//! `dagpane worker`, as somebody runs it: what it prints, and what it exits with. What a worker
//! does among other workers is `dagpane-serve`'s to test, on a clock that a test can move.

#![cfg(feature = "snapshots")]

use std::path::Path;
use std::process::{Command, Output};

/// A directory with an empty store in it, `store`. One that is not there is not made: it is
/// a volume that was not mounted.
fn with_a_store() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("store")).unwrap();
    dir
}

fn write(dir: &Path, name: &str, text: &str) {
    std::fs::write(dir.join(name), text).unwrap();
}

/// `dagpane worker <args>` in `dir`, run to its end.
fn worker(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dagpane"))
        .arg("worker")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn out(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn err(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

const FILES_ONLY: &str = "[app]\ntitle = \"Files\"\n\n[[source]]\nname = \"orders\"\n\
                          csv = \"orders.csv\"\n";

#[test]
fn an_app_with_nothing_to_pull_is_said_to_have_nothing() {
    let dir = with_a_store();
    write(dir.path(), "files.toml", FILES_ONLY);
    let done = worker(
        dir.path(),
        &["files.toml", "--snapshots", "store", "--once"],
    );
    assert_eq!(done.status.code(), Some(0), "{}", err(&done));
    assert!(
        out(&done).contains("files has no http, sql or bucket source, so there is nothing to pull"),
        "{}",
        out(&done)
    );
}

#[test]
fn a_manifest_that_is_not_good_is_an_error_when_it_is_named_and_when_it_is_read_once() {
    let dir = with_a_store();
    std::fs::create_dir(dir.path().join("apps")).unwrap();
    write(dir.path(), "apps/files.toml", FILES_ONLY);
    write(dir.path(), "apps/half.toml", "[app]\ntitle = \"Ha");
    for named in ["apps/half.toml", "apps/none.toml"] {
        let done = worker(dir.path(), &["apps", named, "--snapshots", "store"]);
        assert_eq!(done.status.code(), Some(1));
        assert!(err(&done).contains(named), "{}", err(&done));
    }
    // One of a directory stops nothing, but a run that is to have read everything has not.
    let done = worker(dir.path(), &["apps", "--snapshots", "store", "--once"]);
    assert_eq!(done.status.code(), Some(1));
    let said = err(&done);
    assert!(said.contains("half.toml"), "{said}");
    assert!(said.contains("1 manifest(s) that could not be"), "{said}");
}

#[test]
fn the_flags_it_cannot_do_without_are_asked_for() {
    let dir = with_a_store();
    write(dir.path(), "files.toml", FILES_ONLY);
    for (args, wanted) in [
        (&["files.toml"][..], "--snapshots <STORE>"),
        (&["--snapshots", "store"][..], "<APP|DIR>"),
        (
            &["files.toml", "--snapshots", "store", "--parallel", "0"][..],
            "--parallel",
        ),
    ] {
        let done = worker(dir.path(), args);
        assert_eq!(done.status.code(), Some(2));
        assert!(err(&done).contains(wanted), "{}", err(&done));
    }
}

#[test]
fn a_store_that_is_not_there_is_an_error_and_not_a_directory_to_make() {
    let dir = with_a_store();
    write(dir.path(), "files.toml", FILES_ONLY);
    let done = worker(dir.path(), &["files.toml", "--snapshots", "volume"]);
    assert_eq!(done.status.code(), Some(1));
    let said = err(&done);
    assert!(said.starts_with("dagpane: --snapshots: "), "{said}");
    assert!(!dir.path().join("volume").exists());
}

/// A build without the client a source needs says so, as `dagpane check` does, rather than
/// pulling the rest and leaving a dashboard with a source nobody reads.
#[cfg(not(feature = "http"))]
#[test]
fn a_source_this_build_cannot_read_is_refused_in_the_sources_own_words() {
    let dir = with_a_store();
    write(
        dir.path(),
        "sales.toml",
        "[app]\ntitle = \"Sales\"\n\n[[source]]\nname = \"orders\"\nrefresh_secs = 30\n\
         http = { url = \"https://origin.example/orders\" }\n",
    );
    let done = worker(dir.path(), &["sales.toml", "--snapshots", "store"]);
    assert_eq!(done.status.code(), Some(1));
    let said = err(&done);
    assert!(
        said.contains("sales.toml") && said.contains("orders") && said.contains("`http` feature"),
        "{said}"
    );
}

#[cfg(all(unix, feature = "http"))]
mod over_http {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::process::{Child, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::*;

    /// An origin that answers with a small CSV, or refuses, and counts what it is asked.
    struct Origin {
        port: u16,
        asked: Arc<AtomicU64>,
    }

    fn origin(status: &'static str) -> Origin {
        origin_on(TcpListener::bind("127.0.0.1:0").unwrap(), status)
    }

    /// [`origin`], which answers from now on whoever has asked `listener`.
    fn origin_on(listener: TcpListener, status: &'static str) -> Origin {
        let port = listener.local_addr().unwrap().port();
        let asked = Arc::new(AtomicU64::new(0));
        let counts = Arc::clone(&asked);
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let mut socket = socket.unwrap();
                let mut request = String::new();
                let mut reader = BufReader::new(socket.try_clone().unwrap());
                while reader.read_line(&mut request).is_ok_and(|n| n > 2) {}
                if request.starts_with("GET") {
                    counts.fetch_add(1, Ordering::SeqCst);
                }
                let rows = "id,amount\n1,10\n2,20\n";
                let length = rows.len();
                let body = match request.starts_with("HEAD") {
                    true => "",
                    false => rows,
                };
                let _ = write!(
                    socket,
                    "HTTP/1.1 {status}\r\nETag: \"1\"\r\nContent-Type: text/csv\r\n\
                     Content-Length: {length}\r\nConnection: close\r\n\r\n{body}"
                );
            }
        });
        Origin { port, asked }
    }

    fn sales(dir: &Path, origin: &Origin) {
        sales_at(dir, origin.port);
    }

    fn sales_at(dir: &Path, port: u16) {
        let url = format!("http://127.0.0.1:{port}/orders.csv");
        write(
            dir,
            "sales.toml",
            &format!(
                "[app]\ntitle = \"Sales\"\n\n[[source]]\nname = \"orders\"\nrefresh_secs = 1\n\
                 http = {{ url = \"{url}\" }}\n"
            ),
        );
    }

    fn statuses(dir: &Path) -> Vec<serde_json::Value> {
        let Ok(sources) = std::fs::read_dir(dir.join("store/v1/sources")) else {
            return Vec::new();
        };
        let paths = sources.map(|key| key.unwrap().path().join("status.json"));
        let read = paths.filter_map(|path| std::fs::read(path).ok());
        read.map(|status| serde_json::from_slice(&status).unwrap())
            .collect()
    }

    #[test]
    fn once_publishes_and_exits_0_and_exits_1_when_a_source_could_not_be_read() {
        let dir = with_a_store();
        let good = origin("200 OK");
        sales(dir.path(), &good);
        let args = ["sales.toml", "--snapshots", "store", "--once"];
        let done = worker(dir.path(), &args);
        assert_eq!(done.status.code(), Some(0), "{}", err(&done));
        assert_eq!(good.asked.load(Ordering::SeqCst), 1);
        let said = out(&done);
        assert!(said.contains("sales: orders — read in "), "{said}");
        assert!(said.contains("2 row(s), published"), "{said}");
        let status = statuses(dir.path()).remove(0);
        assert_eq!(status["snapshot"]["rows"], 2);
        assert_eq!(status["expect_by_unix_ms"], serde_json::Value::Null);
        assert_eq!(status["dagpane"], env!("CARGO_PKG_VERSION"));

        let bad = origin("500 Internal Server Error");
        sales(dir.path(), &bad);
        let done = worker(dir.path(), &args);
        assert_eq!(done.status.code(), Some(1));
        let said = err(&done);
        assert!(
            said.contains("1 of 1 source(s) could not be read"),
            "{said}"
        );
    }

    /// It has done all that it was asked to, whether or not anybody can read so. It exited 101, and
    /// what runs it on a schedule took that for a failure and ran it again.
    #[test]
    fn once_exits_0_after_whatever_read_stdout_has_gone() {
        let dir = with_a_store();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        sales_at(dir.path(), listener.local_addr().unwrap().port());
        let mut running = Running(
            Command::new(env!("CARGO_BIN_EXE_dagpane"))
                .args(["worker", "sales.toml", "--snapshots", "store", "--once"])
                .current_dir(dir.path())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut first = String::new();
        let mut stdout = BufReader::new(running.0.stdout.take().unwrap());
        stdout.read_line(&mut first).unwrap();
        assert!(first.starts_with("dagpane: once"), "{first}");

        drop(stdout);
        let _origin = origin_on(listener, "200 OK");
        assert_eq!(running.0.wait().unwrap().code(), Some(0));
        assert_eq!(statuses(dir.path())[0]["snapshot"]["rows"], 2);
    }

    /// A worker that is running, and is not left running by a test that fails.
    struct Running(Child);

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn get(port: u16, path: &str) -> String {
        let mut socket = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let ask = format!("GET {path} HTTP/1.1\r\nHost: worker\r\nConnection: close\r\n\r\n");
        socket.write_all(ask.as_bytes()).unwrap();
        let mut answer = String::new();
        socket.read_to_string(&mut answer).unwrap();
        answer
    }

    /// `dagpane worker` on [`sales`] in `dir`, ready: the process, the rest of its stdout, and the
    /// port of its probes.
    fn ready(
        dir: &Path,
    ) -> (
        Running,
        std::io::Lines<BufReader<std::process::ChildStdout>>,
        u16,
    ) {
        let mut running = Running(
            Command::new(env!("CARGO_BIN_EXE_dagpane"))
                .args(["worker", "sales.toml", "--snapshots", "store"])
                .args(["--admin-bind", "127.0.0.1", "--admin-port", "0"])
                .current_dir(dir)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut lines = BufReader::new(running.0.stdout.take().unwrap()).lines();
        let probes = lines
            .by_ref()
            .map(|line| line.unwrap())
            .find(|line| line.starts_with("dagpane: probes"))
            .unwrap();
        let (_, at) = probes.split_once("http://127.0.0.1:").unwrap();
        let port: u16 = at.split('/').next().unwrap().parse().unwrap();

        let started = Instant::now();
        while !get(port, "/readyz").starts_with("HTTP/1.1 200") {
            assert!(started.elapsed() < Duration::from_secs(10), "never ready");
            std::thread::sleep(Duration::from_millis(20));
        }
        (running, lines, port)
    }

    /// Send SIGTERM, and what it exits with.
    fn terminate(running: &mut Running) -> Option<i32> {
        let pid = running.0.id().to_string();
        let sent = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
        assert!(sent.success());
        running.0.wait().unwrap().code()
    }

    /// How many workers the store says there are.
    fn heartbeats(dir: &Path) -> usize {
        std::fs::read_dir(dir.join("store/v1/workers"))
            .unwrap()
            .flat_map(|set| std::fs::read_dir(set.unwrap().path()).unwrap())
            .count()
    }

    #[test]
    fn a_worker_says_where_its_probes_are_is_ready_and_exits_0_when_it_is_terminated() {
        let dir = with_a_store();
        sales(dir.path(), &origin("200 OK"));
        let (mut running, lines, port) = ready(dir.path());
        assert!(get(port, "/healthz").contains("\"kind\":\"worker\""));
        let page = get(port, "/metrics");
        let version = env!("CARGO_PKG_VERSION");
        let build = format!("dagpane_build_info{{version=\"{version}\",role=\"worker\"}} 1");
        assert!(page.contains(&build), "{page}");
        assert!(page.contains("dagpane_worker_sources{state=\"held\"} 1"));

        assert_eq!(terminate(&mut running), Some(0));
        let rest: Vec<String> = lines.map(|line| line.unwrap()).collect();
        assert_eq!(rest.last().unwrap(), "dagpane: stopped");
        // Nobody has to wait to find out that it is gone.
        assert_eq!(heartbeats(dir.path()), 0);
        assert!(statuses(dir.path())[0]["expect_by_unix_ms"].is_u64());
    }

    /// The first thing a worker does when it is told to stop is to say so. A line that could not be
    /// written used to end it there, before it had given its sources up, and the others waited out
    /// its heartbeat for them.
    #[test]
    fn a_worker_whose_stdout_nobody_reads_still_gives_its_sources_up_when_it_is_terminated() {
        let dir = with_a_store();
        sales(dir.path(), &origin("200 OK"));
        let (mut running, lines, _) = ready(dir.path());
        assert_eq!(heartbeats(dir.path()), 1);
        drop(lines);
        assert_eq!(terminate(&mut running), Some(0));
        assert_eq!(heartbeats(dir.path()), 0);
    }
}
