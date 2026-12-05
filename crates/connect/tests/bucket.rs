//! `BucketSource` (USER-JOURNEY B5) against a stand-in for S3 (`support/fake_s3.rs`), unsigned:
//! the credentials test changes the environment, so it is a binary of its own
//! (`bucket_credentials.rs`).
//!
//! The first five tests are B5's exit criteria, in its order.

#![cfg(feature = "bucket")]

#[path = "support/fake_s3.rs"]
mod fake_s3;

use std::sync::Arc;

use dagpane_connect::bucket::{BucketSource, Select};
use dagpane_connect::{Source, SourceError};
use dagpane_core::frame::{Frame, FrameBuilder, TableBuilder};
use dagpane_core::ColumnType;
use fake_s3::FakeS3;

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

fn source(s3: &FakeS3, prefix: &str) -> BucketSource {
    BucketSource::new(&format!("s3://lake/{prefix}"))
        .unwrap()
        .with_endpoint(s3.endpoint())
        .unwrap()
}

fn texts(frame: &Arc<dyn Frame>, col: usize) -> Vec<String> {
    (0..frame.rows())
        .map(|r| frame.value_at(r, col).as_text().unwrap_or("").to_string())
        .collect()
}

#[test]
fn a_prefix_whose_objects_do_not_move_reports_an_equal_version_and_reads_no_object_bytes() {
    let s3 = FakeS3::start();
    s3.put(
        "marts/orders/dt=2026-11-13/part-0.csv",
        "day,n\n2026-11-13,1\n",
    );
    s3.put(
        "marts/orders/dt=2026-11-14/part-0.csv",
        "day,n\n2026-11-14,2\n",
    );
    s3.put("marts/orders/_SUCCESS", "");
    let src = source(&s3, "marts/orders/").with_ready("_SUCCESS");

    let first = src.version().unwrap();
    assert_eq!(src.version().unwrap(), first);
    assert_eq!(s3.sent(), 0, "a version reads the listing, never an object");
    assert!(s3
        .requests()
        .iter()
        .all(|r| r.target.contains("list-type=2")));

    // `newest`: the newest object, and only it.
    let f = src.load(builder()).unwrap();
    assert_eq!(texts(&f, 0), ["2026-11-14"]);
    assert_eq!(s3.sent(), "day,n\n2026-11-14,2\n".len() as u64);
    assert_eq!(src.version().unwrap(), first);
}

#[test]
fn adding_an_object_moves_the_version() {
    let s3 = FakeS3::start();
    s3.put("m/dt=1/part-0.csv", "n\n1\n");
    let src = source(&s3, "m/");
    let before = src.version().unwrap();
    s3.put("m/dt=2/part-0.csv", "n\n2\n");
    let after = src.version().unwrap();
    assert_ne!(before, after);
    assert_eq!(
        src.load(builder()).unwrap().value_at(0, 0).as_int(),
        Some(2)
    );
    // Rewriting an object in place moves it too: its ETag and time move.
    s3.put("m/dt=2/part-0.csv", "n\n3\n");
    assert_ne!(src.version().unwrap(), after);
}

#[test]
fn a_ready_marker_older_than_the_newest_object_yields_no_version() {
    let s3 = FakeS3::start();
    s3.put_at("m/part-0.csv", "n\n1\n", 10);
    s3.put_at("m/_SUCCESS", "", 20);
    let src = source(&s3, "m/").with_ready("_SUCCESS");
    let published = src.version().unwrap();

    // A publish starts: a new object lands after the marker.
    s3.put_at("m/part-1.csv", "n\n2\n", 30);
    let err = src.version().unwrap_err();
    assert!(
        err.is_retryable(),
        "a refresh waits for the next poll: {err}"
    );
    assert!(
        err.to_string().contains("not ready") && err.to_string().contains("`m/part-1.csv`"),
        "{err}"
    );
    assert!(src.load(builder()).is_err());
    // The publish ends with the marker rewritten: a version, and a different one.
    s3.put_at("m/_SUCCESS", "", 40);
    let republished = src.version().unwrap();
    assert_ne!(republished, published);
    assert_eq!(
        src.load(builder()).unwrap().value_at(0, 0).as_int(),
        Some(2)
    );

    // No marker at all: never published.
    s3.delete("m/_SUCCESS");
    let err = src.version().unwrap_err();
    assert!(
        err.is_retryable() && err.to_string().contains("no `_SUCCESS`"),
        "{err}"
    );
}

#[test]
fn all_over_objects_of_different_shapes_is_refused_naming_the_object_and_the_column() {
    let s3 = FakeS3::start();
    s3.put("m/part-0.csv", "region,revenue\nnorth,10.5\n");
    s3.put("m/part-1.csv", "region,revenue\nsouth,12.0\n");
    s3.put("m/part-2.csv", "region,revenue\neast,n/a\n");
    let src = source(&s3, "m/").with_select(Select::All).unwrap();
    for err in [
        src.load(builder()).map(drop).unwrap_err(),
        src.schema().map(drop).unwrap_err(),
    ] {
        let why = err.to_string();
        assert!(!err.is_retryable(), "{why}");
        assert!(
            why.contains("`m/part-2.csv`") && why.contains("`revenue`"),
            "{why}"
        );
    }
    // A missing column, named.
    s3.put("m/part-2.csv", "region\neast\n");
    let why = src.load(builder()).map(drop).unwrap_err().to_string();
    assert!(
        why.contains("`m/part-2.csv`") && why.contains("no column `revenue`"),
        "{why}"
    );
}

#[test]
fn describe_names_the_bucket_and_prefix_and_nothing_else() {
    let s3 = FakeS3::start();
    let src = source(&s3, "marts/orders/");
    assert_eq!(
        src.describe(),
        format!("bucket s3://lake/marts/orders/ at {}", s3.endpoint())
    );
    let aws = BucketSource::new("s3://acme-lake/marts/orders/").unwrap();
    assert_eq!(aws.describe(), "bucket s3://acme-lake/marts/orders/");
}

// ---------------------------------------------------------------------------

#[test]
fn all_reads_every_matching_object_in_key_order_across_listing_pages() {
    let s3 = FakeS3::start();
    for (k, v) in [("c", 3), ("a", 1), ("b", 2), ("d", 4), ("e", 5)] {
        s3.put(&format!("m/part-{k}.csv"), format!("part,n\n{k},{v}\n"));
    }
    s3.put("m/notes.txt", "not data");
    s3.put("m/_SUCCESS", "");
    let src = source(&s3, "m/")
        .with_select(Select::All)
        .unwrap()
        .with_match("part-*.csv");
    let f = src.load(builder()).unwrap();
    assert_eq!(texts(&f, 0), ["a", "b", "c", "d", "e"]);
    assert_eq!(
        f.schema(),
        vec![
            ("part".to_string(), ColumnType::Text),
            ("n".to_string(), ColumnType::Int)
        ]
    );
    // Seven objects at two a page: four listing requests for one version.
    s3.clear_requests();
    src.version().unwrap();
    assert_eq!(s3.requests().len(), 4);
}

#[test]
fn key_reads_one_object_by_head_and_get() {
    let s3 = FakeS3::start();
    s3.put("exports/orders.csv", "n\n7\n");
    let src = source(&s3, "exports/orders.csv")
        .with_select(Select::Key)
        .unwrap();
    s3.clear_requests();
    let v = src.version().unwrap();
    let seen = s3.requests();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "HEAD");
    assert_eq!(
        src.load(builder()).unwrap().value_at(0, 0).as_int(),
        Some(7)
    );
    assert_eq!(src.version().unwrap(), v);
    s3.delete("exports/orders.csv");
    let err = src.version().unwrap_err();
    assert!(
        !err.is_retryable() && err.to_string().contains("HTTP 404"),
        "{err}"
    );
}

#[test]
fn an_object_replaced_while_it_is_read_is_refused_and_retried_not_misread() {
    let s3 = FakeS3::start();
    s3.put("m/part-0.csv", "n\n1\n");
    let src = source(&s3, "m/");
    s3.swap_on_next_get("m/part-0.csv", "n\n2\n");
    let err = src.load(builder()).map(drop).unwrap_err();
    assert!(err.is_retryable(), "{err}");
    assert!(
        err.to_string().contains("changed while it was read"),
        "{err}"
    );
    assert!(s3.requests().iter().any(|r| r.if_match.is_some()));
    // The next refresh reads the new one.
    assert_eq!(
        src.load(builder()).unwrap().value_at(0, 0).as_int(),
        Some(2)
    );
}

#[test]
fn an_empty_prefix_is_retryable_and_limits_are_kept() {
    let s3 = FakeS3::start();
    let src = source(&s3, "m/");
    assert!(src.version().unwrap_err().is_retryable());
    s3.put("m/part-0.csv", "n\n".to_string() + &"1\n".repeat(100));
    let small = source(&s3, "m/").with_limits(10, 16);
    let err = small.load(builder()).map(drop).unwrap_err();
    assert!(matches!(err, SourceError::Unreadable { .. }), "{err}");
    assert!(err.to_string().contains("over the 16 bytes"), "{err}");
    assert_eq!(s3.sent(), 0, "refused from the listing, before a GET");
    // `columns` on a CSV object would narrow nothing: refused, not ignored.
    let narrowed = source(&s3, "m/").with_columns(vec!["n".to_string()]);
    let err = narrowed.load(builder()).map(drop).unwrap_err();
    assert!(err.to_string().contains("parsed whole"), "{err}");
}

/// A prefix that ends part-way through a name — `m/part-` — puts its `ready` marker outside what
/// is listed: it is asked for by `HEAD`, and its HTTP date compares with the listing's times.
#[test]
fn a_marker_beside_a_partial_prefix_is_found() {
    let s3 = FakeS3::start();
    s3.put_at("m/part-0.csv", "n\n1\n", 10);
    s3.put_at("m/_SUCCESS", "", 20);
    let src = source(&s3, "m/part-").with_ready("_SUCCESS");
    let published = src.version().unwrap();
    assert!(s3
        .requests()
        .iter()
        .any(|r| r.method == "HEAD" && r.target.ends_with("/m/_SUCCESS")));
    assert_eq!(
        src.load(builder()).unwrap().value_at(0, 0).as_int(),
        Some(1)
    );
    s3.put_at("m/part-1.csv", "n\n2\n", 30);
    assert!(src.version().unwrap_err().to_string().contains("not ready"));
    s3.put_at("m/_SUCCESS", "", 40);
    assert_ne!(src.version().unwrap(), published);
    s3.delete("m/_SUCCESS");
    assert!(src
        .version()
        .unwrap_err()
        .to_string()
        .contains("no `_SUCCESS`"));
}

/// Within one second, a listing's milliseconds still order its objects and its marker: the
/// newer object of two in a second is the newest, and a listed marker written before it is not
/// ready. A marker found by `HEAD` has only its second, so inside that second it is taken as
/// no older — taken as older, it would be taken as older on every poll after.
#[test]
fn times_within_one_second_keep_their_order() {
    let s3 = FakeS3::start();
    s3.put_at_millis("m/a.csv", "n\n1\n", 10, 900);
    s3.put_at_millis("m/b.csv", "n\n2\n", 10, 100);
    let newest = source(&s3, "m/");
    assert_eq!(
        newest.load(builder()).unwrap().value_at(0, 0).as_int(),
        Some(1)
    );

    s3.put_at_millis("m/_SUCCESS", "", 10, 500);
    let listed = source(&s3, "m/").with_ready("_SUCCESS");
    assert!(listed
        .version()
        .unwrap_err()
        .to_string()
        .contains("not ready"));
    s3.put_at_millis("m/_SUCCESS", "", 10, 950);
    assert!(listed.version().is_ok());

    // By HEAD, the marker's second is all there is: the same second as the object is ready.
    s3.put_at_millis("m/part-0.csv", "n\n3\n", 20, 900);
    s3.put_at_millis("m/_SUCCESS", "", 20, 100);
    let headed = source(&s3, "m/part-").with_ready("_SUCCESS");
    assert!(headed.version().is_ok());
    s3.put_at_millis("m/part-0.csv", "n\n3\n", 21, 0);
    assert!(headed
        .version()
        .unwrap_err()
        .to_string()
        .contains("not ready"));
}

/// A `HEAD` with neither an ETag nor a time says nothing a same-length rewrite would move: the
/// version is one that never repeats, so every refresh reads the object.
#[test]
fn an_object_without_validators_has_no_version_to_repeat() {
    let s3 = FakeS3::start();
    s3.put("exports/orders.csv", "n\n7\n");
    s3.bare_heads();
    let src = source(&s3, "exports/orders.csv")
        .with_select(Select::Key)
        .unwrap();
    assert_ne!(src.version().unwrap(), src.version().unwrap());
}

/// A key and a store's error message are the store's own text: an error carries at most a
/// bounded amount of either, on one line.
#[test]
fn a_store_cannot_flood_or_split_an_error() {
    let s3 = FakeS3::start();
    s3.put("m/evil\nINFO forged log line", "n\n1\n");
    let src = source(&s3, "m/");
    let why = src.load(builder()).map(drop).unwrap_err().to_string();
    assert!(
        !why.contains('\n') && why.contains("forged log line"),
        "{why}"
    );

    s3.put("m/part-0.csv", "n\n1\n");
    s3.refuse(403, &format!("Access Denied\n{}", "x".repeat(3_000)));
    // A GET, whose error body carries the store's message (a HEAD's has none).
    let err = source(&s3, "m/").load(builder()).map(drop).unwrap_err();
    let why = err.to_string();
    assert!(!err.is_retryable() && why.contains("HTTP 403"), "{why}");
    assert!(
        why.contains("AccessDenied: Access Denied") && !why.contains('\n'),
        "{why}"
    );
    assert!(why.len() < 600, "{} bytes", why.len());
    // A body far past what is read still says what it is: its code comes first.
    s3.refuse(403, &"x".repeat(100_000));
    let why = source(&s3, "m/")
        .load(builder())
        .map(drop)
        .unwrap_err()
        .to_string();
    assert!(
        why.contains("HTTP 403, AccessDenied") && why.len() < 600,
        "{why}"
    );
}

/// A resolver the caller gives a bucket source decides where its requests go: one that refuses
/// the store's address refuses the read as misconfigured — not as an outage to retry — and no
/// request reaches the store; one that answers with it is used for every request.
#[test]
fn a_resolver_decides_where_a_bucket_source_connects() {
    #[derive(Debug)]
    struct Fixed(Option<std::net::SocketAddr>);
    impl dagpane_connect::Resolve for Fixed {
        fn resolve(
            &self,
            host: &str,
            _port: u16,
        ) -> Result<Vec<std::net::SocketAddr>, dagpane_connect::ResolveError> {
            self.0.map(|a| vec![a]).ok_or_else(|| {
                dagpane_connect::ResolveError::Refused(format!("`{host}` is not for this test"))
            })
        }
    }
    let s3 = FakeS3::start();
    s3.put("m/part-0.csv", b"n\n1\n".to_vec());
    let address: std::net::SocketAddr =
        s3.endpoint().trim_start_matches("http://").parse().unwrap();

    let refused = source(&s3, "m/").with_resolver(Arc::new(Fixed(None)));
    let error = refused.version().unwrap_err();
    assert!(
        matches!(error, SourceError::Misconfigured { .. }),
        "{error:?}"
    );
    assert!(
        error.to_string().contains("is not for this test"),
        "{error}"
    );
    assert!(s3.requests().is_empty());

    let allowed = source(&s3, "m/").with_resolver(Arc::new(Fixed(Some(address))));
    assert_eq!(allowed.load(builder()).unwrap().rows(), 1);
}

#[cfg(feature = "parquet")]
mod parquet_objects {
    use super::*;
    use arrow_array::{ArrayRef, Int64Array, RecordBatch, StringArray};
    use parquet::arrow::ArrowWriter;
    use parquet::file::metadata::KeyValue;
    use parquet::file::properties::WriterProperties;

    fn parquet(rows: std::ops::Range<i64>, wide: usize) -> Vec<u8> {
        let n = (rows.end - rows.start) as usize;
        let batch = RecordBatch::try_from_iter(vec![
            (
                "n",
                Arc::new(Int64Array::from(rows.collect::<Vec<_>>())) as ArrayRef,
            ),
            (
                "notes",
                Arc::new(StringArray::from(
                    (0..n)
                        .map(|i| format!("{i}{}", "x".repeat(wide)))
                        .collect::<Vec<_>>(),
                )),
            ),
        ])
        .unwrap();
        let mut out = Vec::new();
        let mut w = ArrowWriter::try_new(&mut out, batch.schema(), None).unwrap();
        w.write(&batch).unwrap();
        w.close().unwrap();
        out
    }

    #[test]
    fn a_parquet_object_naming_columns_reads_its_footer_and_their_chunks() {
        let s3 = FakeS3::start();
        let body = parquet(0..2_000, 2_000);
        let size = body.len() as u64;
        s3.put("m/part-0.parquet", body);
        let src = source(&s3, "m/").with_columns(vec!["n".to_string()]);
        let f = src.load(builder()).unwrap();
        assert_eq!(f.schema(), vec![("n".to_string(), ColumnType::Int)]);
        assert_eq!(f.value_at(1_999, 0).as_int(), Some(1_999));
        assert!(
            s3.sent() * 20 < size,
            "{} of {size} bytes read for one small column",
            s3.sent()
        );
        let gets: Vec<_> = s3
            .requests()
            .into_iter()
            .filter(|r| r.method == "GET" && !r.target.contains("list-type"))
            .collect();
        assert!(
            gets.iter()
                .all(|r| r.range.is_some() && r.if_match.is_some()),
            "{gets:?}"
        );
        // The same object whole is over a limit its one column is well within.
        let whole = source(&s3, "m/").with_limits(1_000_000, 256 * 1024);
        assert!(whole.load(builder()).is_err());
        let narrow = whole.with_columns(vec!["n".to_string()]);
        assert_eq!(narrow.load(builder()).unwrap().rows(), 2_000);
    }

    /// Under `all`, the byte limit is a running budget over what is read and held — so a small
    /// object beside a large one is read, and an object a store gives no ETag is never read
    /// by ranges it could not pin to one version.
    #[test]
    fn all_with_columns_reads_a_small_object_beside_a_large_one() {
        let s3 = FakeS3::start();
        s3.put("m/part-0.parquet", parquet(0..2_000, 2_000));
        s3.put("m/part-1.parquet", parquet(2_000..2_010, 1));
        let src = source(&s3, "m/")
            .with_select(Select::All)
            .unwrap()
            .with_columns(vec!["n".to_string()])
            .with_limits(1_000_000, 512 * 1024);
        let f = src.load(builder()).unwrap();
        assert_eq!(f.rows(), 2_010);
        assert_eq!(f.value_at(2_009, 0).as_int(), Some(2_009));

        s3.put_untagged("m/part-1.parquet", parquet(2_000..2_010, 1));
        let why = src.load(builder()).map(drop).unwrap_err().to_string();
        assert!(
            why.contains("no ETag") && why.contains("`m/part-1.parquet`"),
            "{why}"
        );
        // Read whole, in one response, it needs none.
        let whole = source(&s3, "m/part-1.parquet")
            .with_select(Select::Key)
            .unwrap();
        assert_eq!(whole.load(builder()).unwrap().rows(), 10);
    }

    fn row_groups(columns: Vec<(&str, ArrayRef)>, per_group: usize) -> Vec<u8> {
        let batch = RecordBatch::try_from_iter(columns).unwrap();
        let props = parquet::file::properties::WriterProperties::builder()
            .set_max_row_group_row_count(Some(per_group))
            .build();
        let mut out = Vec::new();
        let mut w = ArrowWriter::try_new(&mut out, batch.schema(), Some(props)).unwrap();
        w.write(&batch).unwrap();
        w.close().unwrap();
        out
    }

    /// The GETs of objects, not listings.
    fn object_gets(s3: &FakeS3) -> Vec<fake_s3::Seen> {
        s3.requests()
            .into_iter()
            .filter(|r| r.method == "GET" && !r.target.contains("list-type"))
            .collect()
    }

    /// Two columns named apart, over ten row groups, with a small column between: twenty
    /// chunks, read with one request for the footer and one for the rest, the small gaps
    /// between them read through.
    #[test]
    fn ranges_a_small_gap_apart_are_read_in_one_request() {
        let s3 = FakeS3::start();
        let rows = 10_000i64;
        let ints = |k: i64| {
            Arc::new(Int64Array::from(
                (0..rows).map(|i| i * k).collect::<Vec<_>>(),
            )) as ArrayRef
        };
        s3.put(
            "m/part-0.parquet",
            row_groups(
                vec![("a", ints(1)), ("between", ints(3)), ("b", ints(2))],
                1_000,
            ),
        );
        let src = source(&s3, "m/").with_columns(vec!["b".to_string(), "a".to_string()]);
        s3.clear_requests();
        let f = src.load(builder()).unwrap();
        assert_eq!(f.rows(), rows as usize);
        assert_eq!(f.value_at(9_999, 0).as_int(), Some(19_998));
        assert_eq!(f.value_at(9_999, 1).as_int(), Some(9_999));
        let gets = object_gets(&s3);
        assert_eq!(gets.len(), 2, "{gets:?}");
        assert!(gets
            .iter()
            .all(|r| r.range.is_some() && r.if_match.is_some()));
    }

    /// A column worth more than the gap a request reads through, between the two named, is
    /// still never read: the ranges either side of it are asked for apart.
    #[test]
    fn a_large_column_between_is_not_read_through() {
        let s3 = FakeS3::start();
        let rows = 3_000usize;
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let notes: Vec<String> = (0..rows)
            .map(|_| {
                (0..600)
                    .map(|_| {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        format!("{:02x}", x as u8)
                    })
                    .collect()
            })
            .collect();
        let ints = Arc::new(Int64Array::from((0..rows as i64).collect::<Vec<_>>())) as ArrayRef;
        let body = row_groups(
            vec![
                ("a", Arc::clone(&ints)),
                ("notes", Arc::new(StringArray::from(notes)) as ArrayRef),
                ("b", ints),
            ],
            1_000,
        );
        let size = body.len() as u64;
        s3.put("m/part-0.parquet", body);
        let src = source(&s3, "m/").with_columns(vec!["a".to_string(), "b".to_string()]);
        let f = src.load(builder()).unwrap();
        assert_eq!(f.rows(), rows);
        assert!(s3.sent() * 20 < size, "{} of {size} bytes read", s3.sent());
        assert!(object_gets(&s3).len() > 2);
    }

    /// `n` values no encoding shrinks, from `seed`.
    fn noise(mut x: u64, n: usize) -> Vec<i64> {
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                x as i64
            })
            .collect()
    }

    /// Plain pages of a few KiB: what decoding holds at once stays well inside a small limit.
    fn small_pages() -> parquet::file::properties::WriterPropertiesBuilder {
        WriterProperties::builder()
            .set_dictionary_enabled(false)
            .set_data_page_size_limit(4 * 1024)
            .set_write_batch_size(256)
    }

    /// A file of one row group, and each of its column chunks' `(start, len)`.
    fn written(
        columns: Vec<(&str, ArrayRef)>,
        props: WriterProperties,
    ) -> (Vec<u8>, Vec<(u64, u64)>) {
        let batch = RecordBatch::try_from_iter(columns).unwrap();
        let mut out = Vec::new();
        let mut w = ArrowWriter::try_new(&mut out, batch.schema(), Some(props)).unwrap();
        w.write(&batch).unwrap();
        let meta = w.close().unwrap();
        assert_eq!(meta.num_row_groups(), 1);
        let chunks = meta
            .row_group(0)
            .columns()
            .iter()
            .map(|c| c.byte_range())
            .collect();
        (out, chunks)
    }

    /// How many bytes each object `GET` asked for, in order.
    fn asked(s3: &FakeS3) -> Vec<u64> {
        object_gets(s3)
            .iter()
            .map(|r| {
                let (a, b) = r
                    .range
                    .as_deref()
                    .and_then(|r| r.strip_prefix("bytes="))
                    .and_then(|r| r.split_once('-'))
                    .unwrap();
                b.parse::<u64>().unwrap() - a.parse::<u64>().unwrap() + 1
            })
            .collect()
    }

    /// The end of an object read with its footer takes no more than the footer's share of the
    /// limit, and counts against the limit while the chunks are read: here, so that the gap
    /// between the two columns named is not read through, which would take the bytes read
    /// past the limit.
    #[test]
    fn the_end_read_with_the_footer_is_held_to_the_limit() {
        let s3 = FakeS3::start();
        let rows = 3_000;
        let ints = |seed| Arc::new(Int64Array::from(noise(seed, rows))) as ArrayRef;
        let wide: Vec<String> = noise(0x2545_F491_4F6C_DD1D, rows)
            .iter()
            .map(|v| format!("{v:032x}"))
            .collect();
        let (body, chunks) = written(
            vec![
                ("a", ints(0xA076_1D64_78BD_642F)),
                ("between", Arc::new(StringArray::from(wide)) as ArrayRef),
                ("b", ints(0xE703_7ED1_A0B4_28DB)),
            ],
            small_pages().build(),
        );
        let footer = u64::from(u32::from_le_bytes(
            body[body.len() - 8..body.len() - 4].try_into().unwrap(),
        )) + 8;
        let named = chunks[0].1 + chunks[2].1;
        let gap = chunks[1].1;
        // Enough for the columns, the footer and the gap — so the gap is read through if the
        // end read with the footer is not counted, and that end, a quarter of the limit, then
        // takes the bytes read past it.
        let limit = named + footer + gap + 4 * 1024;
        assert!(4 * (named + gap) > 3 * limit && limit / 4 < 64 * 1024 && limit / 4 >= footer);
        s3.put("m/part-0.parquet", body);
        let src = source(&s3, "m/")
            .with_columns(vec!["a".to_string(), "b".to_string()])
            .with_limits(1_000_000, limit);
        s3.clear_requests();
        let f = src.load(builder()).unwrap();
        assert_eq!(f.rows(), rows);
        assert_eq!(
            f.value_at(rows - 1, 1).as_int(),
            noise(0xE703_7ED1_A0B4_28DB, rows).last().copied()
        );
        let asked = asked(&s3);
        assert!(asked[0] <= limit / 4, "{asked:?} under a limit of {limit}");
        assert!(
            asked.iter().sum::<u64>() <= limit,
            "{asked:?} under a limit of {limit}"
        );
    }

    /// A footer longer than the end read with its length is read apart and held beside that
    /// end: both count, so a limit one byte short of the footer, the end and the chunk is
    /// refused before the chunk is read. (Long text, which decodes to about what it stores: a
    /// limit the footer is within a quarter of then also holds the column decoded.)
    #[test]
    fn a_footer_longer_than_the_end_read_with_it_counts_beside_it() {
        let s3 = FakeS3::start();
        let rows = 300;
        let long: Vec<String> = (0..rows)
            .map(|i| format!("{i:08}{}", "t".repeat(1_000)))
            .collect();
        let pad = KeyValue::new("pad".to_string(), "p".repeat(80 * 1024));
        let (body, chunks) = written(
            vec![("a", Arc::new(StringArray::from(long)) as ArrayRef)],
            // The writer cuts a page between batches: a few long values a batch keeps the
            // pages small.
            small_pages()
                .set_write_batch_size(4)
                .set_key_value_metadata(Some(vec![pad]))
                .build(),
        );
        let footer = u64::from(u32::from_le_bytes(
            body[body.len() - 8..body.len() - 4].try_into().unwrap(),
        )) + 8;
        let needed = chunks[0].1 + footer + 64 * 1024;
        assert!(footer > 64 * 1024 && needed / 4 >= footer);
        s3.put("m/part-0.parquet", body);
        let src = |limit| {
            source(&s3, "m/")
                .with_columns(vec!["a".to_string()])
                .with_limits(1_000_000, limit)
        };
        s3.clear_requests();
        let why = src(needed - 1)
            .load(builder())
            .map(drop)
            .unwrap_err()
            .to_string();
        assert!(why.contains(&format!("are {needed} bytes")), "{why}");
        assert_eq!(asked(&s3).len(), 2, "the end and the footer, and no chunk");

        s3.clear_requests();
        let f = src(needed).load(builder()).unwrap();
        assert_eq!(f.rows(), rows);
        assert!(f
            .value_at(rows - 1, 0)
            .as_text()
            .unwrap()
            .starts_with("00000299t"));
        let asked = asked(&s3);
        assert_eq!(asked.len(), 3, "{asked:?}");
        assert!(
            asked.iter().sum::<u64>() <= needed,
            "{asked:?} under {needed}"
        );
    }

    #[test]
    fn a_limit_under_the_eight_bytes_a_file_ends_in_reads_nothing() {
        let s3 = FakeS3::start();
        s3.put("m/part-0.parquet", parquet(0..10, 1));
        let src = source(&s3, "m/")
            .with_columns(vec!["n".to_string()])
            .with_limits(1_000_000, 7);
        s3.clear_requests();
        let why = src.load(builder()).map(drop).unwrap_err().to_string();
        assert!(why.contains("under the 8 bytes"), "{why}");
        assert!(object_gets(&s3).is_empty(), "{:?}", object_gets(&s3));
    }

    /// Under `all`, only what is fetched whole is held to the limit up front: a large object read
    /// by ranges beside a small one with no ETag — fetched whole — is not charged its size.
    #[test]
    fn all_with_declared_columns_charges_only_what_is_read_whole() {
        let s3 = FakeS3::start();
        s3.put("m/part-0.parquet", parquet(0..2_000, 2_000));
        s3.put_untagged("m/part-1.parquet", parquet(2_000..2_010, 1));
        let src = source(&s3, "m/")
            .with_select(Select::All)
            .unwrap()
            .with_parquet_columns(vec!["n".to_string()])
            .with_limits(1_000_000, 512 * 1024);
        let f = src.load(builder()).unwrap();
        assert_eq!(f.rows(), 2_010);
        assert_eq!(f.schema(), vec![("n".to_string(), ColumnType::Int)]);
        assert_eq!(f.value_at(2_009, 0).as_int(), Some(2_009));
    }

    /// Columns a declaration chooses are softer than `columns`: a Parquet object reads only
    /// them by ranges, a CSV object under the same prefix is read whole rather than refused,
    /// and an object with no ETag to pin ranges to is fetched whole and decodes only them.
    #[test]
    fn declared_columns_choose_what_a_parquet_object_reads_and_leave_a_csv_one_whole() {
        let s3 = FakeS3::start();
        let body = parquet(0..2_000, 2_000);
        let size = body.len() as u64;
        s3.put("m/part-0.parquet", body);
        let src = source(&s3, "m/").with_parquet_columns(vec!["n".to_string()]);
        let f = src.load(builder()).unwrap();
        assert_eq!(f.schema(), vec![("n".to_string(), ColumnType::Int)]);
        assert!(
            object_gets(&s3).iter().all(|r| r.range.is_some()),
            "{:?}",
            object_gets(&s3)
        );
        assert!(s3.sent() * 20 < size, "{} of {size} bytes read", s3.sent());

        // No ETag: one whole GET, and still only `n` decoded.
        s3.put_untagged("m/part-0.parquet", parquet(0..10, 1));
        s3.clear_requests();
        let f = src.load(builder()).unwrap();
        assert_eq!(f.schema(), vec![("n".to_string(), ColumnType::Int)]);
        assert_eq!(f.rows(), 10);
        assert!(object_gets(&s3).iter().all(|r| r.range.is_none()));

        // A CSV object is read whole, where `columns` would refuse it.
        let s3 = FakeS3::start();
        s3.put("c/part-0.csv", b"n,notes\n1,a\n".to_vec());
        let soft = source(&s3, "c/").with_parquet_columns(vec!["n".to_string()]);
        assert_eq!(soft.load(builder()).unwrap().width(), 2);
        let hard = source(&s3, "c/").with_columns(vec!["n".to_string()]);
        assert!(hard.load(builder()).is_err());
    }

    #[test]
    fn all_concatenates_parquet_objects_and_refuses_a_changed_type() {
        let s3 = FakeS3::start();
        s3.put("m/part-0.parquet", parquet(0..3, 1));
        s3.put("m/part-1.parquet", parquet(3..5, 1));
        let src = source(&s3, "m/").with_select(Select::All).unwrap();
        let f = src.load(builder()).unwrap();
        assert_eq!(f.rows(), 5);
        assert_eq!(f.value_at(4, 0).as_int(), Some(4));
        // Rows are held to the limit across the objects.
        let capped = source(&s3, "m/")
            .with_select(Select::All)
            .unwrap()
            .with_limits(4, u64::MAX);
        assert!(capped.load(builder()).is_err());

        let batch = RecordBatch::try_from_iter(vec![
            ("n", Arc::new(StringArray::from(vec!["5"])) as ArrayRef),
            ("notes", Arc::new(StringArray::from(vec!["x"])) as ArrayRef),
        ])
        .unwrap();
        let mut out = Vec::new();
        let mut w = ArrowWriter::try_new(&mut out, batch.schema(), None).unwrap();
        w.write(&batch).unwrap();
        w.close().unwrap();
        s3.put("m/part-2.parquet", out);
        let why = src.load(builder()).map(drop).unwrap_err().to_string();
        assert!(
            why.contains("`m/part-2.parquet`") && why.contains("`n`"),
            "{why}"
        );
    }
}
