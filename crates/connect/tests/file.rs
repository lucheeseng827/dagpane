//! `FileSource`, and the two questions it answers about a file on disk.

use std::sync::Arc;

use dagpane_connect::file::FileFormat;
use dagpane_connect::{FileSource, Source, SourceError};
use dagpane_core::frame::{Frame, FrameBuilder, TableBuilder};
use dagpane_core::ColumnType;

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

fn write(dir: &std::path::Path, name: &str, text: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    path
}

const SALES: &str = "region,amount,ok\nnorth,10.5,true\nsouth,,false\n";

#[test]
fn a_csv_loads_with_its_types_decided_by_its_values() {
    let dir = tempfile::tempdir().unwrap();
    let source = FileSource::new(write(dir.path(), "s.csv", SALES), FileFormat::Csv);

    assert_eq!(
        source.schema().unwrap(),
        vec![
            ("region".to_string(), ColumnType::Text),
            ("amount".to_string(), ColumnType::Float),
            ("ok".to_string(), ColumnType::Bool),
        ]
    );

    let frame: Arc<dyn Frame> = source.load(builder()).unwrap();
    assert_eq!(frame.rows(), 2);
    assert_eq!(frame.width(), 3);
    // An empty field is a null, never a zero — the distinction an aggregate depends on.
    assert!(frame.is_null(1, 1), "the blank amount became a value");
}

#[test]
fn an_extension_this_build_does_not_read_is_refused_rather_than_guessed() {
    let dir = tempfile::tempdir().unwrap();
    let sheet = write(dir.path(), "s.xlsx", "PK");

    let err = FileSource::of_path(&sheet).unwrap_err();
    assert!(matches!(err, SourceError::Misconfigured { .. }), "{err:?}");
    assert!(
        !err.is_retryable(),
        "a format this build cannot read is not fixed by waiting"
    );

    // And the extension is what decides, not the content: a `.csv` is read as CSV.
    assert!(FileSource::of_path(write(dir.path(), "s.csv", SALES)).is_ok());
}

/// `.parquet` is Parquet in every build. One built without the `parquet` feature says so by
/// name when asked to read it — never "unknown extension", never CSV.
#[test]
fn a_parquet_path_is_parquet_whether_or_not_this_build_reads_it() {
    let dir = tempfile::tempdir().unwrap();
    let source = FileSource::of_path(write(dir.path(), "s.parquet", "PAR1")).unwrap();
    assert_eq!(source.format(), dagpane_connect::file::FileFormat::Parquet);
    let err = source
        .load(Box::new(dagpane_core::frame::TableBuilder::new()))
        .unwrap_err();
    if cfg!(feature = "parquet") {
        // Four bytes are not a Parquet file.
        assert!(matches!(err, SourceError::Unreadable { .. }), "{err:?}");
    } else {
        assert!(matches!(err, SourceError::Misconfigured { .. }), "{err:?}");
        assert!(err.to_string().contains("`parquet` feature"), "{err}");
    }
}

#[test]
fn an_extension_says_the_format_and_a_compression_after_a_text_ones_says_nothing_more() {
    use FileFormat::{Csv, Json, Parquet};
    for (name, format) in [
        ("s.csv", Some(Csv)),
        ("S.CSV", Some(Csv)),
        ("s.csv.gz", Some(Csv)),
        ("s.csv.gzip", Some(Csv)),
        ("s.CSV.ZST", Some(Csv)),
        ("s.json", Some(Json)),
        ("s.ndjson", Some(Json)),
        ("s.jsonl", Some(Json)),
        ("s.jsonl.zstd", Some(Json)),
        ("dt=2026.12.22.json.gz", Some(Json)),
        ("s.parquet", Some(Parquet)),
        // Parquet compresses inside the file: one inside a gzip is not one to open.
        ("s.parquet.gz", None),
        ("s.gz", None),
        ("s.csv.gz.gz", None),
        ("s.csv.bz2", None),
        ("gz", None),
        ("csv", None),
        (".csv", None),
    ] {
        assert_eq!(FileFormat::of_extension(name.as_ref()), format, "{name}");
    }
    for (name, format) in [
        ("csv", Some(Csv)),
        ("json", Some(Json)),
        ("ndjson", Some(Json)),
        ("jsonl", Some(Json)),
        ("parquet", Some(Parquet)),
        ("csv.gz", None),
        ("", None),
    ] {
        assert_eq!(FileFormat::of_name(name), format, "{name}");
    }
    // A name that says nothing is refused with every name that would say something.
    let why = FileSource::of_path("s.gz").unwrap_err().to_string();
    for named in [
        "`.csv`",
        "`.json`",
        "`.ndjson`",
        "`.jsonl`",
        "`.gz`",
        "`.parquet`",
    ] {
        assert!(why.contains(named), "{why}");
    }
}

/// A plain CSV is held to a limit somebody named and to no other: it was never bounded, and a
/// file that has always loaded still does.
#[test]
fn a_csv_is_held_to_the_limits_it_is_given() {
    let dir = tempfile::tempdir().unwrap();
    let text = format!("n\n{}", "1\n".repeat(100));
    let source = FileSource::new(write(dir.path(), "s.csv", &text), FileFormat::Csv);
    let refused = |source: &FileSource| {
        let err = source.load(builder()).map(drop).unwrap_err();
        assert!(matches!(err, SourceError::Unreadable { .. }), "{err:?}");
        assert_eq!(source.schema().unwrap_err(), err);
        err.to_string()
    };
    assert_eq!(source.load(builder()).unwrap().rows(), 100);
    let rows = source.clone().with_max_rows(100);
    assert_eq!(rows.load(builder()).unwrap().rows(), 100);
    let why = refused(&source.clone().with_max_rows(99));
    assert!(why.contains("more than 99 rows"), "{why}");
    let bytes = source.clone().with_max_bytes(202);
    assert_eq!(bytes.load(builder()).unwrap().rows(), 100);
    let why = refused(&source.clone().with_max_bytes(201));
    assert!(
        why.contains("202 bytes, over this source's limit of 201 bytes"),
        "{why}"
    );
    // One limit named is one limit kept: naming the rows does not bring the bytes' default in.
    let long = format!("n\n{}\n", "x".repeat(300));
    let path = write(dir.path(), "l.csv", &long);
    let source = FileSource::new(path, FileFormat::Csv).with_max_rows(1);
    assert_eq!(source.load(builder()).unwrap().rows(), 1);
}

#[test]
fn a_byte_order_mark_is_not_part_of_the_first_column_and_other_encodings_are_named() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = |name: &str, bytes: &[u8]| {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        FileSource::of_path(path).unwrap()
    };
    let marked = bytes("m.csv", b"\xef\xbb\xbfregion,n\nnorth,1\n");
    assert_eq!(marked.schema().unwrap()[0].0, "region");
    assert_eq!(marked.text().unwrap(), "region,n\nnorth,1\n");
    for (file, says) in [
        ("u.csv", "it is UTF-16"),
        ("l.csv", "it is not UTF-8 text"),
        ("u.json", "it is UTF-16"),
        ("l.json", "it is not UTF-8 text"),
    ] {
        let content: &[u8] = if file.starts_with('u') {
            b"\xff\xfen\0\n\x001\0\n\0"
        } else {
            b"n\nMalm\xf6\n"
        };
        let err = bytes(file, content).load(builder()).map(drop).unwrap_err();
        assert!(matches!(err, SourceError::Unreadable { .. }), "{err:?}");
        assert!(err.to_string().contains(says), "{err}");
    }
}

/// The rows as text, for a page to carry: what was read, not what it was parsed into.
#[test]
fn the_text_of_a_source_is_the_file_it_read() {
    let dir = tempfile::tempdir().unwrap();
    let odd = "a,b\r\n\"x \"\"y\"\"\",\r\n";
    let source = FileSource::new(write(dir.path(), "s.csv", odd), FileFormat::Csv);
    assert_eq!(source.text().unwrap(), odd);
    let err = source.with_max_bytes(3).text().unwrap_err();
    assert!(err.to_string().contains("limit of 3 bytes"), "{err}");
    let gone = FileSource::new(dir.path().join("gone.json"), FileFormat::Json);
    assert!(gone.text().unwrap_err().is_retryable());
    let parquet = FileSource::new(write(dir.path(), "s.parquet", "PAR1"), FileFormat::Parquet);
    let err = parquet.text().unwrap_err();
    assert!(err.to_string().contains("not text"), "{err}");
}

#[test]
fn a_missing_file_is_unreachable_and_a_broken_one_is_unreadable() {
    let dir = tempfile::tempdir().unwrap();

    // Missing: a retry may find it — a file being rewritten is briefly absent, and a
    // scheduler that gives up on that is worse than one that waits.
    let missing = FileSource::new(dir.path().join("nope.csv"), FileFormat::Csv);
    let err = missing.load(builder()).unwrap_err();
    assert!(matches!(err, SourceError::Unreachable { .. }), "{err:?}");
    assert!(err.is_retryable());
    assert!(missing.version().unwrap_err().is_retryable());

    // Present and wrong: waiting will not help.
    let ragged = FileSource::new(write(dir.path(), "r.csv", "a,b\n1,2\n3\n"), FileFormat::Csv);
    let err = ragged.load(builder()).unwrap_err();
    assert!(matches!(err, SourceError::Unreadable { .. }), "{err:?}");
    assert!(!err.is_retryable());
    // The message names the line, because a CSV nobody can find the bad line in is one
    // nobody fixes.
    assert!(err.to_string().contains("line 3"), "{err}");
}

#[test]
fn a_version_is_stable_while_the_file_is_and_moves_when_it_is_rewritten() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "s.csv", SALES);
    let source = FileSource::new(&path, FileFormat::Csv);

    let first = source.version().unwrap();
    assert_eq!(first, source.version().unwrap(), "asking twice changed it");

    // A different length: caught by either half of the pair.
    std::fs::write(&path, format!("{SALES}east,1.0,true\n")).unwrap();
    let grown = source.version().unwrap();
    assert_ne!(first, grown);

    // The same length, different content. This is the case a length-only check misses, and
    // it is why the modification time is in there — the two writes are far enough apart in
    // nanoseconds for the timestamp to have moved.
    std::fs::write(&path, format!("{SALES}west,1.0,true\n")).unwrap();
    assert_ne!(
        grown,
        source.version().unwrap(),
        "same length, different rows"
    );
}

#[test]
fn describe_names_the_format_and_the_path_and_appears_in_every_error() {
    let dir = tempfile::tempdir().unwrap();
    let source = FileSource::new(dir.path().join("gone.csv"), FileFormat::Csv);

    assert!(source.describe().starts_with("csv file "));
    assert!(source.describe().ends_with("gone.csv"));
    assert_eq!(
        source.load(builder()).unwrap_err().source_name(),
        source.describe(),
        "an error that does not say which source it is about is one somebody has to reproduce"
    );
}
