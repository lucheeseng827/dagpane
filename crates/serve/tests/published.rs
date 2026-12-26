//! Serving what a worker published, over real sockets: `dagpane serve` from before there is
//! anything to serve, and `dagpane host` over apps whose sources arrive when they do.
//!
//! The worker is played by what a worker is made of — a store, and the functions that write to it
//! — so that what a replica does can be asked of every state a worker can leave a store in.

#![cfg(feature = "snapshots")]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dagpane_app::manifest::{parse, read_source, text_source, Manifest, SourceSpec, Sources};
use dagpane_app::snapshot::{
    read_status, write_snapshot, write_status, DirStore, Expect, Failing, Got, Listed, Published,
    Put, SourceKey, Status, Store, StoreDir, StoreError, StorePath,
};
use dagpane_app::source::source_key;
use dagpane_app::{SourceError, SourceReader};
use dagpane_core::frame::frame_digest;
use dagpane_host::{Budget, DirAppSource, Host};
use dagpane_serve::{Fleet, Identity, Lifecycle, Liveness, Options};
use futures_util::StreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

#[path = "support/exposition.rs"]
mod exposition;
use exposition::Exposition;

type Socket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

/// When the worker read what it published: a while ago, by any clock.
const AT: u64 = 1_794_636_720_000;

/// How many orders there are. `every` is the source's `refresh_secs`, and `more` whatever else it
/// says of itself.
fn manifest(every: u64, more: &str) -> String {
    format!(
        "[app]\ntitle = \"Orders\"\n\n[[source]]\nname = \"orders\"\n\
         http = {{ url = \"https://api.example/orders?token=sesame\" }}\n\
         refresh_secs = {every}\n{more}\n\
         [[cell]]\nname = \"n\"\nfrom = \"orders\"\n[[cell.step]]\ncount = true\n\n\
         [[pane]]\nid = \"n\"\ncell = \"n\"\nmetric = {{ label = \"Orders\" }}\n"
    )
}

const DECLARED: &str = "[[source.column]]\nname = \"id\"\ntype = \"int\"\n";

/// A store that can be made slow, or no store at all, and counts what it is asked for.
#[derive(Debug)]
struct Bent {
    store: DirStore,
    asked: AtomicUsize,
    slow_ms: AtomicU64,
    unusable: AtomicBool,
}

impl Store for Bent {
    fn describe(&self) -> String {
        "a store in a test".to_string()
    }
    fn get(&self, path: &StorePath, limit: u64) -> Result<Option<Got>, StoreError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(self.slow_ms.load(Ordering::SeqCst)));
        if self.unusable.load(Ordering::SeqCst) {
            return Err(StoreError::Unusable {
                store: self.describe(),
                reason: "HTTP 404, NoSuchBucket".to_string(),
            });
        }
        self.store.get(path, limit)
    }
    fn size(&self, path: &StorePath) -> Result<Option<u64>, StoreError> {
        self.store.size(path)
    }
    fn put(&self, path: &StorePath, bytes: &[u8], expect: Expect<'_>) -> Result<Put, StoreError> {
        self.store.put(path, bytes, expect)
    }
    fn delete(&self, path: &StorePath) -> Result<(), StoreError> {
        self.store.delete(path)
    }
    fn list(&self, dir: &StoreDir) -> Result<Vec<Listed>, StoreError> {
        self.store.list(dir)
    }
}

/// A store, a directory of manifests, and somebody who writes to both.
struct Deployment {
    apps: tempfile::TempDir,
    snapshots: tempfile::TempDir,
    store: Arc<Bent>,
}

impl Deployment {
    fn new() -> Deployment {
        let snapshots = tempfile::tempdir().unwrap();
        Deployment {
            apps: tempfile::tempdir().unwrap(),
            store: Arc::new(Bent {
                store: DirStore::open(snapshots.path()).unwrap(),
                asked: AtomicUsize::new(0),
                slow_ms: AtomicU64::new(0),
                unusable: AtomicBool::new(false),
            }),
            snapshots,
        }
    }

    fn published(&self) -> Published {
        Published::new(Arc::clone(&self.store) as Arc<dyn Store>)
    }

    fn asked(&self) -> usize {
        self.store.asked.load(Ordering::SeqCst)
    }

    /// The status of `spec`, or one of a worker that has only just heard of it.
    fn status(&self, spec: &SourceSpec) -> (SourceKey, Status) {
        let key = source_key(spec).unwrap();
        let status = read_status(&self.store.store, &key).unwrap().status;
        let new = r#"{"source":"orders","from":"url https://api.example/orders"}"#;
        let status = status.unwrap_or_else(|| Status::parse(new.as_bytes()).unwrap());
        (key, status)
    }

    fn write(&self, key: &SourceKey, status: &Status) {
        write_status(&self.store.store, key, status, Expect::Any).unwrap();
    }

    /// Publish `rows` orders, read at `at`.
    fn publish(&self, manifest: &Manifest, rows: usize, at: u64) {
        let spec = &manifest.source[0];
        let ids: Vec<String> = (0..rows).map(|id| id.to_string()).collect();
        let text = format!("id\n{}\n", ids.join("\n"));
        let origin = read_source(spec, |spec| Ok(Arc::new(text_source(spec, &text)?))).unwrap();
        let held = SourceReader::over(spec, origin).unwrap();
        let frame = held.read().unwrap().frame;
        let (key, status) = self.status(spec);
        let digest = frame_digest(&*frame);
        let snapshot = write_snapshot(&self.store.store, &key, &*frame, digest, None, at).unwrap();
        self.write(
            &key,
            &Status {
                checked_unix_ms: at,
                snapshot: Some(snapshot),
                failing: None,
                ..status
            },
        );
    }

    /// Say that the origin has been failing since `since`.
    fn fail(&self, manifest: &Manifest, since: u64) {
        let error = SourceError::Unreachable {
            source: "url https://api.example/orders".to_string(),
            reason: "HTTP 503".to_string(),
        };
        let (key, status) = self.status(&manifest.source[0]);
        let failing = Some(Failing::new(&error, since));
        self.write(&key, &Status { failing, ..status });
    }

    /// Say that a worker promised to have checked again by now, and has not.
    fn gone(&self, manifest: &Manifest) {
        let (key, status) = self.status(&manifest.source[0]);
        let expect_by_unix_ms = Some(1);
        self.write(
            &key,
            &Status {
                expect_by_unix_ms,
                ..status
            },
        );
    }

    /// Lose the rows of `manifest`'s source, and keep the status that names them: what a rule that
    /// deletes by age does to a source that has not changed for as long.
    fn expire(&self, manifest: &Manifest) {
        let (key, status) = self.status(&manifest.source[0]);
        let file = key.snapshot(&status.snapshot.unwrap().file);
        self.store.store.delete(&file).unwrap();
    }

    /// Lose every file in the store.
    fn wipe(&self) {
        for entry in std::fs::read_dir(self.snapshots.path()).unwrap() {
            std::fs::remove_dir_all(entry.unwrap().path()).unwrap();
        }
    }
}

// ── one app, from before it is one ──────────────────────────────────────────────────────────

/// `dagpane serve --snapshots`, on ports of its own.
struct Replica {
    app: SocketAddr,
    admin: SocketAddr,
    lifecycle: Arc<Lifecycle>,
    listening: Arc<Mutex<Option<SocketAddr>>>,
    joined: tokio::task::JoinHandle<Result<(), String>>,
}

async fn replica(deployment: &Deployment, text: &str, wait: Duration) -> Replica {
    let lifecycle = Lifecycle::starting("orders", text, Duration::from_millis(50));
    let lifecycle = Arc::new(lifecycle);
    let port = tokio::net::TcpSocket::new_v4().unwrap();
    port.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let probes = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (app, admin) = (port.local_addr().unwrap(), probes.local_addr().unwrap());

    let (published, text) = (deployment.published(), text.to_string());
    let base = deployment.apps.path().to_owned();
    let waiting = Arc::clone(&lifecycle);
    let compiled = async move {
        let manifest = parse(&text).unwrap();
        dagpane_serve::until_published(&manifest, &published, wait, &waiting).await?;
        let sources = Sources::Published {
            base_dir: &base,
            published: &published,
        };
        let app =
            dagpane_app::compile_with(&manifest, sources).map_err(|error| error.to_string())?;
        let identity = Identity::of("orders", &text, &app);
        Ok((Arc::new(app), identity))
    };
    let options = Options {
        app_name: "orders".to_string(),
        heartbeat: None,
        ..Options::default()
    };
    let listening = Arc::new(Mutex::new(None));
    let told = Arc::clone(&listening);
    let joined = tokio::spawn(dagpane_serve::serve_replica_when(
        compiled,
        port,
        probes,
        options,
        Arc::clone(&lifecycle),
        move |addr| *told.lock().unwrap() = Some(addr),
    ));
    Replica {
        app,
        admin,
        lifecycle,
        listening,
        joined,
    }
}

const LONG: Duration = Duration::from_secs(60);

/// One HTTP GET, written by hand: its status, its head and its body.
async fn get(addr: SocketAddr, path: &str, host: &str) -> (u16, String, String) {
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).await.unwrap();
    let status = raw.split_whitespace().nth(1).unwrap().parse().unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    (status, head.to_lowercase(), body.to_string())
}

async fn probe(admin: SocketAddr, path: &str) -> (u16, serde_json::Value) {
    let (status, _, body) = get(admin, path, "kubelet").await;
    (status, serde_json::from_str(&body).unwrap())
}

async fn scrape(admin: SocketAddr) -> Exposition {
    Exposition::parse(&get(admin, "/metrics", "prometheus").await.2)
}

/// Ask `path` until it answers `status`.
async fn until(admin: SocketAddr, path: &str, status: u16) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let (answered, body) = probe(admin, path).await;
        if answered == status {
            return body;
        }
        assert!(Instant::now() < deadline, "{path} is still {answered}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn open(addr: SocketAddr, host: &str) -> (Socket, serde_json::Value) {
    let request = format!("ws://{host}/ws").into_client_request().unwrap();
    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let upgraded = tokio_tungstenite::client_async(request, stream).await;
    let (mut socket, _) = upgraded.expect("the upgrade succeeds");
    let init = next(&mut socket).await;
    assert_eq!(init["type"], "init", "{init}");
    (socket, init)
}

/// The next frame, however many looks it takes: every source here is looked at once a second.
async fn next(socket: &mut Socket) -> serde_json::Value {
    let next = async {
        loop {
            match socket.next().await.expect("the socket is open").unwrap() {
                Message::Text(text) => return serde_json::from_str(&text).unwrap(),
                Message::Close(_) => panic!("the server closed the socket"),
                _ => continue,
            }
        }
    };
    let next = tokio::time::timeout(Duration::from_secs(20), next);
    next.await.expect("a frame within twenty seconds")
}

/// The next frame of this type.
async fn next_of(socket: &mut Socket, kind: &str) -> serde_json::Value {
    loop {
        let frame = next(socket).await;
        if frame["type"] == kind {
            return frame;
        }
    }
}

/// How many orders a frame says there are.
fn orders(frame: &serde_json::Value) -> Option<String> {
    let shown = ["views", "panes"]
        .iter()
        .filter_map(|field| frame[*field].as_array());
    let pane = shown
        .flatten()
        .find(|pane| pane["id"] == "n" && !pane["view"].is_null())?;
    pane["view"]["value"].as_str().map(str::to_string)
}

/// Where the one source stands, in an opening frame.
fn stands(init: &serde_json::Value) -> serde_json::Value {
    let text = init.to_string();
    let fields = init.as_object().unwrap();
    fields
        .values()
        .filter_map(|field| field.as_array())
        .flatten()
        .find(|entry| entry["source"] == "orders" && !entry["state"].is_null())
        .unwrap_or_else(|| panic!("no standing in {text}"))
        .clone()
}

/// The order a supervisor needs: alive from the start, ready once there is an app, and the port
/// that viewers are sent to closed until then.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_waits_for_its_worker_alive_and_not_ready_and_says_what_for() {
    let deployment = Deployment::new();
    let text = manifest(1, "");
    let parsed = parse(&text).unwrap();
    let r = replica(&deployment, &text, LONG).await;

    let ready = until(r.admin, "/readyz", 503).await;
    assert_eq!(
        ready,
        serde_json::json!({"state": "starting", "ready": false, "waiting_for": ["orders"]})
    );
    let (status, alive) = probe(r.admin, "/healthz").await;
    assert_eq!(status, 200);
    assert_eq!(alive["state"], "starting");
    assert_eq!(alive["app"], "orders");
    let digest = dagpane_host::manifest_digest(&text).to_string();
    assert_eq!(alive["fingerprint"], digest);
    assert!(alive.get("cells").is_none(), "nobody knows yet: {alive}");
    let page = scrape(r.admin).await;
    assert_eq!(page.value("dagpane_ready", &[]), 0.0);
    // Refused, and not let in to wait: nothing may take this for a server that is slow.
    let early = tokio::net::TcpStream::connect(r.app).await;
    assert_eq!(
        early.unwrap_err().kind(),
        std::io::ErrorKind::ConnectionRefused
    );
    assert_eq!(*r.listening.lock().unwrap(), None);

    // A worker that cannot read the origin has published nothing: it is still waited for.
    deployment.fail(&parsed, AT);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(probe(r.admin, "/readyz").await.0, 503);

    deployment.publish(&parsed, 3, AT);
    let ready = until(r.admin, "/readyz", 200).await;
    assert_eq!(
        ready,
        serde_json::json!({"state": "serving", "ready": true})
    );
    assert_eq!(*r.listening.lock().unwrap(), Some(r.app));
    let (_, alive) = probe(r.admin, "/healthz").await;
    assert_eq!((&alive["cells"], &alive["panes"]), (&2.into(), &1.into()));
    assert_eq!(alive["fingerprint"], digest);

    let (_socket, init) = open(r.app, "orders").await;
    assert_eq!(orders(&init).as_deref(), Some("3"));
    assert_eq!(stands(&init)["as_of_unix_ms"], AT, "{init}");
    assert_eq!(stands(&init)["state"]["kind"], "ok");

    r.lifecycle.request_stop();
    r.joined.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_that_an_app_can_start_without_is_not_waited_for() {
    let deployment = Deployment::new();
    let text = manifest(1, DECLARED);
    let parsed = parse(&text).unwrap();
    assert!(dagpane_serve::awaited(&parsed).is_empty());
    assert_eq!(
        dagpane_serve::awaited(&parse(&manifest(1, "")).unwrap()).len(),
        1
    );
    deployment.fail(&parsed, AT);
    let r = replica(&deployment, &text, Duration::ZERO).await;
    until(r.admin, "/readyz", 200).await;

    // Why it has no rows is the origin's failure, since the worker first saw it.
    let (mut socket, init) = open(r.app, "orders").await;
    let failing =
        serde_json::json!({"kind": "failing", "since_unix_ms": AT, "reason": "unreachable"});
    assert_eq!(stands(&init)["state"], failing, "{init}");
    assert!(stands(&init)["as_of_unix_ms"].is_null(), "{init}");
    let page = scrape(r.admin).await;
    let labels = [("app", "orders"), ("source", "orders")];
    let last_check = "dagpane_source_last_check_timestamp_seconds";
    assert_eq!(page.get(last_check, &labels), None, "nobody has read it");

    deployment.publish(&parsed, 4, AT + 60_000);
    let told = next_of(&mut socket, "reloaded").await;
    assert_eq!(orders(&told).as_deref(), Some("4"));
    let told = next_of(&mut socket, "source_status").await;
    assert_eq!(told["state"]["kind"], "ok", "{told}");
    assert_eq!(told["as_of_unix_ms"], AT + 60_000);
}

/// A status is not rows. A replica that took it for them would stop with an error, and be started
/// again into the same one until a worker had found out.
#[tokio::test(flavor = "multi_thread")]
async fn a_source_whose_rows_have_gone_from_the_store_is_waited_for() {
    let deployment = Deployment::new();
    let text = manifest(1, "");
    let parsed = parse(&text).unwrap();
    deployment.publish(&parsed, 3, AT);
    deployment.expire(&parsed);
    let r = replica(&deployment, &text, LONG).await;
    let ready = until(r.admin, "/readyz", 503).await;
    assert_eq!(ready["waiting_for"], serde_json::json!(["orders"]));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!r.joined.is_finished(), "it waits");

    deployment.publish(&parsed, 4, AT + 60_000);
    until(r.admin, "/readyz", 200).await;
    let (_socket, init) = open(r.app, "orders").await;
    assert_eq!(orders(&init).as_deref(), Some("4"));

    // And says which file it was, when nobody has brought it back.
    deployment.expire(&parsed);
    let r = replica(&deployment, &text, Duration::ZERO).await;
    let why = r.joined.await.unwrap().unwrap_err();
    assert!(
        why.contains("not every source of this app is published: orders — its status names `")
            && why.contains(".parquet`, which is not in the store"),
        "{why}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wait_that_is_over_names_each_source_and_what_its_worker_said() {
    let deployment = Deployment::new();
    let text = manifest(1, "");
    deployment.fail(&parse(&text).unwrap(), AT);
    let began = Instant::now();
    let r = replica(&deployment, &text, Duration::from_millis(1200)).await;
    let why = r.joined.await.unwrap().unwrap_err();
    assert!(began.elapsed() >= Duration::from_millis(1200));
    assert!(
        why.contains("within 1 s") && why.contains("orders — ") && why.contains("HTTP 503"),
        "{why}"
    );
    assert!(!why.contains("sesame"), "{why}");
    // Nothing of it is left behind.
    assert!(tokio::net::TcpStream::connect(r.admin).await.is_err());
}

/// A bucket that answers after half a minute, or a mount that has lost its server and never does.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_that_does_not_answer_holds_a_wait_that_is_over_for_no_longer_than_a_look() {
    let deployment = Deployment::new();
    let text = manifest(1, "");
    deployment.publish(&parse(&text).unwrap(), 3, AT);
    deployment.store.slow_ms.store(8_000, Ordering::SeqCst);
    for wait in [0, 1_000] {
        let r = replica(&deployment, &text, Duration::from_millis(wait)).await;
        let why = tokio::time::timeout(Duration::from_millis(6_500), r.joined).await;
        let why = why.expect("it gave up").unwrap().unwrap_err();
        assert!(why.contains("orders — the store has not answered"), "{why}");
    }

    // One that is only slow is given the time to say that everything is there, however short the
    // wait is.
    deployment.store.slow_ms.store(1_500, Ordering::SeqCst);
    for wait in [Duration::ZERO, Duration::MAX] {
        let r = replica(&deployment, &text, wait).await;
        until(r.admin, "/readyz", 200).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_store_that_cannot_be_used_is_an_error_at_once_and_nothing_to_wait_for() {
    let deployment = Deployment::new();
    deployment.store.unusable.store(true, Ordering::SeqCst);
    let r = replica(&deployment, &manifest(1, ""), LONG).await;
    let why = tokio::time::timeout(Duration::from_secs(10), r.joined).await;
    let why = why.expect("it did not wait").unwrap().unwrap_err();
    assert!(
        why.contains("source `orders`") && why.contains("NoSuchBucket"),
        "{why}"
    );
    // Nor does an app that could start without the rows start over a store that never has any.
    let r = replica(&deployment, &manifest(1, DECLARED), LONG).await;
    let why = r.joined.await.unwrap().unwrap_err();
    assert!(why.contains("NoSuchBucket"), "{why}");
}

/// What a supervisor does to a replica it no longer wants, which may be one that never got as far
/// as serving.
#[tokio::test(flavor = "multi_thread")]
async fn a_replica_told_to_stop_while_it_waits_stops_at_once_and_without_an_error() {
    let deployment = Deployment::new();
    // Even in the middle of asking a store that takes its time.
    deployment.store.slow_ms.store(3_000, Ordering::SeqCst);
    let r = replica(&deployment, &manifest(1, ""), LONG).await;
    until(r.admin, "/readyz", 503).await;
    let asked = Instant::now();
    r.lifecycle.request_stop();
    r.joined.await.unwrap().unwrap();
    assert!(
        asked.elapsed() < Duration::from_secs(2),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(*r.listening.lock().unwrap(), None);
    assert!(tokio::net::TcpStream::connect(r.admin).await.is_err());
}

/// The whole life of a page over a store, in the frames it gets: the origin fails and recovers,
/// the store is emptied and filled again.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_follows_its_worker_through_failure_and_recovery_and_a_store_that_is_lost() {
    let deployment = Deployment::new();
    let text = manifest(1, "");
    let parsed = parse(&text).unwrap();
    deployment.publish(&parsed, 3, AT);
    let r = replica(&deployment, &text, LONG).await;
    until(r.admin, "/readyz", 200).await;
    let (mut socket, init) = open(r.app, "orders").await;
    assert_eq!(orders(&init).as_deref(), Some("3"));
    let labels = [("app", "orders"), ("source", "orders")];
    let last_check = async || {
        let page = scrape(r.admin).await;
        page.value("dagpane_source_last_check_timestamp_seconds", &labels) * 1000.0
    };
    assert_eq!(last_check().await.round() as u64, AT);

    deployment.fail(&parsed, AT + 7);
    let told = next_of(&mut socket, "source_status").await;
    let failing =
        serde_json::json!({"kind": "failing", "since_unix_ms": AT + 7, "reason": "unreachable"});
    assert_eq!(told["state"], failing, "{told}");
    assert_eq!(
        told["as_of_unix_ms"], AT,
        "the rows are as old as they were"
    );
    // However often this process has looked since, nobody has checked the origin.
    assert_eq!(last_check().await.round() as u64, AT);
    // And whoever opens the page now is told the same by its first frame.
    let (_other, init) = open(r.app, "orders").await;
    assert_eq!(stands(&init)["state"], failing);
    assert_eq!(orders(&init).as_deref(), Some("3"));

    deployment.publish(&parsed, 5, AT + 60_000);
    let told = next_of(&mut socket, "reloaded").await;
    assert_eq!(orders(&told).as_deref(), Some("5"));
    let told = next_of(&mut socket, "source_status").await;
    assert_eq!(told["state"]["kind"], "ok", "{told}");
    assert_eq!(told["as_of_unix_ms"], AT + 60_000);
    assert_eq!(last_check().await.round() as u64, AT + 60_000);

    deployment.wipe();
    let told = next_of(&mut socket, "source_status").await;
    assert_eq!(told["state"]["kind"], "failing", "{told}");
    assert_eq!(told["as_of_unix_ms"], AT + 60_000);
    let (_other, init) = open(r.app, "orders").await;
    assert_eq!(orders(&init).as_deref(), Some("5"), "the rows it holds");

    deployment.publish(&parsed, 6, AT + 120_000);
    let told = next_of(&mut socket, "reloaded").await;
    assert_eq!(orders(&told).as_deref(), Some("6"));
    let told = next_of(&mut socket, "source_status").await;
    assert_eq!(told["state"]["kind"], "ok", "{told}");
}

/// What is published of a feed is the rows it folds to, so a page over one reads a copy like any
/// other: whatever its worker says of the origin, and that it says nothing any more, is on the page,
/// in the first frame of the next one and in the metrics.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_over_a_feed_of_changes_is_told_what_its_worker_says_and_when_it_is_gone() {
    let deployment = Deployment::new();
    let text = manifest(1, "changes = { key = [\"id\"] }\n");
    let parsed = parse(&text).unwrap();
    deployment.publish(&parsed, 3, AT);
    let r = replica(&deployment, &text, LONG).await;
    until(r.admin, "/readyz", 200).await;
    let (mut socket, init) = open(r.app, "orders").await;
    assert_eq!(orders(&init).as_deref(), Some("3"));
    assert_eq!(stands(&init)["state"]["kind"], "ok", "{init}");
    let failing = |since: u64| serde_json::json!({"kind": "failing", "since_unix_ms": since, "reason": "unreachable"});
    let labels = [("app", "orders"), ("source", "orders")];

    deployment.fail(&parsed, AT + 7);
    let told = next_of(&mut socket, "source_status").await;
    assert_eq!(told["state"], failing(AT + 7), "{told}");
    assert_eq!(told["as_of_unix_ms"], AT);
    let (_other, init) = open(r.app, "orders").await;
    assert_eq!(stands(&init)["state"], failing(AT + 7));
    let page = scrape(r.admin).await;
    assert_eq!(page.value("dagpane_source_failing", &labels), 1.0);

    // Mended, and then nobody is there: since the last time anybody was.
    deployment.publish(&parsed, 4, AT + 60_000);
    let told = next_of(&mut socket, "reloaded").await;
    assert_eq!(orders(&told).as_deref(), Some("4"));
    let told = next_of(&mut socket, "source_status").await;
    assert_eq!(told["state"]["kind"], "ok", "{told}");
    deployment.gone(&parsed);
    let told = next_of(&mut socket, "source_status").await;
    assert_eq!(told["state"], failing(AT + 60_000), "{told}");
    let (_other, init) = open(r.app, "orders").await;
    assert_eq!(stands(&init)["state"], failing(AT + 60_000));
    assert_eq!(orders(&init).as_deref(), Some("4"));
}

/// Nobody was viewing, so nothing was read; and nobody sees that.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_viewer_opens_on_what_was_published_since_the_app_was_compiled() {
    let deployment = Deployment::new();
    let text = manifest(3600, "");
    let parsed = parse(&text).unwrap();
    deployment.publish(&parsed, 3, AT);
    let r = replica(&deployment, &text, LONG).await;
    until(r.admin, "/readyz", 200).await;
    deployment.publish(&parsed, 8, AT + 60_000);
    let (_socket, init) = open(r.app, "orders").await;
    assert_eq!(orders(&init).as_deref(), Some("8"));
    assert_eq!(stands(&init)["as_of_unix_ms"], AT + 60_000);
    assert_eq!(stands(&init)["every_secs"], 3600);
}

// ── many apps, when somebody opens them ─────────────────────────────────────────────────────

struct Hosted {
    app: SocketAddr,
    admin: SocketAddr,
    host: Arc<Host>,
}

/// `dagpane host --snapshots` over the deployment's directory.
async fn hosted(deployment: &Deployment) -> Hosted {
    let source = Arc::new(DirAppSource::new(deployment.apps.path()));
    let budget = Budget::new(64 << 20, Duration::from_secs(3600));
    let host = Host::new(source, budget).with_snapshots(deployment.published());
    let host = Arc::new(host);
    let fleet = Arc::new(Fleet::new(Arc::clone(&host)));
    let lifecycle = Arc::new(Lifecycle::describing(fleet, Duration::from_millis(50)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let probes = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (app, admin) = (listener.local_addr().unwrap(), probes.local_addr().unwrap());
    let liveness = Liveness {
        heartbeat: None,
        write_timeout: None,
        ping_timeout: None,
    };
    let served = Arc::clone(&host);
    tokio::spawn(async move {
        dagpane_serve::serve_host_replica(served, listener, probes, None, liveness, lifecycle).await
    });
    Hosted { app, admin, host }
}

/// An app that reads a file beside its manifest, and nothing else.
fn write_local(deployment: &Deployment) {
    let dir = deployment.apps.path();
    std::fs::write(dir.join("local.csv"), "id\n1\n2\n").unwrap();
    let text = manifest(60, "").replace(
        "http = { url = \"https://api.example/orders?token=sesame\" }",
        "csv = \"local.csv\"",
    );
    std::fs::write(dir.join("local.toml"), text).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_waits_for_nothing_and_an_app_that_has_to_says_so_until_it_need_not() {
    let deployment = Deployment::new();
    let text = manifest(1, "");
    std::fs::write(deployment.apps.path().join("orders.toml"), &text).unwrap();
    write_local(&deployment);
    let h = hosted(&deployment).await;
    assert_eq!(probe(h.admin, "/readyz").await.0, 200);
    // Both series are there before there is anything to count, for a rate to start from.
    let page = scrape(h.admin).await;
    let never = [("outcome", "unpublished")];
    assert_eq!(page.value("dagpane_apps_compiled_total", &never), 0.0);
    let never = [("reason", "unpublished")];
    assert_eq!(page.value("dagpane_requests_refused_total", &never), 0.0);

    let (status, head, body) = get(h.app, "/", "orders.localhost").await;
    assert_eq!(status, 503, "{body}");
    assert!(body.contains("has not been published"), "{body}");
    assert!(!body.contains("api.example"), "{body}");
    assert!(head.contains("retry-after: 5") && head.contains("refresh: 5"));
    // The socket too, for a page that was open before this process was.
    let request = "ws://orders.localhost/ws".into_client_request().unwrap();
    let stream = tokio::net::TcpStream::connect(h.app).await.unwrap();
    assert!(tokio_tungstenite::client_async(request, stream)
        .await
        .is_err());
    // Every other app is served as if there were no store.
    assert_eq!(get(h.app, "/", "local.localhost").await.0, 200);

    // Not a manifest that does not compile, for whoever is paged for one.
    let page = scrape(h.admin).await;
    let compiled = |outcome| page.value("dagpane_apps_compiled_total", &[("outcome", outcome)]);
    assert_eq!(compiled("unpublished"), 2.0);
    assert_eq!((compiled("ok"), compiled("failed")), (1.0, 0.0));
    let refused = |reason| page.value("dagpane_requests_refused_total", &[("reason", reason)]);
    assert_eq!(refused("unpublished"), 2.0);
    assert_eq!(refused("compile_failed"), 0.0);

    deployment.publish(&parse(&text).unwrap(), 3, AT);
    assert_eq!(get(h.app, "/", "orders.localhost").await.0, 200);
    let page = scrape(h.admin).await;
    let labels = [("app", "orders"), ("source", "orders")];
    let read = page.value("dagpane_source_data_timestamp_seconds", &labels);
    assert_eq!((read * 1000.0).round() as u64, AT);
    let (mut socket, init) = open(h.app, "orders.localhost").await;
    assert_eq!(orders(&init).as_deref(), Some("3"));
    assert_eq!(stands(&init)["as_of_unix_ms"], AT);

    // And from there on as any app is: what is published reaches the page, and the copy that the
    // next viewer opens on.
    deployment.publish(&parse(&text).unwrap(), 9, AT + 60_000);
    let told = next_of(&mut socket, "reloaded").await;
    assert_eq!(orders(&told).as_deref(), Some("9"));
    let (_other, init) = open(h.app, "orders.localhost").await;
    assert_eq!(orders(&init).as_deref(), Some("9"));
}

/// Nothing is wrong with the manifest, whoever is paged for one that is; and the page is there again
/// when the rows are.
#[tokio::test(flavor = "multi_thread")]
async fn an_app_whose_rows_have_gone_from_the_store_is_one_that_waits_for_a_worker() {
    let deployment = Deployment::new();
    let text = manifest(1, "");
    std::fs::write(deployment.apps.path().join("orders.toml"), &text).unwrap();
    let parsed = parse(&text).unwrap();
    deployment.publish(&parsed, 3, AT);
    deployment.expire(&parsed);
    let h = hosted(&deployment).await;
    let (status, head, body) = get(h.app, "/", "orders.localhost").await;
    assert_eq!(status, 503, "{body}");
    assert!(head.contains("retry-after: 5"), "{head}");
    assert_eq!(h.host.unpublished(), Some(1));
    deployment.publish(&parsed, 4, AT + 60_000);
    assert_eq!(get(h.app, "/", "orders.localhost").await.0, 200);
}

/// Everybody who was looking at an app reconnects to a process that has not read it yet, over a
/// store that takes its time. One thread serves every request here, and it is not the one that
/// waits.
#[tokio::test]
async fn a_herd_at_one_app_is_one_compile_and_keeps_nobody_from_another() {
    let deployment = Deployment::new();
    let text = manifest(3600, "");
    std::fs::write(deployment.apps.path().join("orders.toml"), &text).unwrap();
    write_local(&deployment);
    deployment.publish(&parse(&text).unwrap(), 3, AT);
    deployment.store.slow_ms.store(1_500, Ordering::SeqCst);
    let h = hosted(&deployment).await;

    let app = h.app;
    let herd: Vec<_> = (0..40)
        .map(|_| tokio::spawn(async move { get(app, "/", "orders.localhost").await.0 }))
        .collect();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(get(h.app, "/", "local.localhost").await.0, 200);
    assert!(
        herd.iter().all(|viewer| !viewer.is_finished()),
        "a viewer of one app waited for another's store"
    );
    for viewer in herd {
        assert_eq!(viewer.await.unwrap(), 200);
    }
    assert_eq!(h.host.compiles().ok, 2, "one for each app");
    assert_eq!(deployment.asked(), 2, "a status and a file");
}

/// The same herd at an app that cannot be opened: one of them finds out, and it is every one's
/// answer, rather than forty waits in a row.
#[tokio::test]
async fn a_herd_at_an_app_that_cannot_open_is_told_so_together() {
    let deployment = Deployment::new();
    std::fs::write(
        deployment.apps.path().join("orders.toml"),
        manifest(3600, ""),
    )
    .unwrap();
    deployment.store.slow_ms.store(700, Ordering::SeqCst);
    let h = hosted(&deployment).await;
    let app = h.app;
    let herd: Vec<_> = (0..40)
        .map(|_| tokio::spawn(async move { get(app, "/", "orders.localhost").await.0 }))
        .collect();
    for viewer in herd {
        assert_eq!(viewer.await.unwrap(), 503);
    }
    let compiles = h.host.unpublished().unwrap();
    assert!(compiles <= 3, "{compiles} compiles for one herd");
    // Whoever comes later is not told what somebody else was.
    let text = manifest(3600, "");
    deployment.publish(&parse(&text).unwrap(), 3, AT);
    assert_eq!(get(h.app, "/", "orders.localhost").await.0, 200);
}

/// A manifest that is broken stays that, whatever its sources are read from.
#[tokio::test]
async fn a_manifest_that_does_not_compile_is_not_said_to_wait_for_anything() {
    let deployment = Deployment::new();
    let text = manifest(3600, "").replace("from = \"orders\"", "from = \"odrers\"");
    std::fs::write(deployment.apps.path().join("orders.toml"), &text).unwrap();
    deployment.publish(&parse(&text).unwrap(), 3, AT);
    let h = hosted(&deployment).await;
    let (status, _, body) = get(h.app, "/", "orders.localhost").await;
    assert_eq!(status, 500);
    assert!(body.contains("did not compile"), "{body}");
    // Nor is a store that can never be read.
    std::fs::write(
        deployment.apps.path().join("orders.toml"),
        manifest(3600, ""),
    )
    .unwrap();
    deployment.store.unusable.store(true, Ordering::SeqCst);
    assert_eq!(get(h.app, "/", "orders.localhost").await.0, 500);
    assert_eq!(h.host.unpublished(), Some(0));
}
