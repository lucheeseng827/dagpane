//! A server whose output nobody reads any more: the log shipper it was piped into has gone, or
//! the disk its log is on is full. Each test starts the real binary, closes the end of the pipe
//! that reads it, and then has the server do the thing it writes a line about.
//!
//! What must survive is the page. A line that cannot be written used to end the task that wrote
//! it, and the task that writes most of them is the one that refreshes the app: the page kept the
//! rows it had, with nothing on it, in `/readyz` or in `/metrics` to say that they had stopped.
//!
//! And a server whose output somebody holds and has stopped reading, as a log driver does when its
//! own server is away. A line then used to wait for as long as that lasted, on a thread that
//! serves requests. Once that was mended a panic still did, and so did the line that says why a
//! command could not go on: the process that was over stayed, and nothing started another.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use futures_util::StreamExt;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

#[path = "../../serve/tests/support/stderr.rs"]
mod stderr;

use stderr::{closed, ended, full};

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// How long to wait for anything the server is expected to do: many times the one second it
/// refreshes on.
const PATIENCE: Duration = Duration::from_secs(20);

const MANIFEST: &str = r#"
[app]
title = "Unheard"

[[source]]
name = "sales"
csv = "sales.csv"
refresh_secs = 1

[[cell]]
name = "rows"
from = "sales"
[[cell.step]]
count = true

[[pane]]
id = "rows"
cell = "rows"
metric = { label = "Rows" }
"#;

fn write_rows(dir: &Path, rows: usize) {
    let mut text = String::from("region,amount\n");
    for i in 0..rows {
        text.push_str(&format!("r{},{i}\n", i % 3));
    }
    // In one step, so that no refresh reads half a file.
    std::fs::write(dir.join("next"), text).unwrap();
    std::fs::rename(dir.join("next"), dir.join("sales.csv")).unwrap();
}

/// A `dagpane` process, killed when the test lets go of it.
struct Server {
    child: Child,
    port: u16,
    host: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    /// Start `dagpane <words>` and read its stdout as far as the line that has its address. The
    /// pipes are handed back open, for the test to close.
    fn start(
        words: &[&str],
    ) -> (
        Server,
        impl BufRead + Send + 'static,
        std::process::ChildStderr,
    ) {
        let mut child = Command::new(env!("CARGO_BIN_EXE_dagpane"))
            .args(words)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let stderr = child.stderr.take().unwrap();
        let hosted = words[0] == "host";
        let marker = if hosted {
            "app.localhost:"
        } else {
            "http://127.0.0.1:"
        };
        let mut line = String::new();
        let port = loop {
            line.clear();
            assert_ne!(stdout.read_line(&mut line).unwrap(), 0, "it did not start");
            let Some((_, after)) = line.split_once(marker) else {
                continue;
            };
            // The probes are on another port, and that line comes first.
            if line.contains("/healthz") {
                continue;
            }
            let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
            break digits.parse().unwrap();
        };
        let host = if hosted {
            format!("app.localhost:{port}")
        } else {
            format!("127.0.0.1:{port}")
        };
        (Server { child, port, host }, stdout, stderr)
    }

    async fn view(&self) -> Socket {
        let mut request = format!("ws://127.0.0.1:{}/ws", self.port)
            .into_client_request()
            .unwrap();
        let headers = request.headers_mut();
        headers.insert("host", self.host.parse().unwrap());
        headers.insert("origin", format!("http://{}", self.host).parse().unwrap());
        let (socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
        socket
    }
}

/// Read frames until one shows `rows` as the count.
async fn shows(socket: &mut Socket, rows: usize) {
    let wanted = format!("\"value\":\"{rows}\"");
    let seen = tokio::time::timeout(PATIENCE, frame_with(socket, &wanted)).await;
    assert!(
        seen.is_ok(),
        "the page never showed {rows} rows: its refreshes have stopped"
    );
}

/// Read frames until one contains `wanted`.
async fn frame_with(socket: &mut Socket, wanted: &str) {
    while let Some(message) = socket.next().await {
        let message = message.expect("the connection stays open");
        if message.to_text().is_ok_and(|text| text.contains(wanted)) {
            return;
        }
    }
    panic!("the connection closed");
}

fn app_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("app.toml"), MANIFEST).unwrap();
    write_rows(dir.path(), 4);
    dir
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_is_refreshed_after_whatever_read_stdout_has_gone() {
    let dir = app_dir();
    let app = dir.path().join("app.toml");
    let (server, stdout, _stderr) = Server::start(&[
        "serve",
        app.to_str().unwrap(),
        "--port",
        "0",
        "--bind",
        "127.0.0.1",
        "--admin-port",
        "0",
    ]);
    let mut page = server.view().await;
    shows(&mut page, 4).await;

    drop(stdout);
    // Every refresh writes a line to stdout, so the second is the one that shows the first
    // did not end the schedule.
    for rows in [5, 6] {
        write_rows(dir.path(), rows);
        shows(&mut page, rows).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_recovers_from_a_failed_refresh_after_whatever_read_stderr_has_gone() {
    let dir = app_dir();
    let app = dir.path().join("app.toml");
    let (server, _stdout, stderr) = Server::start(&[
        "serve",
        app.to_str().unwrap(),
        "--port",
        "0",
        "--bind",
        "127.0.0.1",
        "--admin-port",
        "0",
    ]);
    let mut page = server.view().await;
    shows(&mut page, 4).await;

    drop(stderr);
    // A refresh that fails writes a line to stderr.
    std::fs::remove_file(dir.path().join("sales.csv")).unwrap();
    tokio::time::timeout(PATIENCE, frame_with(&mut page, "\"failing\""))
        .await
        .expect("the page says the refresh is failing");
    write_rows(dir.path(), 5);
    shows(&mut page, 5).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_of_a_hosts_is_refreshed_after_whatever_read_stdout_has_gone() {
    let dir = app_dir();
    let (server, stdout, _stderr) = Server::start(&[
        "host",
        dir.path().to_str().unwrap(),
        "--port",
        "0",
        "--admin-port",
        "0",
    ]);
    let mut page = server.view().await;
    shows(&mut page, 4).await;

    drop(stdout);
    for rows in [5, 6] {
        write_rows(dir.path(), rows);
        shows(&mut page, rows).await;
    }
}

/// The first line of the answer to a page request for `app`, on a connection of its own.
fn page_of(server: &Server, app: &str) -> std::io::Result<String> {
    let mut socket = TcpStream::connect(("127.0.0.1", server.port))?;
    socket.set_read_timeout(Some(PATIENCE))?;
    let host = format!("{app}.localhost:{}", server.port);
    let ask = format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    socket.write_all(ask.as_bytes())?;
    let mut first = String::new();
    BufReader::new(socket).read_line(&mut first)?;
    Ok(first)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_answers_and_stops_while_nobody_reads_the_stderr_it_fills() {
    let dir = app_dir();
    std::fs::write(dir.path().join("broken.toml"), "[app]\ntitle = \"Bro").unwrap();
    let (mut server, _stdout, _stderr) = Server::start(&[
        "host",
        dir.path().to_str().unwrap(),
        "--port",
        "0",
        "--admin-port",
        "0",
        "--drain-seconds",
        "0",
    ]);
    // A line on stderr each, from anybody who can reach the page: over a hundred bytes, into a
    // pipe that holds 64 KiB.
    for i in 0..1000 {
        let answer = page_of(&server, "broken");
        let answer = answer.unwrap_or_else(|e| panic!("request {i} was never answered: {e}"));
        assert!(answer.starts_with("HTTP/1.1 500"), "{answer}");
    }
    let answer = page_of(&server, "app").expect("the app that is not broken is served");
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");

    let pid = server.child.id().to_string();
    let sent = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
    assert!(sent.success());
    let exit = ended(&mut server.child, PATIENCE).expect("told to stop, it does");
    assert_eq!(exit.code(), Some(0));
}

/// Every command that serves, on the app in `dir`: [`app_dir`]'s, with a store beside it.
fn each_that_serves(dir: &Path) -> Vec<Vec<String>> {
    let app = dir.join("app.toml").to_str().unwrap().to_string();
    let words = |words: &[&str]| {
        words
            .iter()
            .map(|word| word.to_string())
            .collect::<Vec<_>>()
    };
    let ports = ["--port", "0", "--admin-port", "0"];
    let mut each = vec![
        words(&["run", &app, "--port", "0"]),
        [words(&["serve", &app]), words(&ports)].concat(),
        [words(&["host", dir.to_str().unwrap()]), words(&ports)].concat(),
    ];
    if cfg!(feature = "snapshots") {
        let store = dir.join("store");
        std::fs::create_dir(&store).unwrap();
        let store = store.to_str().unwrap();
        each.push(words(&[
            "worker",
            &app,
            "--snapshots",
            store,
            "--admin-port",
            "0",
        ]));
    }
    each
}

/// A warning is said before anything is served, to a pipe that the server before this one filled.
#[test]
fn a_server_with_something_to_warn_of_starts_while_nobody_reads_it() {
    let dir = app_dir();
    std::fs::write(dir.path().join("No Label.toml"), MANIFEST).unwrap();
    let mut each = each_that_serves(dir.path());
    each.truncate(3);
    for mut words in each {
        // Open to whoever can reach it, with no front door.
        let bind = if words[0] == "run" {
            "--host"
        } else {
            "--bind"
        };
        words.extend([bind, "0.0.0.0"].map(String::from));
        let (stderr, _unread) = full();
        let mut child = Command::new(env!("CARGO_BIN_EXE_dagpane"))
            .args(&words)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let server = Server {
            child,
            port: 0,
            host: String::new(),
        };
        let (serving, served) = std::sync::mpsc::channel();
        let hosted = words[0] == "host";
        std::thread::spawn(move || {
            let address = if hosted {
                "app.localhost:"
            } else {
                "http://0.0.0.0:"
            };
            let mut lines = stdout.lines().map_while(Result::ok);
            if lines.any(|line| line.contains(address) && !line.contains("/healthz")) {
                let _ = serving.send(());
            }
        });
        let served = served.recv_timeout(PATIENCE);
        assert!(served.is_ok(), "{words:?} never served");
        drop(server);
    }
}

/// Run `dagpane <words>` to its end, which must come by itself, and what it exits with.
fn exit_of(words: &[String], stdout: Stdio, stderr: Stdio) -> Option<i32> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_dagpane"))
        .args(words)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr)
        .spawn()
        .unwrap();
    let exit = ended(&mut child, PATIENCE);
    exit.unwrap_or_else(|| panic!("{words:?} never ended"))
        .code()
}

/// Have `check` for each command that serves, all at once: one that nobody reads waits a while.
fn for_each_that_serves(check: impl Fn(Vec<String>) + Sync) {
    let dir = app_dir();
    std::thread::scope(|threads| {
        for words in each_that_serves(dir.path()) {
            let check = &check;
            threads.spawn(move || check(words));
        }
    });
}

#[test]
fn a_command_that_cannot_go_on_ends_while_nobody_reads_why() {
    for_each_that_serves(|mut words| {
        // What it is given is not there.
        words[1].push_str(".none");
        let (stderr, _unread) = full();
        assert_eq!(exit_of(&words, Stdio::null(), stderr), Some(1));
        assert_eq!(exit_of(&words, Stdio::null(), closed()), Some(1));
    });
}

/// The panic is the start-up line that finds stdout gone: `println!`'s own, on the main thread.
#[test]
fn a_command_whose_main_thread_panics_ends_while_nobody_reads_why() {
    for_each_that_serves(|words| {
        let (stderr, _unread) = full();
        assert_eq!(exit_of(&words, closed(), stderr), Some(101), "{words:?}");
    });
}

#[test]
fn a_panic_says_where_it_was_and_how_it_got_there_when_that_is_asked_for() {
    let dir = app_dir();
    let words = each_that_serves(dir.path()).swap_remove(1);
    let said = |asked: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_dagpane"));
        command.args(&words).stdin(Stdio::null()).stdout(closed());
        match asked {
            Some(asked) => command.env("RUST_BACKTRACE", asked),
            None => command.env_remove("RUST_BACKTRACE"),
        };
        String::from_utf8(command.output().unwrap().stderr).unwrap()
    };
    for asked in [None, Some("0")] {
        let said = said(asked);
        assert!(
            said.starts_with("dagpane: thread 'main' panicked at "),
            "{said}"
        );
        assert!(said.contains("failed printing to stdout"), "{said}");
        assert!(!said.contains("backtrace"), "{said}");
    }
    let [short, full] = ["1", "full"].map(|asked| said(Some(asked)));
    for said in [&short, &full] {
        // Its path before it and a hash after it are there or not by toolchain and `debug`.
        let main = |line: &str| line.split([' ', ':']).any(|word| word == "main");
        let (_, trace) = said.split_once("\nstack backtrace:\n").unwrap();
        assert!(trace.lines().any(main), "{said}");
    }
    assert!(full.len() > short.len(), "{full}");
}

/// Read `stdout` as far as the line that has `wanted`, which must come, and hand it back.
fn says<R: BufRead + Send + 'static>(mut stdout: R, wanted: &'static str) -> R {
    let (said, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        while !line.contains(wanted) {
            line.clear();
            if stdout.read_line(&mut line).unwrap_or(0) == 0 {
                return;
            }
        }
        let _ = said.send(stdout);
    });
    let stdout = heard.recv_timeout(PATIENCE);
    stdout.unwrap_or_else(|_| panic!("it never said {wanted:?}"))
}

/// Two saves: one that does not compile, and one that does with something to say on stderr, of a
/// source that it could not read.
#[tokio::test(flavor = "multi_thread")]
async fn a_watch_goes_on_after_whatever_read_stderr_has_gone() {
    let dir = app_dir();
    let app = dir.path().join("app.toml");
    let words = ["run", app.to_str().unwrap(), "--port", "0", "--watch"];
    let (server, stdout, stderr) = Server::start(&words);
    let stdout = says(stdout, "watching");

    drop(stderr);
    // A save that does not compile writes two lines to stderr, once it has held still.
    std::fs::write(&app, "[app\n").unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    // The one after it is served, and says so.
    let absent = "\n[[source]]\nname = \"absent\"\ncsv = \"absent.csv\"\nrefresh_secs = 60\n\n\
                  [[source.column]]\nname = \"region\"\ntype = \"text\"\n";
    std::fs::write(&app, MANIFEST.replace("Unheard", "Mended") + absent).unwrap();
    let _stdout = says(stdout, "reloaded Mended");
    shows(&mut server.view().await, 4).await;
}
