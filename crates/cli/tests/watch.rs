//! `dagpane run --watch`, through the binary: a save that compiles reaches a page that is
//! already open, and a save that does not changes nothing a viewer sees.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

const PATIENCE: Duration = Duration::from_secs(30);

fn manifest(title: &str) -> String {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/sales.toml");
    std::fs::read_to_string(example).unwrap().replacen(
        "title = \"Sales explorer\"",
        &format!("title = {title:?}"),
        1,
    )
}

struct Watching {
    child: Child,
    stdout: Arc<Mutex<String>>,
    stderr: Arc<Mutex<String>>,
}

impl Drop for Watching {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn collect(pipe: impl std::io::Read + Send + 'static) -> Arc<Mutex<String>> {
    let text = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&text);
    std::thread::spawn(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            let mut t = sink.lock().unwrap();
            t.push_str(&line);
            t.push('\n');
        }
    });
    text
}

impl Watching {
    async fn wait_for(&self, pipe: &Arc<Mutex<String>>, needle: &str) -> String {
        let until = tokio::time::Instant::now() + PATIENCE;
        loop {
            if let Some(line) = pipe.lock().unwrap().lines().find(|l| l.contains(needle)) {
                return line.to_string();
            }
            assert!(
                tokio::time::Instant::now() < until,
                "never saw {needle:?}\nstdout:\n{}\nstderr:\n{}",
                self.stdout.lock().unwrap(),
                self.stderr.lock().unwrap()
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

/// The title in the opening frame of a fresh connection.
async fn title_of(port: u16) -> String {
    let stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let request = format!("ws://127.0.0.1:{port}/ws")
        .into_client_request()
        .unwrap();
    let (mut ws, _) = tokio_tungstenite::client_async(request, stream)
        .await
        .unwrap();
    loop {
        let frame = tokio::time::timeout(PATIENCE, ws.next())
            .await
            .expect("an opening frame")
            .expect("the socket stays open")
            .unwrap();
        if let Message::Text(text) = frame {
            let msg: serde_json::Value = serde_json::from_str(&text).unwrap();
            if msg["type"] == "init" {
                return msg["title"].as_str().unwrap().to_string();
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_save_reaches_an_open_page_and_a_broken_one_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    std::fs::copy(examples.join("sales.csv"), dir.path().join("sales.csv")).unwrap();
    let app = dir.path().join("sales.toml");
    std::fs::write(&app, manifest("First")).unwrap();

    let mut child = Command::new(env!("CARGO_BIN_EXE_dagpane"))
        .args(["run", app.to_str().unwrap(), "--port", "0", "--watch"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut server = Watching {
        stdout: collect(child.stdout.take().unwrap()),
        stderr: collect(child.stderr.take().unwrap()),
        child,
    };
    let line = server.wait_for(&server.stdout, "http://").await;
    let port: u16 = line.rsplit(':').next().unwrap().trim().parse().unwrap();
    server.wait_for(&server.stdout, "watching 2 file(s)").await;

    // A page, open before the save.
    let stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let request = format!("ws://127.0.0.1:{port}/ws")
        .into_client_request()
        .unwrap();
    let (mut open_page, _) = tokio_tungstenite::client_async(request, stream)
        .await
        .unwrap();
    assert_eq!(title_of(port).await, "First");

    // A save that compiles: the open page is told the server is going away — the signal a
    // page reconnects on — and a page connecting now gets the new version.
    std::fs::write(&app, manifest("Second")).unwrap();
    server.wait_for(&server.stdout, "reloaded Second").await;
    let closed = tokio::time::timeout(PATIENCE, async {
        while let Some(frame) = open_page.next().await {
            match frame {
                Ok(Message::Close(why)) => return why.map(|f| u16::from(f.code)),
                Ok(_) => continue,
                Err(_) => return None,
            }
        }
        None
    })
    .await
    .expect("the open page was told");
    assert_eq!(
        closed,
        Some(1001),
        "going away, which a page reconnects on at once"
    );
    assert_eq!(title_of(port).await, "Second");

    // A save that does not compile: said, and the last version that compiled keeps serving.
    std::fs::write(&app, manifest("Third").replace("[[pane]]", "[[pain]]")).unwrap();
    server.wait_for(&server.stderr, "not reloaded").await;
    server
        .wait_for(
            &server.stderr,
            "still serving the last version that compiled",
        )
        .await;
    assert_eq!(title_of(port).await, "Second");

    // And fixing it is just another save.
    std::fs::write(&app, manifest("Fourth")).unwrap();
    server.wait_for(&server.stdout, "reloaded Fourth").await;
    assert_eq!(title_of(port).await, "Fourth");

    // A data file is watched too: a save to the CSV reloads.
    let csv = std::fs::read_to_string(dir.path().join("sales.csv")).unwrap();
    let fewer: Vec<&str> = csv.lines().collect();
    std::fs::write(
        dir.path().join("sales.csv"),
        fewer[..fewer.len() - 1].join("\n") + "\n",
    )
    .unwrap();
    let reloads = || {
        server
            .stdout
            .lock()
            .unwrap()
            .matches("reloaded Fourth")
            .count()
    };
    let until = tokio::time::Instant::now() + PATIENCE;
    while reloads() < 2 {
        assert!(
            tokio::time::Instant::now() < until,
            "a CSV save did not reload"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Several generations in, a SIGTERM still stops it — the signal is listened for once for
    // the process, not once per server, so none lands in a gap between two.
    #[cfg(unix)]
    {
        let pid = server.child.id().to_string();
        assert!(std::process::Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success());
        let until = tokio::time::Instant::now() + PATIENCE;
        loop {
            if let Some(status) = server.child.try_wait().unwrap() {
                assert!(status.success(), "stopped by SIGTERM: {status}");
                break;
            }
            assert!(
                tokio::time::Instant::now() < until,
                "SIGTERM did not stop the watch"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}
