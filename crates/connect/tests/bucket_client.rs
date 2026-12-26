//! `BucketClient`, the store as dagpane's own objects are kept in it: written, replaced only when
//! nobody else has, asked for only when it moved, and deleted. Against the stand-in for S3
//! (`support/fake_s3.rs`), and — when `DAGPANE_TEST_S3_URL` names one — a store dagpane did not
//! write:
//!
//! ```sh
//! moto_server -p 5055 &
//! curl -X PUT http://127.0.0.1:5055/dagpane-test
//! DAGPANE_TEST_S3_URL=http://127.0.0.1:5055 \
//!   cargo test -p dagpane-connect --features bucket --test bucket_client
//! ```
//!
//! With `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY` set the requests are signed, which a
//! store that checks signatures needs. The test writes and deletes under `snapshots/`.

#![cfg(feature = "bucket")]

#[path = "support/fake_s3.rs"]
mod fake_s3;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::time::Duration;

use dagpane_connect::bucket::client::{BucketClient, Expect, Got, IfMoved, Put};
use dagpane_connect::SourceError;
use fake_s3::{Dialect, FakeS3};

fn client(s3: &FakeS3) -> BucketClient {
    BucketClient::new("s3://lake/snapshots/")
        .unwrap()
        .with_endpoint(s3.endpoint())
        .unwrap()
}

fn write(store: &BucketClient, bytes: &[u8], expect: Expect<'_>) -> Put {
    store
        .put(
            "snapshots/orders/status.json",
            bytes,
            "application/json",
            expect,
        )
        .unwrap()
}

fn etag(put: Put) -> String {
    match put {
        Put::Stored { etag } => etag,
        Put::Lost => panic!("the write was lost"),
    }
}

/// Every promise the client makes of a store that keeps its side, on whichever store it is
/// given.
fn a_store_keeps_its_promises(store: &BucketClient) {
    const KEY: &str = "snapshots/orders/status.json";
    store.delete(KEY).unwrap();
    store.delete(KEY).unwrap();
    assert_eq!(store.head(KEY).unwrap(), None);
    assert_eq!(
        store.get_if_none_match(KEY, None, 100).unwrap(),
        IfMoved::Absent
    );

    // Two writers of a new object: one of them wins, and the other is told.
    let first = etag(write(store, b"{\"v\":1}", Expect::Absent));
    assert!(!first.is_empty());
    assert_eq!(write(store, b"{\"v\":9}", Expect::Absent), Put::Lost);
    let read = Got {
        bytes: b"{\"v\":1}".to_vec(),
        etag: first.clone(),
    };
    assert_eq!(
        store.get_if_none_match(KEY, None, 100).unwrap(),
        IfMoved::Moved(read.clone())
    );
    assert_eq!(store.get(KEY, Some(&first), None, 100).unwrap(), read);
    assert_eq!(
        store.get(KEY, Some(&first), Some((1, 3)), 3).unwrap().bytes,
        b"\"v\""
    );
    assert_eq!(
        store.get_if_none_match(KEY, Some(&first), 100).unwrap(),
        IfMoved::Unmoved
    );

    // Two writers replacing it, from the version both read.
    let second = etag(write(store, b"{\"v\":22}", Expect::Tag(&first)));
    assert_ne!(second, first);
    assert_eq!(write(store, b"{\"v\":33}", Expect::Tag(&first)), Put::Lost);
    match store.get_if_none_match(KEY, Some(&first), 100).unwrap() {
        IfMoved::Moved(got) => assert_eq!((got.bytes, got.etag), (b"{\"v\":22}".to_vec(), second)),
        other => panic!("{other:?}"),
    }
    let stale = store.get(KEY, Some(&first), None, 100).unwrap_err();
    assert!(stale.is_retryable(), "{stale}");

    // Whatever is there.
    let third = etag(write(store, b"", Expect::Any));
    let listed = store.list("snapshots/").unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (listed[0].key.as_str(), listed[0].size, &listed[0].etag),
        (KEY, 0, &third)
    );
    let headed = store.head(KEY).unwrap().unwrap();
    assert_eq!((headed.size, &headed.etag), (0, &third));
    assert_eq!(store.get(KEY, None, None, 0).unwrap().bytes, b"");

    // Deleted under a writer that meant to replace it: lost, like any other.
    store.delete(KEY).unwrap();
    assert_eq!(write(store, b"x", Expect::Tag(&third)), Put::Lost);
    assert!(store.get(KEY, None, None, 100).unwrap_err().is_retryable());
    assert!(store.list("snapshots/").unwrap().is_empty());
    assert!(store.conditional_writes());

    // A key whose every awkward character is escaped the same way in the request and in what
    // is signed of it.
    const ODD: &str = "snapshots/dt=2026-01-01/a b+c%2F&(\u{e9})~'*!.json";
    let tag = etag(
        store
            .put(ODD, b"odd", "text/plain", Expect::Absent)
            .unwrap(),
    );
    assert_eq!(store.list("snapshots/dt=").unwrap()[0].key, ODD);
    assert_eq!(store.get(ODD, Some(&tag), None, 3).unwrap().bytes, b"odd");
    store.delete(ODD).unwrap();
    assert_eq!(store.head(ODD).unwrap(), None);
}

#[test]
fn an_object_is_written_replaced_and_deleted_and_a_lost_race_is_an_answer() {
    let s3 = FakeS3::start();
    a_store_keeps_its_promises(&client(&s3));
    let writes: Vec<_> = s3
        .requests()
        .into_iter()
        .filter(|r| r.method == "PUT")
        .collect();
    let conditions: Vec<_> = writes
        .iter()
        .map(|r| (r.if_match.is_some(), r.if_none_match.as_deref()))
        .collect();
    assert_eq!(
        conditions,
        [
            (false, Some("*")),
            (false, Some("*")),
            (true, None),
            (true, None),
            (false, None),
            (true, None),
            (false, Some("*")),
        ]
    );
    assert!(writes[..6]
        .iter()
        .all(|r| r.content_type.as_deref() == Some("application/json")));
}

/// A store that says it does not do conditional writes is written without a condition, that
/// write and every one after it, by every clone; and its owner can ask whether it is one.
#[test]
fn a_store_without_conditional_writes_is_written_unconditionally_from_then_on() {
    for (status, code) in [
        (501, "NotImplemented"),
        (501, "Other"),
        (400, "NotImplemented"),
    ] {
        let s3 = FakeS3::start();
        s3.no_conditional_writes(status, code);
        let store = client(&s3);
        let other = store.clone();
        assert!(store.conditional_writes());
        etag(write(&store, b"1", Expect::Absent));
        assert!(!store.conditional_writes() && !other.conditional_writes());
        s3.clear_requests();
        etag(write(&other, b"2", Expect::Absent));
        etag(write(&store, b"3", Expect::Tag("\"not-it\"")));
        let requests = s3.requests();
        assert_eq!(requests.len(), 2, "not asked twice again");
        assert!(requests
            .iter()
            .all(|r| r.if_match.is_none() && r.if_none_match.is_none()));
        assert_eq!(s3.stored("snapshots/orders/status.json").unwrap().0, b"3");
    }
}

/// Every other `400` is about the request, not about conditions: an error, and the next write
/// still carries its condition.
#[test]
fn another_refusal_of_a_conditional_write_is_an_error() {
    let s3 = FakeS3::start();
    s3.no_conditional_writes(400, "ExpiredToken");
    let store = client(&s3);
    let key = "snapshots/a.json";
    let err = store
        .put(key, b"1", "application/json", Expect::Absent)
        .unwrap_err();
    assert!(matches!(err, SourceError::Unreadable { .. }), "{err}");
    assert!(
        err.to_string()
            .contains("writing `snapshots/a.json`: HTTP 400, ExpiredToken"),
        "{err}"
    );
    assert!(store.conditional_writes());
    assert!(s3.stored(key).is_none());
}

#[test]
fn a_write_that_meets_another_is_lost_when_it_had_a_condition_and_retried_when_not() {
    let s3 = FakeS3::start();
    let store = client(&s3);
    s3.refuse_next_put(409);
    assert_eq!(write(&store, b"1", Expect::Absent), Put::Lost);
    // An empty ETag is a store that gave none: there is nothing to hold it to.
    etag(write(&store, b"1", Expect::Tag("")));
    s3.refuse_next_put(409);
    let err = store.put("k", b"1", "text/plain", Expect::Any).unwrap_err();
    assert!(err.is_retryable(), "{err}");
    s3.refuse_next_put(503);
    let err = store
        .put("k", b"1", "text/plain", Expect::Absent)
        .unwrap_err();
    assert!(
        err.is_retryable() && err.to_string().contains("HTTP 503"),
        "{err}"
    );
    s3.refuse_next_put(403);
    let err = store
        .put("k", b"1", "text/plain", Expect::Tag("\"e\""))
        .unwrap_err();
    assert!(!err.is_retryable(), "{err}");
    assert!(s3.stored("k").is_none());
}

/// An object longer than its reader allows is not read into memory. One that a listing gave a
/// length has moved since; one with no length to go by is simply too much.
#[test]
fn a_read_stops_at_its_limit() {
    let s3 = FakeS3::start();
    let store = client(&s3);
    s3.put("k", vec![b'x'; 1_000]);
    assert_eq!(
        store.get("k", None, None, 1_000).unwrap().bytes.len(),
        1_000
    );
    for limit in [999, 10, 0] {
        let err = store.get("k", None, None, limit).unwrap_err();
        assert!(err.is_retryable(), "{err}");
        let err = store.get_if_none_match("k", None, limit).unwrap_err();
        assert!(!err.is_retryable(), "{err}");
        assert!(err.to_string().contains(&format!("over the {limit} bytes")));
    }
}

/// A bucket that is not there is a mistake in the URI, never an object that is not there yet or
/// a write that lost to somebody.
#[test]
fn a_bucket_that_is_not_there_is_not_an_object_that_is_not() {
    let s3 = FakeS3::start();
    let pond = BucketClient::new("s3://pond/snapshots/")
        .unwrap()
        .with_endpoint(s3.endpoint())
        .unwrap();
    for err in [
        pond.get("k", None, None, 9).map(drop).unwrap_err(),
        pond.get_if_none_match("k", None, 9).map(drop).unwrap_err(),
        pond.put("k", b"1", "text/plain", Expect::Tag("\"e\""))
            .map(drop)
            .unwrap_err(),
        pond.put("k", b"1", "text/plain", Expect::Any)
            .map(drop)
            .unwrap_err(),
        pond.list("").map(drop).unwrap_err(),
    ] {
        assert!(!err.is_retryable(), "{err}");
        assert!(err.to_string().contains("NoSuchBucket"), "{err}");
        assert_eq!(
            err.source_name(),
            format!("bucket s3://pond/snapshots/ at {}", s3.endpoint())
        );
    }
}

/// The container of the stand-in for Azure.
const AZURE: &str = "abfss://lake@acmelake.dfs.core.windows.net/snapshots/";

#[test]
fn the_other_clouds_stores_keep_the_same_promises() {
    for (dialect, uri) in [
        (Dialect::Google, "gs://lake/snapshots/"),
        (Dialect::Azure, AZURE),
    ] {
        let store = FakeS3::speaking(dialect);
        let client = BucketClient::new(uri)
            .and_then(|c| c.with_endpoint(store.endpoint()))
            .unwrap();
        a_store_keeps_its_promises(&client);
    }
}

/// Azure's own emulator, which checks what is signed, against its own key. As the S3 test below:
/// `DAGPANE_TEST_AZURE_URL` is where it is, `DAGPANE_TEST_AZURE_KEY` its account's key, and the
/// container is `dagpane-test`.
///
/// ```sh
/// npx azurite-blob --inMemoryPersistence --skipApiVersionCheck &
/// ```
#[test]
fn azures_own_emulator_keeps_the_same_promises() {
    let Some(url) = std::env::var("DAGPANE_TEST_AZURE_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
    else {
        eprintln!("SKIPPED: set DAGPANE_TEST_AZURE_URL to run against Azurite");
        return;
    };
    let store =
        BucketClient::new("https://devstoreaccount1.blob.core.windows.net/dagpane-test/snapshots/")
            .and_then(|c| c.with_endpoint(url))
            .and_then(|c| c.with_account_key_env("DAGPANE_TEST_AZURE_KEY"))
            .unwrap();
    a_store_keeps_its_promises(&store);
}

/// The same promises of a store dagpane did not write. **`DAGPANE_REQUIRE_S3=1` turns the skip
/// into a failure**, for the reason the sql tests give: a skip reads as a pass. The bucket is
/// `dagpane-test`, and the store must have it.
#[test]
fn a_real_store_keeps_the_same_promises() {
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
    // Signed, when there is something to sign with, by the variables an SDK would read.
    let store = BucketClient::new("s3://dagpane-test/snapshots/")
        .unwrap()
        .with_endpoint(url)
        .unwrap();
    let store = match std::env::var("AWS_ACCESS_KEY_ID") {
        Ok(_) => store.with_ambient_credentials().unwrap(),
        Err(_) => store,
    };
    a_store_keeps_its_promises(&store);
}

/// A store that gives each token for the other one names no more of the prefix however long it is
/// asked, and a refresh that went on asking would never say that anything was wrong.
#[test]
fn a_listing_that_goes_round_is_refused() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let asked = lines.next().unwrap().unwrap();
            while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
            let next = if asked.contains("token=a") { "b" } else { "a" };
            let body = format!(
                "<ListBucketResult><IsTruncated>true</IsTruncated>\
                 <NextContinuationToken>{next}</NextContinuationToken></ListBucketResult>"
            );
            let head = "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length:";
            let _ = write!(stream, "{head} {}\r\n\r\n{body}", body.len());
        }
    });
    let store = BucketClient::new("s3://lake/")
        .and_then(|store| store.with_endpoint(endpoint))
        .unwrap();
    let (said, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || said.send(store.list("m/")));
    let refused = heard
        .recv_timeout(Duration::from_secs(20))
        .expect("an answer")
        .unwrap_err();
    assert!(refused.to_string().contains("goes round"), "{refused}");
}
