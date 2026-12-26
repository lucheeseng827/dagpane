//! An app compiled over what a worker published, beside the same app over its origins: the same
//! rows, order, types and label, a refresh that reads the next publish, and a key that is the same
//! for one source wherever it is written and never the same for two.
//!
//! The worker is played by what a worker is made of — a [`SourceReader`] over the manifest's own
//! entry, and a store — with the origin's text handed to it in place of a network.

#![cfg(feature = "snapshots")]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use dagpane_app::manifest::{parse, read_source, text_source, Manifest, SourceSpec};
use dagpane_app::refresh::{read, RefreshOutcome, SourceRefresh};
use dagpane_app::snapshot::{
    read_status, write_snapshot, write_status, DirStore, Expect, Failing, Published, SourceKey,
    Status, Store,
};
use dagpane_app::source::{
    every_secs, is_pulled, published_source, source_key, starts_without_rows,
};
use dagpane_app::{
    compile_with, source_builder, App, AppSession, Held, Label, Loaded, ReadError, Source,
    SourceError, SourceReader, Sources, Version,
};
use dagpane_core::frame::{frame_digest, Frame, FrameBuilder};
use dagpane_core::{ColumnType, Digest, Value};

const AT: u64 = 1_794_636_720_000;

/// An origin's text, with the label its answer carried.
#[derive(Debug)]
struct Labelled(Arc<dyn Source>, Option<Label>);

impl Source for Labelled {
    fn describe(&self) -> String {
        "url https://api.example/orders".into()
    }
    fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
        self.0.schema()
    }
    fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
        self.0.load(into)
    }
    fn load_labelled(&self, into: Box<dyn FrameBuilder>) -> Result<Loaded, SourceError> {
        Ok(Loaded {
            frame: self.0.load(into)?,
            label: self.1.clone(),
        })
    }
    fn version(&self) -> Result<Version, SourceError> {
        self.0.version()
    }
}

fn label(version: &str) -> Label {
    Label {
        table: Some("marts/orders".into()),
        version: Some(version.into()),
        ..Label::default()
    }
}

/// `spec`'s rows when its origin answers `text`, read by whatever `spec` says of them.
fn origin(spec: &SourceSpec, text: &str, label: Option<Label>) -> Arc<dyn Source> {
    let rows = read_source(spec, |spec| Ok(Arc::new(text_source(spec, text)?))).unwrap();
    Arc::new(Labelled(rows, label))
}

/// A directory of the app's own files, a store, and the clock its readers are told the time by.
struct Deployment {
    app: tempfile::TempDir,
    _snapshots: tempfile::TempDir,
    store: Arc<dyn Store>,
    now: Arc<AtomicU64>,
}

impl Deployment {
    fn new() -> Deployment {
        let snapshots = tempfile::tempdir().unwrap();
        Deployment {
            app: tempfile::tempdir().unwrap(),
            store: Arc::new(DirStore::open(snapshots.path()).unwrap()),
            _snapshots: snapshots,
            now: Arc::new(AtomicU64::new(AT)),
        }
    }

    fn published(&self) -> Published {
        let now = Arc::clone(&self.now);
        Published::new(Arc::clone(&self.store))
            .with_clock(Arc::new(move || now.load(Ordering::SeqCst)))
    }

    /// The app a replica holds.
    fn replica(&self, manifest: &Manifest) -> Result<App, String> {
        compile_with(
            manifest,
            Sources::Published {
                base_dir: self.app.path(),
                published: &self.published(),
            },
        )
        .map_err(|e| e.to_string())
    }

    /// The app over its origins.
    fn direct(&self, manifest: &Manifest, source: Arc<dyn Source>) -> App {
        let sources = BTreeMap::from([(manifest.source[0].name.clone(), source)]);
        compile_with(
            manifest,
            Sources::Bound {
                sources: &sources,
                renderers: &BTreeMap::new(),
            },
        )
        .unwrap()
    }

    fn status(&self, spec: &SourceSpec) -> Status {
        read_status(&*self.store, &source_key(spec).unwrap())
            .unwrap()
            .status
            .unwrap_or_else(|| {
                Status::parse(
                    br#"{"source":"orders","from":"url https://api.example/orders","every_secs":60}"#,
                )
                .unwrap()
            })
    }

    fn write(&self, spec: &SourceSpec, status: &Status) {
        write_status(
            &*self.store,
            &source_key(spec).unwrap(),
            status,
            Expect::Any,
        )
        .unwrap();
    }

    /// What a worker does with a source it has not read before.
    fn publish(&self, spec: &SourceSpec, origin: Arc<dyn Source>, at: u64) -> Held {
        let held = SourceReader::over(spec, origin).unwrap().read().unwrap();
        let snapshot = write_snapshot(
            &*self.store,
            &source_key(spec).unwrap(),
            &*held.frame,
            frame_digest(&*held.frame),
            held.label.as_ref(),
            at,
        )
        .unwrap();
        self.write(
            spec,
            &Status {
                checked_unix_ms: at,
                expect_by_unix_ms: Some(at + 240_000),
                snapshot: Some(snapshot),
                failing: None,
                ..self.status(spec)
            },
        );
        held
    }

    fn fail(&self, spec: &SourceSpec, since: u64) {
        let error = SourceError::Unreachable {
            source: "url https://api.example/orders".into(),
            reason: "HTTP 503".into(),
        };
        self.write(
            spec,
            &Status {
                failing: Some(Failing::new(&error, since)),
                ..self.status(spec)
            },
        );
    }
}

/// The rows a source cell holds.
fn rows(app: &App, cell: &str) -> Arc<dyn Frame> {
    let id = app.graph.id(cell).unwrap();
    match app.graph.initial(id).unwrap().value() {
        Some(Value::Frame { v }) => v.arc(),
        other => panic!("`{cell}` holds no rows: {other:?}"),
    }
}

fn digest(app: &App, cell: &str) -> Digest {
    frame_digest(&*rows(app, cell))
}

fn versions(app: &App) -> BTreeMap<String, Version> {
    app.sources
        .iter()
        .map(|b| (b.cell.clone(), b.loaded_version))
        .collect()
}

const HTTP: &str =
    "[[source]]\nname = \"orders\"\nhttp = { url = \"https://api.example/orders\" }\n";

fn app(source: &str) -> Manifest {
    parse(&format!(
        "[app]\ntitle = \"Orders\"\n\n{source}\n\
         [[cell]]\nname = \"n\"\nfrom = \"orders\"\n[[cell.step]]\ncount = true\n\n\
         [[pane]]\ncell = \"n\"\nmetric = {{ label = \"Orders\" }}\n"
    ))
    .unwrap()
}

const DECLARED: &str = r#"refresh_secs = 60
order_by = ["amount", "zip"]
[[source.column]]
name = "zip"
type = "text"
[[source.column]]
name = "amount"
type = "float"
[[source.column]]
name = "note"
type = "bool"
"#;

const CSV: &str = "amount,extra,zip,note\n3,x,00501,\n1,y,10001,\n2,z,00501,\n";

#[test]
fn a_replica_holds_what_the_app_over_its_origins_would() {
    for (what, source, text) in [
        ("as it comes", HTTP.to_string(), CSV),
        // Whole numbers declared float, digits declared text, a column with nothing in it
        // declared bool, one that is not declared, and another order than the file's.
        ("declared and ordered", format!("{HTTP}{DECLARED}"), CSV),
        ("no rows, and columns", HTTP.to_string(), "amount,zip\n"),
        (
            "a feed of changes",
            format!(
                "{HTTP}changes = {{ key = [\"id\"], order_by = [\"at\"], deleted = \"gone\" }}\n"
            ),
            "id,at,gone,city\n1,1,false,Oslo\n2,1,false,Bergen\n1,2,false,Troms\u{f8}\n2,3,true,\n",
        ),
    ] {
        let deployment = Deployment::new();
        let manifest = app(&source);
        let spec = &manifest.source[0];
        let origin = origin(spec, text, Some(label("v1")));
        let direct = deployment.direct(&manifest, Arc::clone(&origin));
        let held = deployment.publish(spec, origin, AT);
        let replica = deployment.replica(&manifest).unwrap();
        assert_eq!(
            digest(&replica, "orders"),
            digest(&direct, "orders"),
            "{what}"
        );
        assert_eq!(
            rows(&replica, "orders").schema(),
            rows(&direct, "orders").schema(),
            "{what}"
        );
        let (a, b) = (&replica.sources[0], &direct.sources[0]);
        assert_eq!(a.loaded_label, Some(label("v1")), "{what}");
        assert_eq!(a.loaded_label, b.loaded_label, "{what}");
        assert_eq!(a.declared, b.declared, "{what}");
        assert_eq!(a.refresh_secs, b.refresh_secs, "{what}");
        // Dropped before it was published, so it is the worker that can say so.
        assert_eq!(held.undeclared, b.undeclared, "{what}");
        assert!(a.undeclared.is_empty(), "{what}");
        assert!(a.unread.is_none(), "{what}");
        assert_eq!(b.source.upstream(), None, "{what}");
        assert_eq!(
            a.source.upstream().unwrap().read_unix_ms,
            Some(AT),
            "{what}"
        );
    }
}

#[test]
fn files_and_pushed_sources_and_scripts_are_the_deployments_own() {
    let deployment = Deployment::new();
    let dir = deployment.app.path();
    std::fs::write(dir.join("regions.csv"), "region\nnorth\nsouth\n").unwrap();
    std::fs::write(dir.join("map.js"), "// draws\n").unwrap();
    let manifest = parse(&format!(
        "[app]\ntitle = \"Orders\"\nrenderers = [\"map.js\"]\n\n{HTTP}\n\
         [[source]]\nname = \"regions\"\ncsv = \"regions.csv\"\n\n\
         [[source]]\nname = \"clicks\"\npush = {{ window = \"1h\", max_rows = 10 }}\n\
         [[source.column]]\nname = \"page\"\ntype = \"text\"\n"
    ))
    .unwrap();
    assert_eq!(
        manifest.source.iter().map(is_pulled).collect::<Vec<_>>(),
        [true, false, false]
    );
    deployment.publish(
        &manifest.source[0],
        origin(&manifest.source[0], CSV, None),
        AT,
    );
    let replica = deployment.replica(&manifest).unwrap();
    assert_eq!(rows(&replica, "regions").rows(), 2);
    assert_eq!(replica.renderers[0].source, "// draws\n");
    assert!(replica.push("clicks").is_some());
}

#[test]
fn a_source_not_published_yet_fails_the_compile_unless_the_app_can_start_without_it() {
    let deployment = Deployment::new();
    let bare = app(HTTP);
    assert!(!starts_without_rows(&bare.source[0]));
    let error = deployment.replica(&bare).unwrap_err();
    assert!(
        error.starts_with("source `orders`: snapshots in directory ")
            && error.contains("no worker has published `orders` as this manifest describes it yet"),
        "{error}"
    );

    let manifest = app(&format!("{HTTP}{DECLARED}"));
    let spec = &manifest.source[0];
    assert!(starts_without_rows(spec));
    let replica = Arc::new(deployment.replica(&manifest).unwrap());
    let unread = replica.sources[0].unread.clone().unwrap();
    assert!(
        unread.to_string().contains("start `dagpane worker`"),
        "{unread}"
    );
    let (session, _) = AppSession::open(Arc::clone(&replica));
    let n = session.session().get("n").unwrap();
    assert_eq!(n.value().and_then(Value::as_int), None, "no rows is not 0");

    // Tried again before there is anything: the same, and no less able to start.
    let previous = versions(&replica);
    let check = |app: &App, previous: &BTreeMap<String, Version>| {
        read(
            app,
            previous,
            RefreshOutcome::IfChanged,
            |_| true,
            source_builder,
        )
    };
    assert!(check(&replica, &previous).failed().next().is_some());
    // Published: read on the next check, held to the declaration and in its order.
    let held = deployment.publish(spec, origin(spec, CSV, Some(label("v1"))), AT);
    let reading = check(&replica, &previous);
    assert!(reading.sources[0].1.reloaded(), "{:?}", reading.sources);
    let next = replica.with_sources(&reading).unwrap().expect("rows");
    assert_eq!(digest(&next, "orders"), frame_digest(&*held.frame));
    assert_eq!(next.sources[0].loaded_label, Some(label("v1")));
    assert!(next.sources[0].unread.is_none());
}

#[test]
fn a_store_that_cannot_work_fails_the_compile_whatever_is_declared() {
    /// Every request answered as a bucket that is not there answers.
    #[derive(Debug)]
    struct NoBucket;
    use dagpane_app::snapshot::{Got, Listed, Put, StoreDir, StoreError, StorePath};
    fn no<T>() -> Result<T, StoreError> {
        Err(StoreError::Unusable {
            store: "bucket s3://lkae/prod".into(),
            reason: "HTTP 404, NoSuchBucket".into(),
        })
    }
    impl Store for NoBucket {
        fn describe(&self) -> String {
            "bucket s3://lkae/prod".into()
        }
        fn get(&self, _: &StorePath, _: u64) -> Result<Option<Got>, StoreError> {
            no()
        }
        fn size(&self, _: &StorePath) -> Result<Option<u64>, StoreError> {
            no()
        }
        fn put(&self, _: &StorePath, _: &[u8], _: Expect<'_>) -> Result<Put, StoreError> {
            no()
        }
        fn delete(&self, _: &StorePath) -> Result<(), StoreError> {
            no()
        }
        fn list(&self, _: &StoreDir) -> Result<Vec<Listed>, StoreError> {
            no()
        }
    }
    let error = compile_with(
        &app(&format!("{HTTP}{DECLARED}")),
        Sources::Published {
            base_dir: Path::new("."),
            published: &Published::new(Arc::new(NoBucket)),
        },
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("NoSuchBucket"), "{error}");
}

#[test]
fn a_refresh_reads_the_next_publish_whatever_state_the_origin_is_in() {
    let deployment = Deployment::new();
    let manifest = app(&format!("{HTTP}refresh_secs = 60\n"));
    let spec = &manifest.source[0];
    let publish = |text: &str, at| deployment.publish(spec, origin(spec, text, None), at);
    publish("id,city\n1,Oslo\n", AT);
    let replica = deployment.replica(&manifest).unwrap();
    let check = |app: &App| {
        read(
            app,
            &versions(app),
            RefreshOutcome::IfChanged,
            |_| true,
            source_builder,
        )
    };
    let upstream = || replica.sources[0].source.upstream().unwrap();
    let unchanged = |app: &App| matches!(check(app).sources[0].1, SourceRefresh::Unchanged { .. });

    // Nothing new, and then nothing new because the origin is down: the rows are as good, no pass
    // runs, and what is wrong is there to be said.
    assert!(unchanged(&replica));
    assert_eq!(upstream().failing, None);
    deployment.fail(spec, AT + 60_000);
    assert!(unchanged(&replica));
    let failing = upstream().failing.unwrap();
    assert_eq!(failing.since_unix_ms, AT + 60_000);
    assert_eq!(
        failing.error.to_string(),
        "url https://api.example/orders could not be reached: HTTP 503"
    );

    // Rows published before it went down that this replica had not read yet: read, and still down.
    publish("id,city\n1,Oslo\n2,Bergen\n", AT + 30_000);
    deployment.fail(spec, AT + 60_000);
    let reading = check(&replica);
    assert!(reading.sources[0].1.reloaded(), "{:?}", reading.sources);
    let next = replica.with_sources(&reading).unwrap().expect("a new row");
    assert_eq!(rows(&next, "orders").rows(), 2);
    assert_eq!(upstream().read_unix_ms, Some(AT + 30_000));
    assert!(upstream().failing.is_some());

    // A column added upstream is dropped here as it is from any source that declares none, and
    // one that is gone is refused with the rows kept.
    publish("id,city,zip\n1,Oslo,0150\n", AT + 90_000);
    let reading = check(&next);
    match &reading.sources[0].1 {
        SourceRefresh::Reloaded { undeclared, .. } => assert_eq!(undeclared, &["zip"]),
        other => panic!("{other:?}"),
    }
    publish("id\n1\n", AT + 120_000);
    let reading = check(&next);
    let (_, error) = reading.failed().next().expect("refused");
    assert!(matches!(error, SourceError::Refused { .. }), "{error}");
    assert_eq!(reading.versions, versions(&next), "so it is tried again");

    // Nobody at the other end: the rows stay, and it is said.
    deployment
        .now
        .store(AT + 120_000 + 240_001, Ordering::SeqCst);
    assert!(upstream()
        .failing
        .unwrap()
        .error
        .to_string()
        .contains("is `dagpane worker` running with this manifest?"));
}

#[test]
fn a_reader_says_which_part_of_a_read_went_wrong() {
    let manifest = app(&format!("{HTTP}{DECLARED}"));
    let spec = &manifest.source[0];
    let reader = |text: &str| SourceReader::over(spec, origin(spec, text, None)).unwrap();
    // Read once, and not again until it moves.
    let first = reader(CSV);
    let held = first.read().unwrap();
    assert_eq!(held.undeclared, ["extra"]);
    assert!(first.read_if_moved(held.version).unwrap().is_none());
    assert!(first
        .read_if_moved(Version::unknowable())
        .unwrap()
        .is_some());
    // Not what is declared: refused, by a reason that names the column.
    let error = reader("amount,zip\n1,2\n").read().unwrap_err();
    assert!(
        matches!(error, ReadError::NotHeld(SourceError::Refused { .. })),
        "{error}"
    );
    assert!(
        error.to_string().contains("column `note` is missing"),
        "{error}"
    );
    let text = "zip,amount,note\n\"broken";
    let error = reader(text).read().unwrap_err();
    assert!(matches!(error, ReadError::Unread(_)), "{error}");
    // A sort key that the rows do not have, of a source that declares none.
    let unsorted = app(&format!("{HTTP}order_by = [\"city\"]\n"));
    let error = SourceReader::over(
        &unsorted.source[0],
        origin(&unsorted.source[0], "id\n1\n", None),
    )
    .unwrap()
    .read()
    .unwrap_err();
    assert!(
        matches!(error, ReadError::NotHeld(SourceError::Misconfigured { .. })),
        "{error}"
    );
}

// ---------------------------------------------------------------------------
// The key
// ---------------------------------------------------------------------------

fn spec(source: &str) -> SourceSpec {
    parse(&format!("[app]\ntitle = \"x\"\n\n[[source]]\n{source}\n"))
        .unwrap()
        .source
        .remove(0)
}

fn key(source: &str) -> SourceKey {
    source_key(&spec(source)).unwrap()
}

/// These digests are where rows already are in somebody's store. One that changes makes every
/// worker read every such source again after an upgrade and every replica wait for it, so change
/// none without meaning to: a new setting must be left out of the JSON while nobody uses it.
///
/// Each is what `sha256sum` says of the JSON written by hand, the first of
/// `{"http":{"url":"https://api.example/orders"}}`.
#[test]
fn a_key_is_what_it_was_in_every_release_before_this_one() {
    for (source, expected) in [
        (
            r#"name = "orders"
http = { url = "https://api.example/orders" }"#,
            "b3870af72cf195143610d40cdf201178",
        ),
        (
            r#"name = "orders"
sql = { dsn_env = "DATABASE_URL", query = "select * from orders", watch = "updated_at" }
refresh_secs = 30"#,
            "6c114c6a1f59b5264b7d60202dd6dc6a",
        ),
        (
            r#"name = "revenue"
bucket = { uri = "s3://lake/marts/revenue/", match = "*.parquet", ready = "_SUCCESS", credentials = "ambient" }
order_by = ["day"]
[[source.column]]
name = "day"
type = "text"
[[source.column]]
name = "revenue"
type = "float""#,
            "43e4d26bc906e0a94c2efccb276ffbe4",
        ),
        (
            r#"name = "customers"
http = { url = "https://api.example/cdc", format = "json", bearer_env = "TOKEN", max_rows = 5000000 }
changes = { preset = "debezium-postgres", key = ["id"] }"#,
            "69dec4e69b7dce8976ebd9da2e1c7c4d",
        ),
    ] {
        assert_eq!(key(source).as_str(), expected, "{source}");
    }
}

#[test]
fn one_source_has_one_key_whatever_it_is_called_and_however_often_it_is_read() {
    let one = key(r#"name = "orders"
sql = { dsn = "postgres://app:hunter2@db/sales", query = "select 1" }"#);
    for same in [
        // Renamed, on a schedule, its settings in another order.
        r#"name = "sales"
refresh_secs = 5
sql = { query = "select 1", dsn = "postgres://app:hunter2@db/sales" }"#,
        // Its password rotated, or taken out.
        r#"name = "orders"
sql = { dsn = "postgres://app:other@db/sales", query = "select 1" }"#,
        r#"name = "orders"
sql = { dsn = "postgres://app@db/sales", query = "select 1" }"#,
        // A list with nothing in it is a setting that is not set.
        r#"name = "orders"
order_by = []
sql = { dsn = "postgres://app@db/sales", query = "select 1" }"#,
    ] {
        assert_eq!(key(same), one, "{same}");
    }
    assert_eq!(
        every_secs(&spec("name = \"a\"\ncsv = \"a.csv\"\nrefresh_secs = 0")),
        Some(1)
    );
}

/// Every setting there is, each with a value no default has.
const EVERYTHING: &str = r#"name = "orders"
csv = "a.csv"
refresh_secs = 30
order_by = ["day"]
file = { path = "b", format = "csv", max_rows = 1, max_bytes = 2, columns = ["c"], records = "d" }
http = { url = "u", format = "csv", timeout_secs = 3, bearer_env = "e", header_env = { name = "n", env = "v" }, max_rows = 4, max_bytes = 5, columns = ["f"], records = "g" }
sql = { dsn = "host=db password=hunter2", dsn_env = "h", query = "q", watch = "w", ca_file = "ca", timeout_secs = 6, max_rows = 7 }
bucket = { uri = "s", select = "all", last = 8, match = "m", ready = "r", format = "csv", region = "i", endpoint = "o", timeout_secs = 9, credentials = "ambient", access_key_env = "j", secret_key_env = "k", session_token_env = "l", max_rows = 10, max_bytes = 11, columns = ["p"], records = "t" }
push = { window = "1h", max_rows = 12, coalesce = "5s" }
changes = { preset = "dms", key = ["id"], order_by = ["ts"], op = "op", insert = ["I"], update = ["U"], delete = ["D"], skip = ["S"], deleted = "x", row = "after", key_from = "before" }
[[source.column]]
name = "day"
type = "text"
"#;

#[test]
fn every_setting_but_the_name_and_the_interval_is_in_the_key() {
    let whole = spec(EVERYTHING);
    let one = source_key(&whole).unwrap();
    let json = serde_json::to_value(&whole).unwrap();
    /// The JSON pointer of every value that holds no other.
    fn leaves(at: String, json: &serde_json::Value, out: &mut Vec<String>) {
        match json {
            serde_json::Value::Object(fields) => {
                for (name, value) in fields {
                    leaves(format!("{at}/{name}"), value, out);
                }
            }
            serde_json::Value::Array(items) => {
                for (i, value) in items.iter().enumerate() {
                    leaves(format!("{at}/{i}"), value, out);
                }
            }
            serde_json::Value::Null => panic!("`{at}` is not set above, so it is not tested"),
            _ => out.push(at),
        }
    }
    let mut every = Vec::new();
    leaves(String::new(), &json, &mut every);
    assert!(every.len() > 50, "{every:?}");
    for at in every {
        let mut other = json.clone();
        let value = other.pointer_mut(&at).unwrap();
        *value = match (&*value, at.as_str()) {
            (_, "/column/0/type") => "int".into(),
            (serde_json::Value::Number(n), _) => (n.as_u64().unwrap() + 100).into(),
            (value, _) => format!("{}2", value.as_str().unwrap()).into(),
        };
        let other: SourceSpec = serde_json::from_value(other).unwrap();
        let same = source_key(&other).unwrap() == one;
        // The end of the connection string is its password.
        let left_out = ["/name", "/refresh_secs", "/sql/dsn"].contains(&at.as_str());
        assert_eq!(same, left_out, "{at}");
    }
}

/// An empty list beside a `preset` turns off what the preset says, so it is a setting like any
/// other: two manifests that differ in one see two tables in the same feed.
#[test]
fn a_list_that_is_set_to_nothing_is_not_one_that_is_not_set() {
    let feed = |more: &str| {
        spec(&format!(
            "name = \"customers\"\nhttp = {{ url = \"https://api.example/cdc\", format = \"json\" }}\n\
             changes = {{ preset = \"debezium-postgres\", key = [\"id\"]{more} }}"
        ))
    };
    // Two changes to one row, the later one delivered first.
    let body = concat!(
        r#"{"op":"u","after":{"id":1,"name":"new"},"source":{"lsn":20}}"#,
        "\n",
        r#"{"op":"c","after":{"id":1,"name":"old"},"source":{"lsn":10}}"#,
        "\n",
    );
    let rows_of = |spec: &SourceSpec| {
        let folded = origin(spec, body, None);
        let held = SourceReader::over(spec, folded).unwrap().read().unwrap();
        frame_digest(&*held.frame)
    };
    let (preset, unordered) = (feed(""), feed(", order_by = []"));
    assert_ne!(rows_of(&preset), rows_of(&unordered));
    let mut keys = BTreeSet::from([source_key(&preset).unwrap()]);
    for more in ["order_by", "insert", "update", "delete", "skip"] {
        let other = source_key(&feed(&format!(", {more} = []"))).unwrap();
        assert!(keys.insert(other), "`{more} = []` is not in the key");
    }
}

#[test]
fn a_source_that_names_two_origins_or_none_is_refused_as_it_is_without_a_store() {
    let deployment = Deployment::new();
    let two = spec("name = \"a\"\nhttp = { url = \"https://a\" }\ncsv = \"a.csv\"");
    let error = published_source(&two, &deployment.published()).unwrap_err();
    assert!(error.to_string().contains("found `csv`, `http`"), "{error}");

    // One that is pushed to as well, by whoever reads the other for it and by the app alike.
    let columns = "[[source.column]]\nname = \"id\"\ntype = \"int\"\n";
    let push = "push = { window = \"1h\", max_rows = 10 }";
    let dir = deployment.app.path();
    for origin in [
        "http = { url = \"https://a\" }",
        "sql = { dsn = \"host=db\", query = \"select 1 as id\" }",
        "bucket = { uri = \"s3://lake/o/\" }",
    ] {
        let manifest = app(&format!(
            "[[source]]\nname = \"a\"\n{origin}\n{push}\n{columns}"
        ));
        let compiled = compile_with(&manifest, Sources::Directory(dir)).unwrap_err();
        let kind = origin.split(' ').next().unwrap();
        assert!(
            compiled
                .to_string()
                .contains(&format!("found `{kind}`, `push`")),
            "{compiled}"
        );
        let both = &manifest.source[0];
        let read = SourceReader::new(both, dir).unwrap_err();
        assert_eq!(read, compiled);
        let served = published_source(both, &deployment.published()).unwrap_err();
        assert_eq!(served, compiled);
    }
    // And one that is only pushed to has nowhere to be read from.
    let pushed = spec(&format!("name = \"a\"\n{push}\n{columns}"));
    for error in [
        SourceReader::new(&pushed, dir).unwrap_err(),
        published_source(&pushed, &deployment.published()).unwrap_err(),
    ] {
        assert!(error.to_string().contains("none was set"), "{error}");
    }
}

/// The whole of it with a database at one end: read as a worker reads it, published, and served to
/// an app that never connects. **`DAGPANE_REQUIRE_PG=1` turns the skip into a failure.**
#[cfg(feature = "sql")]
#[test]
fn a_query_published_is_the_table_the_query_gives() {
    let Some(dsn) = std::env::var("DAGPANE_TEST_PG_URL")
        .ok()
        .filter(|dsn| !dsn.trim().is_empty())
    else {
        assert!(
            std::env::var("DAGPANE_REQUIRE_PG").is_err(),
            "DAGPANE_REQUIRE_PG is set but DAGPANE_TEST_PG_URL is not"
        );
        eprintln!("SKIPPED: set DAGPANE_TEST_PG_URL to run against a database");
        return;
    };
    let query = "select n as id, case when n % 3 = 0 then null else 'r' || n % 7 end as region, \
                 n / 7.0::float8 as amount, n % 2 = 0 as paid, null::bigint as never, \
                 '00' || n as zip from generate_series(1, 9000) n";
    let mut manifest = app(&format!(
        "[[source]]\nname = \"orders\"\norder_by = [\"region\", \"id\"]\n\
         sql = {{ dsn = \"postgres://x\", query = \"{query}\" }}\n"
    ));
    manifest.source[0].sql.as_mut().unwrap().dsn = Some(dsn);
    let spec = &manifest.source[0];
    let deployment = Deployment::new();
    let direct = compile_with(&manifest, Sources::Directory(deployment.app.path())).unwrap();
    let reader = SourceReader::new(spec, deployment.app.path()).unwrap();
    deployment.publish(spec, Arc::clone(reader.source()), AT);
    let replica = deployment.replica(&manifest).unwrap();
    assert_eq!(rows(&replica, "orders").rows(), 9000);
    assert_eq!(
        rows(&replica, "orders").schema(),
        rows(&direct, "orders").schema()
    );
    assert_eq!(digest(&replica, "orders"), digest(&direct, "orders"));
}
