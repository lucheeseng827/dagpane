//! A panic in a server, whoever reads its stderr. It ends what it happened in and nothing else.
//!
//! The hook a process starts with writes to stderr itself, and a thread that panics unwinds only
//! once that is done. So while a log driver held the pipe and did not read it, a request whose
//! compile panicked was never answered at all, where it should have been a `500`.

#![cfg(unix)]

use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use dagpane_host::{
    AppId, AppKey, AppSource, Budget, Host, HostError, ManifestBytes, MemAppSource,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[path = "support/stderr.rs"]
mod stderr;

use stderr::{apart, closed, full};

/// Two apps, one of which has a fault of this process's in the way of its compile.
#[derive(Debug)]
struct Faulty(MemAppSource);

impl AppSource for Faulty {
    fn resolve(&self, host: &str) -> Result<AppKey, HostError> {
        self.0.resolve(host)
    }

    fn fetch(&self, key: &AppKey) -> Result<ManifestBytes, HostError> {
        assert_ne!(key.app_id.to_string(), "doomed", "as this test means it to");
        self.0.fetch(key)
    }
}

/// How many threads this process has, where that is easy to tell.
fn threads() -> Option<usize> {
    let threads = std::fs::read_dir("/proc/self/task").ok()?;
    Some(threads.count())
}

/// Serve both apps, ask for each, and stop: `doomed` is a `500`, and `sales` is served.
fn a_panic_is_one_answer() {
    let before = threads();
    dagpane_serve::log_panics("dagpane");
    // The thread that says them is there before one is for want of a thread.
    assert_eq!(threads(), before.map(|threads| threads + 1));
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sales.csv"), "region\nnorth\n").unwrap();
    let apps = MemAppSource::new();
    for app in ["doomed", "sales"] {
        let text = format!(
            "[app]\ntitle = \"{app}\"\n[[source]]\nname = \"sales\"\ncsv = \"sales.csv\"\n\
             [[pane]]\ncell = \"sales\"\ntable = {{}}\n"
        );
        let host = format!("{app}.localhost");
        apps.publish(&host, &AppId::parse(app).unwrap(), text, dir.path());
    }
    let budget = Budget::new(64 << 20, Duration::from_secs(3600));
    let host = Arc::new(Host::new(Arc::new(Faulty(apps)), budget));

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(dagpane_serve::serve_host_on(host, listener));
        for (app, status) in [("doomed", "500"), ("sales", "200")] {
            let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
            let ask =
                format!("GET / HTTP/1.1\r\nHost: {app}.localhost\r\nConnection: close\r\n\r\n");
            stream.write_all(ask.as_bytes()).await.unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).await.unwrap();
            assert_eq!(answer.split(' ').nth(1), Some(status), "{app}: {answer}");
        }
    });
    // Waits for the thread that panicked, which has to have ended.
    drop(runtime);
}

#[test]
fn a_panic_costs_the_request_it_was_in_and_no_other_whoever_reads_stderr() {
    let name = "a_panic_costs_the_request_it_was_in_and_no_other_whoever_reads_stderr";
    let (stderr, _unread) = full();
    apart(name, stderr, a_panic_is_one_answer);
    apart(name, closed(), a_panic_is_one_answer);

    // Read, it says whose it was, on which thread, where, and why.
    let (stderr, mut read) = UnixStream::pair().unwrap();
    apart(
        name,
        Stdio::from(OwnedFd::from(stderr)),
        a_panic_is_one_answer,
    );
    let mut said = String::new();
    read.read_to_string(&mut said).unwrap();
    let whose = "dagpane: thread 'tokio-r";
    assert!(said.contains(whose), "{said}");
    let place = format!("' panicked at {}:", file!());
    assert!(said.contains(&place), "{said}");
    assert!(said.contains("as this test means it to"), "{said}");
}
