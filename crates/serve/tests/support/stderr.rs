//! The streams a process may be left to say its lines to, and a process of its own to say them in.
//!
//! Included by each test binary that needs it: `#[path = "support/stderr.rs"] mod stderr;`.

// Each test binary that includes this uses some of it, and none uses all of it.
#![allow(dead_code)]

use std::io::{ErrorKind, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// A stream every write to fails: what would read it has gone.
pub fn closed() -> Stdio {
    let (end, _gone) = UnixStream::pair().unwrap();
    Stdio::from(OwnedFd::from(end))
}

/// A stream nobody reads, as full as it gets, so that the first line said to it waits, whatever a
/// pipe holds on the machine; and the end it would be read from.
pub fn full() -> (Stdio, UnixStream) {
    let (mut end, reader) = UnixStream::pair().unwrap();
    end.set_nonblocking(true).unwrap();
    // Down to the byte: where one still fits, a short line may.
    for piece in [4096, 1] {
        let e = loop {
            if let Err(e) = end.write_all(&vec![b'.'; piece]) {
                break e;
            }
        };
        assert_eq!(e.kind(), ErrorKind::WouldBlock);
    }
    end.set_nonblocking(false).unwrap();
    (Stdio::from(OwnedFd::from(end)), reader)
}

/// What `child` ends with by itself, or `None` for one that has not after `limit`, and is killed.
pub fn ended(child: &mut Child, limit: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Run `body` in a process of its own, whose stderr is `stderr` — this process's is every other
/// test's too — and hold it to ending well, and soon. The process is the test `name` again, which
/// is told that it is that one, and goes no further than the first call of this.
pub fn apart(name: &str, stderr: Stdio, body: impl FnOnce()) {
    const APART: &str = "DAGPANE_TEST_APART";
    if std::env::var_os(APART).is_some() {
        body();
        std::process::exit(0);
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        // Uncaptured, or no line of the test's would reach the process's stderr.
        .args([name, "--exact", "--nocapture"])
        .env(APART, "1")
        .stdout(Stdio::null())
        .stderr(stderr)
        .spawn()
        .unwrap();
    let ended = ended(&mut child, Duration::from_secs(30));
    assert!(
        ended.is_some_and(|status| status.success()),
        "in a process of its own: {ended:?}"
    );
}
