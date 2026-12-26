//! Parquet: a file, or a response body, into a frame — refused before a data page
//! is read when it cannot fit.
//!
//! Decision **D2** (`docs/data-to-decision-D2-dagpane-parquet.md` at the repository root) put
//! this reader in dagpane's first year: every table the rest of the suite produces is Parquet,
//! and the workaround — Lakeleto's CSV export — needs a running Lakeleto, loses types and hides
//! the table's provenance behind a header. This is **a reader, not an engine**: it reads whole
//! files into the frame the caller chose, the same contract [`crate::csv`] keeps.
//!
//! # What it maps, and what it refuses by name
//!
//! | Parquet / Arrow type | dagpane | |
//! |---|---|---|
//! | signed ints, `uint8`–`uint32` | `Int` | |
//! | `uint64` | `Int` | a value past `i64::MAX` refuses the source, never wraps |
//! | `float16`/`32`/`64` | `Float` | |
//! | decimals (up to 128 bits) | `Float` | a stated precision trade-off: a dashboard plots it |
//! | `bool` | `Bool` | |
//! | strings | `Text` | dictionary-encoded where the file and the backend allow |
//! | dates | `Text`, `YYYY-MM-DD` | what K3's date axis plots |
//! | timestamps | `Text`, `YYYY-MM-DDTHH:MM:SS[.f]`, `Z` when UTC-adjusted | the same |
//! | an all-null column | `Text`, all nulls | |
//!
//! Everything else — nested columns (lists, structs, maps), binary, times of day, durations,
//! intervals, 256-bit decimals — is **refused with the column's name**. So is a codec other than
//! Snappy or zstd (or none), and the `DELTA_BYTE_ARRAY` encoding. Never misread, never a column
//! of garbage that looks like data.
//!
//! # How a load stays bounded
//!
//! A row limit alone does not bound memory, because one row can hold a large value; and a
//! file's sizes describe *encoded* pages — a dictionary-encoded column can repeat one long
//! string many times in a few bytes. Worse, the parquet crate believes what it parses: it
//! reserves room for as many list elements as a footer claims, and for as many bytes as a page
//! header says the page decompresses to, before reading either. So every allocation a load
//! makes is admitted before it is made, against [`Limits::max_bytes`] (`L`):
//!
//! 0. **One read.** A file is read whole, capped at `L`, before anything else, as a CSV is; every
//!    check and the decode then read those bytes, so a file rewritten on disk mid-load cannot
//!    hand the decoder something no check saw. A file read for the columns it names reads its
//!    footer, then only those columns' chunks — those, with the footer, are what `L` caps — and
//!    every later step reads those parts in the same way (see "Reading some of the columns").
//! 1. **The footer**, before the crate parses it: walked here (the `thrift` module), every list
//!    checked against the bytes that would have to hold it, and what the parse will build
//!    counted. More than `L/4` is refused, and the crate then parses the very bytes walked. (A
//!    22-byte file whose schema claimed two billion elements made the crate ask for 192 GiB,
//!    and a failed allocation aborts the process.)
//! 2. **The row count**: the row groups' own, which the header must agree with; over
//!    [`Limits::max_rows`] is refused. Then every type, codec and encoding.
//! 3. **Every page header**, before any page is decompressed: each chunk's pages must lie inside
//!    it and add up to its rows, each data page's encoding is checked again (a footer can hide
//!    `DELTA_BYTE_ARRAY`), at most one page a chunk holds no rows (so the work is in proportion
//!    to the rows), and the pages decoding holds at once — each column's largest
//!    dictionary page and largest data page, plus one more for a decompression's copy — must fit
//!    in `L/4`. The crate decompresses into exactly the size a header states and refuses data
//!    that does not fit, so a page costs at most what was admitted here.
//! 4. **The frame**, estimated column by column the way the Arrow backend will store it: eight
//!    bytes a row for numbers; for text kept dictionary-encoded, the dictionary once plus four
//!    bytes a row; for text held plain, its pages when they hold the values, and — when they
//!    are dictionary-encoded, so that how far they expand depends on how often each value
//!    repeats — a pass over the column's keys that measures it. Over `L` is refused, before the
//!    frame exists. The backend is told each text column's size, so it sizes its buffers once
//!    instead of doubling them.
//! 5. **While decoding**, row groups are read one at a time, in batches sized from the page
//!    survey so one batch is at most `L/16` (or one row, which step 3 already bounded). Each
//!    batch is counted before it is pushed into the frame, and a running total past `L`
//!    refuses the source — a check that no longer depends on the steps above being right.
//!
//! Peak memory is then the frame (at most `L`), the footer's parse and the pages (each at most
//! `L/4`), one batch, and the file or HTTP body itself, held while it is read and capped at the
//! same limit. `tests/parquet_memory.rs` measures it with a
//! counting allocator, for honest files near their limits and for files built to make the crate
//! over-allocate.
//!
//! Every cell is counted the way the builder says it stores one ([`FrameBuilder::layout`]). The
//! Arrow backend (`dagpane-frame-arrow`), which the binaries ship, keeps text contiguous and
//! dictionary-encoded where the [`ColumnHint`] says that pays. The reference `TableBuilder`
//! holds a `String` a cell, so there a repetitive text column counts — and is refused — at its
//! expanded size. [`schema_file`] and [`schema_bytes`] count for the Arrow backend.
//!
//! # Reading some of the columns
//!
//! Every load and schema entry point takes `columns` (the provenance readers, which read the
//! footer alone, do not): `None` reads every column, in the file's order; `Some(names)` reads
//! those, by the names the file gives them, in the order named. A column not named is never
//! decoded, surveyed or counted, and is never a reason to refuse the file: a nested column, a
//! codec this reader does not take, a page too large for the budget — none of them matter in a
//! column the load does not read. The steps above then run over the named
//! columns only, so the frame, the pages, the batch and the estimate are theirs alone.
//!
//! For a file it narrows step 0 too: the footer is read and checked first — every refusal it
//! can make, a misnamed column included, is made before anything else is read — and then only
//! the named columns' chunks, so a file far larger than the limit reads when the columns named
//! are small. The byte limit holds what is read: the footer and those chunks. Bytes already in
//! hand — an HTTP body — are held whole. A name the file does not have, a name given twice, or
//! an empty list is refused, naming the columns the file has.
//!
//! A column name in an error is the file's own text, so an error shows at most 64 characters
//! of one, with any control character replaced: a file cannot flood a log line, or break it.
//!
//! # Provenance
//!
//! A table Lakeleto wrote carries `lakeleto.provenance` in its footer: the name it was created
//! as, when, and how many rows. [`provenance_file`] and [`provenance_bytes`] read it from the
//! footer alone, without touching a row.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use ::parquet::arrow::arrow_reader::{
    ArrowReaderMetadata, ArrowReaderOptions, ParquetRecordBatchReaderBuilder,
};
use ::parquet::arrow::ProjectionMask;
use ::parquet::basic::{Compression, Encoding};
use ::parquet::column::page::{Page, PageReader};
use ::parquet::file::metadata::{ParquetMetaData, ParquetMetaDataReader};
use ::parquet::file::reader::{ChunkReader, Length};
use ::parquet::file::serialized_reader::SerializedPageReader;
use arrow_array::cast::AsArray;
use arrow_array::types::{
    Date32Type, Date64Type, Decimal128Type, Decimal32Type, Decimal64Type, Float16Type, Float32Type,
    Float64Type, Int16Type, Int32Type, Int64Type, Int8Type, TimestampMicrosecondType,
    TimestampMillisecondType, TimestampNanosecondType, TimestampSecondType, UInt16Type, UInt32Type,
    UInt64Type, UInt8Type,
};
use arrow_array::{Array, ArrayRef};
use arrow_schema::{DataType, Field, Schema, TimeUnit};
use bytes::{Buf, Bytes};

use dagpane_core::frame::{ColumnHint, Frame, FrameBuilder, Layout};
use dagpane_core::ColumnType;

pub use crate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_ROWS};

use crate::calendar;
use crate::text::shown;

mod thrift;

/// The Arrow backend's own rule for when text is dictionary-encoded, copied so the accounting
/// here counts a column the way that backend will hold it. A test in this crate fails if the
/// two drift apart.
pub(crate) const DICTIONARY_MAX_DISTINCT: u64 = 4096;
/// See [`DICTIONARY_MAX_DISTINCT`].
pub(crate) const DICTIONARY_MAX_RATIO: f64 = 0.5;

/// The most rows decoded at once, and the share of the byte limit one batch may take.
const MAX_BATCH_ROWS: usize = 8192;
const BATCH_SHARE: u64 = 16;
/// The share of the byte limit the footer may take parsed, and the share the pages decoding
/// holds at once may take.
pub(crate) const FOOTER_SHARE: u64 = 4;
const PAGE_SHARE: u64 = 4;
/// The longest page header read: enough for statistics an old writer kept untruncated.
const MAX_PAGE_HEADER: u64 = 1024 * 1024;

/// How much a Parquet source may hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Rows, checked against the footer's count before anything is read.
    pub max_rows: u64,
    /// Bytes: the file or body itself, and what the frame holds once decoded.
    pub max_bytes: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_rows: DEFAULT_MAX_ROWS,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

/// Why a Parquet source could not be read.
#[derive(Debug)]
pub enum ParquetError {
    /// The file could not be opened or read.
    Io(io::Error),
    /// The source was read far enough to be refused: a limit, a codec, an encoding or a type
    /// this reader does not take. The message names the column or the limit.
    Refused(String),
    /// The bytes are not Parquet this reader can parse.
    Malformed(String),
}

impl fmt::Display for ParquetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParquetError::Io(e) => write!(f, "{e}"),
            ParquetError::Refused(why) => f.write_str(why),
            ParquetError::Malformed(why) => write!(f, "not readable as Parquet: {why}"),
        }
    }
}

impl std::error::Error for ParquetError {}

impl From<io::Error> for ParquetError {
    fn from(e: io::Error) -> ParquetError {
        ParquetError::Io(e)
    }
}

fn malformed(e: impl fmt::Display) -> ParquetError {
    ParquetError::Malformed(e.to_string())
}

/// What a table Lakeleto wrote says about itself (`lakeleto.provenance` in the footer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provenance {
    /// The name it was created as, such as `marts/revenue_by_city`.
    pub name: Option<String>,
    /// When, in milliseconds since the Unix epoch.
    pub created_at_ms: Option<u64>,
    /// How many rows Lakeleto wrote.
    pub rows: Option<u64>,
    /// The footer entry as written, for anything the fields above do not carry.
    pub raw: String,
}

/// The footer key Lakeleto writes its provenance under.
pub const PROVENANCE_KEY: &str = "lakeleto.provenance";

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

/// Read a Parquet file into `into`: every column when `columns` is `None`, else the columns
/// it names, in its order (see "Reading some of the columns" above).
///
/// # Errors
///
/// [`ParquetError`]: the file could not be opened, was refused by name, or is not Parquet.
pub fn load_file(
    path: &Path,
    limits: Limits,
    columns: Option<&[String]>,
    into: Box<dyn FrameBuilder>,
) -> Result<Arc<dyn Frame>, ParquetError> {
    load_file_told(path, limits, columns, into).map(|(frame, _)| frame)
}

/// [`load_file`], and the `lakeleto.provenance` entry of the footer **this** read: the bytes
/// the rows were decoded from, not the file read again, so a file replaced in between cannot
/// lend its rows another table's name. An entry that will not read is `None`, never an error.
///
/// # Errors
///
/// As [`load_file`].
pub fn load_file_told(
    path: &Path,
    limits: Limits,
    columns: Option<&[String]>,
    into: Box<dyn FrameBuilder>,
) -> Result<(Arc<dyn Frame>, Option<Provenance>), ParquetError> {
    match columns {
        None => {
            let bytes = read_whole(path, limits.max_bytes)?;
            let told = provenance_bytes(&bytes).ok().flatten();
            Ok((load_bytes(bytes, limits, None, into)?, told))
        }
        Some(columns) => {
            let (parts, footer) = read_columns(path, limits, columns)?;
            let told = provenance_in(&footer.meta);
            let plan = Plan::from_footer(footer, &parts, parts.len, limits, into.layout())?;
            Ok((decode(&plan, &parts, into)?, told))
        }
    }
}

/// Read Parquet bytes already in hand — an HTTP body, a test fixture — into `into`.
///
/// # Errors
///
/// As [`load_file`].
pub fn load_bytes(
    bytes: Bytes,
    limits: Limits,
    columns: Option<&[String]>,
    into: Box<dyn FrameBuilder>,
) -> Result<Arc<dyn Frame>, ParquetError> {
    let plan = Plan::of(&bytes, limits, columns, into.layout())?;
    decode(&plan, &bytes, into)
}

/// The columns a Parquet file will produce, with every refusal a load would make before
/// decoding — counted for the Arrow backend, which is the one a binary that reads Parquet
/// ships. A load into a builder that holds a string a cell counts its text as that builder
/// will hold it, and refuses sooner.
///
/// # Errors
///
/// As [`load_file`].
pub fn schema_file(
    path: &Path,
    limits: Limits,
    columns: Option<&[String]>,
) -> Result<Vec<(String, ColumnType)>, ParquetError> {
    match columns {
        None => schema_bytes(&read_whole(path, limits.max_bytes)?, limits, None),
        Some(columns) => {
            let (parts, footer) = read_columns(path, limits, columns)?;
            Ok(Plan::from_footer(footer, &parts, parts.len, limits, Layout::Columnar)?.schema())
        }
    }
}

/// [`schema_file`] for bytes in hand.
///
/// # Errors
///
/// As [`load_file`].
pub fn schema_bytes(
    bytes: &Bytes,
    limits: Limits,
    columns: Option<&[String]>,
) -> Result<Vec<(String, ColumnType)>, ParquetError> {
    Ok(Plan::of(bytes, limits, columns, Layout::Columnar)?.schema())
}

/// The `lakeleto.provenance` entry of a Parquet file's footer, if it has one. Reads the footer
/// only.
///
/// # Errors
///
/// [`ParquetError::Io`] or [`ParquetError::Malformed`]; a missing or unparseable entry is
/// `Ok(None)` or a [`Provenance`] with only `raw` set, never an error.
pub fn provenance_file(path: &Path) -> Result<Option<Provenance>, ParquetError> {
    provenance_of(&File::open(path)?)
}

/// [`provenance_file`] for bytes in hand.
///
/// # Errors
///
/// As [`provenance_file`].
pub fn provenance_bytes(bytes: &Bytes) -> Result<Option<Provenance>, ParquetError> {
    provenance_of(bytes)
}

fn provenance_of<R: ChunkReader>(input: &R) -> Result<Option<Provenance>, ParquetError> {
    // The footer is walked first here too — its parse is where a hostile file does its damage
    // — and parsed from the very bytes the walk checked.
    let footer = check_footer(input, input.len(), DEFAULT_MAX_BYTES / FOOTER_SHARE)?;
    let meta = ParquetMetaDataReader::decode_metadata(&footer).map_err(malformed)?;
    Ok(provenance_in(&meta))
}

/// The `lakeleto.provenance` entry of a footer already decoded.
fn provenance_in(meta: &ParquetMetaData) -> Option<Provenance> {
    let raw = meta
        .file_metadata()
        .key_value_metadata()
        .and_then(|kv| kv.iter().find(|e| e.key == PROVENANCE_KEY))
        .and_then(|e| e.value.clone())?;
    let json: Option<serde_json::Value> = serde_json::from_str(&raw).ok();
    let field = |k: &str| json.as_ref().and_then(|j| j.get(k));
    Some(Provenance {
        name: field("name").and_then(|v| v.as_str()).map(str::to_string),
        created_at_ms: field("created_at_ms").and_then(|v| v.as_u64()),
        rows: field("rows").and_then(|v| v.as_u64()),
        raw,
    })
}

// ---------------------------------------------------------------------------
// The plan: everything decided from the footer
// ---------------------------------------------------------------------------

/// A Parquet file, read whole and once. Every check and the decode then read these bytes, so a
/// file rewritten on disk while it is loaded cannot hand the decoder anything the checks did
/// not see — and the footer, the page headers and the pages are each read from one place. A
/// CSV is read whole the same way; this one is capped at the source's byte limit first.
fn read_whole(path: &Path, max_bytes: u64) -> Result<Bytes, ParquetError> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    if len > max_bytes {
        return Err(too_large(len, max_bytes));
    }
    let mut buf = Vec::with_capacity(len as usize);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    // Grown since it was measured: still capped.
    if buf.len() as u64 > max_bytes {
        return Err(too_large(buf.len() as u64, max_bytes));
    }
    Ok(Bytes::from(buf))
}

fn too_large(len: u64, max_bytes: u64) -> ParquetError {
    ParquetError::Refused(format!(
        "the file is {len} bytes, over this source's limit of {max_bytes} bytes"
    ))
}

/// A Parquet file read for the columns it names: its footer, then the chunks of those columns
/// and nothing else. The footer decides first — every refusal it can make is made before a
/// chunk is read — and the bytes read, footer included, are held to the source's limit, so a
/// file far larger than the limit reads when the columns named are small.
///
/// The reading is [`read_columns_from`]'s, which an object in a bucket shares.
///
/// The footer and the chunks are separate reads of one open file. Nothing past this point reads
/// the file — every check and the decode read these parts — so a file rewritten in place between
/// them is refused as malformed when its chunks disagree with its footer. A rewrite in place that
/// keeps the same layout is not detected, and can hand over columns from two versions: a file is
/// replaced by renaming a new one over it (an open handle keeps reading the old one), never
/// overwritten in place while it is read. Reading it whole narrows that window to one read; it
/// does not close it either.
fn read_columns(
    path: &Path,
    limits: Limits,
    columns: &[String],
) -> Result<(Parts, Footer), ParquetError> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    read_columns_from(&file, len, limits, columns)
}

/// Something read by byte ranges: a file, or an object in a bucket (`crate::bucket`). Its
/// [`ChunkReader`] side reads the footer; [`Ranges::read_range`] reads each range of chunks.
pub(crate) trait Ranges: ChunkReader {
    /// `len` bytes at `start`, all of them or an error.
    fn read_range(&self, start: u64, len: usize) -> io::Result<Bytes>;

    /// The most bytes between two ranges worth reading through rather than asking for each
    /// apart. Nothing, for a file, whose reads cost a call each; a store's requests cost a round
    /// trip each, and an object read for a few columns over many row groups is asked for many.
    fn gap(&self) -> u64 {
        0
    }

    /// How many of the input's last bytes this reader holds once the footer is read: a store's
    /// reader takes the footer's length and the footer itself in one request for the end of the
    /// object, and keeps it. A footer inside those bytes is a slice of them; one longer was read
    /// apart and is held beside them. Nothing, for a file.
    fn tail(&self) -> u64 {
        0
    }
}

impl Ranges for File {
    fn read_range(&self, start: u64, len: usize) -> io::Result<Bytes> {
        let mut buf = vec![0u8; len];
        (&*self).seek(SeekFrom::Start(start))?;
        (&*self).read_exact(&mut buf)?;
        Ok(Bytes::from(buf))
    }
}

/// [`load_file`] with `columns`, for anything read by ranges: a file of `len` bytes, or an
/// object of that size.
#[cfg_attr(not(feature = "bucket"), allow(dead_code))]
pub(crate) fn load_ranges<R: Ranges>(
    input: &R,
    len: u64,
    limits: Limits,
    columns: &[String],
    into: Box<dyn FrameBuilder>,
) -> Result<Arc<dyn Frame>, ParquetError> {
    let (parts, footer) = read_columns_from(input, len, limits, columns)?;
    let plan = Plan::from_footer(footer, &parts, parts.len, limits, into.layout())?;
    decode(&plan, &parts, into)
}

/// [`schema_file`] with `columns`, as [`load_ranges`].
#[cfg_attr(not(feature = "bucket"), allow(dead_code))]
pub(crate) fn schema_ranges<R: Ranges>(
    input: &R,
    len: u64,
    limits: Limits,
    columns: &[String],
) -> Result<Vec<(String, ColumnType)>, ParquetError> {
    let (parts, footer) = read_columns_from(input, len, limits, columns)?;
    Ok(Plan::from_footer(footer, &parts, parts.len, limits, Layout::Columnar)?.schema())
}

/// Refuse a file that has a column of one of `names`, which something other than the file says —
/// a read of only some of its columns would never come across it. The footer says; a reader that
/// keeps its input's end reads it from there, so this costs a request only for a footer longer
/// than that.
#[cfg_attr(not(feature = "bucket"), allow(dead_code))]
pub(crate) fn refuse_columns<R: ChunkReader>(
    input: &R,
    len: u64,
    limits: Limits,
    names: &[String],
) -> Result<(), ParquetError> {
    if names.is_empty() {
        return Ok(());
    }
    let footer = check_footer(input, len, limits.max_bytes / FOOTER_SHARE)?;
    let meta = ParquetMetaDataReader::decode_metadata(&footer).map_err(malformed)?;
    let fields = meta.file_metadata().schema_descr().root_schema();
    let has = |name: &&String| {
        fields
            .get_fields()
            .iter()
            .any(|f| f.name() == name.as_str())
    };
    match names.iter().find(has) {
        Some(name) => Err(ParquetError::Refused(format!(
            "it has a column `{name}` of its own, and `partitions` makes one of that name from \
             its key; leave it out of `partitions` to read the file's"
        ))),
        None => Ok(()),
    }
}

/// How many rows a file has, as its footer says: for a read of none of its columns.
#[cfg_attr(not(feature = "bucket"), allow(dead_code))]
pub(crate) fn count_rows<R: ChunkReader>(
    input: &R,
    len: u64,
    limits: Limits,
) -> Result<u64, ParquetError> {
    let footer = check_footer(input, len, limits.max_bytes / FOOTER_SHARE)?;
    let meta = ParquetMetaDataReader::decode_metadata(&footer).map_err(malformed)?;
    row_count(
        meta.file_metadata().num_rows(),
        meta.row_groups().iter().map(|rg| rg.num_rows()),
    )
}

/// The ranges [`load_ranges`] asks for after the footer, each as its start and end: what a store
/// can be asked for ahead of the read, several at a time. The footer is read to know them.
#[cfg_attr(not(feature = "bucket"), allow(dead_code))]
pub(crate) fn ranges_wanted<R: Ranges>(
    input: &R,
    len: u64,
    limits: Limits,
    columns: &[String],
) -> Result<Vec<(u64, u64)>, ParquetError> {
    Ok(footer_and_ranges(input, len, limits, columns)?.1)
}

/// The footer, and what to read next: the chunks of the columns named, held to the limit.
fn footer_and_ranges<R: Ranges>(
    input: &R,
    len: u64,
    limits: Limits,
    columns: &[String],
) -> Result<(Footer, Vec<(u64, u64)>), ParquetError> {
    let footer = Footer::read(input, len, limits, Some(columns))?;
    let ranges = footer.chunk_ranges(len)?;
    // The end of the input the reader holds counts once with a footer inside it, and beside a
    // footer read apart.
    let tail = input.tail();
    let held = if footer.footer_bytes <= tail {
        tail
    } else {
        footer.footer_bytes.saturating_add(tail)
    };
    let wanted = ranges
        .iter()
        .map(|(start, end)| end - start)
        .fold(held, u64::saturating_add);
    if wanted > limits.max_bytes {
        return Err(ParquetError::Refused(format!(
            "the columns named are {wanted} bytes of a {len}-byte file, footer included, over \
             this source's limit of {} bytes",
            limits.max_bytes
        )));
    }
    // Gaps read through are bytes held like any other, so they come out of what the limit has
    // left over the chunks themselves.
    let ranges = coalesce(ranges, input.gap(), limits.max_bytes - wanted);
    Ok((footer, ranges))
}

fn read_columns_from<R: Ranges>(
    input: &R,
    len: u64,
    limits: Limits,
    columns: &[String],
) -> Result<(Parts, Footer), ParquetError> {
    let (footer, ranges) = footer_and_ranges(input, len, limits, columns)?;
    let mut parts = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        parts.push((start, input.read_range(start, (end - start) as usize)?));
    }
    Ok((
        Parts {
            len,
            parts: parts.into(),
        },
        footer,
    ))
}

/// `ranges` (sorted, apart) with the gaps between them read through where a gap is at most `gap`
/// bytes: the smallest first, and only while the gaps read through add up to no more than
/// `slack`. One request for many where the store's round trips cost more than its bytes, and
/// never a byte past the limit to save one.
fn coalesce(ranges: Vec<(u64, u64)>, gap: u64, slack: u64) -> Vec<(u64, u64)> {
    if gap == 0 || ranges.len() < 2 {
        return ranges;
    }
    let mut gaps: Vec<(u64, usize)> = ranges
        .windows(2)
        .enumerate()
        .map(|(i, w)| (w[1].0.saturating_sub(w[0].1), i))
        .filter(|&(g, _)| g <= gap)
        .collect();
    gaps.sort_unstable();
    let mut joined = vec![false; ranges.len() - 1];
    let mut spent = 0u64;
    for (g, i) in gaps {
        match spent.checked_add(g) {
            Some(total) if total <= slack => {
                spent = total;
                joined[i] = true;
            }
            _ => break,
        }
    }
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for (i, range) in ranges.into_iter().enumerate() {
        match out.last_mut() {
            Some(last) if i > 0 && joined[i - 1] => last.1 = range.1,
            _ => out.push(range),
        }
    }
    out
}

/// The parts of a file a load read, each at its offset in the file: what the page survey, the
/// dictionary pages, the measure and the decode read from when a source names its columns. A
/// read outside them is an error, never a read of the file.
#[derive(Clone, Debug)]
struct Parts {
    /// The file's length: offsets are the file's own.
    len: u64,
    /// Sorted by offset, none overlapping or touching.
    parts: Arc<[(u64, Bytes)]>,
}

impl Parts {
    /// The part holding offset `start`, from `start` to that part's end.
    fn tail_at(&self, start: u64) -> ::parquet::errors::Result<Bytes> {
        let i = self.parts.partition_point(|(at, _)| *at <= start);
        if let Some((at, bytes)) = i.checked_sub(1).and_then(|i| self.parts.get(i)) {
            let from = usize::try_from(start - at).unwrap_or(usize::MAX);
            if from <= bytes.len() {
                return Ok(bytes.slice(from..));
            }
        }
        Err(::parquet::errors::ParquetError::General(format!(
            "offset {start} is outside the column chunks read"
        )))
    }
}

impl Length for Parts {
    fn len(&self) -> u64 {
        self.len
    }
}

impl ChunkReader for Parts {
    type T = bytes::buf::Reader<Bytes>;

    fn get_read(&self, start: u64) -> ::parquet::errors::Result<Self::T> {
        Ok(self.tail_at(start)?.reader())
    }

    fn get_bytes(&self, start: u64, length: usize) -> ::parquet::errors::Result<Bytes> {
        let rest = self.tail_at(start)?;
        if length > rest.len() {
            return Err(::parquet::errors::ParquetError::General(format!(
                "{length} bytes at offset {start} run past the column chunk read"
            )));
        }
        Ok(rest.slice(..length))
    }
}

/// How one column's values become cells.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Int,
    UInt64,
    Float,
    Decimal(i8),
    Bool,
    Text,
    Date,
    Timestamp(TimeUnit, bool),
    Null,
}

impl Kind {
    fn of(ty: &DataType) -> Option<Kind> {
        Some(match ty {
            DataType::Int8
            | DataType::Int16
            | DataType::Int32
            | DataType::Int64
            | DataType::UInt8
            | DataType::UInt16
            | DataType::UInt32 => Kind::Int,
            DataType::UInt64 => Kind::UInt64,
            DataType::Float16 | DataType::Float32 | DataType::Float64 => Kind::Float,
            DataType::Decimal32(_, s) | DataType::Decimal64(_, s) | DataType::Decimal128(_, s) => {
                Kind::Decimal(*s)
            }
            DataType::Boolean => Kind::Bool,
            DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => Kind::Text,
            DataType::Dictionary(_, v) if matches!(**v, DataType::Utf8 | DataType::LargeUtf8) => {
                Kind::Text
            }
            DataType::Date32 | DataType::Date64 => Kind::Date,
            DataType::Timestamp(unit, tz) => Kind::Timestamp(*unit, tz.is_some()),
            DataType::Null => Kind::Null,
            _ => return None,
        })
    }

    fn column_type(self) -> ColumnType {
        match self {
            Kind::Int | Kind::UInt64 => ColumnType::Int,
            Kind::Float | Kind::Decimal(_) => ColumnType::Float,
            Kind::Bool => ColumnType::Bool,
            Kind::Text | Kind::Date | Kind::Timestamp(..) | Kind::Null => ColumnType::Text,
        }
    }

    /// Bytes a row of this column costs a frame laid out as `layout`, not counting text values.
    fn fixed_bytes(self, layout: Layout) -> u64 {
        const DATE: u64 = DATE_TEXT;
        const TIMESTAMP: u64 = TIMESTAMP_TEXT;
        match layout {
            Layout::Columnar => match self {
                Kind::Int | Kind::UInt64 | Kind::Float | Kind::Decimal(_) => 8,
                Kind::Bool => 1,
                // An offset or a dictionary key — and for a null column, an offset all the same.
                Kind::Text | Kind::Null => 4,
                Kind::Date => DATE + 4,
                Kind::Timestamp(..) => TIMESTAMP + 4,
            },
            Layout::PerCell {
                number,
                boolean,
                text,
            } => {
                let (number, boolean, text) = (number as u64, boolean as u64, text as u64);
                match self {
                    Kind::Int | Kind::UInt64 | Kind::Float | Kind::Decimal(_) => number,
                    Kind::Bool => boolean,
                    Kind::Text | Kind::Null => text,
                    Kind::Date => text + DATE,
                    Kind::Timestamp(..) => text + TIMESTAMP,
                }
            }
        }
    }
}

/// The most bytes a date becomes as text. `YYYY-MM-DD` is ten; a year outside 0–9999 is
/// written unpadded and signed, and a `Date64` reaches years in the hundreds of millions:
/// `-292275055-05-16`. A test holds every extreme to it.
const DATE_TEXT: u64 = 16;
/// The most bytes a timestamp becomes as text, whatever its unit: a wider unit reaches
/// further years and a narrower one more fractional digits, and they meet at thirty —
/// `-292275055-05-16T16:47:04.192Z`, `1677-09-21T00:12:43.145224192Z`.
const TIMESTAMP_TEXT: u64 = 30;

#[derive(Debug)]
struct Col {
    name: String,
    /// Where it is in a decoded batch, which holds the columns read in the file's order.
    at: usize,
    kind: Kind,
    /// What a row of it costs the frame, before its text: [`Kind::fixed_bytes`] in the
    /// builder's layout.
    fixed: u64,
    hint: ColumnHint,
    /// Whether the Arrow backend will hold this text column dictionary-encoded, by its own rule.
    dictionary_layout: bool,
}

#[derive(Debug)]
struct Plan {
    meta: ArrowReaderMetadata,
    /// The fields read, as indices into the file's, ascending: what a decode projects.
    read: Vec<usize>,
    /// In the order the frame holds them.
    columns: Vec<Col>,
    row_groups: usize,
    batch_rows: usize,
    max_bytes: u64,
}

impl Plan {
    fn schema(&self) -> Vec<(String, ColumnType)> {
        self.columns
            .iter()
            .map(|c| (c.name.clone(), c.kind.column_type()))
            .collect()
    }

    /// Everything decided before a value is decoded: from the footer, from every page header,
    /// and from the dictionary pages of text columns — the only place a distinct count and the
    /// longest value can be learned without decoding a row. Each is read only once what reading
    /// it costs has been checked. For bytes in hand, which the limit has to hold whole.
    fn of(
        input: &Bytes,
        limits: Limits,
        columns: Option<&[String]>,
        layout: Layout,
    ) -> Result<Plan, ParquetError> {
        let len = input.len() as u64;
        if len > limits.max_bytes {
            return Err(too_large(len, limits.max_bytes));
        }
        let footer = Footer::read(input, len, limits, columns)?;
        Plan::from_footer(footer, input, len, limits, layout)
    }

    /// The rest of [`Plan::of`], once the footer has decided what is read: from the page
    /// headers and dictionary pages of the columns read, in `input` — the whole file, or the
    /// parts of it [`read_columns`] read — at their offsets in a file of `len` bytes.
    fn from_footer<R: ChunkReader + Clone + 'static>(
        footer: Footer,
        input: &R,
        len: u64,
        limits: Limits,
        layout: Layout,
    ) -> Result<Plan, ParquetError> {
        let Footer {
            options,
            meta,
            fields,
            picked,
            leaves,
            kinds,
            rows,
            ..
        } = footer;
        let n = picked.len();
        let names: Vec<&str> = picked.iter().map(|&f| fields[f].name().as_str()).collect();
        // What an error shows of each: a name comes from the file.
        let labels: Vec<String> = names.iter().map(|n| shown(n).into_owned()).collect();

        // Every page header, before any page is decompressed: what each page holds once
        // decompressed is what the parquet crate allocates for it, so it is checked here.
        let survey = survey(input, len, &meta, &leaves, &labels)?;
        let pages = &survey.columns;
        let resident = pages
            .iter()
            .map(|p| p.max_dictionary.saturating_add(p.max_data))
            .fold(0u64, u64::saturating_add)
            .saturating_add(survey.largest_page);
        let page_budget = limits.max_bytes / PAGE_SHARE;
        if resident > page_budget {
            let (k, widest) = pages
                .iter()
                .enumerate()
                .max_by_key(|(_, p)| p.max_dictionary.saturating_add(p.max_data))
                .map(|(k, p)| (k, p.max_dictionary.max(p.max_data)))
                .unwrap_or((0, 0));
            return Err(ParquetError::Refused(format!(
                "decoding would hold {resident} bytes of pages at once (column `{}` has a page \
                 of {widest} bytes decompressed), over a quarter of this source's limit of {} \
                 bytes",
                labels.get(k).map(String::as_str).unwrap_or("?"),
                limits.max_bytes
            )));
        }

        // Dictionary pages of text columns: distinct counts, the longest value, and their bytes.
        let mut distinct = vec![0u64; n];
        let mut longest = vec![0u64; n];
        let mut dictionary_bytes = vec![0u64; n];
        let mut every_chunk_dict = vec![true; n];
        // Per text column, what the frame holds if the strings are stored expanded.
        let mut expanded = vec![0u64; n];
        let text: Vec<usize> = (0..n).filter(|&k| kinds[k] == Kind::Text).collect();
        for (i, rg) in meta.row_groups().iter().enumerate() {
            let rg_rows = rg.num_rows().max(0) as u64;
            for &k in &text {
                let chunk = survey.chunks[i * n + k];
                let dictionary = if chunk.dictionary {
                    let mut reader = SerializedPageReader::new(
                        Arc::new(input.clone()),
                        chunk_of(rg, i, leaves[k], &labels[k])?,
                        rg_rows as usize,
                        None,
                    )
                    .map_err(malformed)?;
                    match reader.get_next_page().map_err(malformed)? {
                        Some(Page::DictionaryPage {
                            buf, num_values, ..
                        }) => Some((
                            u64::from(num_values),
                            plain_byte_array_stats(&buf, num_values),
                        )),
                        _ => None,
                    }
                } else {
                    None
                };
                match dictionary {
                    Some((count, (bytes, max))) => {
                        distinct[k] = distinct[k].saturating_add(count);
                        longest[k] = longest[k].max(max);
                        dictionary_bytes[k] = dictionary_bytes[k].saturating_add(bytes);
                        // Expanded, a dictionary-encoded chunk is its rows times the average
                        // dictionary value: the best estimate the pages allow. If it is low,
                        // the running total during decoding holds the line: it counts every
                        // string a batch copies and every dictionary a batch hands the frame.
                        let avg = bytes.checked_div(count).unwrap_or(0);
                        expanded[k] = expanded[k]
                            .saturating_add(chunk.stored.max(rg_rows.saturating_mul(avg)));
                    }
                    None => {
                        every_chunk_dict[k] = false;
                        // PLAIN or DELTA_LENGTH: decoded strings are at most their pages.
                        expanded[k] = expanded[k].saturating_add(chunk.stored);
                    }
                }
            }
        }

        // Which text the frame keeps dictionary-encoded: none, for a builder that holds a string
        // a cell; for the Arrow backend, by its own rule.
        let dictionary_layout: Vec<bool> = (0..n)
            .map(|k| {
                layout == Layout::Columnar
                    && kinds[k] == Kind::Text
                    && every_chunk_dict[k]
                    && distinct[k] <= DICTIONARY_MAX_DISTINCT
                    && (distinct[k] as f64) <= rows as f64 * DICTIONARY_MAX_RATIO
            })
            .collect();
        let batch_rows = batch_rows(&kinds, pages, &longest, limits.max_bytes / BATCH_SHARE);

        // Ask for dictionary arrays where every chunk is dictionary-encoded: when arrow-rs can
        // keep the file's dictionary, a batch is keys over a shared dictionary rather than the
        // strings themselves. A field not read keeps the type it was read as.
        let mut slot = vec![None; fields.len()];
        for (k, &f) in picked.iter().enumerate() {
            slot[f] = Some(k);
        }
        let read_schema = Arc::new(Schema::new(
            fields
                .iter()
                .zip(&slot)
                .map(|(f, slot)| match slot {
                    Some(k)
                        if kinds[*k] == Kind::Text
                            && every_chunk_dict[*k]
                            && matches!(f.data_type(), DataType::Utf8) =>
                    {
                        Arc::new(Field::new(
                            f.name(),
                            DataType::Dictionary(
                                Box::new(DataType::Int32),
                                Box::new(DataType::Utf8),
                            ),
                            f.is_nullable(),
                        ))
                    }
                    _ => f.clone(),
                })
                .collect::<Vec<_>>(),
        ));
        let meta = ArrowReaderMetadata::try_new(meta, options.with_schema(read_schema))
            .map_err(malformed)?;

        // What each text column will hold. A column the backend keeps dictionary-encoded: its
        // pages, which hold its dictionaries and any values that fell back to PLAIN. A plain
        // column whose pages hold their values: those pages. A plain column whose pages are
        // dictionary-encoded expands by however often each value repeats, which no header
        // says — so it is measured, below, from its keys.
        let mut text_bytes = vec![0u64; n];
        // The field, then the column: sorted by field, the order a projected batch holds them.
        let mut measured = Vec::new();
        for &k in &text {
            if dictionary_layout[k] {
                text_bytes[k] = pages[k].stored;
            } else if pages[k].dictionary_data {
                measured.push((picked[k], k));
            } else {
                text_bytes[k] = expanded[k];
            }
        }
        measured.sort_unstable();
        let over = |estimate: u64| {
            ParquetError::Refused(format!(
                "decoded, this file would hold an estimated {estimate} bytes ({n} columns × \
                 {rows} rows), over this source's limit of {} bytes",
                limits.max_bytes
            ))
        };
        let mut estimate = kinds
            .iter()
            .map(|kind| rows.saturating_mul(kind.fixed_bytes(layout)))
            .chain(text_bytes.iter().copied())
            .fold(0u64, u64::saturating_add);
        if estimate > limits.max_bytes {
            return Err(over(estimate));
        }
        if !measured.is_empty() {
            let budget = limits.max_bytes - estimate;
            let fields_measured: Vec<usize> = measured.iter().map(|&(f, _)| f).collect();
            match measure(input, &meta, &fields_measured, batch_rows, budget)? {
                Measured::Within(bytes) => {
                    for (&(_, k), b) in measured.iter().zip(bytes) {
                        text_bytes[k] = b;
                        estimate = estimate.saturating_add(b);
                    }
                }
                Measured::Over(b) => return Err(over(estimate.saturating_add(b))),
            }
        }

        // A decoded batch holds the fields read in the file's order, whatever order they were
        // named in.
        let mut read = picked.clone();
        read.sort_unstable();
        let columns = picked
            .iter()
            .enumerate()
            .map(|(k, &f)| {
                let kind = kinds[k];
                let mut hint = ColumnHint {
                    rows: usize::try_from(rows).ok(),
                    ..ColumnHint::default()
                };
                if kind == Kind::Text {
                    if every_chunk_dict[k] {
                        hint.distinct = usize::try_from(distinct[k]).ok();
                    }
                    // An upper bound on the text, so the backend sizes its buffers once rather
                    // than doubling them as the strings arrive: for a dictionary, its values
                    // (the dictionaries, and any that fell back to PLAIN); otherwise all of it.
                    hint.bytes = usize::try_from(if dictionary_layout[k] {
                        dictionary_bytes[k].saturating_add(pages[k].plain_bytes)
                    } else {
                        text_bytes[k]
                    })
                    .ok();
                }
                // Columns this reader renders as text: sized at the widest a value can be,
                // which is what the plan counted, so the backend never grows them past it. An
                // all-null column holds no bytes at all.
                let rendered = match kind {
                    Kind::Date => Some(DATE_TEXT),
                    Kind::Timestamp(..) => Some(TIMESTAMP_TEXT),
                    Kind::Null => Some(0),
                    _ => None,
                };
                if let Some(width) = rendered {
                    hint.bytes = usize::try_from(rows.saturating_mul(width)).ok();
                }
                Col {
                    name: names[k].to_string(),
                    at: read.partition_point(|&r| r < f),
                    kind,
                    fixed: kind.fixed_bytes(layout),
                    hint,
                    dictionary_layout: dictionary_layout[k],
                }
            })
            .collect();

        Ok(Plan {
            row_groups: meta.metadata().num_row_groups(),
            meta,
            read,
            columns,
            batch_rows,
            max_bytes: limits.max_bytes,
        })
    }
}

/// What the footer alone decides: the fields read, their types and leaf columns, and the row
/// count. Every refusal that needs no byte past the footer is made here, so a file read column
/// by column is refused before a byte of its columns is read.
struct Footer {
    options: ArrowReaderOptions,
    meta: Arc<ParquetMetaData>,
    fields: arrow_schema::Fields,
    /// The fields read, as indices into the file's, in the order the frame will hold them.
    picked: Vec<usize>,
    /// The leaf column — the column chunks — holding each.
    leaves: Vec<usize>,
    kinds: Vec<Kind>,
    rows: u64,
    /// The footer as stored, its length and magic included.
    footer_bytes: u64,
}

impl Footer {
    /// Walk, parse and check the footer of `input`, a file of `len` bytes.
    fn read<R: ChunkReader>(
        input: &R,
        len: u64,
        limits: Limits,
        columns: Option<&[String]>,
    ) -> Result<Footer, ParquetError> {
        // A file ends in its footer's length and magic: under a limit too small for those, not
        // a byte is read.
        if limits.max_bytes < 8 {
            return Err(ParquetError::Refused(format!(
                "this source's limit of {} bytes is under the 8 bytes a Parquet file ends in",
                limits.max_bytes
            )));
        }
        // Parsed from the bytes the walk checked, not read again.
        let footer = check_footer(input, len, limits.max_bytes / FOOTER_SHARE)?;
        let footer_bytes = footer.len() as u64 + 8;
        let parsed = ParquetMetaDataReader::decode_metadata(&footer).map_err(malformed)?;
        // The Parquet schema decides the types, not an Arrow schema a writer embedded: the
        // same file must read the same way whichever library wrote it.
        let options = ArrowReaderOptions::new().with_skip_arrow_metadata(true);
        let base =
            ArrowReaderMetadata::try_new(Arc::new(parsed), options.clone()).map_err(malformed)?;
        let meta = base.metadata().clone();
        let fields = base.schema().fields().clone();
        drop(base);

        // The fields read, in the order the frame will hold them. A name the file does not
        // have is the caller's mistake, reported before anything about the file.
        let picked = pick(&fields, columns)?;
        let n = picked.len();
        let labels: Vec<Cow<'_, str>> = picked.iter().map(|&f| shown(fields[f].name())).collect();

        let rows = row_count(
            meta.file_metadata().num_rows(),
            meta.row_groups().iter().map(|rg| rg.num_rows()),
        )?;
        if rows > limits.max_rows {
            return Err(ParquetError::Refused(format!(
                "the footer says {rows} rows, over this source's limit of {}; a dashboard is \
                 meant to read an aggregated table",
                limits.max_rows
            )));
        }

        // Types. Every column read that does not map is named, not just the first.
        let mut kinds = Vec::with_capacity(n);
        let mut unmapped = Vec::new();
        for &f in &picked {
            let field = &fields[f];
            match Kind::of(field.data_type()) {
                Some(k) => kinds.push(k),
                // A nested type prints its children's names, which are the file's text too.
                None => unmapped.push(format!(
                    "`{}` ({})",
                    shown(field.name()),
                    crate::text::capped(&field.data_type().to_string(), crate::text::SHOWN_MESSAGE)
                )),
            }
        }
        if !unmapped.is_empty() {
            return Err(ParquetError::Refused(format!(
                "columns dagpane does not map: {}; nested, binary, time-of-day, duration and \
                 interval columns are not read{}",
                unmapped.join(", "),
                if columns.is_none() {
                    "; a source that names its `columns` reads only those"
                } else {
                    ""
                }
            )));
        }

        // The leaf column — the column chunks — that holds each field read. A field read is
        // one leaf, since a nested type was refused above; a field not read may be nested, so
        // field and leaf indices are not the same and are mapped here.
        let descr = meta.file_metadata().schema_descr();
        if descr.root_schema().get_fields().len() != fields.len() {
            return Err(ParquetError::Malformed(format!(
                "{} top-level columns in the Parquet schema, {} in the Arrow schema read from it",
                descr.root_schema().get_fields().len(),
                fields.len()
            )));
        }
        let mut under = vec![(0usize, 0usize); fields.len()];
        for c in 0..descr.num_columns() {
            if let Some(slot) = under.get_mut(descr.get_column_root_idx(c)) {
                *slot = (slot.0 + 1, c);
            }
        }
        let mut leaves = Vec::with_capacity(n);
        for (k, &f) in picked.iter().enumerate() {
            match under[f] {
                (1, c) => leaves.push(c),
                (count, _) => {
                    return Err(ParquetError::Refused(format!(
                        "column `{}` is held in {count} leaf columns: nested columns are not read",
                        labels[k]
                    )))
                }
            }
        }

        // Codecs and encodings, as the footer states them: a cheap refusal by name before a
        // page header is read. The page survey checks every page's own encoding again.
        for (i, rg) in meta.row_groups().iter().enumerate() {
            for (k, name) in labels.iter().enumerate() {
                let cc = chunk_of(rg, i, leaves[k], name)?;
                match cc.compression() {
                    Compression::UNCOMPRESSED | Compression::SNAPPY | Compression::ZSTD(_) => {}
                    other => {
                        return Err(ParquetError::Refused(format!(
                            "column `{name}` is compressed with {}; this reader takes Snappy, \
                             zstd or none",
                            codec_name(other)
                        )))
                    }
                }
                if cc.encodings().any(|e| e == Encoding::DELTA_BYTE_ARRAY) {
                    return Err(delta_byte_array(name));
                }
            }
        }

        Ok(Footer {
            options,
            meta,
            fields,
            picked,
            leaves,
            kinds,
            rows,
            footer_bytes,
        })
    }

    /// Where each chunk of the columns read lies, as the page reader reads it: sorted, with
    /// ranges that overlap or touch merged. Checked against `len` here, and page by page by
    /// the survey, which reads from exactly these.
    fn chunk_ranges(&self, len: u64) -> Result<Vec<(u64, u64)>, ParquetError> {
        let mut ranges = Vec::with_capacity(self.meta.num_row_groups() * self.leaves.len());
        for (i, rg) in self.meta.row_groups().iter().enumerate() {
            for (&leaf, &f) in self.leaves.iter().zip(&self.picked) {
                let name = shown(self.fields[f].name());
                let cc = chunk_of(rg, i, leaf, &name)?;
                let start = cc.dictionary_page_offset().unwrap_or(cc.data_page_offset());
                let size = cc.compressed_size();
                let range = u64::try_from(start)
                    .ok()
                    .zip(u64::try_from(size).ok())
                    .and_then(|(s, n)| s.checked_add(n).map(|e| (s, e)))
                    .filter(|&(_, e)| e <= len);
                match range {
                    Some(r) => ranges.push(r),
                    None => {
                        return Err(ParquetError::Malformed(format!(
                            "column `{name}` in row group {i} claims {size} bytes at offset \
                             {start} of a {len}-byte file"
                        )))
                    }
                }
            }
        }
        ranges.sort_unstable();
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
        for (start, end) in ranges {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        Ok(merged)
    }
}

/// The fields a load reads, as indices into the file's, in the order the frame will hold them:
/// every one for `None`, else the ones `columns` names, by name.
fn pick(
    fields: &arrow_schema::Fields,
    columns: Option<&[String]>,
) -> Result<Vec<usize>, ParquetError> {
    let Some(names) = columns else {
        return Ok((0..fields.len()).collect());
    };
    if names.is_empty() {
        return Err(ParquetError::Refused(format!(
            "no columns are named to read; the file has {}",
            listed(fields)
        )));
    }
    // The first field of a name, should a file repeat one.
    let mut index: HashMap<&str, usize> = HashMap::with_capacity(fields.len());
    for (f, field) in fields.iter().enumerate() {
        index.entry(field.name().as_str()).or_insert(f);
    }
    let mut named: HashSet<&str> = HashSet::with_capacity(names.len());
    let mut picked = Vec::with_capacity(names.len());
    for name in names {
        if !named.insert(name.as_str()) {
            return Err(ParquetError::Refused(format!(
                "column `{}` is named twice",
                shown(name)
            )));
        }
        let Some(&f) = index.get(name.as_str()) else {
            let hint = dagpane_core::expr::nearest(name, fields.iter().map(|f| f.name().as_str()))
                .map(|n| format!(" — did you mean `{}`?", shown(&n)))
                .unwrap_or_default();
            return Err(ParquetError::Refused(format!(
                "no column `{}` in this file{hint}; it has {}",
                shown(name),
                listed(fields)
            )));
        };
        picked.push(f);
    }
    Ok(picked)
}

/// A file's column names for a message: all of them, or the first few of a wide file.
fn listed(fields: &arrow_schema::Fields) -> String {
    const SHOWN: usize = 12;
    if fields.is_empty() {
        return "no columns".to_string();
    }
    let mut out = fields
        .iter()
        .take(SHOWN)
        .map(|f| format!("`{}`", shown(f.name())))
        .collect::<Vec<_>>()
        .join(", ");
    if fields.len() > SHOWN {
        out.push_str(&format!(" and {} more", fields.len() - SHOWN));
    }
    out
}

enum Measured {
    /// Each measured column's text, in order.
    Within(Vec<u64>),
    /// Over the budget, by this much at least.
    Over(u64),
}

/// The text the fields at `columns` (ascending, the order a projected batch holds them) expand
/// to, decoded from their keys alone: arrow-rs hands a dictionary-encoded page over as keys and
/// its chunk's dictionary — which the page budget already counts — so this pass holds a batch
/// of keys at a time, and stops as soon as the total passes `budget`.
fn measure<R: ChunkReader + Clone + 'static>(
    input: &R,
    meta: &ArrowReaderMetadata,
    columns: &[usize],
    batch_rows: usize,
    budget: u64,
) -> Result<Measured, ParquetError> {
    let mut bytes = vec![0u64; columns.len()];
    let mut total = 0u64;
    let schema = meta.metadata().file_metadata().schema_descr();
    for rg in 0..meta.metadata().num_row_groups() {
        let reader =
            ParquetRecordBatchReaderBuilder::new_with_metadata(input.clone(), meta.clone())
                .with_projection(ProjectionMask::roots(schema, columns.iter().copied()))
                .with_row_groups(vec![rg])
                .with_batch_size(batch_rows)
                .build()
                .map_err(malformed)?;
        for batch in reader {
            let batch = batch.map_err(malformed)?;
            for (k, n) in bytes.iter_mut().enumerate() {
                let array = batch.column(k);
                let len = expanded_len(array).ok_or_else(|| {
                    ParquetError::Malformed(format!(
                        "a text column decoded as {}, which its footer did not say",
                        array.data_type()
                    ))
                })?;
                *n = n.saturating_add(len);
                total = total.saturating_add(len);
            }
            if total > budget {
                return Ok(Measured::Over(total));
            }
        }
    }
    Ok(Measured::Within(bytes))
}

/// The bytes of every string in a text array, as a plain column would hold them.
fn expanded_len(array: &ArrayRef) -> Option<u64> {
    let n = array.len();
    Some(match array.data_type() {
        DataType::Utf8 => {
            let o = array.as_string::<i32>().value_offsets();
            (o[n] - o[0]) as u64
        }
        DataType::LargeUtf8 => {
            let o = array.as_string::<i64>().value_offsets();
            (o[n] - o[0]) as u64
        }
        DataType::Utf8View => {
            let a = array.as_string_view();
            (0..n)
                .filter(|&i| a.is_valid(i))
                .map(|i| a.value(i).len() as u64)
                .sum()
        }
        DataType::Dictionary(k, v) if **k == DataType::Int32 && **v == DataType::Utf8 => {
            let d = array.as_dictionary::<Int32Type>();
            let o = d.values().as_string::<i32>().value_offsets();
            d.keys()
                .iter()
                .flatten()
                .map(|k| (o[k as usize + 1] - o[k as usize]) as u64)
                .sum()
        }
        _ => return None,
    })
}

fn delta_byte_array(column: &str) -> ParquetError {
    ParquetError::Refused(format!(
        "column `{column}` uses DELTA_BYTE_ARRAY, which shares prefixes between values and can \
         expand far past its stored size when decoded; this reader takes PLAIN, \
         DELTA_LENGTH_BYTE_ARRAY and dictionary-encoded text"
    ))
}

// ---------------------------------------------------------------------------
// Before the parquet crate reads: the footer, and every page header
// ---------------------------------------------------------------------------

/// Walk the footer before the parquet crate parses it: every list it holds is checked against
/// the bytes left to hold it, and what the parse will build is counted (see the `thrift` module).
/// Returns the footer it walked, for the parse — which must read these bytes and no others.
fn check_footer<R: ChunkReader>(input: &R, len: u64, budget: u64) -> Result<Bytes, ParquetError> {
    if len < 12 {
        return Err(ParquetError::Malformed(format!(
            "{len} bytes is too short to be Parquet"
        )));
    }
    let tail = input.get_bytes(len - 8, 8).map_err(malformed)?;
    match &tail[4..8] {
        b"PAR1" => {}
        b"PARE" => {
            return Err(ParquetError::Refused(
                "the footer is encrypted; this reader does not decrypt".to_string(),
            ))
        }
        _ => {
            return Err(ParquetError::Malformed(
                "the file does not end in PAR1".to_string(),
            ))
        }
    }
    let footer_len = u64::from(u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]));
    if footer_len + 8 > len {
        return Err(ParquetError::Malformed(format!(
            "the footer says it is {footer_len} bytes, in a {len}-byte file"
        )));
    }
    if footer_len > budget {
        return Err(ParquetError::Refused(format!(
            "the footer is {footer_len} bytes, over a quarter of this source's byte limit"
        )));
    }
    let footer = input
        .get_bytes(len - 8 - footer_len, footer_len as usize)
        .map_err(malformed)?;
    let cost = thrift::footer_cost(&footer)?;
    if cost > budget {
        return Err(ParquetError::Refused(format!(
            "the footer describes {cost} bytes of metadata once parsed, over a quarter of this \
             source's byte limit"
        )));
    }
    Ok(footer)
}

/// Row group `i`'s chunk of leaf column `leaf`, which holds the column named `name`.
fn chunk_of<'m>(
    rg: &'m ::parquet::file::metadata::RowGroupMetaData,
    i: usize,
    leaf: usize,
    name: &str,
) -> Result<&'m ::parquet::file::metadata::ColumnChunkMetaData, ParquetError> {
    rg.columns().get(leaf).ok_or_else(|| {
        ParquetError::Malformed(format!(
            "row group {i} has no column chunk for column `{name}`"
        ))
    })
}

/// What the page headers of one column say, across its row groups.
#[derive(Clone, Copy, Debug)]
struct ColumnPages {
    /// Every page, decompressed, in all.
    stored: u64,
    /// The largest dictionary page and the largest data page, decompressed: what decoding the
    /// column holds at once.
    max_dictionary: u64,
    max_data: u64,
    /// Whether any data page is encoded against a dictionary, which arrow-rs may expand.
    dictionary_data: bool,
    /// Data pages holding their values in the page (PLAIN, DELTA_LENGTH_BYTE_ARRAY): their
    /// bytes in all, the largest, and the fewest rows one holds.
    plain_bytes: u64,
    plain_max: u64,
    plain_min_rows: u64,
}

impl Default for ColumnPages {
    fn default() -> Self {
        ColumnPages {
            stored: 0,
            max_dictionary: 0,
            max_data: 0,
            dictionary_data: false,
            plain_bytes: 0,
            plain_max: 0,
            plain_min_rows: u64::MAX,
        }
    }
}

/// One column chunk's pages.
#[derive(Clone, Copy, Debug, Default)]
struct ChunkPages {
    stored: u64,
    /// Whether the chunk starts with a dictionary page.
    dictionary: bool,
}

#[derive(Debug)]
struct Survey {
    columns: Vec<ColumnPages>,
    /// Row group by row group, column by column.
    chunks: Vec<ChunkPages>,
    /// The largest page anywhere: the one being decompressed may be held twice for a moment.
    largest_page: u64,
}

/// Read every page header of the column chunks of the leaf columns `leaves` (named `names`), in
/// the order and from the bytes the parquet crate's page reader will, and check each against
/// its chunk: inside the file, inside the
/// chunk, its rows adding up to the row group's, its encoding one this reader takes.
fn survey<R: ChunkReader>(
    input: &R,
    len: u64,
    meta: &::parquet::file::metadata::ParquetMetaData,
    leaves: &[usize],
    names: &[String],
) -> Result<Survey, ParquetError> {
    let mut columns = vec![ColumnPages::default(); leaves.len()];
    let mut chunks = Vec::with_capacity(meta.num_row_groups() * leaves.len());
    let mut largest_page = 0u64;
    for (i, rg) in meta.row_groups().iter().enumerate() {
        let rg_rows = rg.num_rows().max(0) as u64;
        for (k, (&leaf, name)) in leaves.iter().zip(names).enumerate() {
            let cc = chunk_of(rg, i, leaf, name)?;
            let col = &mut columns[k];
            let mut chunk = ChunkPages::default();
            // Where the crate starts reading, and how far: `ColumnChunkMetaData::byte_range`,
            // which asserts rather than errs on a negative offset — so it is checked here first.
            let start = cc.dictionary_page_offset().unwrap_or(cc.data_page_offset());
            let size = cc.compressed_size();
            let end = u64::try_from(start)
                .ok()
                .zip(u64::try_from(size).ok())
                .and_then(|(s, n)| s.checked_add(n).map(|e| (s, e)))
                .filter(|&(_, e)| e <= len);
            let Some((mut at, end)) = end else {
                return Err(ParquetError::Malformed(format!(
                    "column `{name}` in row group {i} claims {size} bytes at offset {start} of a \
                     {len}-byte file"
                )));
            };
            let stored_as_is = cc.compression() == Compression::UNCOMPRESSED;
            let mut rows = 0u64;
            let mut first = true;
            // Pages that hold no rows: an index page, an empty data page. A writer has reason
            // for one at most — a chunk of an empty row group — and a file of millions of them
            // would cost a decode time out of all proportion to its rows.
            let mut empty = 0u32;
            while at < end {
                let h = thrift::page_header(
                    input.get_read(at).map_err(malformed)?,
                    (end - at).min(MAX_PAGE_HEADER),
                )?;
                let page_end = at
                    .checked_add(h.header_len)
                    .and_then(|a| a.checked_add(h.compressed))
                    .filter(|&e| e <= end)
                    .ok_or_else(|| {
                        ParquetError::Malformed(format!(
                            "a page of column `{name}` in row group {i} runs past its column chunk"
                        ))
                    })?;
                at = page_end;
                if h.page_type == thrift::INDEX_PAGE
                    || (h.page_type != thrift::DICTIONARY_PAGE && h.values == 0)
                {
                    empty += 1;
                    if empty > 1 {
                        return Err(ParquetError::Malformed(format!(
                            "column `{name}` in row group {i} has more than one page that holds \
                             no rows"
                        )));
                    }
                }
                // What the crate allocates for it: the stored bytes when it does not decompress,
                // else the size the header states.
                let held = if stored_as_is || !h.compressed_body {
                    h.compressed
                } else {
                    h.uncompressed
                };
                match h.page_type {
                    // Skipped unread by the crate.
                    thrift::INDEX_PAGE => continue,
                    thrift::DICTIONARY_PAGE => {
                        if !first {
                            return Err(ParquetError::Malformed(format!(
                                "column `{name}` in row group {i} has a dictionary page after \
                                 its first page"
                            )));
                        }
                        chunk.dictionary = true;
                        col.max_dictionary = col.max_dictionary.max(held);
                    }
                    _ => {
                        rows = rows.saturating_add(h.values);
                        col.max_data = col.max_data.max(held);
                        match h.encoding {
                            Some(thrift::PLAIN_DICTIONARY | thrift::RLE_DICTIONARY) => {
                                col.dictionary_data = true;
                            }
                            Some(thrift::DELTA_BYTE_ARRAY) => return Err(delta_byte_array(name)),
                            _ if h.values > 0 => {
                                col.plain_bytes = col.plain_bytes.saturating_add(held);
                                col.plain_max = col.plain_max.max(held);
                                col.plain_min_rows = col.plain_min_rows.min(h.values);
                            }
                            _ => {}
                        }
                    }
                }
                first = false;
                chunk.stored = chunk.stored.saturating_add(held);
                largest_page = largest_page.max(held);
            }
            if rows != rg_rows {
                return Err(ParquetError::Malformed(format!(
                    "column `{name}` in row group {i}: its pages hold {rows} rows, its row group \
                     {rg_rows}"
                )));
            }
            col.stored = col.stored.saturating_add(chunk.stored);
            chunks.push(chunk);
        }
    }
    Ok(Survey {
        columns,
        chunks,
        largest_page,
    })
}

/// The most rows a batch can take and stay within `budget`, at worst. A number costs its
/// width a row. A text column costs a key or an offset a row; for data pages encoded against
/// a dictionary, also the longest dictionary value a row, in case arrow-rs has to expand them;
/// and for pages holding their values (PLAIN), every such page the batch's rows touch, whole,
/// since nothing short of decoding says how a page's bytes split between its rows. At least
/// one row: one row costs at most a page per column, which the page budget has already bounded.
fn batch_rows(kinds: &[Kind], pages: &[ColumnPages], longest: &[u64], budget: u64) -> usize {
    let cost = |n: u64| -> u64 {
        kinds
            .iter()
            .enumerate()
            .map(|(j, kind)| match kind {
                Kind::Text => {
                    let p = &pages[j];
                    let mut cost = n.saturating_mul(4);
                    if p.dictionary_data {
                        cost = cost.saturating_add(n.saturating_mul(longest[j]));
                    }
                    if p.plain_max > 0 {
                        // A window of n rows starting at the last row of a page reaches the
                        // most pages after it: that page and every page n − 1 rows can span.
                        let touched = (n - 1).div_ceil(p.plain_min_rows.max(1)) + 1;
                        cost = cost.saturating_add(touched.saturating_mul(p.plain_max));
                    }
                    cost
                }
                // An array's value and its null bit, at the widest: a 128-bit decimal.
                _ => n.saturating_mul(17),
            })
            .fold(0u64, u64::saturating_add)
    };
    let (mut lo, mut hi) = (1u64, MAX_BATCH_ROWS as u64);
    if cost(lo) > budget {
        return 1;
    }
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if cost(mid) <= budget {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo as usize
}

/// The rows a decode will read. The reader follows each row group's own count, so the sum of
/// those is the count; the header's must agree, or a file whose header understates its row
/// groups would slip past the row limit and scale the estimate wrong.
fn row_count(header: i64, row_groups: impl IntoIterator<Item = i64>) -> Result<u64, ParquetError> {
    let mut sum: u64 = 0;
    for n in row_groups {
        let n = u64::try_from(n).map_err(|_| {
            ParquetError::Malformed(format!("the footer says a row group holds {n} rows"))
        })?;
        sum = sum.saturating_add(n);
    }
    if u64::try_from(header).ok() != Some(sum) {
        return Err(ParquetError::Malformed(format!(
            "the footer says {header} rows, but its row groups hold {sum}"
        )));
    }
    Ok(sum)
}

/// Values in a PLAIN-encoded BYTE_ARRAY dictionary page: their total length and the longest.
/// A page that ends early is read as far as it goes — the decode proper reports the damage.
fn plain_byte_array_stats(buf: &[u8], n: u32) -> (u64, u64) {
    let (mut at, mut total, mut longest) = (0usize, 0u64, 0u64);
    for _ in 0..n {
        let Some(len) = buf
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
        else {
            break;
        };
        at = at.saturating_add(4).saturating_add(len);
        if at > buf.len() {
            break;
        }
        total += len as u64;
        longest = longest.max(len as u64);
    }
    (total, longest)
}

fn codec_name(c: Compression) -> &'static str {
    match c {
        Compression::UNCOMPRESSED => "none",
        Compression::SNAPPY => "Snappy",
        Compression::GZIP(_) => "gzip",
        Compression::LZO => "LZO",
        Compression::BROTLI(_) => "Brotli",
        Compression::LZ4 => "LZ4",
        Compression::ZSTD(_) => "zstd",
        Compression::LZ4_RAW => "LZ4_RAW",
    }
}

// ---------------------------------------------------------------------------
// The load
// ---------------------------------------------------------------------------

/// Decode what `plan` admitted into `into`, counting what the frame holds as it goes.
fn decode<R: ChunkReader + Clone + 'static>(
    plan: &Plan,
    input: &R,
    into: Box<dyn FrameBuilder>,
) -> Result<Arc<dyn Frame>, ParquetError> {
    let mut builder = into;
    let index: Vec<usize> = plan
        .columns
        .iter()
        .map(|c| builder.begin_column(&c.name, c.kind.column_type(), c.hint))
        .collect();

    // What the frame holds so far, counted batch by batch from what decoding hands it — not
    // from the footer, so it bounds the load even when the footer's sizes are wrong.
    let mut held: u64 = 0;
    // Per column, the dictionary its last batch came with, kept alive so that its buffers
    // cannot be freed and their addresses reused by a later dictionary.
    let mut dictionaries: Vec<Option<ArrayRef>> = vec![None; plan.columns.len()];
    let mut scratch = String::new();
    let schema = plan.meta.metadata().file_metadata().schema_descr();
    for rg in 0..plan.row_groups {
        let reader =
            ParquetRecordBatchReaderBuilder::new_with_metadata(input.clone(), plan.meta.clone())
                .with_projection(ProjectionMask::roots(schema, plan.read.iter().copied()))
                .with_row_groups(vec![rg])
                .with_batch_size(plan.batch_rows)
                .build()
                .map_err(malformed)?;
        for batch in reader {
            let batch = batch.map_err(malformed)?;
            // What this batch adds, counted before any of it is pushed: the frame never holds
            // more than the limit, not even by one batch.
            for (j, col) in plan.columns.iter().enumerate() {
                held = held.saturating_add(cost_of(col, batch.column(col.at), &dictionaries[j])?);
            }
            if held > plan.max_bytes {
                return Err(ParquetError::Refused(format!(
                    "decoding passed this source's limit of {} bytes; its text expands past \
                     what its pages showed",
                    plan.max_bytes
                )));
            }
            for (j, col) in plan.columns.iter().enumerate() {
                push_column(
                    &mut *builder,
                    index[j],
                    col,
                    batch.column(col.at),
                    &mut dictionaries[j],
                    &mut scratch,
                )?;
            }
        }
    }
    Ok(builder.finish())
}

/// What pushing one batch of one column will add to the frame, counted the way the Arrow
/// backend stores the column. `last_dictionary` is the dictionary this column's previous batch
/// came with, if any.
fn cost_of(
    col: &Col,
    array: &ArrayRef,
    last_dictionary: &Option<ArrayRef>,
) -> Result<u64, ParquetError> {
    let n = array.len();
    let fixed = (n as u64).saturating_mul(col.fixed);
    if col.kind != Kind::Text {
        return Ok(fixed);
    }
    let text = match array.data_type() {
        DataType::Dictionary(k, v)
            if col.dictionary_layout && **k == DataType::Int32 && **v == DataType::Utf8 =>
        {
            let d = array.as_dictionary::<Int32Type>();
            let values = d.values().as_string::<i32>();
            // The frame interns each value once. arrow-rs hands every batch of a
            // dictionary-encoded column chunk that chunk's dictionary, in the same buffers:
            // counted when it arrives. A batch it had to decode (a page that fell back to
            // PLAIN) comes with a dictionary of its own, counted too.
            let seen = last_dictionary
                .as_ref()
                .is_some_and(|last| same_strings(last, d.values()));
            if seen {
                0
            } else {
                (values.value_data().len() as u64)
                    .saturating_add((values.len() as u64).saturating_mul(4))
            }
        }
        // Held expanded: every value it is handed.
        other => expanded_len(array).ok_or_else(|| unexpected(col, other))?,
    };
    Ok(fixed.saturating_add(text))
}

/// Push one batch of one column, and note the dictionary it came with.
fn push_column(
    b: &mut dyn FrameBuilder,
    at: usize,
    col: &Col,
    array: &ArrayRef,
    last_dictionary: &mut Option<ArrayRef>,
    scratch: &mut String,
) -> Result<(), ParquetError> {
    let n = array.len();
    match col.kind {
        Kind::Int => {
            macro_rules! ints {
                ($t:ty) => {{
                    let a = array.as_primitive::<$t>();
                    for i in 0..n {
                        b.push_int(at, a.is_valid(i).then(|| i64::from(a.value(i))));
                    }
                }};
            }
            match array.data_type() {
                DataType::Int8 => ints!(Int8Type),
                DataType::Int16 => ints!(Int16Type),
                DataType::Int32 => ints!(Int32Type),
                DataType::Int64 => ints!(Int64Type),
                DataType::UInt8 => ints!(UInt8Type),
                DataType::UInt16 => ints!(UInt16Type),
                DataType::UInt32 => ints!(UInt32Type),
                other => return Err(unexpected(col, other)),
            }
        }
        Kind::UInt64 => {
            let a = array.as_primitive::<UInt64Type>();
            for i in 0..n {
                let v = if a.is_valid(i) {
                    let v = a.value(i);
                    Some(i64::try_from(v).map_err(|_| {
                        ParquetError::Refused(format!(
                            "column `{}` holds {v}, which does not fit a 64-bit signed integer",
                            shown(&col.name)
                        ))
                    })?)
                } else {
                    None
                };
                b.push_int(at, v);
            }
        }
        Kind::Float => match array.data_type() {
            DataType::Float16 => {
                let a = array.as_primitive::<Float16Type>();
                for i in 0..n {
                    b.push_float(at, a.is_valid(i).then(|| a.value(i).to_f64()));
                }
            }
            DataType::Float32 => {
                let a = array.as_primitive::<Float32Type>();
                for i in 0..n {
                    b.push_float(at, a.is_valid(i).then(|| f64::from(a.value(i))));
                }
            }
            DataType::Float64 => {
                let a = array.as_primitive::<Float64Type>();
                for i in 0..n {
                    b.push_float(at, a.is_valid(i).then(|| a.value(i)));
                }
            }
            other => return Err(unexpected(col, other)),
        },
        Kind::Decimal(scale) => {
            let unit = pow10(scale);
            macro_rules! decimals {
                ($t:ty) => {{
                    let a = array.as_primitive::<$t>();
                    for i in 0..n {
                        b.push_float(at, a.is_valid(i).then(|| unit.apply(a.value(i) as f64)));
                    }
                }};
            }
            match array.data_type() {
                DataType::Decimal32(..) => decimals!(Decimal32Type),
                DataType::Decimal64(..) => decimals!(Decimal64Type),
                DataType::Decimal128(..) => decimals!(Decimal128Type),
                other => return Err(unexpected(col, other)),
            }
        }
        Kind::Bool => {
            let a = array.as_boolean();
            for i in 0..n {
                b.push_bool(at, a.is_valid(i).then(|| a.value(i)));
            }
        }
        Kind::Null => {
            for _ in 0..n {
                b.push_text(at, None);
            }
        }
        Kind::Text => {
            let mut push = |v: Option<&str>| b.push_text(at, v);
            match array.data_type() {
                DataType::Utf8 => {
                    let a = array.as_string::<i32>();
                    (0..n).for_each(|i| push(a.is_valid(i).then(|| a.value(i))));
                }
                DataType::LargeUtf8 => {
                    let a = array.as_string::<i64>();
                    (0..n).for_each(|i| push(a.is_valid(i).then(|| a.value(i))));
                }
                DataType::Utf8View => {
                    let a = array.as_string_view();
                    (0..n).for_each(|i| push(a.is_valid(i).then(|| a.value(i))));
                }
                DataType::Dictionary(k, v) if **k == DataType::Int32 && **v == DataType::Utf8 => {
                    let d = array.as_dictionary::<Int32Type>();
                    let values = d.values().as_string::<i32>();
                    let keys = d.keys();
                    (0..n).for_each(|i| {
                        push(d.is_valid(i).then(|| values.value(keys.value(i) as usize)))
                    });
                    if !last_dictionary
                        .as_ref()
                        .is_some_and(|last| same_strings(last, d.values()))
                    {
                        *last_dictionary = Some(d.values().clone());
                    }
                }
                other => return Err(unexpected(col, other)),
            }
        }
        Kind::Date => {
            macro_rules! dates {
                ($t:ty, $days:expr) => {{
                    let a = array.as_primitive::<$t>();
                    for i in 0..n {
                        if a.is_valid(i) {
                            scratch.clear();
                            calendar::iso_date(scratch, $days(a.value(i) as i64));
                            b.push_text(at, Some(scratch));
                        } else {
                            b.push_text(at, None);
                        }
                    }
                }};
            }
            match array.data_type() {
                DataType::Date32 => dates!(Date32Type, |d: i64| d),
                DataType::Date64 => dates!(Date64Type, |ms: i64| ms.div_euclid(86_400_000)),
                other => return Err(unexpected(col, other)),
            }
        }
        Kind::Timestamp(unit, utc) => {
            macro_rules! stamps {
                ($t:ty, $per_sec:expr, $digits:expr) => {{
                    let a = array.as_primitive::<$t>();
                    for i in 0..n {
                        if a.is_valid(i) {
                            scratch.clear();
                            calendar::iso_timestamp(scratch, a.value(i), $per_sec, $digits, utc);
                            b.push_text(at, Some(scratch));
                        } else {
                            b.push_text(at, None);
                        }
                    }
                }};
            }
            match unit {
                TimeUnit::Second => stamps!(TimestampSecondType, 1, 0),
                TimeUnit::Millisecond => stamps!(TimestampMillisecondType, 1_000, 3),
                TimeUnit::Microsecond => stamps!(TimestampMicrosecondType, 1_000_000, 6),
                TimeUnit::Nanosecond => stamps!(TimestampNanosecondType, 1_000_000_000, 9),
            }
        }
    }
    Ok(())
}

/// Whether two dictionaries are one: the same strings in the same buffers. arrow-rs rebuilds
/// the dictionary's array for each batch but shares its buffers, so the arrays themselves
/// differ while the buffers match.
fn same_strings(a: &ArrayRef, b: &ArrayRef) -> bool {
    match (a.as_string_opt::<i32>(), b.as_string_opt::<i32>()) {
        (Some(a), Some(b)) => {
            a.len() == b.len()
                && a.value_data().as_ptr() == b.value_data().as_ptr()
                && a.value_offsets().as_ptr() == b.value_offsets().as_ptr()
        }
        _ => false,
    }
}

fn unexpected(col: &Col, ty: &DataType) -> ParquetError {
    ParquetError::Malformed(format!(
        "column `{}` decoded as {ty}, which its footer did not say",
        shown(&col.name)
    ))
}

/// Ten to a decimal's scale, as a multiply or a divide — exact in `f64` up to 10^22, which is
/// past any scale a 128-bit decimal can carry meaningfully.
#[derive(Clone, Copy)]
enum Pow10 {
    Div(f64),
    Mul(f64),
}

impl Pow10 {
    fn apply(self, v: f64) -> f64 {
        match self {
            Pow10::Div(p) => v / p,
            Pow10::Mul(p) => v * p,
        }
    }
}

fn pow10(scale: i8) -> Pow10 {
    let mut p = 1.0f64;
    for _ in 0..scale.unsigned_abs() {
        p *= 10.0;
    }
    if scale >= 0 {
        Pow10::Div(p)
    } else {
        Pow10::Mul(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_coalesce_smallest_gap_first_within_the_slack() {
        let ranges = vec![(0, 10), (12, 20), (30, 40), (100, 110)];
        // No gap allowed: as they are.
        assert_eq!(coalesce(ranges.clone(), 0, u64::MAX), ranges);
        // Gaps of 2, 10 and 60: up to 10 read through, the 60 not.
        assert_eq!(
            coalesce(ranges.clone(), 10, u64::MAX),
            vec![(0, 40), (100, 110)]
        );
        // Every gap allowed, but only 11 bytes to spend: the 2, then the 10 would be 12 — no.
        assert_eq!(
            coalesce(ranges.clone(), 100, 11),
            vec![(0, 20), (30, 40), (100, 110)]
        );
        assert_eq!(coalesce(ranges.clone(), 100, 72), vec![(0, 110)]);
        assert_eq!(coalesce(vec![(5, 9)], 100, 100), vec![(5, 9)]);
    }

    #[test]
    fn the_dictionary_rule_is_the_arrow_backends_rule() {
        assert_eq!(
            DICTIONARY_MAX_DISTINCT,
            dagpane_frame_arrow::DICTIONARY_MAX_DISTINCT as u64
        );
        assert_eq!(
            DICTIONARY_MAX_RATIO,
            dagpane_frame_arrow::DICTIONARY_MAX_RATIO
        );
    }

    #[test]
    fn dates_and_timestamps_are_iso_text() {
        let mut s = String::new();
        calendar::iso_date(&mut s, 0);
        assert_eq!(s, "1970-01-01");
        s.clear();
        calendar::iso_date(&mut s, 20_769); // 2026-11-12
        assert_eq!(s, "2026-11-12");
        s.clear();
        calendar::iso_date(&mut s, -1);
        assert_eq!(s, "1969-12-31");
        s.clear();
        calendar::iso_date(&mut s, 11_016); // a leap day
        assert_eq!(s, "2000-02-29");

        s.clear();
        // 1_794_225_600 s is 2026-11-09 12:00 UTC.
        calendar::iso_timestamp(&mut s, 1_794_225_600_000, 1_000, 3, true);
        assert_eq!(s, "2026-11-09T12:00:00Z");
        s.clear();
        calendar::iso_timestamp(&mut s, 1_794_225_600_123, 1_000, 3, false);
        assert_eq!(s, "2026-11-09T12:00:00.123");
        s.clear();
        calendar::iso_timestamp(&mut s, -1, 1, 0, true);
        assert_eq!(s, "1969-12-31T23:59:59Z");
    }

    /// Every extreme a date or a timestamp can hold renders within the widths the plan counts
    /// and the backend is sized to — and the widest of them meets the width exactly.
    #[test]
    fn dates_and_timestamps_render_within_their_counted_width() {
        let mut widest_date = 0;
        let mut s = String::new();
        // Date32 days, and Date64 milliseconds as days.
        for days in [
            i64::from(i32::MIN),
            i64::from(i32::MAX),
            i64::MIN.div_euclid(86_400_000),
            i64::MAX.div_euclid(86_400_000),
        ] {
            s.clear();
            calendar::iso_date(&mut s, days);
            widest_date = widest_date.max(s.len());
        }
        assert_eq!(widest_date as u64, DATE_TEXT);
        let mut widest_stamp = 0;
        for (per_sec, digits) in [(1, 0), (1_000, 3), (1_000_000, 6), (1_000_000_000, 9)] {
            for v in [i64::MIN, i64::MIN + 1, i64::MAX, i64::MAX - 1] {
                s.clear();
                calendar::iso_timestamp(&mut s, v, per_sec, digits, true);
                widest_stamp = widest_stamp.max(s.len());
            }
        }
        assert_eq!(widest_stamp as u64, TIMESTAMP_TEXT);
    }

    #[test]
    fn a_dictionary_page_is_measured_without_decoding_rows() {
        let mut page = Vec::new();
        for v in ["a", "hello", ""] {
            page.extend_from_slice(&(v.len() as u32).to_le_bytes());
            page.extend_from_slice(v.as_bytes());
        }
        assert_eq!(plain_byte_array_stats(&page, 3), (6, 5));
        // A page that ends early is read as far as it goes.
        assert_eq!(plain_byte_array_stats(&page[..7], 3), (1, 1));
    }

    #[test]
    fn decimals_scale_both_ways() {
        assert_eq!(pow10(2).apply(12_345.0), 123.45);
        assert_eq!(pow10(-3).apply(7.0), 7_000.0);
        assert_eq!(pow10(0).apply(5.0), 5.0);
    }

    #[test]
    fn the_row_count_is_the_row_groups_and_the_header_must_agree() {
        assert_eq!(row_count(5_000, [1_000; 5]).unwrap(), 5_000);
        assert_eq!(row_count(0, []).unwrap(), 0);
        // A header that understates its row groups, the case that slipped the row limit.
        match row_count(1, [1_000_000]) {
            Err(ParquetError::Malformed(why)) => {
                assert!(why.contains("1 rows") && why.contains("1000000"), "{why}")
            }
            other => panic!("{other:?}"),
        }
        // One that overstates them, and counts no file can hold.
        assert!(matches!(
            row_count(6_000, [1_000; 5]),
            Err(ParquetError::Malformed(_))
        ));
        assert!(matches!(
            row_count(-1, [0]),
            Err(ParquetError::Malformed(_))
        ));
        assert!(matches!(
            row_count(0, [5, -5]),
            Err(ParquetError::Malformed(_))
        ));
    }

    /// Nothing an honest file or a lying header can do reaches the running total any more —
    /// every byte it counts was estimated or measured first — but it stays, behind them, as the
    /// check that does not depend on the plan being right. Here the plan is made wrong.
    #[test]
    fn the_running_total_stops_a_decode_the_plan_underestimated() {
        use ::parquet::arrow::ArrowWriter;
        use arrow_array::{RecordBatch, StringArray};
        let values: Vec<String> = (0..2_000).map(|i| format!("{i:0512}")).collect();
        let batch = RecordBatch::try_from_iter(vec![(
            "code",
            Arc::new(StringArray::from(values)) as ArrayRef,
        )])
        .unwrap();
        let mut out = Vec::new();
        let mut w = ArrowWriter::try_new(&mut out, batch.schema(), None).unwrap();
        w.write(&batch).unwrap();
        w.close().unwrap();
        let bytes = Bytes::from(out);
        let mut plan = Plan::of(&bytes, Limits::default(), None, Layout::Columnar).unwrap();
        // ~1 MB of text, against a plan that says the frame may hold 64 KiB.
        plan.max_bytes = 64 * 1024;
        match decode(
            &plan,
            &bytes,
            Box::new(dagpane_core::frame::TableBuilder::new()),
        ) {
            Err(ParquetError::Refused(why)) => assert!(why.contains("decoding passed"), "{why}"),
            Err(other) => panic!("{other:?}"),
            Ok(_) => panic!("decoded past the plan's limit"),
        }
    }

    #[test]
    fn one_dictionary_in_shared_buffers_is_counted_once() {
        use arrow_array::StringArray;
        let a: ArrayRef = Arc::new(StringArray::from(vec!["north", "south"]));
        // What arrow-rs does per batch: a new array over the same buffers.
        let again = arrow_array::make_array(a.to_data());
        assert!(!Arc::ptr_eq(&a, &again));
        assert!(same_strings(&a, &again));
        // The same strings in buffers of their own are another dictionary.
        let copy: ArrayRef = Arc::new(StringArray::from(vec!["north", "south"]));
        assert!(!same_strings(&a, &copy));
    }
}
