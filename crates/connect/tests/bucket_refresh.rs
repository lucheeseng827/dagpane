//! What a bucket source costs a schedule that asks it again and again, counted in requests at
//! the stand-in for S3 (`support/fake_s3.rs`): one listing for a tick that finds nothing, one
//! listing and one `GET` for a tick that finds one new object among many — and the rows, every
//! time, those of a source that has never read the prefix before.

#![cfg(feature = "bucket")]

#[path = "support/fake_s3.rs"]
mod fake_s3;

use std::sync::Arc;

use dagpane_connect::bucket::{BucketSource, Select};
use dagpane_connect::{Source, SourceError};
use dagpane_core::frame::{Frame, FrameBuilder, TableBuilder};
use fake_s3::FakeS3;

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

/// A store that lists a prefix in one request, as S3 does one of under a thousand objects.
fn store() -> FakeS3 {
    let s3 = FakeS3::start();
    s3.page(1_000);
    s3
}

fn source(s3: &FakeS3, prefix: &str) -> BucketSource {
    BucketSource::new(&format!("s3://lake/{prefix}"))
        .unwrap()
        .with_endpoint(s3.endpoint())
        .unwrap()
}

fn all(s3: &FakeS3, prefix: &str) -> BucketSource {
    source(s3, prefix).with_select(Select::All).unwrap()
}

fn ints(frame: &Arc<dyn Frame>) -> Vec<i64> {
    (0..frame.rows())
        .map(|r| frame.value_at(r, 0).as_int().unwrap())
        .collect()
}

/// The version and the load after it, as a refresh asks for them.
fn read(src: &BucketSource) -> Vec<i64> {
    src.version().unwrap();
    ints(&src.load(builder()).unwrap())
}

/// Listings and object `GET`s since the last call.
fn cost(s3: &FakeS3) -> (usize, usize) {
    let cost = s3.lists_and_gets();
    s3.clear_requests();
    cost
}

fn part(n: i64) -> String {
    format!("m/part-{n:03}.csv")
}

#[test]
fn an_unchanged_tick_is_one_listing_and_one_new_object_of_many_is_one_get_more() {
    let s3 = store();
    for n in 0..40 {
        s3.put(&part(n), format!("n\n{n}\n"));
    }
    let src = all(&s3, "m/");
    let first = src.version().unwrap();
    assert_eq!(
        ints(&src.load(builder()).unwrap()),
        (0..40).collect::<Vec<_>>()
    );
    assert_eq!(
        cost(&s3),
        (1, 40),
        "the first read lists once and reads all"
    );
    // `n\n`, a digit or two and the end of the line, of forty objects.
    assert_eq!(src.held_bytes(), 10 * 4 + 30 * 5, "and says what it keeps");

    assert_eq!(src.version().unwrap(), first);
    assert_eq!(cost(&s3), (1, 0), "a tick that finds nothing moved");

    s3.put(&part(40), "n\n40\n");
    assert_eq!(read(&src), (0..41).collect::<Vec<_>>());
    assert_eq!(cost(&s3), (1, 1), "a tick that finds one new object");

    // One in the middle rewritten to the same length, one gone, and nothing moved but asked for
    // anyway (`dagpane refresh --force`): each the rows of a source that never read before.
    s3.put(&part(7), "n\n9\n");
    let rows = read(&src);
    assert_eq!(cost(&s3), (1, 1), "a rewritten object is read again");
    assert_eq!(rows[7], 9);
    assert_eq!(rows, read(&all(&s3, "m/")));
    s3.delete(&part(0));
    cost(&s3);
    assert_eq!(read(&src)[0], 1);
    assert_eq!(cost(&s3), (1, 0), "a deleted object costs nothing");
    assert_eq!(read(&src).len(), 40);
    assert_eq!(cost(&s3), (1, 0), "every object read, and none fetched");
}

#[test]
fn a_load_with_no_version_before_it_lists_for_itself() {
    let s3 = store();
    s3.put(&part(0), "n\n0\n");
    let src = all(&s3, "m/");
    src.load(builder()).unwrap();
    assert_eq!(cost(&s3), (1, 1));
    // The listing a version was taken from serves one load. The one after it asks again, and
    // finds what has been written since.
    src.version().unwrap();
    src.load(builder()).unwrap();
    s3.put(&part(1), "n\n1\n");
    assert_eq!(ints(&src.load(builder()).unwrap()), [0, 1]);
    assert_eq!(cost(&s3), (2, 1));
    // One that failed leaves none behind for the load after it.
    src.version().unwrap();
    s3.delete(&part(0));
    s3.delete(&part(1));
    assert!(src.version().is_err());
    let err = src.load(builder()).map(drop).unwrap_err();
    assert!(
        err.to_string().contains("no object under the prefix"),
        "{err}"
    );
}

/// A store that fails half way through a listing may have said `200` already, and a proxy may say
/// it for one. What has no objects in it for being no listing is not the end of the prefix: taken
/// for that, the objects of the pages after it are rows gone without a word.
#[test]
fn a_page_that_is_not_a_listing_does_not_end_one() {
    let s3 = FakeS3::start();
    for n in 0..5 {
        s3.put(&part(n), format!("n\n{n}\n"));
    }
    let src = all(&s3, "m/");
    for (body, retry, says) in [
        (
            "<Error><Code>InternalError</Code><Message>Please try again.</Message></Error>",
            true,
            "listing the prefix: HTTP 200, InternalError: Please try again.",
        ),
        (
            "<html><body>sign in</body></html>",
            false,
            "the listing: the answer is not one",
        ),
        ("", false, "the listing: the answer is not one"),
    ] {
        s3.break_next_continuation(body);
        let err = src.load(builder()).map(|f| ints(&f)).unwrap_err();
        assert_eq!(err.is_retryable(), retry, "{err}");
        assert!(err.to_string().ends_with(says), "{err}");
    }
    assert_eq!(read(&src), [0, 1, 2, 3, 4]);
}

#[test]
fn newest_and_key_ask_once_for_the_version_and_the_rows() {
    let s3 = store();
    s3.put(&part(0), "n\n0\n");
    s3.put(&part(1), "n\n1\n");
    let newest = source(&s3, "m/");
    assert_eq!(read(&newest), [1]);
    assert_eq!(cost(&s3), (1, 1));
    let key = source(&s3, &part(0)).with_select(Select::Key).unwrap();
    assert_eq!(read(&key), [0]);
    let methods: Vec<String> = s3.requests().into_iter().map(|r| r.method).collect();
    assert_eq!(methods, ["HEAD", "GET"]);
}

/// Between a version and its load the prefix may be rewritten. The object that is not the one
/// listed any more refuses the read, as something to try again; the next refresh reads what is
/// there, and does not fetch again what the first attempt had read before it was refused.
#[test]
fn a_listing_gone_stale_before_the_load_is_retried_not_misread() {
    let s3 = store();
    for n in 0..4 {
        s3.put(&part(n), format!("n\n{n}\n"));
    }
    let src = all(&s3, "m/");
    src.version().unwrap();
    s3.put(&part(2), "n\n8\n");
    let replaced = src.load(builder()).map(drop).unwrap_err();
    assert!(replaced.is_retryable(), "{replaced}");
    assert!(
        replaced.to_string().contains("changed while it was read"),
        "{replaced}"
    );
    s3.clear_requests();
    assert_eq!(read(&src), [0, 1, 8, 3]);
    // The two before it in key order had been fetched, and are held. The one after it may not
    // have been: a read that has failed asks for nothing more.
    let asked: Vec<String> = s3.requests().into_iter().map(|r| r.target).collect();
    let asked_for = |n| asked.iter().filter(|t| t.ends_with(&part(n))).count();
    assert_eq!((asked_for(0), asked_for(1), asked_for(2)), (0, 0, 1));
    assert!(asked_for(3) <= 1);
    assert_eq!(cost(&s3).0, 1);

    s3.put(&part(4), "n\n4\n");
    src.version().unwrap();
    s3.delete(&part(4));
    let gone = src.load(builder()).map(drop).unwrap_err();
    assert!(gone.is_retryable(), "{gone}");
    assert!(
        gone.to_string()
            .contains("`m/part-004.csv`: HTTP 404: the object is gone since it was listed"),
        "{gone}"
    );
    assert_eq!(read(&src), [0, 1, 8, 3]);
}

/// Bytes are the same bytes only by an ETag. A store that gives none has every object read
/// again, and a rewrite of the same length and second is seen.
#[test]
fn an_object_with_no_etag_is_never_kept() {
    let s3 = store();
    s3.put(&part(0), "n\n0\n");
    s3.put_untagged(&part(1), "n\n1\n");
    let src = all(&s3, "m/");
    assert_eq!(read(&src), [0, 1]);
    assert_eq!(cost(&s3), (1, 2));
    s3.put_untagged(&part(1), "n\n5\n");
    assert_eq!(read(&src), [0, 5]);
    assert_eq!(cost(&s3), (1, 1));
    assert_eq!(read(&src), [0, 5]);
    assert_eq!(cost(&s3), (1, 1));
}

/// Not every store makes an ETag of the content: MinIO's filesystem mode gave each file it had not
/// written itself this one. A rewrite of the same length is then told by its time alone, which
/// moves the version, and the bytes held of what it replaced are not the bytes it has.
#[test]
fn an_etag_that_two_writes_share_does_not_make_them_one_object() {
    let s3 = store();
    let etag = "\"00000000000000000000000000000000-1\"";
    s3.put_tagged(&part(0), "n\n0\n", etag);
    s3.put_tagged(&part(1), "n\n1\n", etag);
    let src = all(&s3, "m/");
    let first = src.version().unwrap();
    assert_eq!(ints(&src.load(builder()).unwrap()), [0, 1]);
    s3.put_tagged(&part(1), "n\n5\n", etag);
    cost(&s3);
    assert_ne!(src.version().unwrap(), first);
    assert_eq!(ints(&src.load(builder()).unwrap()), [0, 5]);
    assert_eq!(cost(&s3), (1, 1), "and the one that did not move is held");
}

/// Two threads refresh one source at once. The one listing kept is of whichever asked last, and
/// only that thread may load from it: the other's version may be of a later listing, and rows
/// older than the version they are stored beside are never read again.
#[test]
fn a_thread_loads_only_from_its_own_listing() {
    let s3 = store();
    s3.put(&part(0), "n\n0\n");
    let src = all(&s3, "m/");
    std::thread::scope(|s| {
        s.spawn(|| src.version().unwrap());
    });
    s3.put(&part(1), "n\n1\n");
    cost(&s3);
    assert_eq!(ints(&src.load(builder()).unwrap()), [0, 1]);
    assert_eq!(cost(&s3).0, 1, "not the other thread's: one of its own");
}

/// A prefix of more than a page is listed by several requests, each of its own moment. Objects of
/// the first page rewritten into one of the second and deleted, between the two, are both listed.
/// A source that has never read finds them gone when it asks for them, and one that has their
/// bytes already must find it out too, or their rows are counted twice.
#[test]
fn objects_moved_between_two_pages_of_a_listing_are_not_read_twice() {
    let compacted = [
        ("m/a-0.csv", None),
        ("m/a-1.csv", None),
        ("m/a-2.csv", None),
        ("m/b.csv", Some("n\n0\n1\n2\n")),
    ];
    for held in [false, true] {
        let s3 = FakeS3::start();
        s3.page(2);
        for n in 0..3 {
            s3.put(&format!("m/a-{n}.csv"), format!("n\n{n}\n"));
        }
        let src = all(&s3, "m/");
        if held {
            assert_eq!(read(&src), [0, 1, 2]);
        }
        s3.publish_between_pages(&compacted);
        src.version().unwrap();
        let err = src.load(builder()).map(|f| ints(&f)).unwrap_err();
        assert!(err.is_retryable(), "{err}");
        assert_eq!(read(&src), [0, 1, 2], "the next refresh");
    }
}

/// Many threads reading while a publisher writes: every read is whole and of one moment, or it
/// is an error worth retrying.
#[test]
fn readers_at_once_beside_a_publisher_read_whole_prefixes() {
    let s3 = store();
    // Every object of a publish holds that publish's number.
    let publish = |n: i64| {
        for k in 0..6 {
            s3.put(&part(k), format!("n\n{n}\n"));
        }
    };
    publish(0);
    let src = all(&s3, "m/");
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                let mut last = vec![0; 6];
                for _ in 0..25 {
                    let read = src.version().and_then(|_| src.load(builder()));
                    match read {
                        Ok(frame) => {
                            let rows = ints(&frame);
                            assert_eq!(rows.len(), 6);
                            // No object goes back to what an earlier read found under it.
                            assert!(rows.iter().zip(&last).all(|(now, was)| now >= was));
                            // Written in key order, a listing is of at most two publishes.
                            assert!(rows.windows(2).all(|w| w[0] == w[1] || w[0] == w[1] + 1));
                            last = rows;
                        }
                        Err(e) => assert!(e.is_retryable(), "{e}"),
                    }
                }
            });
        }
        for n in 1..60 {
            publish(n);
        }
    });
    assert_eq!(read(&src), [59; 6]);
}

/// A clone shares what the source remembers, and a clone told to read something else does not.
#[test]
fn a_source_set_otherwise_remembers_nothing_of_the_one_it_was_made_from() {
    let s3 = store();
    let other = store();
    for (store, n) in [(&s3, 1), (&other, 2)] {
        // The same key, ETag and size in two stores, as two copies of one bucket may have.
        store.put("m/a.csv", format!("n\n{n}\n"));
        store.put("m/b.csv", format!("n\n{n}0\n"));
    }
    let src = all(&s3, "m/");
    assert_eq!(read(&src), [1, 10]);
    cost(&s3);
    assert_eq!(read(&src.clone()), [1, 10]);
    assert_eq!(cost(&s3), (1, 0));

    src.version().unwrap();
    let narrowed = src.clone().with_match("b*");
    assert_eq!(ints(&narrowed.load(builder()).unwrap()), [10]);
    let elsewhere = src.clone().with_endpoint(other.endpoint()).unwrap();
    assert_eq!(read(&elsewhere), [2, 20]);
    assert_eq!(cost(&other), (1, 2));
}

#[test]
fn objects_are_fetched_several_at_a_time_and_never_more_than_eight() {
    let s3 = store();
    for n in 0..40 {
        s3.put(&part(n), format!("n\n{n}\n"));
    }
    s3.slow_gets(25);
    assert_eq!(read(&all(&s3, "m/")), (0..40).collect::<Vec<_>>());
    let most = s3.most_gets_at_once();
    assert!((2..=8).contains(&most), "{most} at once");
}

/// Every object refused: the error is of the first, however the requests raced.
#[test]
fn the_first_object_that_fails_is_the_one_reported() {
    let s3 = store();
    for n in 0..30 {
        s3.put(&part(n), format!("n\n{n}\n"));
    }
    s3.refuse(403, "Access Denied");
    for _ in 0..10 {
        cost(&s3);
        let err = all(&s3, "m/").load(builder()).map(drop).unwrap_err();
        assert!(
            matches!(err, SourceError::Unreadable { .. })
                && err.to_string().contains("`m/part-000.csv`: HTTP 403"),
            "{err}"
        );
        assert!(cost(&s3).1 < 30, "it stops asking once one has failed");
    }
}

/// What the listing alone refuses costs no `GET`: a prefix over the byte limit, and one of two
/// formats.
#[test]
fn nothing_is_fetched_of_a_prefix_the_listing_refuses() {
    let s3 = store();
    for n in 0..10 {
        s3.put(&part(n), format!("n\n{n}\n"));
    }
    let small = all(&s3, "m/").with_limits(1_000, 39);
    let err = small.load(builder()).map(drop).unwrap_err();
    assert!(err.to_string().contains("are 40 bytes"), "{err}");
    assert_eq!(cost(&s3), (1, 0));

    s3.put("m/part-999.parquet", "PAR1");
    let err = all(&s3, "m/").load(builder()).map(drop).unwrap_err();
    assert!(!err.is_retryable(), "{err}");
    assert_eq!(cost(&s3), (1, 0));
}

/// What is held is bounded by the source's own limit, dropped when the prefix no longer names
/// it, and never shown: a source's debug form says how much and not what.
#[test]
fn what_is_held_is_counted_bounded_and_not_shown() {
    let s3 = store();
    s3.put(&part(0), "name\nsecret-row\n");
    s3.put(&part(1), "name\nsecret-too\n");
    let src = all(&s3, "m/");
    src.load(builder()).unwrap();
    let shown = format!("{src:?}");
    assert!(shown.contains("Cache { objects: 2, bytes: 32 }"), "{shown}");
    assert!(!shown.contains("secret"), "{shown}");
    s3.delete(&part(0));
    src.load(builder()).unwrap();
    assert!(format!("{src:?}").contains("Cache { objects: 1, bytes: 16 }"));

    // `newest` reads one object, and when it moves all of it has: nothing is held for it.
    let newest = source(&s3, "m/");
    newest.load(builder()).unwrap();
    assert!(format!("{newest:?}").contains("Cache { objects: 0, bytes: 0 }"));
}

#[test]
fn last_reads_the_newest_objects_in_key_order() {
    let s3 = store();
    for (key, at) in [("a", 50), ("b", 10), ("c", 40), ("d", 20), ("e", 40)] {
        s3.put_at(&format!("m/{key}.csv"), format!("n\n{at}\n"), at);
    }
    let last = |n| all(&s3, "m/").with_last(n).unwrap();
    // The newest of one is `newest`'s own answer, and each more is the next newest: of two
    // written at one time, the one whose key sorts last.
    assert_eq!(read(&last(1)), read(&source(&s3, "m/")));
    assert_eq!(read(&last(1)), [50]);
    let two = last(2);
    s3.clear_requests();
    assert_eq!(read(&two), [50, 40]);
    let read_keys: Vec<String> = s3
        .requests()
        .into_iter()
        .filter(|r| !r.target.contains("list-type"))
        .map(|r| r.target)
        .collect();
    assert_eq!(read_keys.len(), 2);
    assert!(read_keys.iter().any(|t| t.ends_with("/m/e.csv")));
    assert_eq!(read(&last(3)), [50, 40, 40]);
    assert_eq!(read(&last(99)), [50, 10, 40, 20, 40]);

    // Its version is that of the objects it reads: one outside the window moves nothing.
    let before = two.version().unwrap();
    s3.put_at("m/b.csv", "n\n11\n", 11);
    assert_eq!(two.version().unwrap(), before);
    // The window moves on by one object, and the rest of it is not fetched again.
    s3.put_at("m/f.csv", "n\n60\n", 60);
    cost(&s3);
    assert_eq!(read(&two), [50, 60]);
    assert_eq!(cost(&s3), (1, 1));

    let one = source(&s3, "m/").with_last(2).unwrap_err().to_string();
    assert!(one.contains("`last` keeps the newest"), "{one}");
    let none = all(&s3, "m/").with_last(0).unwrap_err().to_string();
    assert!(none.contains("`last = 0` would read nothing"), "{none}");
}

#[test]
fn a_window_of_the_newest_waits_for_its_marker() {
    let s3 = store();
    s3.put_at("m/a.csv", "n\n1\n", 10);
    s3.put_at("m/b.csv", "n\n2\n", 30);
    s3.put_at("m/_SUCCESS", "", 20);
    let src = all(&s3, "m/").with_last(1).unwrap().with_ready("_SUCCESS");
    assert!(src.version().unwrap_err().to_string().contains("not ready"));
    s3.put_at("m/_SUCCESS", "", 30);
    assert_eq!(read(&src), [2]);
}

#[test]
fn a_lake_tables_files_are_not_read_as_rows() {
    for (table, extra, format) in [
        (
            "t/orders/",
            "_delta_log/00000000000000000000.json",
            "a Delta Lake",
        ),
        ("", "_delta_log/_last_checkpoint", "a Delta Lake"),
        (
            "t/orders/",
            "metadata/00000-9c1.metadata.json",
            "an Apache Iceberg",
        ),
        ("", "metadata/v1.gz.metadata.json", "an Apache Iceberg"),
        (
            "t/orders/",
            "metadata/00001-9c1.metadata.json.gz",
            "an Apache Iceberg",
        ),
    ] {
        let s3 = store();
        s3.put(&format!("{table}part-0.csv"), "n\n1\n");
        s3.put(&format!("{table}{extra}"), "{}");
        let src = all(&s3, table).with_match("*.csv");
        for err in [
            src.version().map(drop).unwrap_err(),
            src.load(builder()).map(drop).unwrap_err(),
            src.schema().map(drop).unwrap_err(),
        ] {
            assert!(matches!(err, SourceError::Misconfigured { .. }), "{err}");
            let why = err.to_string();
            let named = if table.is_empty() {
                "the whole bucket".to_string()
            } else {
                format!("`{table}`")
            };
            assert!(
                why.contains(&format!("{named} is {format} table"))
                    && why.contains("publish a mart from it as plain files"),
                "{why}"
            );
        }
        assert_eq!(cost(&s3).1, 0, "refused by its listing");
        // One file is no claim to be the table.
        assert_eq!(read(&source(&s3, table).with_match("*.csv")), [1]);
    }
}

/// Only what is read has to be outside a table: a table beside it, files in a folder that only
/// happens to be called `metadata`, and a name that only ends like the log's, are not refused.
#[test]
fn a_table_beside_what_is_read_is_no_reason_to_refuse() {
    let s3 = store();
    s3.put("m/a.csv", "n\n1\n");
    s3.put("m/metadata/b.csv", "n\n2\n");
    s3.put("m/old_delta_log/c.csv", "n\n3\n");
    s3.put("m/zt/_delta_log/00000000000000000000.json", "{}");
    s3.put("m/zt/part-0.parquet", "PAR1");
    let src = all(&s3, "m/").with_match("*.csv");
    assert_eq!(read(&src), [1, 2, 3]);
    let err = all(&s3, "m/").version().map(drop).unwrap_err();
    assert!(
        err.to_string().contains("`m/zt/` is a Delta Lake table"),
        "{err}"
    );
}

#[cfg(feature = "parquet")]
mod parquet_objects {
    use super::*;
    use arrow_array::{ArrayRef, Int64Array, RecordBatch, StringArray};
    use parquet::arrow::ArrowWriter;
    use parquet::file::properties::WriterProperties;

    /// `n`, and a column of text nobody asks for, over row groups of 100 rows.
    fn parquet(rows: std::ops::Range<i64>, wide: usize) -> Vec<u8> {
        let notes: Vec<String> = rows
            .clone()
            .map(|i| format!("{i}{}", "x".repeat(wide)))
            .collect();
        let batch = RecordBatch::try_from_iter(vec![
            (
                "n",
                Arc::new(Int64Array::from(rows.collect::<Vec<_>>())) as ArrayRef,
            ),
            ("notes", Arc::new(StringArray::from(notes)) as ArrayRef),
        ])
        .unwrap();
        let props = WriterProperties::builder()
            .set_max_row_group_row_count(Some(100))
            .set_compression(parquet::basic::Compression::UNCOMPRESSED)
            .set_dictionary_enabled(false)
            .build();
        let mut out = Vec::new();
        let mut w = ArrowWriter::try_new(&mut out, batch.schema(), Some(props)).unwrap();
        w.write(&batch).unwrap();
        w.close().unwrap();
        out
    }

    fn key(n: i64) -> String {
        format!("m/part-{n:03}.parquet")
    }

    /// Read by ranges, an object costs its end and the chunks of the columns named: asked for
    /// eight objects at a time, once, and only of the object that is new after that.
    #[test]
    fn ranges_already_read_are_not_asked_for_again() {
        let s3 = store();
        for n in 0..12 {
            s3.put(&key(n), parquet(n * 300..(n + 1) * 300, 11_000));
        }
        let src = all(&s3, "m/").with_columns(vec!["n".to_string()]);
        let everything: Vec<i64> = (0..3_600).collect();
        s3.slow_gets(10);
        assert_eq!(read(&src), everything);
        assert!((2..=8).contains(&s3.most_gets_at_once()));
        s3.slow_gets(0);
        let (lists, gets) = cost(&s3);
        // Three row groups a megabyte apart: the end of each object, and three ranges.
        assert_eq!((lists, gets), (1, 12 * 4));

        assert_eq!(read(&src), everything);
        assert_eq!(cost(&s3), (1, 0));
        s3.put(&key(12), parquet(3_600..3_900, 11_000));
        assert_eq!(read(&src), (0..3_900).collect::<Vec<_>>());
        let new: Vec<_> = s3.requests();
        assert_eq!(cost(&s3), (1, 4));
        assert!(new[1..]
            .iter()
            .all(|r| r.target.ends_with("part-012.parquet") && r.range.is_some()));
        // One rewritten in place is read again, and none of its old ranges with it.
        s3.put(&key(3), parquet(9_000..9_300, 11_000));
        assert_eq!(read(&src)[900], 9_000);
        assert_eq!(cost(&s3), (1, 4));
    }

    /// A limit smaller than what the ranges come to: what is held stops at the limit, and the
    /// rest is asked for as it is read, once each.
    #[test]
    fn ranges_past_the_limit_are_read_and_not_held() {
        let s3 = store();
        for n in 0..6 {
            s3.put(&key(n), parquet(n * 1_000..(n + 1) * 1_000, 200));
        }
        let whole: usize = (0..6).map(|n| s3.stored(&key(n)).unwrap().0.len()).sum();
        // Room for the rows and for one object's reading at a time, not for everything read.
        let limit = 700 * 1024;
        assert!(whole > limit as usize);
        let src = all(&s3, "m/")
            .with_columns(vec!["n".to_string()])
            .with_limits(1_000_000, limit);
        assert_eq!(read(&src), (0..6_000).collect::<Vec<_>>());
        let shown = format!("{src:?}");
        let held: u64 = shown
            .split_once(" bytes: ")
            .and_then(|(_, rest)| rest.split_once(' '))
            .and_then(|(n, _)| n.parse().ok())
            .unwrap();
        assert!(held > 0 && held <= limit, "{held} of {limit}");
        // The gaps between the ranges are read through, so what was sent is most of each object.
        assert!(s3.sent() > limit, "all of it would fit: {}", s3.sent());
        let mut asked: Vec<(String, Option<String>)> = s3
            .requests()
            .into_iter()
            .map(|r| (r.target, r.range))
            .collect();
        let count = asked.len();
        asked.sort();
        asked.dedup();
        assert_eq!(asked.len(), count, "nothing is asked for twice in one read");
        assert_eq!(read(&src), (0..6_000).collect::<Vec<_>>());
    }

    /// A file that is not what its name says is refused by the read, in its words, with every
    /// object before it read — and a store that goes away while an object's end is asked for is
    /// unreachable, not a file that is not Parquet.
    #[test]
    fn what_is_wrong_with_a_file_is_said_by_the_read_of_it() {
        let s3 = store();
        s3.put(&key(0), parquet(0..10, 1));
        s3.put(&key(1), "not parquet, and long enough to have a footer");
        let src = all(&s3, "m/").with_columns(vec!["n".to_string()]);
        let err = src.load(builder()).map(drop).unwrap_err();
        assert!(matches!(err, SourceError::Unreadable { .. }), "{err}");
        assert!(err.to_string().contains("`m/part-001.parquet`"), "{err}");
        s3.refuse(503, "Slow Down");
        let err = all(&s3, "m/")
            .with_columns(vec!["n".to_string()])
            .load(builder())
            .map(drop)
            .unwrap_err();
        assert!(err.is_retryable(), "{err}");
        assert!(err.to_string().contains("HTTP 503"), "{err}");
    }
}
