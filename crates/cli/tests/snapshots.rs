//! `dagpane serve --snapshots` and `dagpane host --snapshots`, run as an operator runs them: the
//! lines they print, what the probes say meanwhile, and how they end.
//!
//! The worker is played by the functions that write to a store, so that a test says when it does.

#![cfg(feature = "snapshots")]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dagpane_app::manifest::{parse, text_source};
use dagpane_app::snapshot::{
    write_snapshot, write_status, DirStore, Expect, Failing, Status, Store,
};
use dagpane_app::source::source_key;
use dagpane_app::{SourceError, SourceReader};
use dagpane_core::frame::frame_digest;

const ORDERS: &str = r#"
[app]
title = "Orders"

[[source]]
name = "orders"
http = { url = "https://api.example/orders?token=sesame" }
refresh_secs = 3600

[[cell]]
name = "n"
from = "orders"
[[cell.step]]
count = true

[[pane]]
cell = "n"
metric = { label = "Orders" }
"#;

/// Nothing a worker would read.
const LOCAL: &str = r#"
[app]
title = "Local"

[[source]]
name = "orders"
csv = "orders.csv"

[[cell]]
name = "n"
from = "orders"
[[cell.step]]
count = true

[[pane]]
cell = "n"
metric = { label = "Orders" }
"#;

/// A directory of apps and a store beside it.
struct Deployment {
    dir: tempfile::TempDir,
    store: DirStore,
}

impl Deployment {
    fn new() -> Deployment {
        let dir = tempfile::tempdir().unwrap();
        for made in ["apps", "store"] {
            std::fs::create_dir(dir.path().join(made)).unwrap();
        }
        std::fs::write(dir.path().join("apps/orders.csv"), "id\n1\n2\n").unwrap();
        let store = DirStore::open(&dir.path().join("store")).unwrap();
        Deployment { dir, store }
    }

    fn app(&self, name: &str, text: &str) -> String {
        let path = self.dir.path().join("apps").join(name);
        std::fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_string()
    }

    fn at(&self, name: &str) -> String {
        let path: PathBuf = self.dir.path().join(name);
        path.to_str().unwrap().to_string()
    }

    fn worker(&self, publishes: Option<&str>, failing: Option<Failing>) {
        let manifest = parse(ORDERS).unwrap();
        let spec = &manifest.source[0];
        let key = source_key(spec).unwrap();
        let store: &dyn Store = &self.store;
        let snapshot = publishes.map(|text| {
            let origin = Arc::new(text_source(spec, text).unwrap());
            let frame = SourceReader::over(spec, origin)
                .unwrap()
                .read()
                .unwrap()
                .frame;
            write_snapshot(store, &key, &*frame, frame_digest(&*frame), None, 7).unwrap()
        });
        let status = Status {
            snapshot,
            failing,
            ..Status::parse(br#"{"source":"orders","from":"url https://api.example/orders"}"#)
                .unwrap()
        };
        write_status(store, &key, &status, Expect::Any).unwrap();
    }
}

/// A `dagpane` process, killed when the test lets go of it, and what it has printed so far.
struct Running {
    child: Child,
    said: Arc<Mutex<String>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Running {
    /// Start `dagpane` with `args`, on loopback and on ports the kernel picks.
    fn start(args: &[&str]) -> Running {
        let on = "--bind 127.0.0.1 --port 0 --admin-bind 127.0.0.1 --admin-port 0";
        let mut child = Command::new(env!("CARGO_BIN_EXE_dagpane"))
            .args(args)
            .args(on.split(' '))
            .args(["--drain-seconds", "0"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the binary was built by the test harness");
        let said = Arc::new(Mutex::new(String::new()));
        let printed: [Box<dyn Read + Send>; 2] = [
            Box::new(child.stdout.take().unwrap()),
            Box::new(child.stderr.take().unwrap()),
        ];
        for stream in printed {
            let said = Arc::clone(&said);
            std::thread::spawn(move || {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    said.lock().unwrap().push_str(&(line + "\n"));
                }
            });
        }
        Running { child, said }
    }

    fn said(&self) -> String {
        self.said.lock().unwrap().clone()
    }

    /// The first line it printed containing `needle`, waiting up to 30 s for it.
    fn line(&self, needle: &str) -> String {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            let said = self.said();
            if let Some(line) = said.lines().find(|line| line.contains(needle)) {
                return line.to_string();
            }
            assert!(
                Instant::now() < until,
                "it never printed {needle:?}:\n{said}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The port in the URL on the line containing `needle`.
    fn port(&self, needle: &str) -> u16 {
        let line = self.line(needle);
        let authority = line.split("http://").nth(1).unwrap();
        let authority = authority.split(['/', ' ']).next().unwrap();
        authority.rsplit_once(':').unwrap().1.parse().unwrap()
    }

    /// Wait for it to end by itself.
    fn ended(&mut self) -> ExitStatus {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < until, "still running:\n{}", self.said());
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// `GET path` at `host`: the status, and everything after the status line.
fn get(port: u16, host: &str, path: &str) -> (u16, String) {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut said = String::new();
    stream.read_to_string(&mut said).unwrap();
    let status = said.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, said)
}

#[test]
fn serve_waits_for_a_worker_and_says_so_and_serves_once_it_has_published() {
    let deployment = Deployment::new();
    let app = deployment.app("orders.toml", ORDERS);
    let store = deployment.at("store");
    let served = Running::start(&["serve", &app, "--snapshots", &store]);

    let probes = served.port("probes ");
    served.line("waiting   up to 120 s for a worker to publish orders");
    let why = served.line("  orders — ");
    assert!(why.contains("start `dagpane worker`"), "{why}");
    let (status, ready) = get(probes, "kubelet", "/readyz");
    assert_eq!(status, 503);
    assert!(ready.contains(r#""waiting_for":["orders"]"#), "{ready}");
    assert_eq!(get(probes, "kubelet", "/healthz").0, 200);
    assert!(!served.said().contains("dagpane: app "), "not yet");

    // What its worker cannot do is said here, once, by the process somebody is looking at.
    let error = SourceError::Unreachable {
        source: "url https://api.example/orders".to_string(),
        reason: "HTTP 503".to_string(),
    };
    deployment.worker(None, Some(Failing::new(&error, 7)));
    served.line("HTTP 503");
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(
        served.said().matches("HTTP 503").count(),
        1,
        "{}",
        served.said()
    );

    deployment.worker(Some("id\n1\n2\n3\n"), None);
    served.line("  orders — published");
    served.line("dagpane: Orders — 2 cells, 1 panes");
    let port = served.port("dagpane: app ");
    assert_eq!(get(port, "orders", "/").0, 200);
    assert_eq!(get(probes, "kubelet", "/readyz").0, 200);
    assert!(!served.said().contains("sesame"), "{}", served.said());
}

/// Its last two start-up lines are said once there are rows, which may be a long while after the
/// others. One that nobody could read ended the replica.
#[test]
fn a_serve_whose_stdout_nobody_reads_any_more_still_serves_what_is_published() {
    let deployment = Deployment::new();
    let app = deployment.app("orders.toml", ORDERS);
    let store = deployment.at("store");
    let on = "--bind 127.0.0.1 --port 0 --admin-bind 127.0.0.1 --admin-port 0";
    let mut child = Command::new(env!("CARGO_BIN_EXE_dagpane"))
        .args(["serve", &app, "--snapshots", &store])
        .args(on.split(' '))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut said = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut served = Running {
        child,
        said: Arc::default(),
    };
    let probes = said
        .by_ref()
        .map(Result::unwrap)
        .find(|line| line.contains("probes "));
    *served.said.lock().unwrap() = probes.unwrap();
    let probes = served.port("probes ");
    assert_eq!(get(probes, "kubelet", "/readyz").0, 503);

    drop(said);
    deployment.worker(Some("id\n1\n"), None);
    let until = Instant::now() + Duration::from_secs(30);
    while get(probes, "kubelet", "/readyz").0 != 200 {
        assert!(served.child.try_wait().unwrap().is_none(), "it ended");
        assert!(Instant::now() < until, "never ready");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_serve_whose_wait_is_over_fails_and_names_what_it_waited_for() {
    let deployment = Deployment::new();
    let app = deployment.app("orders.toml", ORDERS);
    let store = deployment.at("store");
    let wait = ["--snapshots-wait-seconds", "1"];
    let args = [&["serve", &app, "--snapshots", &store], &wait[..]].concat();
    let mut served = Running::start(&args);
    assert_eq!(served.ended().code(), Some(1));
    let why = served.line("not every source of this app was published within 1 s");
    assert!(why.contains("orders.toml: ") && why.contains("orders — "));

    // Without a wait it looks once, and promises none.
    let wait = ["--snapshots-wait-seconds", "0"];
    let args = [&["serve", &app, "--snapshots", &store], &wait[..]].concat();
    let mut served = Running::start(&args);
    assert_eq!(served.ended().code(), Some(1));
    served.line("not every source of this app is published: orders — ");
    assert!(!served.said().contains("waiting"), "{}", served.said());

    // A store that is not there is found out before anything else is done.
    let mut served = Running::start(&["serve", &app, "--snapshots", &deployment.at("nowhere")]);
    assert_eq!(served.ended().code(), Some(1));
    served.line("--snapshots: directory");
    assert!(!served.said().contains("http://"), "{}", served.said());
}

#[cfg(unix)]
#[test]
fn a_sigterm_while_serve_waits_ends_it_at_once_and_in_order() {
    let deployment = Deployment::new();
    let app = deployment.app("orders.toml", ORDERS);
    let mut served = Running::start(&["serve", &app, "--snapshots", &deployment.at("store")]);
    served.line("  orders — ");
    let pid = served.child.id().to_string();
    assert!(Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap()
        .success());
    let asked = Instant::now();
    assert_eq!(served.ended().code(), Some(0), "{}", served.said());
    assert!(asked.elapsed() < Duration::from_secs(5));
    served.line("asked to stop before the app was ready");
}

#[test]
fn an_app_with_nothing_to_publish_says_so_and_is_served() {
    let deployment = Deployment::new();
    let app = deployment.app("local.toml", LOCAL);
    let store = deployment.at("store");
    let served = Running::start(&["serve", &app, "--snapshots", &store]);
    served.line("this app has no http, sql or bucket source, so nothing is read from it");
    let port = served.port("dagpane: app ");
    assert_eq!(get(port, "local", "/").0, 200);
    assert!(!served.said().contains("waiting"), "{}", served.said());

    let apps = deployment.at("apps");
    let hosted = Running::start(&["host", &apps, "--snapshots", &store]);
    hosted.line("no app here has an http, sql or bucket source, so nothing is read from it");
    assert_eq!(
        get(
            hosted.port("http://local.localhost:"),
            "local.localhost",
            "/"
        )
        .0,
        200
    );
}

#[test]
fn host_starts_without_a_worker_and_its_app_opens_once_there_has_been_one() {
    let deployment = Deployment::new();
    deployment.app("orders.toml", ORDERS);
    let store = deployment.at("store");
    let hosted = Running::start(&["host", &deployment.at("apps"), "--snapshots", &store]);
    hosted.line("every http, sql and bucket source is read from it, never from its origin");
    let port = hosted.port("http://orders.localhost:");
    assert_eq!(get(hosted.port("probes "), "kubelet", "/readyz").0, 200);

    // Asked for as often as a page that retries asks, and said once.
    for _ in 0..3 {
        let (status, page) = get(port, "orders.localhost", "/");
        assert_eq!(status, 503);
        assert!(page.contains("has not been published"), "{page}");
    }
    let why = hosted.line("cannot be served yet");
    assert!(why.contains("no worker has published `orders`"), "{why}");
    assert_eq!(hosted.said().matches("cannot be served yet").count(), 1);

    deployment.worker(Some("id\n1\n"), None);
    assert_eq!(get(port, "orders.localhost", "/").0, 200);

    let mut nowhere = Running::start(&[
        "host",
        &deployment.at("apps"),
        "--snapshots",
        &deployment.at("nowhere"),
    ]);
    assert_eq!(nowhere.ended().code(), Some(1));
    assert!(!nowhere.said().contains("http://"));
}

fn refused(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_dagpane"))
        .args(args)
        .output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0));
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn the_flags_are_refused_where_they_would_do_nothing() {
    let sales = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/sales.toml");
    let sales = sales.to_str().unwrap();
    let run = refused(&["run", sales, "--snapshots", "store"]);
    assert!(run.contains("unexpected argument '--snapshots'"), "{run}");
    let wait = refused(&["serve", sales, "--snapshots-wait-seconds", "5"]);
    assert!(
        wait.contains("--snapshots <STORE>"),
        "a wait for nothing: {wait}"
    );
    let host = refused(&["host", "apps", "--snapshots-wait-seconds", "5"]);
    assert!(host.contains("unexpected argument"), "{host}");
    // And a secret in a store's name goes no further.
    let secret = "s3://key:hunter2@bucket/x?token=sesame";
    let store = refused(&["serve", sales, "--snapshots", secret]);
    assert!(
        !store.contains("hunter2") && !store.contains("sesame"),
        "{store}"
    );
}
