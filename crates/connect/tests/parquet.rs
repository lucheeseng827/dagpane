//! The Parquet reader (decision D2): what it maps, what it refuses by name, and the bound on
//! what a load holds.
//!
//! Fixtures are written here with arrow-rs's own writer, set the way the suite's writers are
//! set — Snappy as Lakeleto writes, zstd as shapeshift can — plus the codecs and encodings the
//! reader must refuse. The cross-tool check against files Lakeleto and shapeshift actually wrote
//! is `rust_modules/lab/integration/lakehouse-to-dashboard`.

#![cfg(feature = "parquet")]

use std::sync::Arc;

use ::parquet::arrow::ArrowWriter;
use ::parquet::basic::{Compression, Encoding, GzipLevel, ZstdLevel};
use ::parquet::file::metadata::{
    KeyValue, ParquetMetaData, ParquetMetaDataReader, ParquetMetaDataWriter,
};
use ::parquet::file::properties::WriterProperties;
use arrow_array::builder::{ListBuilder, StringBuilder};
use arrow_array::{
    ArrayRef, BinaryArray, BooleanArray, Date32Array, Decimal128Array, Float32Array, Float64Array,
    Int32Array, Int64Array, Int8Array, NullArray, RecordBatch, StringArray,
    TimestampMicrosecondArray, TimestampMillisecondArray, UInt32Array, UInt64Array,
};
use bytes::Bytes;
use dagpane_connect::file::FileFormat;
use dagpane_connect::parquet::{self, Limits, ParquetError};
use dagpane_connect::{BytesSource, FileSource, Source, SourceError};
use dagpane_core::frame::{frame_digest, Frame, FrameBuilder, FrameRef, TableBuilder};
use dagpane_core::value::ColumnData;
use dagpane_core::ColumnType;
use dagpane_frame_arrow::ArrowFrameBuilder;

fn table_builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

fn arrow_builder() -> Box<dyn FrameBuilder> {
    Box::new(ArrowFrameBuilder::new())
}

fn batch(columns: Vec<(&str, ArrayRef)>) -> RecordBatch {
    RecordBatch::try_from_iter(columns).unwrap()
}

/// Write `batch` as Parquet with `props`.
fn write(batch: &RecordBatch, props: WriterProperties) -> Bytes {
    let mut out = Vec::new();
    let mut w = ArrowWriter::try_new(&mut out, batch.schema(), Some(props)).unwrap();
    w.write(batch).unwrap();
    w.close().unwrap();
    Bytes::from(out)
}

fn snappy() -> WriterProperties {
    WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .build()
}

fn load(bytes: Bytes, limits: Limits) -> Result<Arc<dyn Frame>, ParquetError> {
    parquet::load_bytes(bytes, limits, None, table_builder())
}

fn column(frame: &Arc<dyn Frame>, name: &str) -> ColumnData {
    FrameRef::new(frame.clone())
        .to_table()
        .column(name)
        .unwrap_or_else(|| panic!("no column {name}"))
        .data
        .clone()
}

fn refused(r: Result<Arc<dyn Frame>, ParquetError>) -> String {
    match r {
        Err(ParquetError::Refused(why)) => why,
        Err(other) => panic!("expected a refusal by name, got {other:?}"),
        Ok(_) => panic!("expected a refusal, but it loaded"),
    }
}

#[test]
fn every_supported_type_maps_and_nulls_stay_null() {
    let b = batch(vec![
        (
            "i8",
            Arc::new(Int8Array::from(vec![Some(-3), None])) as ArrayRef,
        ),
        ("i32", Arc::new(Int32Array::from(vec![Some(7), Some(8)]))),
        (
            "u32",
            Arc::new(UInt32Array::from(vec![Some(4_000_000_000), None])),
        ),
        ("u64", Arc::new(UInt64Array::from(vec![Some(42), Some(0)]))),
        ("f32", Arc::new(Float32Array::from(vec![Some(1.5), None]))),
        (
            "f64",
            Arc::new(Float64Array::from(vec![Some(2.25), Some(f64::NAN)])),
        ),
        (
            "dec",
            Arc::new(
                Decimal128Array::from(vec![Some(12_345), None])
                    .with_precision_and_scale(10, 2)
                    .unwrap(),
            ),
        ),
        ("flag", Arc::new(BooleanArray::from(vec![Some(true), None]))),
        (
            "city",
            Arc::new(StringArray::from(vec![Some("Paris"), None])),
        ),
        ("day", Arc::new(Date32Array::from(vec![Some(20_769), None]))),
        (
            "at",
            Arc::new(
                TimestampMillisecondArray::from(vec![Some(1_794_225_600_000), None])
                    .with_timezone("UTC"),
            ),
        ),
        (
            "local",
            Arc::new(TimestampMicrosecondArray::from(vec![
                Some(1_794_225_600_000_250),
                None,
            ])),
        ),
        ("nothing", Arc::new(NullArray::new(2))),
    ]);
    let bytes = write(&b, snappy());

    let schema = parquet::schema_bytes(&bytes, Limits::default(), None).unwrap();
    let types: Vec<ColumnType> = schema.iter().map(|(_, t)| *t).collect();
    use ColumnType::*;
    assert_eq!(
        types,
        vec![Int, Int, Int, Int, Float, Float, Float, Bool, Text, Text, Text, Text, Text]
    );

    let f = load(bytes, Limits::default()).unwrap();
    assert_eq!(f.rows(), 2);
    assert_eq!(column(&f, "i8"), ColumnData::Int(vec![Some(-3), None]));
    assert_eq!(
        column(&f, "u32"),
        ColumnData::Int(vec![Some(4_000_000_000), None])
    );
    assert_eq!(column(&f, "u64"), ColumnData::Int(vec![Some(42), Some(0)]));
    assert_eq!(column(&f, "f32"), ColumnData::Float(vec![Some(1.5), None]));
    match column(&f, "f64") {
        ColumnData::Float(v) => assert!(v[0] == Some(2.25) && v[1].unwrap().is_nan()),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        column(&f, "dec"),
        ColumnData::Float(vec![Some(123.45), None])
    );
    assert_eq!(column(&f, "flag"), ColumnData::Bool(vec![Some(true), None]));
    let text =
        |v: &[Option<&str>]| ColumnData::Text(v.iter().map(|s| s.map(String::from)).collect());
    assert_eq!(column(&f, "city"), text(&[Some("Paris"), None]));
    assert_eq!(column(&f, "day"), text(&[Some("2026-11-12"), None]));
    // 1_794_225_600 s is 2026-11-09 12:00 UTC.
    assert_eq!(
        column(&f, "at"),
        text(&[Some("2026-11-09T12:00:00Z"), None])
    );
    assert_eq!(
        column(&f, "local"),
        text(&[Some("2026-11-09T12:00:00.000250"), None])
    );
    assert_eq!(column(&f, "nothing"), text(&[None, None]));
}

#[test]
fn snappy_zstd_and_none_read_to_the_same_frame() {
    let b = batch(vec![
        (
            "region",
            Arc::new(StringArray::from(vec!["north", "south", "north"])) as ArrayRef,
        ),
        ("amount", Arc::new(Int64Array::from(vec![10, 20, 30]))),
    ]);
    let codecs = [
        Compression::SNAPPY,
        Compression::ZSTD(ZstdLevel::default()),
        Compression::UNCOMPRESSED,
    ];
    let digests: Vec<_> = codecs
        .iter()
        .map(|c| {
            let props = WriterProperties::builder().set_compression(*c).build();
            frame_digest(&*load(write(&b, props), Limits::default()).unwrap())
        })
        .collect();
    assert_eq!(digests[0], digests[1]);
    assert_eq!(digests[0], digests[2]);
}

#[test]
fn another_codec_is_refused_with_the_column_and_codec_named() {
    let b = batch(vec![(
        "amount",
        Arc::new(Int64Array::from(vec![1, 2])) as ArrayRef,
    )]);
    let props = WriterProperties::builder()
        .set_compression(Compression::GZIP(GzipLevel::default()))
        .build();
    let why = refused(load(write(&b, props), Limits::default()));
    assert!(why.contains("`amount`") && why.contains("gzip"), "{why}");
}

#[test]
fn delta_byte_array_is_refused_because_it_expands() {
    let b = batch(vec![(
        "name",
        Arc::new(StringArray::from(vec!["alpha", "alphabet", "alphanumeric"])) as ArrayRef,
    )]);
    let props = WriterProperties::builder()
        .set_writer_version(::parquet::file::properties::WriterVersion::PARQUET_2_0)
        .set_dictionary_enabled(false)
        .set_encoding(Encoding::DELTA_BYTE_ARRAY)
        .build();
    let why = refused(load(write(&b, props), Limits::default()));
    assert!(
        why.contains("`name`") && why.contains("DELTA_BYTE_ARRAY"),
        "{why}"
    );
}

#[test]
fn nested_and_binary_columns_are_refused_by_name_together() {
    let mut list = ListBuilder::new(StringBuilder::new());
    list.values().append_value("a");
    list.append(true);
    list.append(false);
    let b = batch(vec![
        ("tags", Arc::new(list.finish()) as ArrayRef),
        (
            "blob",
            Arc::new(BinaryArray::from(vec![b"x".as_ref(), b"y".as_ref()])),
        ),
        ("ok", Arc::new(Int64Array::from(vec![1, 2]))),
    ]);
    let why = refused(load(write(&b, snappy()), Limits::default()));
    assert!(why.contains("`tags`") && why.contains("`blob`"), "{why}");
    assert!(!why.contains("`ok`"), "{why}");
}

/// Rewrite `bytes`' footer with `edit` applied to its metadata, leaving the pages as written:
/// a file whose footer lies, as a broken or hostile writer could produce.
fn with_footer(bytes: &Bytes, edit: impl FnOnce(ParquetMetaData) -> ParquetMetaData) -> Bytes {
    let meta = ParquetMetaDataReader::new()
        .parse_and_finish(bytes)
        .unwrap();
    let mut out = bytes[..footer_start(bytes)].to_vec();
    ParquetMetaDataWriter::new(&mut out, &edit(meta))
        .finish()
        .unwrap();
    Bytes::from(out)
}

/// Where the footer's metadata begins: before its length and the closing `PAR1`.
fn footer_start(bytes: &Bytes) -> usize {
    let at = bytes.len() - 8;
    let len = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    at - len
}

/// A Thrift compact-protocol i64: zigzag, then a varint.
fn thrift_i64(n: i64) -> Vec<u8> {
    let mut v = ((n << 1) ^ (n >> 63)) as u64;
    let mut out = Vec::new();
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
    }
}

#[test]
fn the_row_limit_is_checked_against_the_footer() {
    let b = batch(vec![(
        "n",
        Arc::new(Int64Array::from((0..100).collect::<Vec<i64>>())) as ArrayRef,
    )]);
    let limits = Limits {
        max_rows: 99,
        ..Limits::default()
    };
    let why = refused(load(write(&b, snappy()), limits));
    assert!(why.contains("100 rows") && why.contains("99"), "{why}");

    // Over several row groups the count is their sum, and the header agrees with it.
    let props = WriterProperties::builder()
        .set_max_row_group_row_count(Some(30))
        .build();
    let bytes = write(&b, props);
    let meta = ParquetMetaDataReader::new()
        .parse_and_finish(&bytes)
        .unwrap();
    assert_eq!(meta.num_row_groups(), 4);
    let why = refused(load(bytes, limits));
    assert!(why.contains("100 rows") && why.contains("99"), "{why}");
}

/// A header that understates its row groups. The reader decodes what the row groups hold, so
/// a header saying 100 rows over 5,000 would slip past a 1,000-row limit — it is refused as
/// malformed instead, before a row is decoded.
#[test]
fn a_header_row_count_that_disagrees_with_its_row_groups_is_malformed() {
    let b = batch(vec![(
        "n",
        Arc::new(Int64Array::from((0..5_000).collect::<Vec<i64>>())) as ArrayRef,
    )]);
    let props = WriterProperties::builder()
        .set_max_row_group_row_count(Some(1_000))
        .build();
    let honest = write(&b, props);

    // arrow-rs writes the header from the row groups, so the lie is patched in by hand: the
    // header's `num_rows` is the first field 3, i64 (0x16), in the footer, before the row
    // groups. Same-length varints keep every other byte where it was.
    let (truth, lie) = (thrift_i64(5_000), thrift_i64(100));
    assert_eq!(truth.len(), lie.len());
    let needle: Vec<u8> = [0x16].into_iter().chain(truth.iter().copied()).collect();
    let start = footer_start(&honest);
    let at = start
        + honest[start..]
            .windows(needle.len())
            .position(|w| w == needle)
            .expect("the header's row count");
    let mut patched = honest.to_vec();
    patched[at + 1..at + needle.len()].copy_from_slice(&lie);
    let lying = Bytes::from(patched);
    let meta = ParquetMetaDataReader::new()
        .parse_and_finish(&lying)
        .unwrap();
    assert_eq!(meta.file_metadata().num_rows(), 100);
    assert_eq!(
        meta.row_groups()
            .iter()
            .map(|rg| rg.num_rows())
            .sum::<i64>(),
        5_000
    );

    let limits = Limits {
        max_rows: 1_000,
        ..Limits::default()
    };
    for error in [
        load(lying.clone(), limits).err(),
        load(lying.clone(), Limits::default()).err(),
        parquet::schema_bytes(&lying, Limits::default(), None).err(),
    ] {
        match error {
            Some(ParquetError::Malformed(why)) => {
                assert!(why.contains("100 rows") && why.contains("5000"), "{why}")
            }
            other => panic!("expected malformed, got {other:?}"),
        }
    }
}

#[test]
fn a_file_over_the_byte_limit_is_refused_before_it_is_parsed() {
    let b = batch(vec![("n", Arc::new(Int64Array::from(vec![1])) as ArrayRef)]);
    let bytes = write(&b, snappy());
    let limits = Limits {
        max_bytes: bytes.len() as u64 - 1,
        ..Limits::default()
    };
    let why = refused(load(bytes, limits));
    assert!(why.contains("bytes") && why.contains("limit"), "{why}");
}

/// The case a per-column bound misses: every column is small, there are many of them. Each
/// row costs four bytes of dictionary key per text column, so 200 columns × 5,000 rows is ~4 MB
/// of keys alone, against an encoded file of a few KB. (At 2 MiB rather than less: a quarter
/// of the limit is what the footer may cost parsed, and 200 columns' worth costs ~300 KB.)
#[test]
fn a_wide_table_is_refused_from_its_footer_before_decoding() {
    let values: Vec<&str> = (0..5_000).map(|i| ["a", "b", "c"][i % 3]).collect();
    let columns: Vec<(String, ArrayRef)> = (0..200)
        .map(|c| {
            (
                format!("c{c}"),
                Arc::new(StringArray::from(values.clone())) as ArrayRef,
            )
        })
        .collect();
    let b = RecordBatch::try_from_iter(columns).unwrap();
    let bytes = write(&b, snappy());
    assert!(
        bytes.len() < 1024 * 1024,
        "the encoded file is small: {}",
        bytes.len()
    );
    let limits = Limits {
        max_bytes: 2 * 1024 * 1024,
        ..Limits::default()
    };
    let why = refused(load(bytes, limits));
    assert!(
        why.contains("estimated") && why.contains("200 columns"),
        "{why}"
    );
}

/// The case behind the decoded-memory requirement: one 16 KiB string repeated 20,000 times is
/// 320 MiB of strings and a few KB of Parquet. Read into the Arrow backend it stays a
/// dictionary, and the whole load is held well under an 8 MiB limit.
#[test]
fn a_repeated_long_string_loads_as_a_dictionary_within_the_limit() {
    let long = "x".repeat(16 * 1024);
    let rows = 20_000;
    let b = batch(vec![(
        "note",
        Arc::new(StringArray::from(vec![long.as_str(); rows])) as ArrayRef,
    )]);
    let bytes = write(&b, snappy());
    assert!(bytes.len() < 64 * 1024, "{}", bytes.len());
    let limits = Limits {
        max_bytes: 8 * 1024 * 1024,
        ..Limits::default()
    };
    let f = parquet::load_bytes(bytes, limits, None, arrow_builder()).unwrap();
    assert_eq!(f.rows(), rows);
    assert!(
        (f.memory_size() as u64) < limits.max_bytes,
        "held {} bytes",
        f.memory_size()
    );
    match f.value_at(rows - 1, 0) {
        dagpane_core::Value::Text { v } => assert_eq!(v.len(), 16 * 1024),
        other => panic!("{other:?}"),
    }
}

/// Past the Arrow backend's dictionary threshold (4,096 distinct values) a column is stored as
/// plain strings, so repetition expands it. 5,000 distinct 1 KiB values, each four times, is
/// ~20 MiB held against a file of a few MB: refused, not loaded.
#[test]
fn text_that_repeats_past_the_dictionary_threshold_is_refused() {
    let distinct: Vec<String> = (0..5_000).map(|i| format!("{i:01024}")).collect();
    let values: Vec<&str> = (0..20_000).map(|i| distinct[i % 5_000].as_str()).collect();
    let b = batch(vec![(
        "code",
        Arc::new(StringArray::from(values)) as ArrayRef,
    )]);
    let bytes = write(&b, snappy());
    let limits = Limits {
        max_bytes: 8 * 1024 * 1024,
        ..Limits::default()
    };
    let why = refused(parquet::load_bytes(bytes, limits, None, arrow_builder()));
    assert!(why.contains("limit"), "{why}");
}

/// A footer that understates a column's decoded size no longer gets anywhere: the sizes the
/// estimate counts come from the page headers, which the parquet crate holds each page to when
/// it decompresses it. The column falls back from a small dictionary to PLAIN, so its text is
/// 4,000 distinct 2 KiB values over 10,000 rows — ~20 MiB against a 4 MiB limit — in pages of
/// at most ~64 KiB.
#[test]
fn a_footer_that_understates_its_text_is_refused_before_decoding() {
    let distinct: Vec<String> = (0..4_000).map(|i| format!("{i:02048}")).collect();
    let values: Vec<&str> = (0..10_000).map(|i| distinct[i % 4_000].as_str()).collect();
    let b = batch(vec![(
        "code",
        Arc::new(StringArray::from(values.clone())) as ArrayRef,
    )]);
    let props = WriterProperties::builder()
        .set_compression(Compression::ZSTD(ZstdLevel::default()))
        .set_write_batch_size(16)
        .set_dictionary_page_size_limit(32 * 1024)
        .set_data_page_size_limit(32 * 1024)
        .build();
    let honest = write(&b, props);
    let limits = Limits {
        max_bytes: 4 * 1024 * 1024,
        ..Limits::default()
    };
    assert!((honest.len() as u64) < limits.max_bytes, "{}", honest.len());

    // Honest, it is refused before a row is decoded.
    let why = refused(parquet::load_bytes(
        honest.clone(),
        limits,
        None,
        arrow_builder(),
    ));
    assert!(why.contains("estimated"), "{why}");

    // Every text chunk now claims 1 KiB decoded: refused the same way, the lie unread.
    let lying = with_footer(&honest, |meta| {
        let mut builder = meta.into_builder();
        let row_groups = builder
            .take_row_groups()
            .into_iter()
            .map(|rg| {
                let columns = rg
                    .columns()
                    .iter()
                    .map(|cc| {
                        cc.clone()
                            .into_builder()
                            .set_total_uncompressed_size(1024)
                            .build()
                            .unwrap()
                    })
                    .collect();
                rg.into_builder()
                    .set_column_metadata(columns)
                    .build()
                    .unwrap()
            })
            .collect();
        builder.set_row_groups(row_groups).build()
    });
    let why = refused(parquet::load_bytes(
        lying.clone(),
        limits,
        None,
        arrow_builder(),
    ));
    assert!(why.contains("estimated"), "{why}");
    // It still decodes, exactly, under a limit it fits — the lie is only in the sizes.
    let f = parquet::load_bytes(lying, Limits::default(), None, arrow_builder()).unwrap();
    assert_eq!(
        column(&f, "code"),
        ColumnData::Text(values.iter().map(|v| Some(v.to_string())).collect())
    );
}

/// How far a dictionary-encoded column expands depends on how often each value repeats, which
/// no page header says. Assumed from the average dictionary value, one 4 KiB value on half the
/// rows among 5,000 short ones would pass as under 5 bytes a row; it is measured from the keys
/// instead, and its ~20 MiB of strings are refused before the frame is built — from a file of a
/// few KB, against a 4 MiB limit.
#[test]
fn text_that_repeats_unevenly_is_measured_from_its_keys_and_refused_before_decoding() {
    let long = "x".repeat(4096);
    let short: Vec<String> = (0..5_000).map(|i| format!("{i:04}")).collect();
    let values: Vec<&str> = (0..10_000)
        .map(|i| {
            if i % 2 == 0 {
                long.as_str()
            } else {
                short[i / 2].as_str()
            }
        })
        .collect();
    let b = batch(vec![(
        "note",
        Arc::new(StringArray::from(values.clone())) as ArrayRef,
    )]);
    let bytes = write(&b, snappy());
    let limits = Limits {
        max_bytes: 4 * 1024 * 1024,
        ..Limits::default()
    };
    assert!(bytes.len() < 256 * 1024, "{}", bytes.len());
    // 5,001 distinct values: past the dictionary threshold, so the frame holds every string.
    let why = refused(parquet::load_bytes(
        bytes.clone(),
        limits,
        None,
        arrow_builder(),
    ));
    assert!(why.contains("estimated"), "{why}");
    // The schema check makes the same refusal, without building anything.
    match parquet::schema_bytes(&bytes, limits, None) {
        Err(ParquetError::Refused(why)) => assert!(why.contains("estimated"), "{why}"),
        other => panic!("{other:?}"),
    }
    // Under a limit it fits, it reads exactly — into buffers sized from the measure, so the
    // frame holds what it was told and not twice that.
    let f = parquet::load_bytes(bytes, Limits::default(), None, arrow_builder()).unwrap();
    assert_eq!(
        column(&f, "note"),
        ColumnData::Text(values.iter().map(|v| Some(v.to_string())).collect())
    );
    let text: usize = values.iter().map(|v| v.len()).sum();
    assert!(
        f.memory_size() < text + text / 4 + 64 * 1024,
        "{} bytes held for {text} bytes of text",
        f.memory_size()
    );
}

/// A dictionary that fills makes the writer fall back to PLAIN part-way through a column chunk:
/// the one shape arrow-rs cannot keep dictionary-encoded. It must still read exactly.
#[test]
fn a_chunk_that_falls_back_from_dictionary_to_plain_reads_exactly() {
    let values: Vec<String> = (0..3_000).map(|i| format!("value-{i:05}")).collect();
    let b = batch(vec![(
        "v",
        Arc::new(StringArray::from(values.clone())) as ArrayRef,
    )]);
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .set_dictionary_page_size_limit(1024)
        .set_data_page_size_limit(1024)
        .build();
    let f =
        parquet::load_bytes(write(&b, props), Limits::default(), None, arrow_builder()).unwrap();
    assert_eq!(
        column(&f, "v"),
        ColumnData::Text(values.into_iter().map(Some).collect())
    );
}

/// Several row groups, each with its own dictionary, read one at a time.
#[test]
fn several_row_groups_read_exactly_and_in_order() {
    let regions: Vec<&str> = (0..5_000)
        .map(|i| ["north", "south", "east"][i % 3])
        .collect();
    let amounts: Vec<i64> = (0..5_000).collect();
    let b = batch(vec![
        (
            "region",
            Arc::new(StringArray::from(regions.clone())) as ArrayRef,
        ),
        ("amount", Arc::new(Int64Array::from(amounts.clone()))),
    ]);
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .set_max_row_group_row_count(Some(1_000))
        .build();
    let bytes = write(&b, props);
    let via_arrow =
        parquet::load_bytes(bytes.clone(), Limits::default(), None, arrow_builder()).unwrap();
    let via_table = load(bytes, Limits::default()).unwrap();
    assert_eq!(frame_digest(&*via_arrow), frame_digest(&*via_table));
    assert_eq!(
        column(&via_table, "amount"),
        ColumnData::Int(amounts.into_iter().map(Some).collect())
    );
    assert_eq!(
        column(&via_table, "region"),
        ColumnData::Text(regions.into_iter().map(|s| Some(s.to_string())).collect())
    );
}

#[test]
fn provenance_is_read_from_the_footer_alone() {
    let b = batch(vec![("n", Arc::new(Int64Array::from(vec![1])) as ArrayRef)]);
    let json = r#"{"provenance_version":1,"name":"marts/revenue","created_at_ms":1794225600000,"lakeleto_version":"0.5.0","rows":1,"from":{"kind":"sql"}}"#;
    let props = WriterProperties::builder()
        .set_key_value_metadata(Some(vec![KeyValue::new(
            parquet::PROVENANCE_KEY.to_string(),
            json.to_string(),
        )]))
        .build();
    let p = parquet::provenance_bytes(&write(&b, props))
        .unwrap()
        .unwrap();
    assert_eq!(p.name.as_deref(), Some("marts/revenue"));
    assert_eq!(p.created_at_ms, Some(1_794_225_600_000));
    assert_eq!(p.rows, Some(1));
    assert_eq!(p.raw, json);

    assert_eq!(
        parquet::provenance_bytes(&write(&b, snappy())).unwrap(),
        None
    );
}

/// A Parquet file Lakeleto wrote is labelled from the footer of the read its rows came from —
/// every column read or some — and one it did not write is not labelled at all.
#[test]
fn a_file_lakeleto_wrote_is_labelled_from_its_own_footer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v20261130T040000Z.parquet");
    let b = batch(vec![
        ("n", Arc::new(Int64Array::from(vec![1, 2])) as ArrayRef),
        ("m", Arc::new(Int64Array::from(vec![3, 4])) as ArrayRef),
    ]);
    let json = r#"{"provenance_version":1,"name":"marts/revenue/v20261130T040000Z","created_at_ms":1795996800000,"rows":2}"#;
    let props = WriterProperties::builder()
        .set_key_value_metadata(Some(vec![KeyValue::new(
            parquet::PROVENANCE_KEY.to_string(),
            json.to_string(),
        )]))
        .build();
    std::fs::write(&path, write(&b, props)).unwrap();
    let want = Some(dagpane_connect::Label {
        table: Some("marts/revenue".into()),
        version: Some("v20261130T040000Z".into()),
        withdrawn: false,
        made_unix_ms: Some(1_795_996_800_000),
    });
    let whole = FileSource::of_path(&path).unwrap();
    let loaded = whole.load_labelled(table_builder()).unwrap();
    assert_eq!(loaded.frame.rows(), 2);
    assert_eq!(loaded.label, want);
    let some = FileSource::of_path(&path)
        .unwrap()
        .with_columns(vec!["m".to_string()]);
    let loaded = some.load_labelled(table_builder()).unwrap();
    assert_eq!(loaded.frame.width(), 1);
    assert_eq!(loaded.label, want, "the footer of the ranged read");

    let other = dir.path().join("other.parquet");
    std::fs::write(&other, write(&b, snappy())).unwrap();
    let loaded = FileSource::of_path(&other)
        .unwrap()
        .load_labelled(table_builder())
        .unwrap();
    assert_eq!(loaded.label, None);
}

#[test]
fn a_file_source_reads_parquet_by_extension_and_versions_it_like_any_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sales.parquet");
    let b = batch(vec![
        (
            "region",
            Arc::new(StringArray::from(vec!["north", "south"])) as ArrayRef,
        ),
        ("amount", Arc::new(Int64Array::from(vec![10, 20]))),
    ]);
    std::fs::write(&path, write(&b, snappy())).unwrap();

    let source = FileSource::of_path(&path).unwrap();
    assert_eq!(source.format(), FileFormat::Parquet);
    assert!(source.describe().starts_with("parquet file "));
    assert_eq!(
        source.schema().unwrap(),
        vec![
            ("region".to_string(), ColumnType::Text),
            ("amount".to_string(), ColumnType::Int)
        ]
    );
    let f = source.load(table_builder()).unwrap();
    assert_eq!(f.rows(), 2);
    assert_eq!(source.version().unwrap(), source.version().unwrap());
    assert_eq!(source.provenance().unwrap(), None);

    // A limit set on the source is the one a load is held to.
    let small = FileSource::of_path(&path).unwrap().with_limits(1, u64::MAX);
    match small.load(table_builder()) {
        Err(SourceError::Unreadable { reason, .. }) => {
            assert!(reason.contains("2 rows"), "{reason}")
        }
        other => panic!("{other:?}"),
    }
    // A file that is not there is unreachable — a retry may find it.
    let gone = FileSource::of_path(dir.path().join("gone.parquet")).unwrap();
    assert!(gone.load(table_builder()).unwrap_err().is_retryable());
}

#[test]
fn an_in_memory_source_says_parquet_is_read_from_a_file_or_url() {
    let err = BytesSource::of_name("sales.parquet", "PAR1").unwrap_err();
    assert!(
        err.to_string().contains("file") && err.to_string().contains("http"),
        "{err}"
    );
    let s = BytesSource::new("sales.parquet", FileFormat::Parquet, "PAR1");
    assert!(matches!(
        s.load(table_builder()),
        Err(SourceError::Misconfigured { .. })
    ));
}

#[test]
fn bytes_that_are_not_parquet_are_unreadable_not_a_panic() {
    match load(
        Bytes::from_static(b"region,amount\nnorth,10\n"),
        Limits::default(),
    ) {
        Err(ParquetError::Malformed(_)) => {}
        other => panic!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Files built to make the parquet crate allocate before anything checks them
// ---------------------------------------------------------------------------

/// The 22-byte file that aborted the process: a footer whose schema list claims 2³¹ − 1
/// elements, for which the parquet crate reserved 192 GiB before reading one. Now the footer is
/// walked first, and the claim checked against the bytes that would have to hold it.
fn a_footer_claiming_two_billion_schema_elements() -> Bytes {
    let footer = [0x15, 0x02, 0x19, 0xFC, 0xFF, 0xFF, 0xFF, 0xFF, 0x07, 0x00];
    let mut file = b"PAR1".to_vec();
    file.extend_from_slice(&footer);
    file.extend_from_slice(&(footer.len() as u32).to_le_bytes());
    file.extend_from_slice(b"PAR1");
    Bytes::from(file)
}

#[test]
fn a_footer_that_claims_more_than_it_holds_is_malformed_not_an_abort() {
    let bytes = a_footer_claiming_two_billion_schema_elements();
    assert_eq!(bytes.len(), 22);
    let malformed = |r: Result<(), ParquetError>| match r {
        Err(ParquetError::Malformed(why)) => assert!(why.contains("2147483647"), "{why}"),
        other => panic!("{other:?}"),
    };
    malformed(load(bytes.clone(), Limits::default()).map(drop));
    malformed(parquet::schema_bytes(&bytes, Limits::default(), None).map(drop));
    malformed(parquet::provenance_bytes(&bytes).map(drop));
}

/// One Int64 column of 200,000 values in a single zstd page, ~1.6 MB decompressed: big enough
/// that its header's size is a four-byte varint, so a lie of another size can be patched in
/// without moving a byte.
fn one_big_page() -> (Bytes, u64) {
    let b = batch(vec![(
        "n",
        Arc::new(Int64Array::from((0..200_000).collect::<Vec<i64>>())) as ArrayRef,
    )]);
    let props = WriterProperties::builder()
        .set_compression(Compression::ZSTD(ZstdLevel::default()))
        .set_dictionary_enabled(false)
        .set_data_page_size_limit(4 * 1024 * 1024)
        .set_data_page_row_count_limit(1_000_000)
        .build();
    let bytes = write(&b, props);
    let meta = ::parquet::file::metadata::ParquetMetaDataReader::new()
        .parse_and_finish(&bytes)
        .unwrap();
    let offset = meta.row_group(0).column(0).data_page_offset() as u64;
    (bytes, offset)
}

/// Patch the uncompressed size of the page header at `offset` — `type` (field 1), then the size
/// (field 2) — to `size`, which must encode to as many bytes as the size it replaces.
fn with_page_size(bytes: &Bytes, offset: u64, size: i64) -> Bytes {
    let at = offset as usize;
    assert_eq!(bytes[at], 0x15, "field 1, i32");
    assert_eq!(bytes[at + 2], 0x15, "field 2, i32");
    let old_len = bytes[at + 3..].iter().position(|b| b & 0x80 == 0).unwrap() + 1;
    let new = thrift_i64(size);
    assert_eq!(new.len(), old_len, "a same-length varint");
    let mut out = bytes.to_vec();
    out[at + 3..at + 3 + old_len].copy_from_slice(&new);
    Bytes::from(out)
}

#[test]
fn a_page_header_claiming_a_huge_page_is_refused_before_it_is_allocated() {
    let (bytes, offset) = one_big_page();
    // A 1.6 MB page, held while it decodes and once more for a moment while it decompresses,
    // is within a quarter of 16 MiB.
    let limits = Limits {
        max_bytes: 16 * 1024 * 1024,
        ..Limits::default()
    };
    // As written, it loads.
    let f = parquet::load_bytes(bytes.clone(), limits, None, arrow_builder()).unwrap();
    assert_eq!(f.rows(), 200_000);
    // Claiming 120 MiB: the parquet crate would reserve that before decompressing a byte.
    let lying = with_page_size(&bytes, offset, 120 * 1024 * 1024);
    let why = refused(parquet::load_bytes(
        lying.clone(),
        limits,
        None,
        arrow_builder(),
    ));
    assert!(
        why.contains("bytes of pages at once") && why.contains("column `n`"),
        "{why}"
    );
    let why = match parquet::schema_bytes(&lying, limits, None) {
        Err(ParquetError::Refused(why)) => why,
        other => panic!("{other:?}"),
    };
    assert!(why.contains("pages at once"), "{why}");
}

/// The other lie: a header that understates its page. The parquet crate decompresses into a
/// buffer of exactly the stated size and refuses when the data does not fit, so the lie costs
/// at most what it states.
#[test]
fn a_page_header_understating_its_page_is_malformed_not_overrun() {
    let (bytes, offset) = one_big_page();
    let lying = with_page_size(&bytes, offset, 1_100_000);
    match parquet::load_bytes(lying, Limits::default(), None, arrow_builder()) {
        Err(ParquetError::Malformed(_)) => {}
        Err(other) => panic!("expected malformed, got {other:?}"),
        Ok(_) => panic!("a page larger than its header loaded"),
    }
}

/// A footer can leave `DELTA_BYTE_ARRAY` out of a chunk's encodings; the pages still name it.
#[test]
fn delta_byte_array_is_refused_from_its_pages_when_the_footer_hides_it() {
    let values: Vec<String> = (0..1_000).map(|i| format!("prefix-{i:05}")).collect();
    let b = batch(vec![(
        "code",
        Arc::new(StringArray::from(values)) as ArrayRef,
    )]);
    let props = WriterProperties::builder()
        .set_dictionary_enabled(false)
        .set_encoding(Encoding::DELTA_BYTE_ARRAY)
        .build();
    let hidden = with_footer(&write(&b, props), |meta| {
        let mut builder = meta.into_builder();
        let row_groups = builder
            .take_row_groups()
            .into_iter()
            .map(|rg| {
                let columns = rg
                    .columns()
                    .iter()
                    .map(|cc| {
                        cc.clone()
                            .into_builder()
                            .set_encodings(vec![Encoding::PLAIN, Encoding::RLE])
                            .set_page_encoding_stats(vec![])
                            .build()
                            .unwrap()
                    })
                    .collect();
                rg.into_builder()
                    .set_column_metadata(columns)
                    .build()
                    .unwrap()
            })
            .collect();
        builder.set_row_groups(row_groups).build()
    });
    let why = refused(load(hidden, Limits::default()));
    assert!(
        why.contains("DELTA_BYTE_ARRAY") && why.contains("`code`"),
        "{why}"
    );
}

/// A negative offset made the parquet crate's page reader panic on an assertion; a chunk that
/// claims bytes past the end of the file, or pages whose rows do not add up to their row
/// group's, are malformed too — before any page is read.
#[test]
fn a_column_chunk_that_points_outside_the_file_is_malformed_not_a_panic() {
    let b = batch(vec![(
        "n",
        Arc::new(Int64Array::from((0..1_000).collect::<Vec<i64>>())) as ArrayRef,
    )]);
    let bytes = write(&b, snappy());
    let len = bytes.len() as i64;
    let edit = |f: &dyn Fn(
        ::parquet::file::metadata::ColumnChunkMetaDataBuilder,
    ) -> ::parquet::file::metadata::ColumnChunkMetaDataBuilder,
                rows: Option<i64>| {
        with_footer(&bytes, |meta| {
            let mut builder = meta.into_builder();
            let row_groups = builder
                .take_row_groups()
                .into_iter()
                .map(|rg| {
                    let n = rows.unwrap_or(rg.num_rows());
                    let columns = rg
                        .columns()
                        .iter()
                        .map(|cc| f(cc.clone().into_builder()).build().unwrap())
                        .collect();
                    rg.into_builder()
                        .set_column_metadata(columns)
                        .set_num_rows(n)
                        .build()
                        .unwrap()
                })
                .collect();
            builder.set_row_groups(row_groups).build()
        })
    };
    let cases = [
        edit(&|c| c.set_dictionary_page_offset(Some(-8)), None),
        edit(&|c| c.set_total_compressed_size(len * 2), None),
        edit(&|c| c, Some(900)),
    ];
    for (i, case) in cases.into_iter().enumerate() {
        match load(case, Limits::default()) {
            Err(ParquetError::Malformed(why)) => {
                assert!(why.contains("column `n`"), "case {i}: {why}")
            }
            other => panic!("case {i}: {other:?}"),
        }
    }
}

/// Text is counted the way the builder holds it. The Arrow backend keeps one 16 KiB string
/// repeated 20,000 times as a dictionary, a few KB; the reference `TableBuilder` holds a string
/// a cell, 320 MiB — so the same file and limit that load into one are refused, before the
/// frame exists, for the other. The schema check counts for the Arrow backend, which is the one
/// a binary that reads Parquet ships.
#[test]
fn text_is_counted_the_way_the_builder_holds_it() {
    let long = "x".repeat(16 * 1024);
    let b = batch(vec![(
        "note",
        Arc::new(StringArray::from(vec![long.as_str(); 20_000])) as ArrayRef,
    )]);
    let bytes = write(&b, snappy());
    let limits = Limits {
        max_bytes: 8 * 1024 * 1024,
        ..Limits::default()
    };
    assert!(parquet::schema_bytes(&bytes, limits, None).is_ok());
    assert!(parquet::load_bytes(bytes.clone(), limits, None, arrow_builder()).is_ok());
    let why = refused(parquet::load_bytes(bytes, limits, None, table_builder()));
    assert!(why.contains("estimated"), "{why}");

    // What it admits into a `TableBuilder` the frame then holds within the limit, by the
    // frame's own count.
    let values: Vec<String> = (0..2_000).map(|i| format!("{i:01024}")).collect();
    let b = batch(vec![(
        "code",
        Arc::new(StringArray::from(values)) as ArrayRef,
    )]);
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .set_write_batch_size(16)
        .set_dictionary_page_size_limit(64 * 1024)
        .set_data_page_size_limit(64 * 1024)
        .build();
    let limits = Limits {
        max_bytes: 4 * 1024 * 1024,
        ..Limits::default()
    };
    let f = parquet::load_bytes(write(&b, props), limits, None, table_builder()).unwrap();
    assert!(
        (f.memory_size() as u64) <= limits.max_bytes,
        "{} bytes held",
        f.memory_size()
    );
}

/// An empty data page, as Thrift's compact protocol writes its header: a `DATA_PAGE` of 0 bytes
/// holding 0 values, PLAIN, its levels RLE.
const EMPTY_PAGE: [u8; 17] = [
    0x15, 0x00, 0x15, 0x00, 0x15, 0x00, // type 0, 0 bytes decompressed, 0 bytes stored
    0x2C, // field 5: the data page header
    0x15, 0x00, 0x15, 0x00, 0x15, 0x06, 0x15, 0x06, // 0 values, PLAIN, RLE, RLE
    0x00, 0x00,
];

/// `bytes` with `n` empty data pages put in front of its one column chunk's first page, and the
/// chunk's size in the footer grown to cover them.
fn with_empty_pages(bytes: &Bytes, n: usize) -> Bytes {
    let meta = ::parquet::file::metadata::ParquetMetaDataReader::new()
        .parse_and_finish(bytes)
        .unwrap();
    let at = meta.row_group(0).column(0).data_page_offset() as usize;
    let mut spliced = bytes[..at].to_vec();
    for _ in 0..n {
        spliced.extend_from_slice(&EMPTY_PAGE);
    }
    spliced.extend_from_slice(&bytes[at..]);
    let grown = (n * EMPTY_PAGE.len()) as i64;
    with_footer(&Bytes::from(spliced), |meta| {
        let mut builder = meta.into_builder();
        let row_groups = builder
            .take_row_groups()
            .into_iter()
            .map(|rg| {
                let columns = rg
                    .columns()
                    .iter()
                    .map(|cc| {
                        cc.clone()
                            .into_builder()
                            .set_total_compressed_size(cc.compressed_size() + grown)
                            .set_total_uncompressed_size(cc.uncompressed_size() + grown)
                            .build()
                            .unwrap()
                    })
                    .collect();
                rg.into_builder()
                    .set_column_metadata(columns)
                    .build()
                    .unwrap()
            })
            .collect();
        builder.set_row_groups(row_groups).build()
    })
}

/// A page that holds no rows costs a decode its header and nothing else, so a file of millions
/// of them is work out of all proportion to its rows. A writer has reason for one at most — the
/// chunk of an empty row group — and one is read; more are malformed.
#[test]
fn pages_that_hold_no_rows_are_read_once_and_refused_in_number() {
    let schema = Arc::new(arrow_schema::Schema::new(vec![arrow_schema::Field::new(
        "n",
        arrow_schema::DataType::Int64,
        false,
    )]));
    let b = RecordBatch::try_new(
        schema,
        vec![Arc::new(Int64Array::from((0..1_000).collect::<Vec<i64>>()))],
    )
    .unwrap();
    let props = WriterProperties::builder()
        .set_compression(Compression::UNCOMPRESSED)
        .set_dictionary_enabled(false)
        .build();
    let bytes = write(&b, props);
    let one = load(with_empty_pages(&bytes, 1), Limits::default()).unwrap();
    assert_eq!(
        column(&one, "n"),
        ColumnData::Int((0..1_000).map(Some).collect())
    );
    match load(with_empty_pages(&bytes, 3), Limits::default()) {
        Err(ParquetError::Malformed(why)) => {
            assert!(
                why.contains("more than one page that holds no rows"),
                "{why}"
            )
        }
        other => panic!("{other:?}"),
    }
}

/// A file is read once, whole, and capped at the limit before it is read: what is checked is
/// what is decoded, whatever happens to the file on disk meanwhile.
#[test]
fn a_file_over_the_byte_limit_is_refused_before_it_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("n.parquet");
    let b = batch(vec![(
        "n",
        Arc::new(Int64Array::from((0..1_000).collect::<Vec<i64>>())) as ArrayRef,
    )]);
    let bytes = write(&b, snappy());
    std::fs::write(&path, &bytes).unwrap();
    let limits = Limits {
        max_bytes: bytes.len() as u64 - 1,
        ..Limits::default()
    };
    let why = refused(parquet::load_file(&path, limits, None, table_builder()));
    assert!(why.contains(&format!("{} bytes", bytes.len())), "{why}");
    match parquet::schema_file(&path, limits, None) {
        Err(ParquetError::Refused(why)) => assert!(why.contains("limit"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        parquet::load_file(&path, Limits::default(), None, table_builder())
            .unwrap()
            .rows(),
        1_000
    );
}

/// Columns this reader renders as text — dates, timestamps, an all-null column — reach the
/// Arrow backend sized to what the plan counted. Unsized, its builder started at twelve bytes
/// a value and doubled: a microsecond timestamp is 27, so the buffer ended at 48 a row against
/// the 34 the plan counted, and an all-null column reserved twelve it never used.
#[test]
fn rendered_columns_are_held_within_what_the_plan_counted() {
    let rows = 50_000;
    let stamps: Vec<i64> = (0..rows)
        .map(|i| 1_794_225_600_123_456 + i as i64 * 1_000_001)
        .collect();
    let b = batch(vec![
        (
            "at",
            Arc::new(TimestampMicrosecondArray::from(stamps).with_timezone("UTC")) as ArrayRef,
        ),
        (
            "day",
            Arc::new(Date32Array::from(
                (0..rows)
                    .map(|i| 20_000 + (i % 400) as i32)
                    .collect::<Vec<_>>(),
            )),
        ),
        ("nothing", Arc::new(NullArray::new(rows))),
    ]);
    let f = parquet::load_bytes(
        write(&b, snappy()),
        Limits::default(),
        None,
        arrow_builder(),
    )
    .unwrap();
    assert_eq!(f.rows(), rows);
    // What the plan counts a row: a timestamp's 30 bytes and an offset, a date's 16 and an
    // offset, a null column's offset — and a validity bit each, which it rounds away.
    let counted = rows * ((30 + 4) + (16 + 4) + 4);
    let bits = rows * 3 / 8 + 3 * 64;
    assert!(
        f.memory_size() <= counted + bits + 3 * 64,
        "{} bytes held against {counted} counted",
        f.memory_size()
    );
}

// ---------------------------------------------------------------------------
// Reading some of the columns (USER-JOURNEY A3)
// ---------------------------------------------------------------------------

fn names(columns: &[&str]) -> Vec<String> {
    columns.iter().map(|c| c.to_string()).collect()
}

fn schema_of(frame: &Arc<dyn Frame>) -> Vec<(String, ColumnType)> {
    frame.schema()
}

/// Three row groups, a dictionary-encoded text column and a plain one: the columns named come
/// out in the order named, with the values the whole file holds, into either backend.
#[test]
fn only_the_named_columns_are_read_in_the_order_named() {
    let rows = 3_000;
    let b = batch(vec![
        (
            "region",
            Arc::new(StringArray::from(
                (0..rows)
                    .map(|i| ["north", "south", "east"][i % 3])
                    .collect::<Vec<_>>(),
            )) as ArrayRef,
        ),
        (
            "units",
            Arc::new(Int32Array::from((0..rows as i32).collect::<Vec<_>>())),
        ),
        (
            "code",
            Arc::new(StringArray::from(
                (0..rows).map(|i| format!("c{i:05}")).collect::<Vec<_>>(),
            )),
        ),
        (
            "price",
            Arc::new(Float64Array::from(
                (0..rows).map(|i| i as f64 / 4.0).collect::<Vec<_>>(),
            )),
        ),
    ]);
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .set_max_row_group_row_count(Some(1_000))
        .build();
    let bytes = write(&b, props);
    let whole =
        parquet::load_bytes(bytes.clone(), Limits::default(), None, table_builder()).unwrap();
    let picked = names(&["price", "code", "region"]);

    assert_eq!(
        parquet::schema_bytes(&bytes, Limits::default(), Some(&picked)).unwrap(),
        vec![
            ("price".to_string(), ColumnType::Float),
            ("code".to_string(), ColumnType::Text),
            ("region".to_string(), ColumnType::Text),
        ]
    );
    for into in [table_builder(), arrow_builder()] {
        let f = parquet::load_bytes(bytes.clone(), Limits::default(), Some(&picked), into).unwrap();
        assert_eq!(f.rows(), rows);
        assert_eq!(
            schema_of(&f)
                .iter()
                .map(|(n, _)| n.as_str())
                .collect::<Vec<_>>(),
            ["price", "code", "region"]
        );
        for name in &picked {
            assert_eq!(column(&f, name), column(&whole, name), "{name}");
        }
    }
}

/// A file with a struct (two leaf columns under one field), a list, a binary column, a gzip
/// column and a DELTA_BYTE_ARRAY column: each would refuse the whole file. Named around, none
/// of them is read — and the fields after the struct are found by their own leaf columns.
#[test]
fn a_column_not_read_is_never_a_reason_to_refuse_the_file() {
    use ::parquet::schema::types::ColumnPath;
    use arrow_array::StructArray;
    use arrow_schema::{DataType, Field};

    let mut list = ListBuilder::new(StringBuilder::new());
    list.values().append_value("a");
    list.append(true);
    list.append(false);
    let point = StructArray::from(vec![
        (
            Arc::new(Field::new("x", DataType::Int64, false)),
            Arc::new(Int64Array::from(vec![1, 2])) as ArrayRef,
        ),
        (
            Arc::new(Field::new("y", DataType::Int64, false)),
            Arc::new(Int64Array::from(vec![3, 4])) as ArrayRef,
        ),
    ]);
    let b = batch(vec![
        ("point", Arc::new(point) as ArrayRef),
        ("tags", Arc::new(list.finish())),
        (
            "blob",
            Arc::new(BinaryArray::from(vec![b"x".as_ref(), b"y".as_ref()])),
        ),
        ("zipped", Arc::new(Int64Array::from(vec![5, 6]))),
        (
            "prefixed",
            Arc::new(StringArray::from(vec!["alpha", "alphabet"])),
        ),
        ("amount", Arc::new(Int64Array::from(vec![10, 20]))),
        ("city", Arc::new(StringArray::from(vec!["Paris", "Lyon"]))),
    ]);
    let props = WriterProperties::builder()
        .set_writer_version(::parquet::file::properties::WriterVersion::PARQUET_2_0)
        .set_compression(Compression::SNAPPY)
        .set_column_compression(
            ColumnPath::from("zipped"),
            Compression::GZIP(GzipLevel::default()),
        )
        .set_column_dictionary_enabled(ColumnPath::from("prefixed"), false)
        .set_column_encoding(ColumnPath::from("prefixed"), Encoding::DELTA_BYTE_ARRAY)
        .build();
    let bytes = write(&b, props);

    let why = refused(parquet::load_bytes(
        bytes.clone(),
        Limits::default(),
        None,
        arrow_builder(),
    ));
    assert!(
        why.contains("`point`") && why.contains("`tags`") && why.contains("`blob`"),
        "{why}"
    );
    assert!(
        why.contains("`columns`"),
        "says how to read around them: {why}"
    );

    let picked = names(&["city", "amount"]);
    let f = parquet::load_bytes(
        bytes.clone(),
        Limits::default(),
        Some(&picked),
        arrow_builder(),
    )
    .unwrap();
    assert_eq!(
        schema_of(&f),
        vec![
            ("city".to_string(), ColumnType::Text),
            ("amount".to_string(), ColumnType::Int),
        ]
    );
    assert_eq!(f.value_at(1, 0).as_text(), Some("Lyon"));
    assert_eq!(f.value_at(1, 1).as_int(), Some(20));

    // Named, each is refused as it would be in a file of its own.
    for (name, says) in [
        ("point", "`point`"),
        ("zipped", "gzip"),
        ("prefixed", "DELTA_BYTE_ARRAY"),
    ] {
        let why = refused(parquet::load_bytes(
            bytes.clone(),
            Limits::default(),
            Some(&names(&[name, "amount"])),
            arrow_builder(),
        ));
        assert!(why.contains(says), "{name}: {why}");
    }
}

/// The 200-column table a 2 MiB limit refuses whole (above) reads two of its columns within
/// it: the estimate, the pages and the batch are the columns read, not the file's.
#[test]
fn a_wide_table_reads_the_columns_it_names_within_a_limit_the_whole_would_fail() {
    let values: Vec<&str> = (0..5_000).map(|i| ["a", "b", "c"][i % 3]).collect();
    let columns: Vec<(String, ArrayRef)> = (0..200)
        .map(|c| {
            (
                format!("c{c}"),
                Arc::new(StringArray::from(values.clone())) as ArrayRef,
            )
        })
        .collect();
    let bytes = write(&RecordBatch::try_from_iter(columns).unwrap(), snappy());
    let limits = Limits {
        max_bytes: 2 * 1024 * 1024,
        ..Limits::default()
    };
    for into in [table_builder(), arrow_builder()] {
        let why = refused(parquet::load_bytes(bytes.clone(), limits, None, into));
        assert!(why.contains("200 columns"), "{why}");
    }
    let picked = names(&["c199", "c0"]);
    for into in [table_builder(), arrow_builder()] {
        let f = parquet::load_bytes(bytes.clone(), limits, Some(&picked), into).unwrap();
        assert_eq!(f.rows(), 5_000);
        assert_eq!(f.width(), 2);
        assert!(
            (f.memory_size() as u64) < limits.max_bytes,
            "{}",
            f.memory_size()
        );
        assert_eq!(f.value_at(4_999, 0).as_text(), Some("b"));
    }
}

/// A page the page budget refuses, in a column that is not read, costs the load nothing.
#[test]
fn a_page_too_large_for_the_budget_does_not_count_in_a_column_not_read() {
    let rows = 200_000;
    let b = batch(vec![
        (
            "n",
            Arc::new(Int64Array::from((0..rows as i64).collect::<Vec<_>>())) as ArrayRef,
        ),
        (
            "flag",
            Arc::new(BooleanArray::from(
                (0..rows).map(|i| i % 2 == 0).collect::<Vec<_>>(),
            )),
        ),
    ]);
    let props = WriterProperties::builder()
        .set_compression(Compression::ZSTD(ZstdLevel::default()))
        .set_dictionary_enabled(false)
        .set_data_page_size_limit(4 * 1024 * 1024)
        .set_data_page_row_count_limit(1_000_000)
        .build();
    let bytes = write(&b, props);
    let limits = Limits {
        max_bytes: 4 * 1024 * 1024,
        ..Limits::default()
    };
    let why = refused(parquet::load_bytes(
        bytes.clone(),
        limits,
        None,
        arrow_builder(),
    ));
    assert!(why.contains("column `n`"), "{why}");
    let f = parquet::load_bytes(bytes, limits, Some(&names(&["flag"])), arrow_builder()).unwrap();
    assert_eq!(f.rows(), rows);
    assert_eq!(f.value_at(1, 0).as_bool(), Some(false));
}

#[test]
fn a_column_the_file_does_not_have_is_refused_naming_the_columns_it_has() {
    let b = batch(vec![
        (
            "region",
            Arc::new(StringArray::from(vec!["north", "south"])) as ArrayRef,
        ),
        ("amount", Arc::new(Int64Array::from(vec![10, 20]))),
    ]);
    let bytes = write(&b, snappy());
    let refusal = |columns: &[&str]| match parquet::schema_bytes(
        &bytes,
        Limits::default(),
        Some(&names(columns)),
    ) {
        Err(ParquetError::Refused(why)) => why,
        other => panic!("{columns:?}: {other:?}"),
    };

    let why = refusal(&["regoin"]);
    assert!(why.contains("no column `regoin`"), "{why}");
    assert!(why.contains("did you mean `region`?"), "{why}");
    assert!(why.contains("`region`, `amount`"), "{why}");
    // Exactly as the file names it: a column name is case-sensitive.
    assert!(refusal(&["Amount"]).contains("did you mean `amount`?"));
    assert!(refusal(&["amount", "amount"]).contains("`amount` is named twice"));
    assert!(refusal(&[]).contains("no columns are named"));
}

#[test]
fn a_file_source_reads_the_columns_it_is_given() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sales.parquet");
    let b = batch(vec![
        (
            "region",
            Arc::new(StringArray::from(vec!["north", "south"])) as ArrayRef,
        ),
        ("amount", Arc::new(Int64Array::from(vec![10, 20]))),
        ("note", Arc::new(StringArray::from(vec!["x", "y"]))),
    ]);
    std::fs::write(&path, write(&b, snappy())).unwrap();

    let source = FileSource::of_path(&path)
        .unwrap()
        .with_columns(names(&["amount", "region"]));
    assert_eq!(
        source.schema().unwrap(),
        vec![
            ("amount".to_string(), ColumnType::Int),
            ("region".to_string(), ColumnType::Text),
        ]
    );
    let f = source.load(table_builder()).unwrap();
    assert_eq!(f.width(), 2);
    assert_eq!(f.value_at(1, 0).as_int(), Some(20));
    assert_eq!(f.value_at(1, 1).as_text(), Some("south"));

    let wrong = FileSource::of_path(&path)
        .unwrap()
        .with_columns(names(&["amont"]));
    match wrong.load(table_builder()) {
        Err(SourceError::Unreadable { reason, .. }) => {
            assert!(reason.contains("did you mean `amount`?"), "{reason}")
        }
        other => panic!("{other:?}"),
    }
}

/// The measured path under a projection: two text columns that repeat unevenly — past the
/// dictionary threshold, with dictionary-encoded pages, so how far they expand is measured
/// from their keys — after a struct, so field and leaf indices differ, named out of file
/// order. Each is measured as itself: read under a limit they fit, the frame holds what each
/// was measured at (a measure handed to the wrong column would leave one buffer doubling and
/// the other oversized); under one they do not, they are refused before decoding, and the
/// columns that do fit still read.
#[test]
fn text_measured_from_its_keys_is_measured_as_the_column_named() {
    use arrow_array::StructArray;
    use arrow_schema::{DataType, Field};

    let rows = 10_000;
    let uneven = |long: usize| -> Vec<String> {
        let long = "x".repeat(long);
        (0..rows)
            .map(|i| {
                if i % 2 == 0 {
                    long.clone()
                } else {
                    format!("{:04}", i / 2)
                }
            })
            .collect()
    };
    let (a, b) = (uneven(2048), uneven(512));
    let point = StructArray::from(vec![
        (
            Arc::new(Field::new("x", DataType::Int64, false)),
            Arc::new(Int64Array::from(vec![1; rows])) as ArrayRef,
        ),
        (
            Arc::new(Field::new("y", DataType::Int64, false)),
            Arc::new(Int64Array::from(vec![2; rows])) as ArrayRef,
        ),
    ]);
    let file = batch(vec![
        ("point", Arc::new(point) as ArrayRef),
        (
            "id",
            Arc::new(Int64Array::from((0..rows as i64).collect::<Vec<_>>())),
        ),
        ("a", Arc::new(StringArray::from(a.clone()))),
        ("b", Arc::new(StringArray::from(b.clone()))),
    ]);
    let bytes = write(&file, snappy());
    let picked = names(&["b", "id", "a"]);

    let f = parquet::load_bytes(
        bytes.clone(),
        Limits::default(),
        Some(&picked),
        arrow_builder(),
    )
    .unwrap();
    let text = |v: &[String]| ColumnData::Text(v.iter().map(|s| Some(s.clone())).collect());
    assert_eq!(column(&f, "a"), text(&a));
    assert_eq!(column(&f, "b"), text(&b));
    assert_eq!(f.value_at(rows - 1, 1).as_int(), Some(rows as i64 - 1));
    let held: usize = a.iter().chain(&b).map(String::len).sum();
    assert!(
        f.memory_size() < held + held / 4 + 64 * 1024,
        "{} bytes held for {held} bytes of text",
        f.memory_size()
    );

    // ~12.5 MB of text named: refused under 8 MiB before a row is decoded. Without `a`, the
    // ~2.5 MB that is left reads.
    let limits = Limits {
        max_bytes: 8 * 1024 * 1024,
        ..Limits::default()
    };
    let why = refused(parquet::load_bytes(
        bytes.clone(),
        limits,
        Some(&picked),
        arrow_builder(),
    ));
    assert!(
        why.contains("estimated") && why.contains("3 columns"),
        "{why}"
    );
    let f =
        parquet::load_bytes(bytes, limits, Some(&names(&["b", "id"])), arrow_builder()).unwrap();
    assert_eq!(column(&f, "b"), text(&b));
}

// ---------------------------------------------------------------------------
// A file read by its columns: the footer, then only their chunks
// ---------------------------------------------------------------------------

/// Bytes no codec can shrink, from a fixed seed.
fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

/// A file far over its limit — 8 MB of text nobody reads — loads the small columns it names:
/// the bytes read are the footer and those columns' chunks, and those are what the limit holds.
/// Whole, the file is refused before it is read; naming the large column refuses the load from
/// the footer, before a chunk is read, saying how much of the file the columns named are.
#[test]
fn a_file_over_its_limit_reads_the_columns_it_names() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wide.parquet");
    let rows = 1_000;
    let notes: Vec<String> = (0..rows)
        .map(|i| {
            noise(4 * 1024, i as u64)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        })
        .collect();
    let b = batch(vec![
        ("notes", Arc::new(StringArray::from(notes)) as ArrayRef),
        (
            "n",
            Arc::new(Int64Array::from((0..rows as i64).collect::<Vec<_>>())),
        ),
        (
            "region",
            Arc::new(StringArray::from(
                (0..rows)
                    .map(|i| ["north", "south"][i % 2])
                    .collect::<Vec<_>>(),
            )),
        ),
    ]);
    std::fs::write(&path, write(&b, snappy())).unwrap();
    let file_len = std::fs::metadata(&path).unwrap().len();
    let limits = Limits {
        max_bytes: 1024 * 1024,
        ..Limits::default()
    };
    assert!(file_len > 7 * limits.max_bytes, "{file_len}");

    let why = refused(parquet::load_file(&path, limits, None, arrow_builder()));
    assert!(why.contains("the file is"), "{why}");

    let picked = names(&["region", "n"]);
    assert_eq!(
        parquet::schema_file(&path, limits, Some(&picked)).unwrap(),
        vec![
            ("region".to_string(), ColumnType::Text),
            ("n".to_string(), ColumnType::Int),
        ]
    );
    for into in [table_builder(), arrow_builder()] {
        let f = parquet::load_file(&path, limits, Some(&picked), into).unwrap();
        assert_eq!(f.rows(), rows);
        assert_eq!(f.value_at(rows - 1, 0).as_text(), Some("south"));
        assert_eq!(f.value_at(rows - 1, 1).as_int(), Some(rows as i64 - 1));
    }
    // The same through a source.
    let source = FileSource::of_path(&path)
        .unwrap()
        .with_limits(limits.max_rows, limits.max_bytes)
        .with_columns(picked.clone());
    assert_eq!(source.load(table_builder()).unwrap().width(), 2);

    // Named, the large column is refused from the footer.
    let why = refused(parquet::load_file(
        &path,
        limits,
        Some(&names(&["n", "notes"])),
        arrow_builder(),
    ));
    assert!(why.contains("the columns named are"), "{why}");
}

/// Read from its columns' chunks, a file decodes exactly as the same bytes in hand do: across
/// row groups, with columns that sit side by side in the file (read as one range a row group)
/// and apart (read as several), after a struct, through the measured path.
#[test]
fn a_file_read_by_its_columns_reads_as_the_whole_bytes_do() {
    use arrow_array::StructArray;
    use arrow_schema::{DataType, Field};

    let rows = 9_000;
    let long = "x".repeat(1024);
    let uneven: Vec<String> = (0..rows)
        .map(|i| {
            if i % 2 == 0 {
                long.clone()
            } else {
                format!("{:04}", i / 2)
            }
        })
        .collect();
    let point = StructArray::from(vec![
        (
            Arc::new(Field::new("x", DataType::Int64, false)),
            Arc::new(Int64Array::from(vec![1; rows])) as ArrayRef,
        ),
        (
            Arc::new(Field::new("y", DataType::Int64, false)),
            Arc::new(Int64Array::from(vec![2; rows])) as ArrayRef,
        ),
    ]);
    let file = batch(vec![
        ("point", Arc::new(point) as ArrayRef),
        (
            "id",
            Arc::new(Int64Array::from((0..rows as i64).collect::<Vec<_>>())),
        ),
        ("note", Arc::new(StringArray::from(uneven))),
        (
            "city",
            Arc::new(StringArray::from(
                (0..rows)
                    .map(|i| ["Paris", "Lyon", "Nice"][i % 3])
                    .collect::<Vec<_>>(),
            )),
        ),
    ]);
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .set_max_row_group_row_count(Some(4_000))
        .build();
    let bytes = write(&file, props);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.parquet");
    std::fs::write(&path, &bytes).unwrap();

    for picked in [
        names(&["city", "id", "note"]),
        names(&["city", "id"]),
        names(&["note"]),
    ] {
        let from_file =
            parquet::load_file(&path, Limits::default(), Some(&picked), arrow_builder()).unwrap();
        let in_hand = parquet::load_bytes(
            bytes.clone(),
            Limits::default(),
            Some(&picked),
            arrow_builder(),
        )
        .unwrap();
        assert_eq!(
            frame_digest(&*from_file),
            frame_digest(&*in_hand),
            "{picked:?}"
        );
        assert_eq!(from_file.width(), picked.len());
    }
}

/// A column name comes from the file, and an error goes to a log line and a page: what an error
/// shows of one is capped, and cannot break the line it is on.
#[test]
fn a_column_name_in_an_error_is_capped_and_kept_on_one_line() {
    let long = format!("{}\nforged log line", "n".repeat(10_000));
    let b = batch(vec![
        (
            long.as_str(),
            Arc::new(BinaryArray::from(vec![b"x".as_ref(), b"y".as_ref()])) as ArrayRef,
        ),
        ("ok", Arc::new(Int64Array::from(vec![1, 2]))),
    ]);
    let bytes = write(&b, snappy());

    let why = refused(load(bytes.clone(), Limits::default()));
    assert!(why.len() < 600, "{} bytes: {why}", why.len());
    assert!(!why.contains('\n'), "{why}");
    assert!(why.contains(&format!("`{}…`", "n".repeat(64))), "{why}");

    // A nested type prints its children's names: those are capped too.
    {
        use arrow_array::StructArray;
        use arrow_schema::{DataType, Field};
        let child = format!("{}\nforged", "c".repeat(10_000));
        let nested = StructArray::from(vec![(
            Arc::new(Field::new(child.as_str(), DataType::Int64, false)),
            Arc::new(Int64Array::from(vec![1, 2])) as ArrayRef,
        )]);
        let b = batch(vec![("nested", Arc::new(nested) as ArrayRef)]);
        let why = refused(load(write(&b, snappy()), Limits::default()));
        assert!(
            why.len() < 800 && !why.contains('\n'),
            "{} bytes: {why}",
            why.len()
        );
        assert!(why.contains("`nested`"), "{why}");
    }

    // A name the file does not have lists the ones it has the same way; a name the manifest
    // gives is shown the same way too.
    match parquet::schema_bytes(&bytes, Limits::default(), Some(&names(&["OK"]))) {
        Err(ParquetError::Refused(why)) => {
            assert!(why.len() < 600 && !why.contains('\n'), "{why}");
            assert!(why.contains("did you mean `ok`?"), "{why}");
        }
        other => panic!("{other:?}"),
    }
    // The frame keeps the name whole: only what an error shows is capped.
    let f = parquet::load_bytes(
        bytes,
        Limits::default(),
        Some(&names(&["ok"])),
        table_builder(),
    )
    .unwrap();
    assert_eq!(f.schema(), vec![("ok".to_string(), ColumnType::Int)]);
}
