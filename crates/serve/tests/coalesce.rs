//! A viewer who stops reading — `SAAS-DESIGN.md` §9's B4 exit criterion, over real sockets:
//!
//! > two consecutive passes change *different* panes while a client is stalled: it receives one
//! > merged patch carrying the newest view of **both**, never an intermediate frame, and no
//! > pane's change is dropped; two *different* sources moving while stalled arrive … each
//! > stamped with its own `version` and `as_of` — never one source's panes stamped with the
//! > other's freshness.
//!
//! The client stops reading after its opening frame. The first refresh goes out at once, with a
//! read receipt behind it; the server takes no further refresh until the client has read that
//! far, so the two that land while it is stalled wait in the channel — which keeps only the
//! newest — and arrive as one frame when it reads again. `refresh_secs = 1`, so each step waits
//! on a real clock.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

type Socket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

/// Long enough for a one-second schedule to have read a file written just before it.
const TICK: Duration = Duration::from_millis(1600);

fn write(dir: &std::path::Path, file: &str, text: &str) {
    // The version is the length and the modification time; the pause keeps the time distinct.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(dir.join(file), text).unwrap();
}

async fn serve(dir: &std::path::Path, manifest: &str) -> SocketAddr {
    std::fs::write(dir.join("app.toml"), manifest).unwrap();
    let app = Arc::new(dagpane_app::load(&dir.join("app.toml")).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let options = dagpane_serve::Options {
        // No heartbeat: the only pings on these sockets are the read receipts under test.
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

/// The next frame of the app's. Reading is what answers a read receipt: the client library
/// replies to a ping as it reads past it, as a browser does.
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

/// Every pane view a frame carries, by id, as the text it shows: an opening frame's `views`, a
/// later frame's `panes`. An opening frame's `panes` are the definitions, with no view, and are
/// passed over.
fn panes(frame: &serde_json::Value) -> BTreeMap<String, String> {
    ["views", "panes"]
        .iter()
        .filter_map(|field| frame[*field].as_array())
        .flatten()
        .filter(|u| u.get("view").is_some())
        .map(|u| {
            (
                u["id"].as_str().unwrap().to_string(),
                u["view"]["value"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

fn shown(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

const ONE_SOURCE: &str = r#"
[app]
title = "Regions"

[[source]]
name = "sales"
csv = "sales.csv"
refresh_secs = 1

[[cell]]
name = "north"
from = "sales"
[[cell.step]]
filter = { column = "region", op = "eq", value = "north" }
[[cell.step]]
group_by = { agg = [{ column = "amount", agg = "sum", as = "t" }] }
[[cell.step]]
scalar = { column = "t" }

[[cell]]
name = "south"
from = "sales"
[[cell.step]]
filter = { column = "region", op = "eq", value = "south" }
[[cell.step]]
group_by = { agg = [{ column = "amount", agg = "sum", as = "t" }] }
[[cell.step]]
scalar = { column = "t" }

[[pane]]
cell = "north"
metric = { label = "North" }

[[pane]]
cell = "south"
metric = { label = "South" }
"#;

fn sales(north: u32, south: u32) -> String {
    format!("region,amount\nnorth,{north}\nsouth,{south}\n")
}

#[tokio::test(flavor = "multi_thread")]
async fn passes_that_land_while_a_viewer_is_not_reading_arrive_as_one_merged_frame() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "sales.csv", &sales(10, 20));
    let addr = serve(dir.path(), ONE_SOURCE).await;
    let (mut viewer, init) = open(addr).await;
    assert_eq!(
        panes(&init),
        shown(&[("north", "10"), ("south", "20")]),
        "{init}"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;

    // The viewer stops reading. The first change goes out at once, a receipt behind it.
    write(dir.path(), "sales.csv", &sales(11, 20));
    tokio::time::sleep(TICK).await;
    // Two more passes while it is unread: one moves `south`, the next moves `north` again.
    write(dir.path(), "sales.csv", &sales(11, 21));
    tokio::time::sleep(TICK).await;
    write(dir.path(), "sales.csv", &sales(12, 21));
    tokio::time::sleep(TICK).await;

    // Reading again: the frame that was already on its way…
    let first = next_within(&mut viewer, Duration::from_secs(2))
        .await
        .expect("the first refresh was not sent");
    assert_eq!(first["type"], "reloaded", "{first}");
    assert_eq!(panes(&first), shown(&[("north", "11")]));
    // …then one frame for everything since: the newest view of both panes, `south` from the
    // second pass and `north` from the third. Never the second pass on its own.
    let merged = next_within(&mut viewer, Duration::from_secs(3))
        .await
        .expect("the passes that landed while it was stalled were not sent");
    assert_eq!(merged["type"], "reloaded", "{merged}");
    assert_eq!(panes(&merged), shown(&[("north", "12"), ("south", "21")]));
    assert_eq!(
        next_within(&mut viewer, Duration::from_millis(2500)).await,
        None,
        "an intermediate frame was sent as well"
    );
}

const TWO_SOURCES: &str = r#"
[app]
title = "Two"

[[source]]
name = "sales"
csv = "sales.csv"
refresh_secs = 1

[[source]]
name = "targets"
csv = "targets.csv"
refresh_secs = 1

[[cell]]
name = "sold"
from = "sales"
[[cell.step]]
group_by = { agg = [{ column = "amount", agg = "sum", as = "t" }] }
[[cell.step]]
scalar = { column = "t" }

[[cell]]
name = "target"
from = "targets"
[[cell.step]]
group_by = { agg = [{ column = "amount", agg = "sum", as = "t" }] }
[[cell.step]]
scalar = { column = "t" }

[[pane]]
cell = "sold"
metric = { label = "Sold" }

[[pane]]
cell = "target"
metric = { label = "Target" }
"#;

#[tokio::test(flavor = "multi_thread")]
async fn two_sources_moving_while_a_viewer_is_not_reading_keep_their_own_ages() {
    let dir = tempfile::tempdir().unwrap();
    let amounts = |n: u32| format!("region,amount\nnorth,{n}\n");
    write(dir.path(), "sales.csv", &amounts(10));
    write(dir.path(), "targets.csv", &amounts(50));
    let addr = serve(dir.path(), TWO_SOURCES).await;
    let (mut viewer, init) = open(addr).await;
    // Which source each pane reads, as the opening frame says.
    let reads: BTreeMap<String, String> = init["panes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["id"].as_str().unwrap().to_string(),
                p["sources"][0].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(reads["sold"], "sales");
    assert_eq!(reads["target"], "targets");
    tokio::time::sleep(Duration::from_millis(300)).await;

    write(dir.path(), "sales.csv", &amounts(11));
    tokio::time::sleep(TICK).await;
    // Unread: `targets` moves, then `sales` again.
    write(dir.path(), "targets.csv", &amounts(55));
    tokio::time::sleep(TICK).await;
    write(dir.path(), "sales.csv", &amounts(12));
    tokio::time::sleep(TICK).await;

    let first = next_within(&mut viewer, Duration::from_secs(2))
        .await
        .expect("the first refresh was not sent");
    assert_eq!(panes(&first), shown(&[("sold", "11")]));
    let sales_then = first["freshness"][0].clone();
    assert_eq!(sales_then["source"], "sales", "{first}");

    let merged = next_within(&mut viewer, Duration::from_secs(3))
        .await
        .expect("the passes that landed while it was stalled were not sent");
    assert_eq!(panes(&merged), shown(&[("sold", "12"), ("target", "55")]));
    // One age per source, each its own: every pane is labelled from the entry for the source
    // it reads, so neither is stamped with the other's.
    let ages: BTreeMap<String, serde_json::Value> = merged["freshness"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["source"].as_str().unwrap().to_string(), f.clone()))
        .collect();
    assert_eq!(
        ages.keys().collect::<Vec<_>>(),
        ["sales", "targets"],
        "{merged}"
    );
    for (pane, _) in panes(&merged) {
        assert!(ages.contains_key(&reads[&pane]), "{pane}: {merged}");
    }
    assert_ne!(ages["sales"]["version"], sales_then["version"], "{merged}");
    assert_ne!(ages["sales"]["version"], ages["targets"]["version"]);
    assert!(
        ages["sales"]["as_of_unix_ms"].as_u64() > ages["targets"]["as_of_unix_ms"].as_u64(),
        "`sales` was read after `targets`, and its age says so: {merged}"
    );
    assert_eq!(
        next_within(&mut viewer, Duration::from_millis(2500)).await,
        None,
        "an intermediate frame was sent as well"
    );
}
