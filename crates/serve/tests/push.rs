//! A pushed source over real sockets — `SAAS-DESIGN.md` §9's B2 exit criterion, the part only a
//! server can show:
//!
//! > batches that land with no session open materialise **on the first open**, and that viewer
//! > sees them rather than the previous snapshot.
//!
//! No viewers, no work: a schedule runs only while somebody is viewing, so a batch pushed while
//! nobody is waits in its window, unread. The first viewer back is the moment it is read — and
//! before that viewer's opening frame, not after it.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use dagpane_core::frame::Frame;
use dagpane_core::{Column, Table};
use futures_util::StreamExt;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

type Socket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

const MANIFEST: &str = r#"
[app]
title = "Live orders"

[[source]]
name = "orders"
push = { window = "1h", max_rows = 100, coalesce = "1s" }

[[source.column]]
name = "region"
type = "text"

[[source.column]]
name = "amount"
type = "float"

[[cell]]
name = "orders_count"
from = "orders"
[[cell.step]]
count = true

[[pane]]
cell = "orders_count"
metric = { label = "Orders" }
"#;

fn rows(regions: &[&str]) -> Arc<dyn Frame> {
    Arc::new(
        Table::new(vec![
            Column::text(
                "region",
                regions.iter().map(|r| Some(r.to_string())).collect(),
            ),
            Column::float("amount", regions.iter().map(|_| Some(1.0)).collect()),
        ])
        .unwrap(),
    )
}

/// Connect, upgrade and read the opening frame — the whole of it under one deadline, so a server
/// that stalls anywhere in it fails the test rather than holding the suite.
async fn open(addr: SocketAddr) -> (Socket, serde_json::Value) {
    tokio::time::timeout(Duration::from_secs(10), async {
        let request = format!("ws://{addr}/ws").into_client_request().unwrap();
        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (mut socket, _) = tokio_tungstenite::client_async(request, stream)
            .await
            .expect("the upgrade succeeds");
        let init = next(&mut socket).await;
        assert_eq!(init["type"], "init", "{init}");
        (socket, init)
    })
    .await
    .expect("the socket did not open within ten seconds")
}

async fn next(socket: &mut Socket) -> serde_json::Value {
    loop {
        match socket
            .next()
            .await
            .expect("the socket closed early")
            .unwrap()
        {
            Message::Text(text) => return serde_json::from_str(&text).expect("valid JSON"),
            Message::Close(_) => panic!("the server closed the socket"),
            _ => continue,
        }
    }
}

/// The count pane's value in an opening frame's `views` or a later frame's `panes`.
fn count(frame: &serde_json::Value) -> Option<String> {
    ["views", "panes"]
        .iter()
        .filter_map(|field| frame[*field].as_array())
        .flatten()
        .find(|u| u["id"] == "orders_count" && u.get("view").is_some())
        .and_then(|u| u["view"]["value"].as_str().map(str::to_string))
}

#[tokio::test(flavor = "multi_thread")]
async fn batches_pushed_with_nobody_viewing_are_what_the_first_viewer_back_opens_on() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("app.toml"), MANIFEST).unwrap();
    let app = Arc::new(dagpane_app::load(&dir.path().join("app.toml")).unwrap());
    let window = Arc::clone(app.push("orders").expect("a pushed source"));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let options = dagpane_serve::Options {
        heartbeat: None,
        ..dagpane_serve::Options::default()
    };
    tokio::spawn(async move {
        let _ = dagpane_serve::serve_on_with(app, listener, options).await;
    });
    for _ in 0..200 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Nobody is viewing: the batch lands in the window, and nothing reads it.
    window
        .append("b1", rows(&["north", "south"]), SystemTime::now())
        .unwrap();
    // The first viewer opens on it — in the opening frame, not a frame after.
    let (mut viewer, init) = open(addr).await;
    assert_eq!(count(&init).as_deref(), Some("2"), "{init}");

    // While somebody is viewing, a batch reaches them within `coalesce`.
    window
        .append("b2", rows(&["east"]), SystemTime::now())
        .unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(4), next(&mut viewer))
        .await
        .expect("a batch pushed while viewing never arrived");
    assert_eq!(frame["type"], "reloaded", "{frame}");
    assert_eq!(count(&frame).as_deref(), Some("3"), "{frame}");

    // The last viewer leaves; a batch lands; the next viewer opens on it too.
    viewer.close(None).await.unwrap();
    drop(viewer);
    tokio::time::sleep(Duration::from_millis(500)).await;
    window
        .append("b3", rows(&["west"]), SystemTime::now())
        .unwrap();
    let (_back, init) = open(addr).await;
    assert_eq!(count(&init).as_deref(), Some("4"), "{init}");
}
