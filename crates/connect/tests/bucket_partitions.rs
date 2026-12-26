//! `BucketSource::with_partitions`: the `key=value` directories of a partitioned prefix as
//! columns, over the layouts Spark, Athena and Firehose leave — and which of what they leave is
//! not data. Against the stand-in for S3 (`support/fake_s3.rs`), and, when `DAGPANE_TEST_S3_URL`
//! names one, a store dagpane did not write (see `bucket_client.rs`).

#![cfg(feature = "bucket")]

#[path = "support/fake_s3.rs"]
mod fake_s3;

use std::sync::Arc;

use dagpane_connect::bucket::{BucketSource, Select};
use dagpane_connect::{Source, SourceError};
use dagpane_core::frame::{frame_digest, Frame, FrameBuilder, TableBuilder};
use dagpane_core::{ColumnType, Value};
use dagpane_frame_arrow::ArrowFrameBuilder;
use fake_s3::FakeS3;

use ColumnType::{Bool, Float, Int, Text};

fn table() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

fn arrow() -> Box<dyn FrameBuilder> {
    Box::new(ArrowFrameBuilder::new())
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(ToString::to_string).collect()
}

fn source(s3: &FakeS3, uri: &str, select: Select, partitions: &[&str]) -> BucketSource {
    BucketSource::new(&format!("s3://lake/{uri}"))
        .unwrap()
        .with_endpoint(s3.endpoint())
        .unwrap()
        .with_select(select)
        .unwrap()
        .with_partitions(names(partitions))
        .unwrap()
}

/// The frame, once both backends have agreed on it and `schema` on its columns.
fn read(src: &BucketSource) -> Arc<dyn Frame> {
    let frame = src.load(table()).unwrap_or_else(|e| panic!("{e}"));
    let same = src.load(arrow()).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(frame_digest(&*frame), frame_digest(&*same));
    assert_eq!(src.schema().unwrap(), frame.schema());
    frame
}

fn refused(src: &BucketSource) -> String {
    let err = src.load(table()).map(drop).unwrap_err();
    assert_eq!(src.load(arrow()).map(drop).unwrap_err(), err);
    assert!(!err.is_retryable(), "{err:?}");
    err.to_string()
}

fn schema(of: &[(&str, ColumnType)]) -> Vec<(String, ColumnType)> {
    of.iter().map(|(n, t)| (n.to_string(), *t)).collect()
}

/// Every row, its values between bars.
fn rows(frame: &Arc<dyn Frame>) -> Vec<String> {
    let cell = |value: Value| match value {
        Value::Null => "-".to_string(),
        Value::Int { v } => v.to_string(),
        Value::Float { v } => v.to_string(),
        Value::Bool { v } => v.to_string(),
        Value::Text { v } => v,
        other => format!("{other:?}"),
    };
    (0..frame.rows())
        .map(|r| {
            let row = frame.row(r).into_iter().map(cell);
            row.collect::<Vec<_>>().join("|")
        })
        .collect()
}

#[test]
fn a_named_directory_is_a_column_after_the_objects_own() {
    let s3 = FakeS3::start();
    s3.put("o/dt=2026-12-20/region=eu/p-0.csv", "id\n1\n2\n");
    s3.put("o/dt=2026-12-20/region=us/p-0.csv", "id\n");
    s3.put(
        "o/dt=2026-12-21/region=__HIVE_DEFAULT_PARTITION__/p-0.csv",
        "id,note\n3,late\n",
    );
    s3.put("o/dt=2026-12-21/region=a%2Fb c/p-0.csv", "id\n4\n");
    // In the order they are named, which need not be the path's, nor all of it.
    let f = read(&source(&s3, "o/", Select::All, &["region", "dt"]));
    assert_eq!(
        f.schema(),
        schema(&[("id", Int), ("note", Text), ("region", Text), ("dt", Text)])
    );
    assert_eq!(
        rows(&f),
        [
            "1|-|eu|2026-12-20",
            "2|-|eu|2026-12-20",
            "3|late|-|2026-12-21",
            "4|-|a/b c|2026-12-21"
        ]
    );
    // None named, and nothing is guessed.
    let f = read(&source(&s3, "o/", Select::All, &[]));
    assert_eq!(f.schema(), schema(&[("id", Int), ("note", Text)]));

    s3.put("j/n=1/p-0.json", r#"[{"id":1,"at":{"h":3}}]"#);
    s3.put("j/n=2/p-0.ndjson", "{\"id\":2}\n{\"id\":3}\n");
    s3.put("j/n=3/p-0.json", "[]");
    let f = read(&source(&s3, "j/", Select::All, &["n"]));
    assert_eq!(
        f.schema(),
        schema(&[("id", Int), ("at.h", Int), ("n", Int)])
    );
    assert_eq!(rows(&f), ["1|3|1", "2|-|2", "3|-|2"]);
}

/// The type is decided over every object selected, those with no rows among them, as if the
/// values were a CSV column — but `01` is not 1.
#[test]
fn a_partitions_type_is_a_csv_columns_unless_a_value_would_change_by_it() {
    let s3 = FakeS3::start();
    s3.put("m/y=2025/m=09/v=1/live=true/p.csv", "id\n1\n");
    s3.put("m/y=2026/m=10/v=2.5/live=false/p.csv", "id\n2\n");
    let src = source(&s3, "m/", Select::All, &["y", "m", "v", "live"]);
    let f = read(&src);
    let of = |m| {
        schema(&[
            ("id", Int),
            ("y", Int),
            ("m", m),
            ("v", Float),
            ("live", Bool),
        ])
    };
    assert_eq!(f.schema(), of(Text));
    assert_eq!(rows(&f), ["1|2025|09|1|true", "2|2026|10|2.5|false"]);

    // Declared, it is what it is declared; and a feed's or a CSV's `text` is as written.
    let declared = |m| vec![("m".to_string(), m)];
    let f = read(&src.clone().with_declared_columns(declared(Int)));
    assert_eq!(f.schema(), of(Int));
    assert_eq!(f.value_at(0, 2).as_int(), Some(9));
    let f = read(&src.clone().with_text_columns(names(&["y"])));
    assert_eq!(f.value_at(0, 1).as_text(), Some("2025"));

    // An object with no rows still has a value, and one no value fits.
    s3.put("m/y=n.d./m=11/v=3/live=true/p.csv", "id\n");
    assert_eq!(read(&src).schema()[1], ("y".to_string(), Text));
}

/// `newest` and `last` choose objects, as they do over any prefix, and an object brings the
/// partitions it is in.
#[test]
fn every_selection_reads_the_partitions_of_the_objects_it_selects() {
    let s3 = FakeS3::start();
    for (at, dt) in [(10, "2026-12-19"), (30, "2026-12-20"), (20, "2026-12-21")] {
        let key = format!("o/dt={dt}/p.csv");
        s3.put_at(&key, format!("id\n{at}\n"), at);
    }
    // The one written last, though a later day's was written before it.
    let newest = source(&s3, "o/", Select::Newest, &["dt"]);
    assert_eq!(rows(&read(&newest)), ["30|2026-12-20"]);
    let last = source(&s3, "o/", Select::All, &["dt"])
        .with_last(2)
        .unwrap();
    assert_eq!(rows(&read(&last)), ["30|2026-12-20", "20|2026-12-21"]);
    let before = newest.version().unwrap();
    s3.put_at("o/dt=2026-12-22/p.csv", "id\n40\n", 40);
    assert_ne!(newest.version().unwrap(), before);
    assert_eq!(rows(&read(&newest)), ["40|2026-12-22"]);

    // One partition, or one object, of an outer key.
    let one = source(&s3, "o/dt=2026-12-19/", Select::Newest, &["dt"]);
    assert_eq!(rows(&read(&one)), ["10|2026-12-19"]);
    let key = source(&s3, "o/dt=2026-12-19/p.csv", Select::Key, &["dt"]);
    assert_eq!(rows(&read(&key)), ["10|2026-12-19"]);

    // What is not selected is not asked for its partitions.
    s3.put_at("o/before-there-were-any.csv", "id\n1\n", 5);
    assert_eq!(rows(&read(&newest)), ["40|2026-12-22"]);
    let all = source(&s3, "o/", Select::All, &["dt"]);
    assert!(refused(&all).contains("`o/before-there-were-any.csv` is under no `dt=`"));
}

/// The hours of a day are `00` to `23`, and a window over them must not find a number in the ones
/// that happen to have two digits: the next refresh would be refused for a column's type.
#[test]
fn a_partitions_type_is_that_of_every_object_there_is_not_of_the_ones_read() {
    let s3 = FakeS3::start();
    for hour in 8..12 {
        s3.put_at(&format!("o/hour={hour:02}/p.csv"), "id\n1\n", hour);
    }
    for src in [
        source(&s3, "o/", Select::Newest, &["hour"]),
        source(&s3, "o/", Select::All, &["hour"])
            .with_last(1)
            .unwrap(),
    ] {
        assert_eq!(rows(&read(&src)), ["1|11"]);
        assert_eq!(read(&src).schema()[1], ("hour".to_string(), Text));
        assert_eq!(src.schema().unwrap()[1], ("hour".to_string(), Text));
        // Declared, only what is read has to fit.
        let declared = src.with_declared_columns(vec![("hour".to_string(), Int)]);
        s3.put_at("o/hour=unknown/p.csv", "id\n1\n", 1);
        assert_eq!(read(&declared).schema()[1], ("hour".to_string(), Int));
        s3.delete("o/hour=unknown/p.csv");
    }
}

/// The key is part of the version, so rows that only moved between partitions are a change — and
/// the bytes kept of an object are not taken for those of the one now in its place.
#[test]
fn two_objects_that_swap_partitions_are_a_change() {
    let s3 = FakeS3::start();
    s3.put_at("o/dt=1/p.csv", "id\n7\n", 10);
    s3.put_at("o/dt=2/p.csv", "id\n8\n", 10);
    let src = source(&s3, "o/", Select::All, &["dt"]);
    let before = src.version().unwrap();
    assert_eq!(rows(&read(&src)), ["7|1", "8|2"]);
    s3.put_at("o/dt=1/p.csv", "id\n8\n", 10);
    s3.put_at("o/dt=2/p.csv", "id\n7\n", 10);
    let after = src.version().unwrap();
    assert_ne!(after, before);
    assert_eq!(rows(&read(&src)), ["8|1", "7|2"]);
    // One moved whole to another partition, too.
    s3.delete("o/dt=2/p.csv");
    s3.put_at("o/dt=3/p.csv", "id\n7\n", 10);
    assert_ne!(src.version().unwrap(), after);
    assert_eq!(rows(&read(&src)), ["8|1", "7|3"]);
}

/// What Spark leaves beside its output: the files of tasks that have not been committed, and a
/// streaming sink's log of the ones that have.
#[test]
fn objects_under_a_writers_own_directories_are_not_read() {
    let s3 = FakeS3::start();
    s3.put_at("o/dt=1/p.csv", "id\n1\n", 10);
    s3.put_at("o/_day=2/dt=2/p.csv", "id\n2\n", 11);
    for (at, key) in [
        "o/_temporary/0/_temporary/attempt_20261222_0001_m_000000_0/dt=3/part-0.csv",
        "o/_temporary/0/task_20261222_0001_m_000001/dt=3/part-0.csv",
        "o/dt=1/.spark-staging-5f/dt=1/part-0.csv",
        "o/_spark_metadata/0",
        "o/.hive-staging_hive_2026-12-22/-ext-10000/000000_0",
        "o/_SUCCESS",
    ]
    .into_iter()
    .enumerate()
    {
        s3.put_at(key, "v1\n", 20 + at as u64);
    }
    let src = source(&s3, "o/", Select::All, &["dt"]);
    // `_day=2/` is a partition whose column begins with an underscore, as Spark has it.
    assert_eq!(rows(&read(&src)), ["2|2", "1|1"]);
    let newest = source(&s3, "o/", Select::Newest, &["dt"]);
    let version = newest.version().unwrap();
    assert_eq!(rows(&read(&newest)), ["2|2"]);
    // A write under way moves nothing.
    s3.put_at("o/_temporary/1/dt=4/part-0.csv", "id\n9\n", 40);
    assert_eq!(newest.version().unwrap(), version);

    // Nor does a pattern reach into one: an unfinished write's files are named like any other's.
    let matched = src.clone().with_match("*.csv");
    assert_eq!(rows(&read(&matched)), ["2|2", "1|1"]);
    let uncommitted = src.with_match("part-*.csv").version().unwrap_err();
    assert!(
        uncommitted
            .to_string()
            .contains("no object under the prefix matches"),
        "{uncommitted}"
    );
    // A prefix that names such a directory, or begins to, asked for it.
    for uri in ["o/_temporary/1/", "o/_temporary/1", "o/_temp"] {
        let inside = source(&s3, uri, Select::Newest, &["dt"]);
        assert_eq!(rows(&read(&inside)), ["9|4"], "{uri}");
    }
    // Nor is `orders_v2/` hidden for what is left of its name after `orders`.
    s3.put("orders_v2/dt=5/p.csv", "id\n6\n");
    let begun = source(&s3, "orders", Select::All, &["dt"]);
    assert_eq!(rows(&read(&begun)), ["6|5"]);
}

#[test]
fn what_a_key_does_not_say_or_a_file_says_too_is_refused_by_name() {
    let s3 = FakeS3::start();
    s3.put("o/dt=1/region=eu/p-0.csv", "id\n1\n");
    s3.put("o/dt=1/p-1.csv", "id\n2\n");
    let src = source(&s3, "o/", Select::All, &["dt", "region"]);
    let why = refused(&src);
    assert!(
        why.contains("`partitions` names `region`, and `o/dt=1/p-1.csv` is under no `region=`")
            && why.contains("it is under `dt=`"),
        "{why}"
    );
    assert_eq!(src.schema().unwrap_err().to_string(), why);
    assert_eq!(s3.sent(), 0, "told from the keys, before a GET");

    // In any one of the objects.
    s3.put("own/dt=1/p.csv", "id\n1\n");
    s3.put("own/dt=2/p.csv", "id,dt\n1,2\n");
    let src = source(&s3, "own/", Select::All, &["dt"]);
    let why = refused(&src);
    assert!(
        why.contains("have a column `dt` of their own") && why.contains("out of `partitions`"),
        "{why}"
    );
    assert_eq!(src.schema().unwrap_err().to_string(), why);
    // Even when no row says so.
    s3.put("own/dt=2/p.csv", "id,dt\n");
    assert_eq!(refused(&src), why);
}

/// JSON objects with no rows have the declared columns, of which a partition is not one: it is
/// had already.
#[test]
fn an_empty_partition_has_the_declared_columns_once() {
    let s3 = FakeS3::start();
    s3.put("o/dt=1/p.json", "[]");
    let src = source(&s3, "o/", Select::Newest, &["dt"])
        .with_declared_columns(schema(&[("dt", Text), ("id", Int)]))
        .with_text_columns(names(&["dt"]));
    let f = read(&src);
    assert_eq!(f.rows(), 0);
    assert_eq!(f.schema(), schema(&[("id", Int), ("dt", Text)]));
}

/// A value stands for every row of its object. Where the backend has dictionaries it is held
/// once, however long it is; where a string is held a row, the source's limit is on all of them.
#[test]
fn a_partition_costs_a_key_a_row_and_is_held_to_the_limit() {
    let s3 = FakeS3::start();
    let (long, each) = ("x".repeat(500), 100_000);
    for part in 0..3 {
        let key = format!("o/day={part}/tag={part}{long}/p.csv");
        s3.put(&key, "id\n".to_string() + &"1\n".repeat(each));
    }
    let of = |partitions| source(&s3, "o/", Select::All, partitions).with_max_bytes(16 << 20);
    let bare = of(&[]).load(arrow()).unwrap().memory_size();
    let day = of(&["day"]).load(arrow()).unwrap().memory_size();
    let tag = of(&["tag"]).load(arrow()).unwrap().memory_size();
    let rows = 3 * each;
    // Eight bytes a row for a number, four for a key into three strings, and what is little.
    assert!(
        (rows * 8..rows * 9).contains(&(day - bare)),
        "{}",
        day - bare
    );
    assert!(
        (rows * 4..rows * 5).contains(&(tag - bare)),
        "{}",
        tag - bare
    );

    let why = of(&["tag"]).load(table()).map(drop).unwrap_err();
    assert!(matches!(why, SourceError::Unreadable { .. }), "{why:?}");
    let why = why.to_string();
    assert!(
        why.contains("`partitions` would hold") && why.contains("limit of 16777216 bytes"),
        "{why}"
    );
    // Within it alone, and over it beside the objects' own.
    let tight = source(&s3, "o/", Select::All, &["day"]).with_max_bytes(rows as u64 * 12);
    let why = tight.load(arrow()).map(drop).unwrap_err().to_string();
    assert!(why.contains("and their `partitions` hold"), "{why}");
}

#[cfg(feature = "parquet")]
mod parquet_objects {
    use super::*;
    use arrow_array::{ArrayRef, BinaryArray, Int64Array, RecordBatch, StringArray};
    use parquet::arrow::ArrowWriter;

    fn parquet(columns: Vec<(&str, ArrayRef)>) -> Vec<u8> {
        let batch = RecordBatch::try_from_iter(columns).unwrap();
        let mut out = Vec::new();
        let mut w = ArrowWriter::try_new(&mut out, batch.schema(), None).unwrap();
        w.write(&batch).unwrap();
        w.close().unwrap();
        out
    }

    /// `ids`, and a column of notes far larger than they are.
    fn orders(ids: std::ops::Range<i64>) -> Vec<(&'static str, ArrayRef)> {
        let notes = ids.clone().map(|i| format!("{i:02000}"));
        let notes = Arc::new(StringArray::from(notes.collect::<Vec<_>>())) as ArrayRef;
        let ids = Arc::new(Int64Array::from(ids.collect::<Vec<_>>())) as ArrayRef;
        vec![("id", ids), ("notes", notes)]
    }

    #[test]
    fn a_partition_is_not_asked_of_a_parquet_object() {
        let s3 = FakeS3::start();
        s3.page(100);
        s3.put("o/dt=2026-12-20/p.parquet", parquet(orders(0..500)));
        s3.put("o/dt=2026-12-21/p.parquet", parquet(orders(500..502)));
        let both = schema(&[("id", Int), ("notes", Text), ("dt", Text)]);
        let all = source(&s3, "o/", Select::All, &["dt"]);
        let f = read(&all);
        assert_eq!(f.schema(), both);
        assert_eq!(f.value_at(499, 2).as_text(), Some("2026-12-20"));
        assert_eq!(f.value_at(501, 2).as_text(), Some("2026-12-21"));

        // Named in `columns` or not, declared or not, it is there, and only `id` is fetched.
        for src in [
            all.clone().with_columns(names(&["dt", "id"])),
            all.clone().with_columns(names(&["id"])),
            all.clone().with_parquet_columns(names(&["dt", "id"])),
            // `columns` wins, and what is declared beside it has nothing to choose.
            all.clone()
                .with_columns(names(&["id"]))
                .with_parquet_columns(names(&["dt"])),
            source(&s3, "o/", Select::Newest, &["dt"]).with_columns(names(&["id"])),
            source(&s3, "o/dt=2026-12-20/p.parquet", Select::Key, &["dt"])
                .with_columns(names(&["id"])),
        ] {
            assert_eq!(read(&src).schema(), schema(&[("id", Int), ("dt", Text)]));
        }
        let newest =
            source(&s3, "o/dt=2026-12-20/", Select::Newest, &["dt"]).with_columns(names(&["id"]));
        s3.clear_requests();
        let sent = s3.sent();
        assert_eq!(newest.load(arrow()).unwrap().rows(), 500);
        assert!(s3.sent() - sent < 100_000, "{} bytes", s3.sent() - sent);
        assert_eq!(
            s3.lists_and_gets(),
            (1, 2),
            "the footer and `id`, once each"
        );

        // `columns` promises to read what it names, and there would be no row to read.
        let why = refused(&all.with_columns(names(&["dt"])));
        assert!(why.contains("`columns` names only partitions"), "{why}");
    }

    /// Declared columns that are all partitions leave no column to ask a file for: it is as many
    /// rows of them as its footer says, and whatever else is in it is neither fetched nor refused.
    #[test]
    fn a_read_of_nothing_but_partitions_takes_the_rows_from_the_footers() {
        let s3 = FakeS3::start();
        s3.page(100);
        s3.put("o/dt=2026-12-20/p.parquet", parquet(orders(0..500)));
        s3.put("o/dt=2026-12-21/none.parquet", parquet(orders(0..0)));
        s3.put("o/dt=2026-12-22/p.parquet", parquet(orders(0..2)));
        // Two columns, and a type that no column of a frame has.
        let days = Arc::new(BinaryArray::from(vec![&b"\xFF"[..]; 3])) as ArrayRef;
        s3.put_untagged("o/dt=2026-12-23/p.parquet", parquet(vec![("raw", days)]));
        let only = |select| {
            source(&s3, "o/", select, &["dt"])
                .with_text_columns(names(&["dt"]))
                .with_declared_columns(schema(&[("dt", Text)]))
                .with_parquet_columns(names(&["dt"]))
        };
        let all = only(Select::All);
        let f = read(&all);
        assert_eq!((f.rows(), f.schema()), (505, schema(&[("dt", Text)])));
        let day = |row| f.value_at(row, 0).as_text().unwrap().to_string();
        assert_eq!(
            [day(0), day(499), day(500), day(501), day(502), day(504)],
            [
                "2026-12-20",
                "2026-12-20",
                "2026-12-22",
                "2026-12-22",
                "2026-12-23",
                "2026-12-23"
            ]
        );
        assert_eq!(read(&only(Select::Newest)).rows(), 3);

        // The end of each object, once, and not a megabyte of notes; nothing at all the next time
        // but for the one whose bytes have no tag to be known by.
        let fresh = only(Select::All);
        s3.clear_requests();
        let sent = s3.sent();
        assert_eq!(fresh.load(arrow()).unwrap().rows(), 505);
        assert_eq!(s3.lists_and_gets(), (1, 4));
        assert!(s3.sent() - sent < 300_000, "{} bytes", s3.sent() - sent);
        s3.clear_requests();
        assert_eq!(fresh.load(arrow()).unwrap().rows(), 505);
        assert_eq!(s3.lists_and_gets(), (1, 1));

        let why = refused(&all.clone().with_max_rows(504));
        assert!(why.contains("limit of 504 rows"), "{why}");
        assert_eq!(read(&all.with_max_rows(505)).rows(), 505);
    }

    /// A file that has the column too is refused by the object's name, by the read that would
    /// not have come across it as well: which of the two is meant is not for a reader to guess.
    #[test]
    fn a_parquet_object_with_the_column_is_refused_though_the_read_leaves_it_out() {
        let s3 = FakeS3::start();
        s3.put("o/dt=1/p.parquet", parquet(orders(0..2)));
        let mut columns = orders(2..4);
        let days = StringArray::from(vec!["1", "2"]);
        columns.push(("dt", Arc::new(days) as ArrayRef));
        for tagged in [true, false] {
            match tagged {
                true => s3.put("o/dt=2/p.parquet", parquet(columns.clone())),
                false => s3.put_untagged("o/dt=2/p.parquet", parquet(columns.clone())),
            }
            let all = source(&s3, "o/", Select::All, &["dt"]);
            let newest = source(&s3, "o/", Select::Newest, &["dt"]);
            for src in [
                all.clone(),
                newest.clone(),
                all.clone().with_parquet_columns(names(&["id"])),
                newest.clone().with_parquet_columns(names(&["id"])),
                all.with_parquet_columns(names(&["dt"])),
                newest.with_parquet_columns(names(&["dt"])),
            ] {
                let why = refused(&src);
                assert!(
                    why.contains("`o/dt=2/p.parquet`: it has a column `dt` of its own"),
                    "{why}"
                );
                assert_eq!(src.schema().unwrap_err().to_string(), why);
            }
        }
    }
}

/// The same of a store that lists keys its own way. The bucket is `dagpane-test`, as in
/// `bucket_client.rs`, and **`DAGPANE_REQUIRE_S3=1` turns the skip into a failure**.
#[test]
fn a_real_stores_keys_are_read_as_partitions() {
    use dagpane_connect::bucket::client::{BucketClient, Expect};
    let Some(url) = std::env::var("DAGPANE_TEST_S3_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
    else {
        assert!(
            std::env::var("DAGPANE_REQUIRE_S3").is_err(),
            "DAGPANE_REQUIRE_S3 is set but DAGPANE_TEST_S3_URL is not: this environment \
             promised a store and there is none"
        );
        eprintln!("SKIPPED: set DAGPANE_TEST_S3_URL to run against a real store");
        return;
    };
    const URI: &str = "s3://dagpane-test/partitions/";
    let store = BucketClient::new(URI)
        .unwrap()
        .with_endpoint(url.clone())
        .unwrap();
    let src = BucketSource::new(URI).unwrap().with_endpoint(url).unwrap();
    let signed = std::env::var("AWS_ACCESS_KEY_ID").is_ok();
    let (store, src) = match signed {
        true => (
            store.with_ambient_credentials().unwrap(),
            src.with_ambient_credentials().unwrap(),
        ),
        false => (store, src),
    };
    let objects = [
        ("at=10%3A05/region=é+ü/p.csv", "id\n1\n"),
        (
            "at=10%3A06/region=__HIVE_DEFAULT_PARTITION__/p.csv",
            "id\n2\n",
        ),
        ("_temporary/0/at=10%3A07/region=x/p.csv", "id\n3\n"),
    ];
    let key = |rest: &str| format!("partitions/{rest}");
    for (rest, body) in objects {
        let body = body.as_bytes();
        store
            .put(&key(rest), body, "text/csv", Expect::Any)
            .unwrap();
    }
    let src = src
        .with_select(Select::All)
        .unwrap()
        .with_partitions(names(&["at", "region"]))
        .unwrap();
    let read = src.load(arrow());
    for (rest, _) in objects {
        store.delete(&key(rest)).unwrap();
    }
    assert_eq!(rows(&read.unwrap()), ["1|10:05|é+ü", "2|10:06|-"]);
}
