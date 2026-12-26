//! A store of snapshots, on both kinds of store there are: the operations on it, a frame through
//! it and back, and the source an app reads it by. Against a directory, against the stand-in for
//! S3 (`support/fake_s3.rs`), and — when `DAGPANE_TEST_S3_URL` names one — a store dagpane did not
//! write, as `bucket_client.rs` says how to start.
//!
//! ```sh
//! cargo test -p dagpane-connect --features snapshots,bucket --test snapshots
//! ```

#![cfg(feature = "snapshots")]

#[cfg(feature = "bucket")]
#[path = "support/fake_s3.rs"]
mod fake_s3;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use dagpane_connect::snapshot::path::{heartbeat, heartbeat_named};
use dagpane_connect::snapshot::{
    decode, encode, open_store_with, read_status, write_snapshot, write_status, DirStore, Expect,
    Failing, Published, PublishedSource, Put, SnapshotFile, SourceKey, Status, Store, StoreDir,
    StoreError, WorkerId, WorkerSet,
};
use dagpane_connect::{Label, Source, SourceError};
use dagpane_core::frame::{frame_digest, ColumnHint, Frame, FrameBuilder, TableBuilder};
use dagpane_core::{ColumnType, Value};
use dagpane_frame_arrow::ArrowFrameBuilder;

// ---------------------------------------------------------------------------
// Stores
// ---------------------------------------------------------------------------

/// What it is, the store, and what keeps it there.
type Kept = (&'static str, Arc<dyn Store>, Box<dyn std::any::Any>);

/// Every store there is to test against, each empty.
fn every_store() -> Vec<Kept> {
    let dir = tempfile::tempdir().unwrap();
    #[cfg_attr(not(feature = "bucket"), allow(unused_mut))]
    let mut stores: Vec<Kept> = vec![(
        "a directory",
        Arc::new(DirStore::open(dir.path()).unwrap()),
        Box::new(dir),
    )];
    #[cfg(feature = "bucket")]
    {
        use dagpane_connect::bucket::client::BucketClient;
        use dagpane_connect::snapshot::BucketStore;
        use fake_s3::Dialect;

        for (name, dialect, uri) in [
            ("a stand-in for S3", Dialect::S3, "s3://lake/prod/dash"),
            ("one for Google's", Dialect::Google, "gs://lake/prod/dash"),
            (
                "one for Azure's",
                Dialect::Azure,
                "abfss://lake@acmelake.dfs.core.windows.net/prod/dash",
            ),
        ] {
            let there = fake_s3::FakeS3::speaking(dialect);
            stores.push((name, Arc::new(bucket_at(&there, uri)), Box::new(there)));
        }
        // A prefix of this process's own: a store that is not a stand-in is shared, and outlives the
        // test.
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let mine = NEXT.fetch_add(1, Ordering::Relaxed);
        let mine = format!("dagpane-test/snapshot-store/{}-{mine}/", std::process::id());
        // Azure's own emulator, as `bucket_client.rs` says how to start.
        if let Ok(url) = std::env::var("DAGPANE_TEST_AZURE_URL") {
            let uri = format!("https://devstoreaccount1.blob.core.windows.net/{mine}");
            let client = BucketClient::new(&uri)
                .and_then(|c| c.with_endpoint(url))
                .and_then(|c| c.with_account_key_env("DAGPANE_TEST_AZURE_KEY"))
                .unwrap();
            stores.push((
                "Azure's emulator",
                Arc::new(BucketStore::over(client).unwrap()),
                Box::new(()),
            ));
        }
        match std::env::var("DAGPANE_TEST_S3_URL") {
            Ok(url) if !url.trim().is_empty() => {
                let uri = format!("s3://{mine}");
                let client = BucketClient::new(&uri).unwrap().with_endpoint(url).unwrap();
                // Signed, when there is something to sign with.
                let client = match std::env::var("AWS_ACCESS_KEY_ID") {
                    Ok(_) => client.with_ambient_credentials().unwrap(),
                    Err(_) => client,
                };
                let store: Arc<dyn Store> = Arc::new(BucketStore::over(client).unwrap());
                stores.push(("a real store", Arc::clone(&store), Box::new(Emptied(store))));
            }
            _ => assert!(
                std::env::var("DAGPANE_REQUIRE_S3").is_err(),
                "DAGPANE_REQUIRE_S3 is set but DAGPANE_TEST_S3_URL is not: this environment \
                 promised a store and there is none"
            ),
        }
    }
    stores
}

#[cfg(feature = "bucket")]
fn bucket_at(s3: &fake_s3::FakeS3, uri: &str) -> dagpane_connect::snapshot::BucketStore {
    let client = dagpane_connect::bucket::client::BucketClient::new(uri)
        .unwrap()
        .with_endpoint(s3.endpoint())
        .unwrap();
    dagpane_connect::snapshot::BucketStore::over(client).unwrap()
}

/// Leaves nothing behind in a store that others use.
#[cfg(feature = "bucket")]
struct Emptied(Arc<dyn Store>);

#[cfg(feature = "bucket")]
impl Drop for Emptied {
    fn drop(&mut self) {
        for key in ["orders", "events", "other"].map(SourceKey::of) {
            for dir in [key.dir(), StoreDir::workers()] {
                for listed in self.0.list(&dir).unwrap_or_default() {
                    let _ = self.0.delete(&dir.path(&listed.name).unwrap());
                }
            }
        }
    }
}

fn etag(put: Put) -> String {
    match put {
        Put::Stored { etag } => etag,
        Put::Lost => panic!("the write was lost"),
    }
}

#[test]
fn every_store_keeps_the_same_promises() {
    for (which, store, _keep) in every_store() {
        let key = SourceKey::of("orders");
        let status = key.status();
        let put = |bytes: &[u8], expect: Expect<'_>| store.put(&status, bytes, expect).unwrap();

        // Nothing yet, and nothing is not an error, to read, to list or to delete.
        assert_eq!(store.get(&status, 10).unwrap(), None, "{which}");
        assert_eq!(store.size(&status).unwrap(), None, "{which}");
        assert_eq!(store.list(&key.dir()).unwrap(), vec![], "{which}");
        store.delete(&status).unwrap();

        // Two writers of a new object: one wins, and the other is told.
        let first = etag(put(b"one", Expect::Absent));
        assert!(!first.is_empty(), "{which}");
        assert_eq!(put(b"two", Expect::Absent), Put::Lost, "{which}");
        let got = store.get(&status, 3).unwrap().unwrap();
        assert_eq!((got.bytes, &got.etag), (b"one".to_vec(), &first), "{which}");

        // Two writers replacing the one both read.
        let second = etag(put(b"three", Expect::Tag(&first)));
        assert_eq!(put(b"four", Expect::Tag(&first)), Put::Lost, "{which}");
        assert_eq!(
            store.get(&status, 100).unwrap().unwrap().bytes,
            b"three",
            "{which}"
        );
        // A store that gave no ETag cannot be held to one.
        etag(put(b"five", Expect::Tag("")));
        assert_eq!(put(b"six", Expect::Tag(&second)), Put::Lost, "{which}");
        etag(put(b"seven", Expect::Any));
        assert!(store.conditional_writes(), "{which}");

        // A limit is a limit, and what is exactly at it is within it.
        assert_eq!(store.get(&status, 5).unwrap().unwrap().bytes, b"seven");
        let over = store.get(&status, 4).unwrap_err();
        assert!(
            matches!(over, StoreError::TooLarge { .. }),
            "{which}: {over}"
        );
        assert_eq!(store.size(&status).unwrap(), Some(5), "{which}");

        // Listed by the names under the directory, at any depth, with lengths and times.
        let set = WorkerSet::of([(&key, Some(30))]);
        let ids = [WorkerId::new("a", 1), WorkerId::new("b", 2)];
        for id in &ids {
            store.put(&heartbeat(&set, id), b"", Expect::Any).unwrap();
        }
        let listed = store.list(&key.dir()).unwrap();
        assert_eq!(listed.len(), 1, "{which}");
        assert_eq!(
            (listed[0].name.as_str(), listed[0].bytes),
            ("status.json", 5)
        );
        assert!(
            listed[0].modified_unix_ms > 1_700_000_000_000,
            "{which}: {}",
            listed[0].modified_unix_ms
        );
        let beats = store.list(&StoreDir::workers()).unwrap();
        let whose: Vec<_> = beats
            .iter()
            .map(|beat| heartbeat_named(&beat.name).unwrap())
            .collect();
        assert_eq!(
            whose,
            ids.iter()
                .map(|id| (set.clone(), id.clone()))
                .collect::<Vec<_>>(),
            "{which}"
        );
        // What is listed can be read and deleted by the name it is listed under.
        let beat = StoreDir::workers().path(&beats[0].name).unwrap();
        assert_eq!(beat, heartbeat(&set, &ids[0]));
        assert_eq!(store.get(&beat, 0).unwrap().unwrap().bytes, b"");
        assert_eq!(store.size(&beat).unwrap(), Some(0), "{which}");
        store.delete(&beat).unwrap();
        assert_eq!(
            store.list(&StoreDir::workers()).unwrap().len(),
            1,
            "{which}"
        );

        // Deleted under a writer that meant to replace it: lost, like any other.
        let held = store.get(&status, 100).unwrap().unwrap().etag;
        store.delete(&status).unwrap();
        assert_eq!(put(b"eight", Expect::Tag(&held)), Put::Lost, "{which}");
        assert_eq!(store.get(&status, 100).unwrap(), None, "{which}");
    }
}

#[test]
fn a_later_write_is_dated_no_earlier_than_the_one_before_it() {
    for (which, store, _keep) in every_store() {
        let key = SourceKey::of("orders");
        let digest = frame_digest(&*table(&[]));
        for at in [1, 2] {
            let file = key.snapshot(&SnapshotFile::new(at, digest));
            store.put(&file, b"x", Expect::Any).unwrap();
        }
        let listed = store.list(&key.dir()).unwrap();
        assert_eq!(listed.len(), 2, "{which}");
        assert!(
            listed[0].modified_unix_ms <= listed[1].modified_unix_ms,
            "{which}: {listed:?}"
        );
    }
}

#[test]
fn a_file_being_written_is_never_listed_and_an_abandoned_one_is_swept() {
    let dir = tempfile::tempdir().unwrap();
    let store = DirStore::open(dir.path()).unwrap();
    let key = SourceKey::of("orders");
    store.put(&key.status(), b"{}", Expect::Any).unwrap();
    let source = dir.path().join(key.dir().as_str());
    let (old, new) = (source.join(".tmp-0ld"), source.join(".tmp-new"));
    for path in [&old, &new] {
        std::fs::write(path, b"half a sta").unwrap();
    }
    let ago = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 60 * 60);
    std::fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(ago)
        .unwrap();
    assert_eq!(store.list(&key.dir()).unwrap().len(), 1);
    store.put(&key.status(), b"{}\n", Expect::Any).unwrap();
    assert!(!old.exists(), "abandoned two hours ago");
    assert!(new.exists(), "somebody may be writing it");
    // And a write leaves none of its own, won or lost.
    std::fs::remove_file(&new).unwrap();
    assert_eq!(
        store.put(&key.status(), b"x", Expect::Absent).unwrap(),
        Put::Lost
    );
    assert_eq!(
        store.put(&key.status(), b"x", Expect::Tag("no")).unwrap(),
        Put::Lost
    );
    let names: Vec<_> = std::fs::read_dir(&source)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["status.json"]);
}

#[test]
fn of_many_writers_in_one_process_each_write_that_lands_replaced_what_it_read() {
    let dir = tempfile::tempdir().unwrap();
    let key = SourceKey::of("orders");
    let store = DirStore::open(dir.path()).unwrap();
    store.put(&key.status(), b"0", Expect::Absent).unwrap();
    // Each thread through a store of its own, as two parts of a process may hold them.
    let landed: u64 = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    let store = DirStore::open(dir.path()).unwrap();
                    let mut landed = 0;
                    for _ in 0..20 {
                        let got = store.get(&key.status(), 100).unwrap().unwrap();
                        let n: u64 = String::from_utf8(got.bytes).unwrap().parse().unwrap();
                        let next = (n + 1).to_string();
                        let put = store
                            .put(&key.status(), next.as_bytes(), Expect::Tag(&got.etag))
                            .unwrap();
                        landed += u64::from(put != Put::Lost);
                    }
                    landed
                })
            })
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).sum()
    });
    let last = store.get(&key.status(), 100).unwrap().unwrap().bytes;
    assert_eq!(String::from_utf8(last).unwrap(), landed.to_string());
}

#[test]
fn a_directory_that_went_away_is_not_a_store_with_nothing_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("mounted");
    std::fs::create_dir(&root).unwrap();
    let store = DirStore::open(&root).unwrap();
    std::fs::remove_dir(&root).unwrap();
    let key = SourceKey::of("orders");
    for error in [
        store.get(&key.status(), 10).unwrap_err(),
        store.size(&key.status()).unwrap_err(),
        store.list(&key.dir()).unwrap_err(),
        store.delete(&key.status()).unwrap_err(),
        store.put(&key.status(), b"x", Expect::Any).unwrap_err(),
    ] {
        assert!(error.is_retryable(), "{error}");
    }
    assert!(!root.exists(), "a write must not make another disk of it");
}

#[test]
fn a_store_is_opened_from_what_a_flag_says_or_refused_in_words() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_str().unwrap();
    let none = |_: &str| None;
    let plain = open_store_with(path, &none).unwrap();
    let slashed = open_store_with(&format!("{path}/"), &none).unwrap();
    assert_eq!(plain.describe(), format!("directory {path}"));
    assert_eq!(plain.describe(), slashed.describe());

    let file = dir.path().join("file");
    std::fs::write(&file, b"").unwrap();
    let missing = format!("{path}/missing");
    for (text, says) in [
        ("", "name a directory, or `s3://bucket/prefix`"),
        (" ", "name a directory, or `s3://bucket/prefix`"),
        (
            missing.as_str(),
            "there is no such directory; create it, or check that the volume is mounted",
        ),
        (
            file.to_str().unwrap(),
            "it is a file, and a store is a directory",
        ),
        ("s3:/lake/prod", "with two slashes"),
        ("S3://lake/prod", "write it in lower case"),
        ("GS://lake/prod", "write it in lower case, `gs://`"),
        (
            "r2://lake/prod",
            "`AWS_ENDPOINT_URL_S3` naming its endpoint",
        ),
        (
            "ftp://user:hunter2@host/lake?sig=hunter2",
            "a store is a directory, or `s3://bucket/prefix`",
        ),
    ] {
        let error = open_store_with(text, &none).unwrap_err();
        assert!(matches!(error, StoreError::Unusable { .. }), "{text}");
        let said = error.to_string();
        assert!(said.contains(says), "{text}: {said}");
        assert!(!said.contains("hunter2"), "{said}");
        assert!(matches!(
            SourceError::from(error),
            SourceError::Misconfigured { .. }
        ));
    }
}

#[cfg(not(feature = "bucket"))]
#[test]
fn a_build_that_reaches_no_bucket_says_what_to_build_with() {
    let error = open_store_with("s3://lake/prod", &|_| None).unwrap_err();
    assert!(!error.is_retryable());
    let said = error.to_string();
    assert!(said.contains("`cargo build --features bucket`"), "{said}");
}

#[cfg(feature = "bucket")]
#[test]
fn what_is_not_a_buckets_uri_is_refused_without_repeating_it() {
    use dagpane_connect::snapshot::BucketStore;
    for uri in [
        "key:hunter2@lake/prod",
        "key:hunter2@lake://prod?x",
        "hunter2://lake/prod?x",
    ] {
        let error = BucketStore::open(uri, &|_| None).unwrap_err();
        for said in [error.to_string(), format!("{error:?}")] {
            assert!(!said.contains("hunter2"), "{said}");
        }
    }
}

#[cfg(feature = "bucket")]
#[test]
fn a_bucket_is_configured_by_the_deployments_own_variables() {
    let open = |uri: &str, set: &[(&str, &str)]| {
        open_store_with(uri, &|name| {
            set.iter()
                .find(|(n, _)| *n == name)
                .map(|(_, value)| value.to_string())
        })
        .map(|store| store.describe())
    };
    let local = ("AWS_ENDPOINT_URL_S3", "http://127.0.0.1:9000");
    for (uri, set, describes) in [
        ("s3://lake/prod", &[][..], "bucket s3://lake/prod"),
        ("s3://lake/prod/", &[], "bucket s3://lake/prod"),
        ("s3://lake", &[], "bucket s3://lake/"),
        // Another cloud's, which AWS's variables say nothing of.
        (
            "gs://lake/prod/",
            &[("AWS_ENDPOINT_URL_S3", "http://127.0.0.1:9000")],
            "bucket gs://lake/prod",
        ),
        (
            "abfss://marts@acmelake.dfs.core.windows.net/prod/",
            &[("AWS_REGION", "eu-west-1")],
            "container https://acmelake.blob.core.windows.net/marts/prod",
        ),
        ("s3://lake/", &[], "bucket s3://lake/"),
        (
            "s3://lake/prod",
            &[local, ("AWS_ENDPOINT_URL", "https://other")],
            "bucket s3://lake/prod at http://127.0.0.1:9000",
        ),
        (
            "s3://lake/prod",
            &[
                ("AWS_ENDPOINT_URL_S3", ""),
                ("AWS_ENDPOINT_URL", "https://minio.internal/"),
            ],
            "bucket s3://lake/prod at https://minio.internal",
        ),
    ] {
        assert_eq!(open(uri, set).unwrap(), describes);
    }
    for (uri, set, says) in [
        (
            "s3://lake/prod",
            &[("AWS_ENDPOINT_URL", "http://minio.internal:9000")][..],
            "the endpoint in `AWS_ENDPOINT_URL`: credentials are not sent over plain http to another machine",
        ),
        ("s3://lake/prod", &[("AWS_ENDPOINT_URL_S3", "minio:9000")], "the endpoint in `AWS_ENDPOINT_URL_S3`"),
        ("s3://", &[], "is not a bucket name"),
        ("s3://La_ke/x", &[], "is not a bucket name"),
        ("s3://key:hunter2@lake/prod", &[], "carries no credentials"),
        ("gs://key:hunter2@lake/prod", &[], "carries no credentials"),
        (
            "abfss://key:hunter2@acmelake.dfs.core.windows.net/m",
            &[],
            "carries no credentials",
        ),
        ("https://acmelake.blob.core.windows.net/m?sig=hunter2", &[], "no `?` or `#`"),
        ("https://data.example.com/m", &[], "an Azure container is written"),
        ("s3://lake/prod?token=hunter2", &[], "no `?` or `#`"),
        ("s3://lake/a//b", &[], "a part of its prefix is empty"),
        ("s3://lake/../b", &[], "a part of its prefix is empty"),
    ] {
        let error = open(uri, set).unwrap_err();
        assert!(matches!(error, StoreError::Unusable { .. }), "{error}");
        let said = error.to_string();
        assert!(said.contains(says), "{uri}: {said}");
        assert!(!said.contains("hunter2"), "{said}");
    }
}

#[cfg(feature = "bucket")]
#[test]
fn a_bucket_says_whether_it_is_down_or_was_never_going_to_work() {
    let s3 = fake_s3::FakeS3::start();
    let store = bucket_at(&s3, "s3://lake/prod");
    let key = SourceKey::of("orders");
    s3.refuse(503, "slow down");
    let down = store.get(&key.status(), 10).unwrap_err();
    assert!(down.is_retryable(), "{down}");
    // Refused: maybe not there, to a reader that may not list.
    s3.refuse(403, "Access Denied");
    let denied = store.get(&key.status(), 10).unwrap_err();
    assert!(matches!(denied, StoreError::Denied { .. }), "{denied}");
    let write = store.put(&key.status(), b"x", Expect::Any).unwrap_err();
    assert!(matches!(write, StoreError::Unusable { .. }), "{write}");
    // `403` as well, and about nothing but the credentials.
    for (status, code) in [
        (403, "InvalidAccessKeyId"),
        (403, "SignatureDoesNotMatch"),
        (404, "NoSuchBucket"),
        (301, "PermanentRedirect"),
    ] {
        s3.refuse_as(status, code, "no");
        let error = store.get(&key.status(), 10).unwrap_err();
        assert!(matches!(error, StoreError::Unusable { .. }), "{error}");
        assert!(error.to_string().contains(code), "{error}");
        assert_eq!(
            status == 301,
            error.to_string().contains("set `AWS_REGION`")
        );
    }
    // Nobody is there at all.
    let client = dagpane_connect::bucket::client::BucketClient::new("s3://lake/prod")
        .unwrap()
        .with_endpoint("http://127.0.0.1:9")
        .unwrap();
    let nobody = dagpane_connect::snapshot::BucketStore::over(client).unwrap();
    let error = nobody.get(&key.status(), 10).unwrap_err();
    assert!(error.is_retryable(), "{error}");
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

type Columns<'a> = &'a [(&'a str, ColumnType, Vec<Value>)];

fn fill(mut into: Box<dyn FrameBuilder>, columns: Columns<'_>) -> Arc<dyn Frame> {
    for (name, ty, cells) in columns {
        let col = into.begin_column(name, *ty, ColumnHint::default());
        for cell in cells {
            match (ty, cell) {
                (ColumnType::Int, Value::Int { v }) => into.push_int(col, Some(*v)),
                (ColumnType::Int, _) => into.push_int(col, None),
                (ColumnType::Float, Value::Float { v }) => into.push_float(col, Some(*v)),
                (ColumnType::Float, _) => into.push_float(col, None),
                (ColumnType::Bool, Value::Bool { v }) => into.push_bool(col, Some(*v)),
                (ColumnType::Bool, _) => into.push_bool(col, None),
                (ColumnType::Text, Value::Text { v }) => into.push_text(col, Some(v)),
                (ColumnType::Text, _) => into.push_text(col, None),
            }
        }
    }
    into.finish()
}

fn table(columns: Columns<'_>) -> Arc<dyn Frame> {
    fill(Box::new(TableBuilder::new()), columns)
}

fn arrow(columns: Columns<'_>) -> Arc<dyn Frame> {
    fill(Box::new(ArrowFrameBuilder::new()), columns)
}

/// The rows of `columns` through a file, from and to each of the two backends: the digest of
/// what is loaded is the digest of what was held.
fn comes_back(what: &str, columns: Columns<'_>) {
    for held in [table(columns), arrow(columns)] {
        let file = encode(&*held).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(encode(&*held).unwrap(), file, "{what}: the same bytes");
        let builders: [Box<dyn FrameBuilder>; 2] = [
            Box::new(TableBuilder::new()),
            Box::new(ArrowFrameBuilder::new()),
        ];
        for builder in builders {
            let loaded = decode(file.clone(), held.rows() as u64, builder)
                .unwrap_or_else(|e| panic!("{what}: {e}"));
            assert_eq!(loaded.schema(), held.schema(), "{what}");
            assert_eq!(loaded.rows(), held.rows(), "{what}");
            assert_eq!(
                frame_digest(&*loaded),
                frame_digest(&*held),
                "{what}, from {} to {}",
                held.backend(),
                loaded.backend()
            );
        }
    }
    // Two backends, one set of rows, one file.
    assert_eq!(
        encode(&*table(columns)).unwrap(),
        encode(&*arrow(columns)).unwrap(),
        "{what}"
    );
}

fn text(v: &str) -> Value {
    Value::Text { v: v.to_string() }
}

#[test]
fn what_is_easy_to_lose_comes_back() {
    use ColumnType::{Bool, Float, Int, Text};
    comes_back("no columns at all", &[]);
    comes_back(
        "columns and no rows",
        &[
            ("id", Int, vec![]),
            ("at", Text, vec![]),
            ("x", Float, vec![]),
            ("ok", Bool, vec![]),
        ],
    );
    comes_back(
        "the ends of every type",
        &[
            (
                "int",
                Int,
                [i64::MIN, i64::MAX, 0, -1, (1 << 53) + 1]
                    .map(|v| Value::Int { v })
                    .to_vec(),
            ),
            (
                "float",
                Float,
                [
                    f64::NAN,
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    -0.0,
                    f64::MIN_POSITIVE / 2.0,
                ]
                .map(|v| Value::Float { v })
                .to_vec(),
            ),
            (
                "text",
                Text,
                vec![
                    text(""),
                    Value::Null,
                    text("null"),
                    text("\u{0}\n"),
                    text("007"),
                ],
            ),
            (
                "bool",
                Bool,
                vec![
                    Value::Bool { v: true },
                    Value::Null,
                    Value::Bool { v: false },
                    Value::Null,
                    Value::Bool { v: true },
                ],
            ),
        ],
    );
    // Nothing in any row says what type a column of nulls is, but the file does.
    let nulls = || vec![Value::Null; 3];
    comes_back(
        "nothing but nulls",
        &[
            ("i", Int, nulls()),
            ("f", Float, nulls()),
            ("t", Text, nulls()),
            ("b", Bool, nulls()),
        ],
    );
    // Text that a reader of text would take for something else.
    comes_back(
        "text that looks like numbers and dates",
        &[(
            "zip",
            Text,
            vec![text("01234"), text("2026-01-01"), text("true")],
        )],
    );
    let one = || vec![Value::Int { v: 1 }];
    comes_back(
        "names nobody planned for",
        &[
            ("\u{5730}\u{57df} \u{1f30d}", Int, one()),
            ("after.id", Int, one()),
            ("", Int, one()),
            ("a\nb", Int, one()),
            ("list.element", Int, one()),
            ("A", Int, one()),
            ("a", Int, one()),
        ],
    );
}

/// xorshift64*: the frames are the same ones on every run, so one that fails can be looked at.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn cell(&mut self, ty: ColumnType, distinct: u64) -> Value {
        if self.below(5) == 0 {
            return Value::Null;
        }
        match ty {
            ColumnType::Int => Value::Int {
                v: match self.below(3) {
                    0 => self.next() as i64,
                    _ => self.below(distinct) as i64 - 5,
                },
            },
            ColumnType::Float => Value::Float {
                v: match self.below(4) {
                    // Any bits at all: subnormals, and NaNs of every payload and sign.
                    0 => f64::from_bits(self.next()),
                    1 => f64::NAN,
                    _ => self.below(distinct) as f64 / 7.0,
                },
            },
            ColumnType::Bool => Value::Bool {
                v: self.below(2) == 0,
            },
            ColumnType::Text => {
                const LETTERS: [&str; 8] =
                    ["a", "\u{e9}", "\u{1f980}", " ", "\"", "\0", "7", "\u{202e}"];
                let word = self.below(distinct);
                text(
                    &(0..word % 11)
                        .map(|i| LETTERS[((word >> i) % 8) as usize])
                        .collect::<String>(),
                )
            }
        }
    }
}

#[test]
fn random_frames_come_back_with_the_digest_they_had() {
    const TYPES: [ColumnType; 4] = [
        ColumnType::Int,
        ColumnType::Float,
        ColumnType::Text,
        ColumnType::Bool,
    ];
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    for round in 0..150 {
        let rows = match random.below(10) {
            0 => 0,
            // Across a batch, of the writer's and of the reader's.
            1 => 8190 + random.below(6),
            _ => random.below(200),
        };
        let names: Vec<String> = (0..random.below(8)).map(|c| format!("c{c}")).collect();
        let columns: Vec<_> = names
            .iter()
            .map(|name| {
                let ty = TYPES[random.below(4) as usize];
                // Few distinct values to be kept as a dictionary, or many not to be.
                let distinct = [2, 40, 1 << 40][random.below(3) as usize];
                let cells = (0..rows).map(|_| random.cell(ty, distinct)).collect();
                (name.as_str(), ty, cells)
            })
            .collect();
        comes_back(&format!("round {round}"), &columns);
    }
}

#[test]
fn a_wide_table_comes_back() {
    let names: Vec<String> = (0..3000).map(|c| format!("column number {c}")).collect();
    let columns: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(c, name)| match c % 2 {
            0 => (
                name.as_str(),
                ColumnType::Text,
                vec![text(name), Value::Null],
            ),
            _ => (
                name.as_str(),
                ColumnType::Int,
                vec![Value::Int { v: c as i64 }, Value::Null],
            ),
        })
        .collect();
    comes_back("three thousand columns", &columns);
}

#[test]
fn long_texts_come_back_a_few_at_a_time() {
    // A hundred of a megabyte are past every page and batch limit there is, and past a row
    // group's; one of twenty is past them alone.
    let long: Vec<Value> = (0..100u8)
        .map(|i| text(&char::from(b'a' + i % 26).to_string().repeat(1 << 20)))
        .chain([Value::Null, text(&"\u{e9}".repeat(10 << 20)), text("")])
        .collect();
    let held = arrow(&[("body", ColumnType::Text, long)]);
    let file = encode(&*held).unwrap();
    let loaded = decode(file, held.rows() as u64, Box::new(ArrowFrameBuilder::new())).unwrap();
    assert_eq!(frame_digest(&*loaded), frame_digest(&*held));
}

/// `rows` rows of an order table: a label that repeats, a text that never does, a null here and
/// there.
fn many(rows: usize) -> Arc<dyn Frame> {
    let mut into: Box<dyn FrameBuilder> = Box::new(ArrowFrameBuilder::new());
    let hint = ColumnHint {
        rows: Some(rows),
        ..ColumnHint::default()
    };
    let id = into.begin_column("id", ColumnType::Int, hint);
    let region = into.begin_column("region", ColumnType::Text, hint);
    let amount = into.begin_column("amount", ColumnType::Float, hint);
    let note = into.begin_column("note", ColumnType::Text, hint);
    for row in 0..rows {
        into.push_int(id, Some(row as i64));
        into.push_text(region, Some(["north", "south", "east", "west"][row % 4]));
        into.push_float(amount, (row % 13 != 0).then_some(row as f64 / 3.0));
        into.push_text(note, Some(&format!("order {row}")));
    }
    into.finish()
}

#[test]
fn more_rows_than_a_source_may_hold_unasked_come_back() {
    // Past the reader's own default of a million: a snapshot's limits are its status's, since the
    // manifest that raised them did so on the worker.
    let held = many(1_000_001);
    let file = encode(&*held).unwrap();
    let builder = || Box::new(ArrowFrameBuilder::new());
    let refused = decode(file.clone(), 1_000_000, builder()).unwrap_err();
    assert!(refused.to_string().contains("1000001"), "{refused}");
    let loaded = decode(file, 1_000_001, builder()).unwrap();
    assert_eq!(frame_digest(&*loaded), frame_digest(&*held));
}

/// A golden file: its bytes are not a promise between releases, and its rows are. Whoever changes
/// the writer finds out here that every snapshot will be written once more after the upgrade, and
/// whoever changes the engine's digest, that every one will be.
#[test]
fn rows_have_the_digest_that_a_status_written_by_another_release_says() {
    let frame = table(&[
        (
            "id",
            ColumnType::Int,
            vec![Value::Int { v: 1 }, Value::Int { v: 2 }, Value::Null],
        ),
        (
            "region",
            ColumnType::Text,
            vec![text("north"), Value::Null, text("")],
        ),
        (
            "amount",
            ColumnType::Float,
            vec![
                Value::Float { v: 0.5 },
                Value::Float { v: f64::NAN },
                Value::Null,
            ],
        ),
        (
            "ok",
            ColumnType::Bool,
            vec![
                Value::Bool { v: true },
                Value::Bool { v: false },
                Value::Null,
            ],
        ),
    ]);
    assert_eq!(
        frame_digest(&*frame).to_hex(),
        "1040ce833ca146761bbfeb0a15de33d3"
    );
    let file = encode(&*frame).unwrap();
    let whole = String::from_utf8_lossy(&file).into_owned();
    assert!(whole.contains("dagpane"));
    assert!(
        !whole.contains("ARROW:schema") && !whole.contains("parquet-rs"),
        "neither the writer's version nor its schema is in the file"
    );
}

/// What is in `fixtures/snapshot.v1.parquet`: every type, a null and the odd values of each, a text
/// that repeats and one that does not, and a column with nothing in it.
fn of_the_first_release() -> Arc<dyn Frame> {
    let some = |n: i64, cell: Value| if n % 7 == 3 { Value::Null } else { cell };
    let ids = [i64::MIN, i64::MAX, -1, 0];
    let amounts = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.0, 0.1];
    let column = |cell: &dyn Fn(i64) -> Value| (0..40).map(cell).collect::<Vec<_>>();
    table(&[
        (
            "id",
            ColumnType::Int,
            column(&|n| Value::Int {
                v: ids.get(n as usize).copied().unwrap_or(n * 1000),
            }),
        ),
        (
            "region",
            ColumnType::Text,
            column(&|n| some(n, text(["north", "s\u{fc}d", "", "east"][n as usize % 4]))),
        ),
        (
            "note",
            ColumnType::Text,
            column(&|n| some(n, text(&format!("order {n}\n\u{1f600}")))),
        ),
        (
            "amount",
            ColumnType::Float,
            column(&|n| {
                let v = amounts.get(n as usize).copied().unwrap_or(n as f64 / 3.0);
                some(n + 4, Value::Float { v })
            }),
        ),
        (
            "paid",
            ColumnType::Bool,
            column(&|n| some(n, Value::Bool { v: n % 3 == 0 })),
        ),
        ("refunded", ColumnType::Int, column(&|_| Value::Null)),
    ])
}

/// A file that 0.5.0 wrote, by `encode` of the rows above, and that no release since has written
/// again. A replica reads what a worker of another release left in the store, and a writer and a
/// reader that change together agree with each other whatever that file holds. One that writes
/// another kind of file adds its own beside this one, which stays readable for as long as the
/// store's paths say `v1`.
#[test]
fn a_snapshot_written_by_the_first_release_is_read_as_it_was() {
    let file = include_bytes!("fixtures/snapshot.v1.parquet");
    let expected = of_the_first_release();
    let builders: [Box<dyn FrameBuilder>; 2] = [
        Box::new(TableBuilder::new()),
        Box::new(ArrowFrameBuilder::new()),
    ];
    for into in builders {
        let read = decode(file.to_vec(), 40, into).unwrap();
        assert_eq!(read.schema(), expected.schema());
        assert_eq!(read.rows(), 40);
        for row in 0..40 {
            // By what each prints: a NaN is not equal to itself.
            let cells = |frame: &dyn Frame| format!("{:?}", frame.row(row));
            assert_eq!(cells(&*read), cells(&*expected), "row {row}");
        }
        // The digest its status has, by which a worker of this release knows the rows for the same.
        assert_eq!(
            frame_digest(&*read).to_hex(),
            "a5ef62f2190f3ddfc52d6059dddd12d3"
        );
    }
}

// ---------------------------------------------------------------------------
// The source
// ---------------------------------------------------------------------------

const AT: u64 = 1_794_636_720_000;

/// A worker, as far as a test needs one: it publishes what it is told to.
struct Worker {
    store: Arc<dyn Store>,
    key: SourceKey,
}

fn rows(n: i64) -> Arc<dyn Frame> {
    arrow(&[
        (
            "id",
            ColumnType::Int,
            (0..n).map(|v| Value::Int { v }).collect(),
        ),
        (
            "zip",
            ColumnType::Text,
            (0..n).map(|v| text(&format!("0{v}"))).collect(),
        ),
    ])
}

fn label(version: &str) -> Label {
    Label {
        table: Some("marts/orders".into()),
        version: Some(version.into()),
        withdrawn: false,
        made_unix_ms: Some(AT - 1000),
    }
}

impl Worker {
    fn status(&self) -> Status {
        read_status(&*self.store, &self.key)
            .unwrap()
            .status
            .unwrap_or_else(|| Status {
                source: "orders".into(),
                from: "query on postgres://db:5432/sales".into(),
                worker: WorkerId::new("worker", 7).to_string(),
                dagpane: "0.5.0".into(),
                every_secs: Some(30),
                checked_unix_ms: 0,
                expect_by_unix_ms: Some(AT + 240_000),
                snapshot: None,
                failing: None,
            })
    }

    fn write(&self, status: &Status) {
        etag(write_status(&*self.store, &self.key, status, Expect::Any).unwrap());
    }

    fn publish(&self, frame: &dyn Frame, label: Option<&Label>, at: u64) -> SnapshotFile {
        let snapshot = write_snapshot(
            &*self.store,
            &self.key,
            frame,
            frame_digest(frame),
            label,
            at,
        )
        .unwrap();
        let file = snapshot.file;
        self.write(&Status {
            checked_unix_ms: at,
            snapshot: Some(snapshot),
            failing: None,
            ..self.status()
        });
        file
    }

    fn fail(&self, error: &SourceError, since: u64) {
        self.write(&Status {
            failing: Some(Failing::new(error, since)),
            ..self.status()
        });
    }
}

/// A worker and a reader of one source in `store`, and the reader's clock.
fn pair(store: &Arc<dyn Store>) -> (Worker, PublishedSource, Arc<AtomicU64>) {
    let key = SourceKey::of("orders");
    let now = Arc::new(AtomicU64::new(AT));
    let clock = Arc::clone(&now);
    let source = Published::new(Arc::clone(store))
        .with_clock(Arc::new(move || clock.load(Ordering::SeqCst)))
        .source("orders", key.clone());
    let worker = Worker {
        store: Arc::clone(store),
        key,
    };
    (worker, source, now)
}

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(ArrowFrameBuilder::new())
}

fn unreachable(reason: &str) -> SourceError {
    SourceError::Unreachable {
        source: "query on postgres://db:5432/sales".into(),
        reason: reason.into(),
    }
}

#[test]
fn a_replica_reads_what_a_worker_published_and_reads_it_again_only_when_it_moved() {
    for (which, store, _keep) in every_store() {
        let (worker, source, _) = pair(&store);
        assert_eq!(source.upstream(), None, "{which}: nobody has looked");
        worker.publish(&*rows(3), Some(&label("v1")), AT - 500);
        let first = source.version().unwrap();
        assert!(first.is_known());
        let loaded = source.load_labelled(builder()).unwrap();
        assert_eq!(
            frame_digest(&*loaded.frame),
            frame_digest(&*rows(3)),
            "{which}"
        );
        assert_eq!(loaded.label, Some(label("v1")), "{which}");
        assert_eq!(source.schema().unwrap(), rows(3).schema(), "{which}");
        let upstream = source.upstream().unwrap();
        assert_eq!(
            (
                upstream.read_unix_ms,
                upstream.checked_unix_ms,
                upstream.failing
            ),
            (Some(AT - 500), Some(AT - 500), None),
            "{which}"
        );

        // The same rows and label, read again from the origin and even published again: nothing
        // for a replica to load.
        worker.publish(&*rows(3), Some(&label("v1")), AT - 400);
        assert_eq!(source.version().unwrap(), first, "{which}");
        // Another label is another version, of the same rows; and other rows are one.
        worker.publish(&*rows(3), Some(&label("v2")), AT - 300);
        let relabelled = source.version().unwrap();
        assert_ne!(relabelled, first, "{which}");
        worker.publish(&*rows(4), Some(&label("v2")), AT - 200);
        assert_ne!(source.version().unwrap(), relabelled, "{which}");
        assert_eq!(source.load(builder()).unwrap().rows(), 4, "{which}");
    }
}

#[test]
fn an_origin_that_fails_neither_stops_a_newer_snapshot_nor_goes_unsaid() {
    for (which, store, _keep) in every_store() {
        let (worker, source, _) = pair(&store);
        worker.publish(&*rows(3), None, AT - 5000);
        let held = source.version().unwrap();
        worker.fail(&unreachable("connection refused"), AT - 4000);
        // Unchanged rows, and what is wrong: two answers to two questions.
        assert_eq!(source.version().unwrap(), held, "{which}");
        let failing = source.upstream().unwrap().failing.unwrap();
        assert_eq!(failing.since_unix_ms, AT - 4000, "{which}");
        assert_eq!(failing.error, unreachable("connection refused"), "{which}");

        // Rows this replica never saw, published before the origin went down.
        let published = worker.publish(&*rows(5), None, AT - 3000);
        worker.fail(&unreachable("connection refused"), AT - 2000);
        assert_ne!(source.version().unwrap(), held, "{which}");
        assert_eq!(source.load(builder()).unwrap().rows(), 5, "{which}");
        let upstream = source.upstream().unwrap();
        assert_eq!(
            upstream.read_unix_ms,
            Some(published.read_unix_ms()),
            "{which}"
        );
        assert_eq!(
            upstream.failing.unwrap().since_unix_ms,
            AT - 2000,
            "{which}"
        );

        // And over.
        worker.publish(&*rows(5), None, AT - 1000);
        source.version().unwrap();
        assert_eq!(source.upstream().unwrap().failing, None, "{which}");
    }
}

#[test]
fn a_worker_that_went_quiet_is_said_before_whatever_it_said_last() {
    let (_, store, _keep) = every_store().remove(0);
    let (worker, source, now) = pair(&store);
    worker.publish(&*rows(3), None, AT);
    worker.fail(&unreachable("connection refused"), AT + 1000);
    source.version().unwrap();
    // Up to the moment it said to expect it by, it is taken at its word.
    now.store(AT + 240_000, Ordering::SeqCst);
    let failing = source.upstream().unwrap().failing.unwrap();
    assert_eq!(failing.error, unreachable("connection refused"));
    // A moment later, and with no read of the store in between.
    now.store(AT + 240_001, Ordering::SeqCst);
    let failing = source.upstream().unwrap().failing.unwrap();
    assert_eq!(failing.since_unix_ms, AT);
    assert_eq!(
        failing.error,
        unreachable(
            "no worker has checked it since 2026-11-14 06:12:00 UTC; is `dagpane worker` running \
             with this manifest?"
        )
    );
    // The rows are as good as they were.
    source.version().unwrap();
    assert_eq!(source.load(builder()).unwrap().rows(), 3);

    // One that is read once is never late.
    worker.write(&Status {
        expect_by_unix_ms: None,
        every_secs: None,
        failing: None,
        ..worker.status()
    });
    source.version().unwrap();
    now.store(u64::MAX, Ordering::SeqCst);
    assert_eq!(source.upstream().unwrap().failing, None);
}

#[test]
fn a_source_nobody_has_published_says_what_to_start() {
    for (which, store, _keep) in every_store() {
        let (worker, source, _) = pair(&store);
        let place = format!("key {}, in {}", source.key(), store.describe());
        let expected = SourceError::Unreachable {
            source: format!("snapshots in {}", store.describe()),
            reason: format!(
                "no worker has published `orders` as this manifest describes it yet ({place}); \
                 start `dagpane worker` with this manifest and the same `--snapshots`"
            ),
        };
        assert_eq!(source.version().unwrap_err(), expected, "{which}");
        assert_eq!(source.load(builder()).unwrap_err(), expected, "{which}");
        assert_eq!(source.schema().unwrap_err(), expected, "{which}");
        assert_eq!(source.upstream(), None, "{which}");

        // What is there and is no status is no status.
        store
            .put(&worker.key.status(), b"<html>", Expect::Any)
            .unwrap();
        assert_eq!(source.version().unwrap_err(), expected, "{which}");
        let long = vec![b' '; 300 * 1024];
        store.put(&worker.key.status(), &long, Expect::Any).unwrap();
        assert_eq!(source.version().unwrap_err(), expected, "{which}");
        // Which a worker writes over, whatever it is.
        let read = read_status(&*store, &worker.key).unwrap();
        assert_eq!(read.status, None);
        etag(write_status(&*store, &worker.key, &worker.status(), read.expect()).unwrap());

        // A worker is at it, and then has tried and failed.
        let error = source.version().unwrap_err();
        assert!(error.is_retryable(), "{which}");
        assert!(
            error
                .to_string()
                .contains("a worker is reading `orders` for the first time"),
            "{error}"
        );
        worker.fail(
            &SourceError::Misconfigured {
                source: String::new(),
                reason: "permission denied for table orders".into(),
            },
            AT,
        );
        let error = source.version().unwrap_err();
        // To be waited out, whatever the worker makes of it: nothing here can mend it.
        assert!(error.is_retryable(), "{which}");
        assert!(
            error
                .to_string()
                .contains("permission denied for table orders"),
            "{error}"
        );
        assert!(source.upstream().unwrap().failing.is_some(), "{which}");
    }
}

/// A store in whose way something can be put.
struct Meddled {
    inner: Arc<dyn Store>,
    /// Run once, before the next read of a snapshot's file.
    before_file: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
    gets: AtomicU64,
}

impl std::fmt::Debug for Meddled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Meddled")
    }
}

impl Store for Meddled {
    fn describe(&self) -> String {
        self.inner.describe()
    }
    fn get(
        &self,
        path: &dagpane_connect::snapshot::StorePath,
        limit: u64,
    ) -> Result<Option<dagpane_connect::snapshot::Got>, StoreError> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        if path.name().ends_with(".parquet") {
            let first = self.before_file.lock().unwrap().take();
            if let Some(first) = first {
                first();
            }
        }
        self.inner.get(path, limit)
    }
    fn size(&self, path: &dagpane_connect::snapshot::StorePath) -> Result<Option<u64>, StoreError> {
        self.inner.size(path)
    }
    fn put(
        &self,
        path: &dagpane_connect::snapshot::StorePath,
        bytes: &[u8],
        expect: Expect<'_>,
    ) -> Result<Put, StoreError> {
        self.inner.put(path, bytes, expect)
    }
    fn delete(&self, path: &dagpane_connect::snapshot::StorePath) -> Result<(), StoreError> {
        self.inner.delete(path)
    }
    fn list(&self, dir: &StoreDir) -> Result<Vec<dagpane_connect::snapshot::Listed>, StoreError> {
        self.inner.list(dir)
    }
}

fn meddled() -> (Arc<Meddled>, Arc<dyn Store>, Box<dyn std::any::Any>) {
    let (_, inner, keep) = every_store().remove(0);
    let meddled = Arc::new(Meddled {
        inner,
        before_file: std::sync::Mutex::default(),
        gets: AtomicU64::new(0),
    });
    (Arc::clone(&meddled), meddled, keep)
}

#[test]
fn a_check_and_its_load_read_the_status_once_and_the_file_once() {
    let (meddled, store, _keep) = meddled();
    let (worker, source, _) = pair(&store);
    worker.publish(&*rows(3), None, AT);
    meddled.gets.store(0, Ordering::SeqCst);
    source.version().unwrap();
    assert_eq!(meddled.gets.load(Ordering::SeqCst), 1);
    source.load(builder()).unwrap();
    assert_eq!(meddled.gets.load(Ordering::SeqCst), 2);
    // A load that follows no check asks for itself.
    source.load(builder()).unwrap();
    assert_eq!(meddled.gets.load(Ordering::SeqCst), 4);
}

#[test]
fn a_load_never_takes_the_status_another_thread_was_answered_with() {
    let (_, store, _keep) = meddled();
    let (worker, source, _) = pair(&store);
    worker.publish(&*rows(3), None, AT);
    std::thread::scope(|scope| {
        scope.spawn(|| source.version().unwrap()).join().unwrap();
    });
    worker.publish(&*rows(4), None, AT + 1);
    assert_eq!(source.load(builder()).unwrap().rows(), 4);
}

#[test]
fn a_file_replaced_and_swept_under_a_reader_is_looked_for_again_once() {
    let (meddled, store, _keep) = meddled();
    let (worker, source, _) = pair(&store);
    let first = worker.publish(&*rows(3), Some(&label("v1")), AT);
    source.version().unwrap();
    // Published and swept between a reader's status and its file.
    let other = Worker {
        store: Arc::clone(&meddled.inner),
        key: worker.key.clone(),
    };
    *meddled.before_file.lock().unwrap() = Some(Box::new(move || {
        other.publish(&*rows(4), Some(&label("v2")), AT + 1);
        other.store.delete(&other.key.snapshot(&first)).unwrap();
    }));
    let loaded = source.load_labelled(builder()).unwrap();
    assert_eq!(loaded.frame.rows(), 4);
    assert_eq!(loaded.label, Some(label("v2")), "of the rows it is with");
    assert_eq!(source.upstream().unwrap().read_unix_ms, Some(AT + 1));

    // One that is simply gone: said, and worth trying again.
    let second = worker.status().snapshot.unwrap().file;
    store.delete(&worker.key.snapshot(&second)).unwrap();
    let error = source.load(builder()).unwrap_err();
    assert!(error.is_retryable(), "{error}");
    assert!(error.to_string().contains(&second.to_string()), "{error}");
}

/// What a replica asks before it starts, and a worker of a source it does not read just now.
#[test]
fn rows_are_there_when_their_file_is_and_a_look_reads_none_of_them() {
    for (which, store, _keep) in every_store() {
        let (worker, source, _) = pair(&store);
        let error = source.look().unwrap_err().to_string();
        assert!(
            error.contains("no worker has published"),
            "{which}: {error}"
        );
        let file = worker.publish(&*rows(3), None, AT);
        source.look().unwrap();

        // Cut short, or gone: another file will be there once a worker has seen it.
        let path = worker.key.snapshot(&file);
        store.put(&path, b"PAR1", Expect::Any).unwrap();
        let error = source.look().unwrap_err();
        assert!(error.is_retryable(), "{which}: {error}");
        assert!(error.to_string().contains("not whole in the store"));
        store.delete(&path).unwrap();
        let error = source.look().unwrap_err();
        assert!(error.is_retryable(), "{which}: {error}");
        let said = format!("its status names `{file}`, which is not in the store");
        assert!(error.to_string().contains(&said), "{which}: {error}");
    }
}

#[cfg(feature = "bucket")]
#[test]
fn a_reader_that_may_not_list_waits_for_rows_that_are_gone_and_finds_the_ones_that_are_not() {
    let s3 = fake_s3::FakeS3::start();
    let store: Arc<dyn Store> = Arc::new(bucket_at(&s3, "s3://lake/prod"));
    let (worker, source, _) = pair(&store);
    let file = worker.publish(&*rows(3), None, AT);
    s3.hide_absence();
    source.look().unwrap();
    let status = store.size(&worker.key.status()).unwrap().unwrap();
    assert_eq!(s3.sent(), status, "the status, and no byte of the rows");

    store.delete(&worker.key.snapshot(&file)).unwrap();
    let error = source.look().unwrap_err();
    assert!(error.is_retryable(), "{error}");
    let said = error.to_string();
    let both = format!("`{file}` is gone, or this process may not read it: ");
    assert!(said.contains(&both) && said.contains("HTTP 403"), "{said}");
}

#[test]
fn a_file_that_is_not_what_its_status_says_is_refused() {
    let (_, store, _keep) = meddled();
    let (worker, source, _) = pair(&store);
    let file = worker.publish(&*rows(3), None, AT);
    let path = worker.key.snapshot(&file);
    let whole = store.get(&path, u64::MAX).unwrap().unwrap().bytes;
    for (bytes, says) in [
        (
            whole[..whole.len() - 1].to_vec(),
            "bytes, and its status says",
        ),
        (
            [&whole[..], b"x"].concat(),
            "holds more bytes, and its status says",
        ),
        (vec![0; whole.len()], "not readable as Parquet"),
    ] {
        store.put(&path, &bytes, Expect::Any).unwrap();
        let error = source.load(builder()).unwrap_err();
        assert!(matches!(error, SourceError::Unreadable { .. }), "{error}");
        assert!(error.to_string().contains(says), "{error}");
    }
    store.put(&path, &whole, Expect::Any).unwrap();
    let mut status = worker.status();
    status.snapshot.as_mut().unwrap().rows = 4;
    worker.write(&status);
    let error = source.load(builder()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("holds 3 rows, and its status says 4"),
        "{error}"
    );
    // Fewer than there are: refused before they are read.
    status.snapshot.as_mut().unwrap().rows = 2;
    worker.write(&status);
    source.load(builder()).unwrap_err();
}

#[cfg(feature = "bucket")]
#[test]
fn a_reader_that_may_not_list_is_told_both_things_a_refusal_may_mean() {
    let s3 = fake_s3::FakeS3::start();
    let store: Arc<dyn Store> = Arc::new(bucket_at(&s3, "s3://lake/prod"));
    let (_, source, _) = pair(&store);
    s3.refuse(403, "Access Denied");
    let error = source.version().unwrap_err();
    assert!(error.is_retryable(), "a new store is waited for: {error}");
    let said = error.to_string();
    assert!(
        said.contains("`orders` is not published yet, or this process may not read it (key "),
        "{said}"
    );
    assert!(said.contains("AccessDenied"), "{said}");
}

/// Everything the store and the pages show of an origin comes from [`Source::describe`] and
/// [`SourceError`]; this holds both to it, with the sources whose addresses carry secrets.
#[cfg(all(feature = "http", feature = "sql"))]
#[test]
fn a_status_holds_no_secret_of_the_origin_it_is_about() {
    use dagpane_connect::{HttpSource, SqlSource};

    // Nobody listens on either, and neither error may say more than that.
    let sources: Vec<Box<dyn Source>> = vec![
        Box::new(
            SqlSource::new(
                "postgres://app:hunter2@127.0.0.1:9/sales?connect_timeout=1",
                "select 1",
            )
            .unwrap(),
        ),
        Box::new(
            SqlSource::new(
                "host=127.0.0.1 port=9 user=app password='hunter2 hunter2' dbname=sales",
                "select 1",
            )
            .unwrap(),
        ),
        Box::new(HttpSource::new("http://127.0.0.1:9/export.csv?token=hunter2").unwrap()),
    ];
    let (_, store, _keep) = every_store().remove(0);
    let (worker, reader, now) = pair(&store);
    for source in sources {
        let error = source.version().unwrap_err();
        let status = Status {
            from: source.describe(),
            failing: Some(Failing::new(&error, AT)),
            ..worker.status()
        };
        let json = String::from_utf8(status.to_json()).unwrap();
        assert!(json.contains("127.0.0.1:9"), "{json}");
        worker.write(&status);
        let mut said = format!("{json}{:?}", reader.version().unwrap_err());
        for at in [AT, u64::MAX] {
            now.store(at, Ordering::SeqCst);
            said += &format!("{:?}{reader:?}", reader.upstream().unwrap());
        }
        assert!(
            !said.contains("hunter2") && !said.contains("token"),
            "{said}"
        );
    }
}
