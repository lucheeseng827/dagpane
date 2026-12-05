//! A source that stops answering, over real sockets — `SAAS-DESIGN.md` §9's B1 exit criterion,
//! the part a refresh that works cannot show:
//!
//! > a *failing* refresh sends `SourceStatus` once per transition, repaints nothing, and puts
//! > both panes in "refresh failing"; a viewer connecting **during** that failure reads the
//! > same state from its opening frame alone; no `FailureReason` on the wire can carry a URL,
//! > a DSN or a query.
//!
//! The source is a file that is deleted and later written again; `refresh_secs = 1` is the
//! finest a manifest can say, so each step waits on a real clock for a second or two.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

type Socket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

/// `total` reads the rows; `floor` reads only the control, and has no source to be stale.
const MANIFEST: &str = r#"
[app]
title = "Live"

[[source]]
name = "sales"
csv = "sales.csv"
refresh_secs = 1

[[input]]
name = "min_amount"
slider = { min = 0.0, max = 1000.0, step = 10.0, default = 0.0 }

[[cell]]
name = "big"
from = "sales"
[[cell.step]]
filter = { column = "amount", op = "ge", param = "min_amount" }

[[cell]]
name = "total"
from = "big"
[[cell.step]]
group_by = { agg = [{ column = "amount", agg = "sum", as = "t" }] }
[[cell.step]]
scalar = { column = "t" }

[[cell]]
name = "floor"
from = "min_amount"

[[pane]]
id = "total"
cell = "total"
metric = { label = "Total" }

[[pane]]
id = "floor"
cell = "floor"
metric = { label = "Floor" }
"#;

fn write(dir: &std::path::Path, rows: usize) {
    // The version is the length and the modification time; the pause keeps the time distinct
    // even on a filesystem that stamps coarsely.
    std::thread::sleep(Duration::from_millis(20));
    let mut text = String::from("region,amount\n");
    for i in 0..rows {
        text.push_str(&format!("r{},{}.0\n", i % 4, (i % 50) * 10));
    }
    std::fs::write(dir.join("sales.csv"), text).unwrap();
}

async fn serve_one(dir: &std::path::Path) -> SocketAddr {
    serve(dir, MANIFEST).await
}

async fn serve(dir: &std::path::Path, manifest: &str) -> SocketAddr {
    std::fs::write(dir.join("app.toml"), manifest).unwrap();
    let app = Arc::new(dagpane_app::load(&dir.join("app.toml")).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let options = dagpane_serve::Options {
        // No pings: these tests read every frame and a ping is not one of the app's.
        heartbeat: None,
        ..dagpane_serve::Options::default()
    };
    tokio::spawn(async move {
        let _ = dagpane_serve::serve_on_with(app, listener, options).await;
    });
    for _ in 0..200 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            return addr;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the server never began accepting on {addr}");
}

async fn open(addr: SocketAddr) -> (Socket, serde_json::Value) {
    let request = format!("ws://{addr}/ws").into_client_request().unwrap();
    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let (mut socket, _) = tokio_tungstenite::client_async(request, stream)
        .await
        .expect("the upgrade succeeds");
    let init = next(&mut socket).await;
    assert_eq!(init["type"], "init", "{init}");
    (socket, init)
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

async fn next_within(socket: &mut Socket, within: Duration) -> Option<serde_json::Value> {
    tokio::time::timeout(within, next(socket)).await.ok()
}

fn total(frame: &serde_json::Value) -> Option<String> {
    ["views", "panes"]
        .iter()
        .filter_map(|field| frame[*field].as_array())
        .flatten()
        .find(|u| u["id"] == "total")
        .and_then(|u| u["view"]["value"].as_str().map(str::to_string))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failing_source_is_said_once_as_it_starts_and_once_as_it_stops_and_never_repaints() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), 100);
    let addr = serve_one(dir.path()).await;
    let path = dir.path().display().to_string();

    // The opening frame says where the source stands, and which panes read it.
    let (mut first, init) = open(addr).await;
    let opened = init["freshness"][0].clone();
    assert_eq!(opened["source"], "sales", "{init}");
    assert_eq!(opened["state"], serde_json::json!({ "kind": "ok" }));
    assert_eq!(opened["every_secs"], 1);
    assert!(opened["version"].is_string(), "{opened}");
    assert!(opened["as_of_unix_ms"].is_u64(), "{opened}");
    let panes = init["panes"].as_array().unwrap();
    assert_eq!(panes[0]["sources"], serde_json::json!(["sales"]));
    assert!(panes[1].get("sources").is_none(), "{init}");
    let shown = total(&init).expect("a total");
    let (mut second, _) = open(addr).await;

    // Let the first check find the file as it is, then take the file away.
    tokio::time::sleep(Duration::from_millis(300)).await;
    std::fs::remove_file(dir.path().join("sales.csv")).unwrap();

    let mut failing = serde_json::Value::Null;
    for socket in [&mut first, &mut second] {
        let frame = next_within(socket, Duration::from_secs(5))
            .await
            .expect("a viewer was not told the source stopped answering");
        assert_eq!(frame["type"], "source_status", "{frame}");
        assert!(frame.get("seq").is_none(), "{frame}");
        assert!(frame.get("panes").is_none(), "a status repainted: {frame}");
        assert_eq!(frame["source"], "sales");
        assert_eq!(frame["state"]["kind"], "failing", "{frame}");
        assert_eq!(frame["state"]["reason"], "unreachable", "{frame}");
        assert!(frame["state"]["since_unix_ms"].is_u64(), "{frame}");
        // The rows being served are the last good ones: same version, same age.
        assert_eq!(frame["version"], opened["version"]);
        assert_eq!(frame["as_of_unix_ms"], opened["as_of_unix_ms"]);
        // The error names the file; the frame cannot.
        let text = frame.to_string();
        for leak in [path.as_str(), "sales.csv", "No such file"] {
            assert!(!text.contains(leak), "{leak} reached the wire: {text}");
        }
        failing = frame;
    }
    // Still failing, for the same reason, every second since: nothing more is said.
    assert_eq!(
        next_within(&mut first, Duration::from_millis(2500)).await,
        None,
        "a source that went on failing was announced again"
    );

    // A viewer arriving now has no transition left to receive, and is told by the opening
    // frame alone — beside the last good value, which nobody took away.
    let (mut late, init) = open(addr).await;
    assert_eq!(init["freshness"][0]["state"], failing["state"], "{init}");
    assert_eq!(init["freshness"][0]["version"], opened["version"]);
    assert_eq!(total(&init).as_deref(), Some(shown.as_str()));

    // The file comes back with new rows: each viewer is repainted on them, labelled with their
    // age, and then told the source is answering again.
    write(dir.path(), 160);
    for socket in [&mut first, &mut second, &mut late] {
        let frame = next_within(socket, Duration::from_secs(5))
            .await
            .expect("new rows were not sent");
        assert_eq!(frame["type"], "reloaded", "{frame}");
        assert_ne!(total(&frame).as_deref(), Some(shown.as_str()), "{frame}");
        let fresh = &frame["freshness"][0];
        assert_eq!(fresh["source"], "sales", "{frame}");
        assert_ne!(fresh["version"], opened["version"], "{frame}");
        assert!(
            fresh["as_of_unix_ms"].as_u64() > opened["as_of_unix_ms"].as_u64(),
            "{frame}"
        );
        let status = next_within(socket, Duration::from_secs(2))
            .await
            .expect("a recovery was not announced");
        assert_eq!(status["type"], "source_status", "{status}");
        assert_eq!(status["state"], serde_json::json!({ "kind": "ok" }));
        assert_eq!(status["version"], fresh["version"]);
        assert_eq!(
            next_within(socket, Duration::from_millis(1500)).await,
            None,
            "a source answering again was announced more than once"
        );
    }
}

/// A refresh whose rows lost a column the app reads is **refused**, and viewers are told so —
/// as `refused`, not as a source that could not be read — with no pane sent and the last good
/// rows kept. A file that then only *adds* a column is not a new shape: it is applied, and the
/// source is answering again.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_refresh_is_said_as_refused_and_repaints_nothing() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), 100);
    let addr = serve_one(dir.path()).await;
    let (mut viewer, init) = open(addr).await;
    let opened = init["freshness"][0].clone();
    let shown = total(&init).expect("a total");

    tokio::time::sleep(Duration::from_millis(300)).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    std::fs::write(dir.path().join("sales.csv"), "region,value\nr0,1.0\n").unwrap();
    let frame = next_within(&mut viewer, Duration::from_secs(5))
        .await
        .expect("a viewer was not told the refresh was refused");
    assert_eq!(frame["type"], "source_status", "{frame}");
    assert!(frame.get("panes").is_none(), "a refusal repainted: {frame}");
    assert_eq!(frame["state"]["kind"], "failing", "{frame}");
    assert_eq!(frame["state"]["reason"], "refused", "{frame}");
    assert!(frame["state"]["since_unix_ms"].is_u64(), "{frame}");
    assert_eq!(frame["version"], opened["version"]);
    assert_eq!(frame["as_of_unix_ms"], opened["as_of_unix_ms"]);
    // The refusal names the column to the operator; the wire carries the code alone.
    assert!(!frame.to_string().contains("amount"), "{frame}");
    let (_, late) = open(addr).await;
    assert_eq!(total(&late).as_deref(), Some(shown.as_str()), "{late}");

    // New rows, and a column nobody reads: applied, and the source is answering again.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let mut text = String::from("region,amount,channel\n");
    for i in 0..160 {
        text.push_str(&format!("r{},{}.0,web\n", i % 4, (i % 50) * 10));
    }
    std::fs::write(dir.path().join("sales.csv"), text).unwrap();
    let frame = next_within(&mut viewer, Duration::from_secs(5))
        .await
        .expect("rows with an added column were not applied");
    assert_eq!(frame["type"], "reloaded", "{frame}");
    assert_ne!(total(&frame).as_deref(), Some(shown.as_str()), "{frame}");
    let status = next_within(&mut viewer, Duration::from_secs(2))
        .await
        .expect("the recovery was not announced");
    assert_eq!(
        status["state"],
        serde_json::json!({ "kind": "ok" }),
        "{status}"
    );
}

/// A source that recovers on the very rows it had: no repaint, and one frame to say so.
#[tokio::test(flavor = "multi_thread")]
async fn a_source_that_recovers_on_the_same_rows_is_relabelled_and_not_repainted() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), 100);
    let addr = serve_one(dir.path()).await;
    let (mut viewer, init) = open(addr).await;
    let version = init["freshness"][0]["version"].clone();

    tokio::time::sleep(Duration::from_millis(300)).await;
    std::fs::remove_file(dir.path().join("sales.csv")).unwrap();
    let frame = next_within(&mut viewer, Duration::from_secs(5))
        .await
        .expect("the failure was not announced");
    assert_eq!(frame["state"]["kind"], "failing", "{frame}");

    write(dir.path(), 100);
    let frame = next_within(&mut viewer, Duration::from_secs(5))
        .await
        .expect("the recovery was not announced");
    assert_eq!(frame["type"], "source_status", "{frame}");
    assert_eq!(frame["state"], serde_json::json!({ "kind": "ok" }));
    assert_eq!(frame["version"], version, "the rows served did not change");
    assert_eq!(
        next_within(&mut viewer, Duration::from_millis(2000)).await,
        None,
        "rows identical to the last good ones repainted a page"
    );
}

/// A source whose first read fails has no last good value: the app starts without its rows,
/// its panes have nothing to show — an error standing in a value's place, never a zero — and
/// the opening frame says so with no version and no age. When it can be read, it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_source_never_read_says_so_from_the_first_frame_until_it_is() {
    let dir = tempfile::tempdir().unwrap();
    // Only a source that declares its columns can start without rows: the declaration is what
    // the app is checked against in their place.
    let manifest = MANIFEST.replacen(
        "refresh_secs = 1\n",
        "refresh_secs = 1\n\n[[source.column]]\nname = \"region\"\ntype = \"text\"\n\n\
         [[source.column]]\nname = \"amount\"\ntype = \"float\"\n",
        1,
    );
    let addr = serve(dir.path(), &manifest).await;
    let path = dir.path().display().to_string();

    let (mut viewer, init) = open(addr).await;
    let never = &init["freshness"][0];
    assert_eq!(never["source"], "sales", "{init}");
    assert!(never["version"].is_null(), "{never}");
    assert!(never["as_of_unix_ms"].is_null(), "{never}");
    assert_eq!(never["state"]["kind"], "failing", "{never}");
    assert_eq!(never["state"]["reason"], "unreachable", "{never}");
    let shown = init["views"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == "total")
        .unwrap();
    assert_eq!(
        shown["view"]["view"], "error",
        "a number for rows never read: {shown}"
    );
    assert!(!init.to_string().contains(&path), "{init}");
    // The control's pane reads no source, and is untouched by one that is missing.
    assert!(init["panes"][1].get("sources").is_none(), "{init}");

    // Failing on every tick since, for the same reason: nothing more is said.
    assert_eq!(
        next_within(&mut viewer, Duration::from_millis(2500)).await,
        None,
        "a source that went on failing was announced again"
    );

    write(dir.path(), 100);
    let frame = next_within(&mut viewer, Duration::from_secs(5))
        .await
        .expect("the first rows were not sent");
    assert_eq!(frame["type"], "reloaded", "{frame}");
    assert!(total(&frame).is_some(), "{frame}");
    assert!(frame["freshness"][0]["version"].is_string(), "{frame}");
    let status = next_within(&mut viewer, Duration::from_secs(2))
        .await
        .expect("the first read was not announced");
    assert_eq!(
        status["state"],
        serde_json::json!({ "kind": "ok" }),
        "{status}"
    );
    assert_eq!(status["version"], frame["freshness"][0]["version"]);
}
