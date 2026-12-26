//! A frame as a Parquet file, and back.
//!
//! The one property that matters is that a replica's rows are the worker's: the engine's digest of
//! what [`decode`] returns is the digest of what [`encode`] was given, for every frame there is.
//! Everything else is chosen so that dagpane's own reader, and anybody's, reads it cheaply:
//!
//! - **Types.** `int` is `INT64`, `float` is `DOUBLE`, `bool` is `BOOLEAN` and `text` is a UTF-8
//!   string, every one of them nullable. A file's types are the frame's, so nothing is inferred
//!   again from what the rows happen to hold: a column with no value in it is still an `int`.
//! - **No statistics and no indexes.** Nothing here reads part of a snapshot, and a page's header
//!   that repeats its longest strings is one the reader has to bound.
//! - **zstd**, at its fastest: a snapshot is written once and fetched by every replica.
//! - **Bounded pieces.** A row group ends at a number of rows or of bytes of text, whichever comes
//!   first, and a page with the batch it is in, so neither side holds much more than the encoded
//!   file and the frame.
//! - **The same rows are the same bytes**, for one release: no time, no host, and no version of
//!   the writer in the file. When they were read, and what they said of themselves, is in the
//!   status beside it — so a label can change without the rows being another file's.

use std::sync::Arc;

use arrow_array::builder::{BooleanBuilder, Float64Builder, Int64Builder, StringBuilder};
use arrow_array::{ArrayRef, RecordBatch, RecordBatchOptions};
use arrow_schema::{DataType, Field, Schema};
use dagpane_core::frame::{Frame, FrameBuilder};
use dagpane_core::{ColumnType, Value};
use parquet::arrow::arrow_writer::{ArrowWriter, ArrowWriterOptions};
use parquet::basic::{Compression, ZstdLevel};
use parquet::file::properties::{EnabledStatistics, WriterProperties};

use crate::parquet::{load_bytes, schema_bytes, Limits, ParquetError};

/// What a file says wrote it. Without a version, so that an upgrade alone changes no byte.
const CREATED_BY: &str = "dagpane";

/// The most rows encoded at a time, and the bytes of text that end a batch before that.
const BATCH_ROWS: usize = 8192;
const BATCH_TEXT: usize = 1024 * 1024;

/// The most rows of a row group, and the bytes of text that end one before that. The reader decodes
/// a row group at a time and never a batch across two, so this is also what keeps a batch of
/// long strings within the two gigabytes an array of them can hold.
const GROUP_ROWS: usize = 128 * 1024;
const GROUP_TEXT: usize = 64 * 1024 * 1024;

/// `frame` as a Parquet file.
///
/// # Errors
///
/// What the encoder would not take, or a frame whose cells are not of the types it says its
/// columns are. No frame a source loads is either.
pub fn encode(frame: &dyn Frame) -> Result<Vec<u8>, String> {
    let columns = frame.schema();
    let schema = Arc::new(Schema::new(
        columns
            .iter()
            .map(|(name, ty)| Field::new(name, data_type(*ty), true))
            .collect::<Vec<_>>(),
    ));
    let properties = WriterProperties::builder()
        .set_created_by(CREATED_BY.to_string())
        .set_compression(Compression::ZSTD(
            ZstdLevel::try_new(1).map_err(|e| e.to_string())?,
        ))
        .set_statistics_enabled(EnabledStatistics::None)
        .set_offset_index_disabled(true)
        .set_max_row_group_row_count(Some(GROUP_ROWS))
        .build();
    let mut writer = ArrowWriter::try_new_with_options(
        Vec::new(),
        Arc::clone(&schema),
        // The Arrow schema an Arrow writer would add says nothing the Parquet one does not.
        ArrowWriterOptions::new()
            .with_properties(properties)
            .with_skip_arrow_metadata(true),
    )
    .map_err(|e| e.to_string())?;

    let rows = frame.rows();
    let texts: Vec<usize> = (0..columns.len())
        .filter(|&c| columns[c].1 == ColumnType::Text)
        .collect();
    let (mut start, mut group_text) = (0, 0);
    while start < rows {
        let (mut end, mut text) = (start, 0);
        while end < rows && end - start < BATCH_ROWS && text < BATCH_TEXT {
            for &c in &texts {
                text += frame.text_at(end, c).map_or(0, |t| t.len());
            }
            end += 1;
        }
        let arrays = columns
            .iter()
            .enumerate()
            .map(|(c, (name, ty))| array(frame, c, name, *ty, start, end))
            .collect::<Result<Vec<_>, _>>()?;
        let batch = RecordBatch::try_new_with_options(
            Arc::clone(&schema),
            arrays,
            &RecordBatchOptions::new().with_row_count(Some(end - start)),
        )
        .map_err(|e| e.to_string())?;
        writer.write(&batch).map_err(|e| e.to_string())?;
        group_text += text;
        if group_text >= GROUP_TEXT {
            writer.flush().map_err(|e| e.to_string())?;
            group_text = 0;
        }
        start = end;
    }
    writer.into_inner().map_err(|e| e.to_string())
}

fn data_type(ty: ColumnType) -> DataType {
    match ty {
        ColumnType::Int => DataType::Int64,
        ColumnType::Float => DataType::Float64,
        ColumnType::Bool => DataType::Boolean,
        ColumnType::Text => DataType::Utf8,
    }
}

/// One column's cells from row `start` to before `end`.
fn array(
    frame: &dyn Frame,
    col: usize,
    name: &str,
    ty: ColumnType,
    start: usize,
    end: usize,
) -> Result<ArrayRef, String> {
    let odd = |row: usize, found: &Value| {
        // Its type and never its value, which is a row's.
        format!(
            "column `{}`, row {row}: a cell that is not {ty}, but {}",
            crate::text::shown(name),
            found.type_name()
        )
    };
    let rows = start..end;
    macro_rules! typed {
        ($builder:expr, $variant:ident) => {{
            let mut out = $builder;
            for row in rows {
                match frame.value_at(row, col) {
                    Value::$variant { v } => out.append_value(v),
                    Value::Null => out.append_null(),
                    other => return Err(odd(row, &other)),
                }
            }
            Arc::new(out.finish()) as ArrayRef
        }};
    }
    Ok(match ty {
        ColumnType::Int => typed!(Int64Builder::with_capacity(end - start), Int),
        ColumnType::Float => typed!(Float64Builder::with_capacity(end - start), Float),
        ColumnType::Bool => typed!(BooleanBuilder::with_capacity(end - start), Bool),
        ColumnType::Text => {
            let mut out = StringBuilder::new();
            for row in rows {
                // Lent by the frame, where `value_at` would build a string for each cell.
                match frame.text_at(row, col) {
                    Some(text) => out.append_value(text),
                    None => out.append_null(),
                }
            }
            Arc::new(out.finish())
        }
    })
}

/// What a file of `rows` rows may hold when it is read back: as many rows as its status says, and
/// however many bytes they take. The worker held them to the manifest's limits when it read them
/// from the origin, and a second opinion here could only be a different one.
fn limits(rows: u64) -> Limits {
    Limits {
        max_rows: rows,
        max_bytes: u64::MAX,
    }
}

/// The rows of a file [`encode`] made, read into `into`. One of more than `rows` rows is refused
/// before any is read.
///
/// # Errors
///
/// [`ParquetError`] for bytes that are not such a file.
pub fn decode(
    file: Vec<u8>,
    rows: u64,
    into: Box<dyn FrameBuilder>,
) -> Result<Arc<dyn Frame>, ParquetError> {
    load_bytes(file.into(), limits(rows), None, into)
}

/// The columns of a file [`encode`] made.
///
/// # Errors
///
/// As [`decode`].
pub(super) fn schema(file: Vec<u8>, rows: u64) -> Result<Vec<(String, ColumnType)>, ParquetError> {
    schema_bytes(&file.into(), limits(rows), None)
}
