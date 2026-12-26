//! `/metrics`, scraped from real servers while things happen to them.
//!
//! What the page's own tests in `src/metrics.rs` cannot show is that a server counts the right
//! thing in the right place: that a connection is counted closed once whichever way it goes, that
//! a refused upgrade is no connection, that a source's standing is the one its viewers have. So
//! every test here does the thing to a real server over real sockets, scrapes it as a Prometheus
//! would, and reads the page with a reader that refuses what the format does not allow.

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use dagpane_auth::{Access, Algorithm, EmbedPolicy, Jwks, Policy};
use dagpane_host::{
    AppId, AppKey, AppSource, Budget, DirAppSource, Host, HostError, ManifestBytes, MemAppSource,
};
use dagpane_serve::metrics::{Metrics, Role};
use dagpane_serve::{Auth, Embed, Fleet, Identity, Lifecycle, Liveness, Options};
use futures_util::{SinkExt, StreamExt};
use jsonwebtoken::{encode, EncodingKey, Header};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

#[path = "support/exposition.rs"]
mod exposition;
use exposition::Exposition;

type Socket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

/// One source, checked every second, and a total over the rows a control lets through: a
/// control at its top lets none through, and then new rows move nothing its viewer can see.
const LIVE: &str = r#"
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

[[pane]]
id = "total"
cell = "total"
metric = { label = "Total" }
"#;

fn write(dir: &Path, rows: usize) {
    // The version is the length and the modification time; the pause keeps the time distinct
    // even on a filesystem that stamps coarsely.
    std::thread::sleep(Duration::from_millis(20));
    let mut text = String::from("region,amount\n");
    for i in 0..rows {
        text.push_str(&format!("r{},{}.0\n", i % 4, (i % 50) * 10));
    }
    std::fs::write(dir.join("sales.csv"), text).unwrap();
}

/// A server on two ephemeral ports: what an ingress publishes, and what it does not.
struct Served {
    app: SocketAddr,
    admin: SocketAddr,
    lifecycle: Arc<Lifecycle>,
    joined: tokio::task::JoinHandle<std::io::Result<()>>,
}

async fn listeners() -> (tokio::net::TcpListener, tokio::net::TcpListener) {
    (
        tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(),
        tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(),
    )
}

/// No pings and no deadlines, for the tests that are not about them.
fn quiet() -> Options {
    Options {
        app_name: "live".into(),
        heartbeat: None,
        write_timeout: None,
        ping_timeout: None,
        ..Options::default()
    }
}

/// `dagpane serve`, over `manifest` in `dir`.
async fn serve(dir: &Path, manifest: &str, options: Options) -> Served {
    std::fs::write(dir.join("live.toml"), manifest).unwrap();
    let app = Arc::new(dagpane_app::load(&dir.join("live.toml")).unwrap());
    let identity = Identity::of("live", manifest, &app);
    let lifecycle = Arc::new(
        Lifecycle::new(identity, Duration::from_millis(50))
            .with_metrics(Metrics::new(Role::Serve, "9.8.7")),
    );
    let (listener, probes) = listeners().await;
    let (app_addr, admin) = (listener.local_addr().unwrap(), probes.local_addr().unwrap());
    let joined = tokio::spawn(dagpane_serve::serve_replica(
        app,
        listener,
        probes,
        options,
        Arc::clone(&lifecycle),
    ));
    Served {
        app: app_addr,
        admin,
        lifecycle,
        joined,
    }
}

/// `dagpane host`, over whatever `source` routes to.
async fn host(
    source: Arc<dyn AppSource>,
    budget: Budget,
    auth: Option<Arc<Auth>>,
) -> (Served, Arc<Host>) {
    let host = Arc::new(Host::new(source, budget));
    let fleet = Arc::new(Fleet::new(Arc::clone(&host)));
    let lifecycle = Arc::new(Lifecycle::describing(fleet, Duration::from_millis(50)));
    let (listener, probes) = listeners().await;
    let (app, admin) = (listener.local_addr().unwrap(), probes.local_addr().unwrap());
    let joined = tokio::spawn(dagpane_serve::serve_host_replica(
        Arc::clone(&host),
        listener,
        probes,
        auth,
        Liveness {
            heartbeat: None,
            write_timeout: None,
            ping_timeout: None,
        },
        Arc::clone(&lifecycle),
    ));
    let served = Served {
        app,
        admin,
        lifecycle,
        joined,
    };
    (served, host)
}

fn roomy() -> Budget {
    Budget::new(64 << 20, Duration::from_secs(3600))
}

/// One HTTP request, written by hand: its status, its head and its body.
async fn ask(addr: SocketAddr, method: &str, path: &str, host: &str) -> (u16, String, String) {
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let request = format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).await.unwrap();
    let status = raw.split_whitespace().nth(1).unwrap().parse().unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    (status, head.to_lowercase(), body.to_string())
}

async fn get(addr: SocketAddr, host: &str) -> u16 {
    ask(addr, "GET", "/", host).await.0
}

async fn scrape(admin: SocketAddr) -> Exposition {
    let (status, _, body) = ask(admin, "GET", "/metrics", "prometheus").await;
    assert_eq!(status, 200, "{body}");
    Exposition::parse(&body)
}

/// Scrape until the page `holds`, for what a server does in its own time: a socket it notices has
/// gone, a source it checks on a schedule.
async fn until(admin: SocketAddr, what: &str, holds: impl Fn(&Exposition) -> bool) -> Exposition {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let page = scrape(admin).await;
        if holds(&page) {
            return page;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{what}, never:\n{page:#?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Upgrade at `host`, with `headers`: the socket, or the status it was refused with.
async fn upgrade(
    addr: SocketAddr,
    host: &str,
    headers: &[(&'static str, &str)],
) -> Result<Socket, u16> {
    let mut request = format!("ws://{host}/ws").into_client_request().unwrap();
    for (name, value) in headers {
        request.headers_mut().insert(*name, value.parse().unwrap());
    }
    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    match tokio_tungstenite::client_async(request, stream).await {
        Ok((socket, _)) => Ok(socket),
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            Err(response.status().as_u16())
        }
        Err(e) => panic!("the upgrade failed for another reason: {e}"),
    }
}

/// The next message a page is sent, as it was sent.
async fn next(socket: &mut Socket) -> String {
    loop {
        match socket.next().await.expect("closed").unwrap() {
            Message::Text(text) => return text.to_string(),
            Message::Close(frame) => panic!("closed: {frame:?}"),
            _ => continue,
        }
    }
}

/// A socket past its opening frame.
async fn open(addr: SocketAddr, host: &str) -> Socket {
    let mut socket = upgrade(addr, host, &[]).await.expect("the upgrade");
    let init = next(&mut socket).await;
    assert!(init.contains("\"type\":\"init\""), "{init}");
    socket
}

async fn say(socket: &mut Socket, message: serde_json::Value) {
    let message = Message::Text(message.to_string().into());
    socket.send(message).await.unwrap();
}

fn closed(page: &Exposition, reason: &str) -> f64 {
    page.value("dagpane_connections_closed_total", &[("reason", reason)])
}

fn refused(page: &Exposition, reason: &str) -> f64 {
    page.value("dagpane_requests_refused_total", &[("reason", reason)])
}

fn passes(page: &Exposition, kind: &str) -> f64 {
    page.value("dagpane_passes_total", &[("kind", kind)])
}

/// A figure of `app`'s source `sales`, if the page has it.
fn sales(page: &Exposition, app: &str, figure: &str) -> Option<f64> {
    page.get(
        &format!("dagpane_source_{figure}"),
        &[("app", app), ("source", "sales")],
    )
}

fn checks(page: &Exposition, app: &str, outcome: &str) -> f64 {
    page.value(
        "dagpane_source_checks_total",
        &[("app", app), ("source", "sales"), ("outcome", outcome)],
    )
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

/// The families every server has, wherever it runs.
const SERVING: [(&str, &str); 14] = [
    ("dagpane_build_info", "gauge"),
    ("dagpane_ready", "gauge"),
    ("dagpane_connections", "gauge"),
    ("dagpane_connections_opened_total", "counter"),
    ("dagpane_connections_closed_total", "counter"),
    ("dagpane_requests_refused_total", "counter"),
    ("dagpane_passes_total", "counter"),
    ("dagpane_pass_duration_seconds", "histogram"),
    ("dagpane_cells_total", "counter"),
    ("dagpane_inputs_rejected_total", "counter"),
    ("dagpane_sent_frames_total", "counter"),
    ("dagpane_sent_bytes_total", "counter"),
    ("dagpane_metrics_labels_dropped_total", "counter"),
    // On Linux with the three beside it, and on nothing else: see `families`.
    ("process_start_time_seconds", "gauge"),
];

const PROCESS: [(&str, &str); 3] = [
    ("process_resident_memory_bytes", "gauge"),
    ("process_cpu_seconds_total", "counter"),
    ("process_open_fds", "gauge"),
];

const SOURCE: [(&str, &str); 8] = [
    ("dagpane_source_checks_total", "counter"),
    ("dagpane_source_failures_total", "counter"),
    ("dagpane_source_last_check_timestamp_seconds", "gauge"),
    ("dagpane_source_data_timestamp_seconds", "gauge"),
    ("dagpane_source_failing", "gauge"),
    ("dagpane_source_rows", "gauge"),
    ("dagpane_source_scheduled", "gauge"),
    ("dagpane_source_refresh_interval_seconds", "gauge"),
];

const HOSTING: [(&str, &str); 5] = [
    ("dagpane_apps_resident", "gauge"),
    ("dagpane_resident_bytes", "gauge"),
    ("dagpane_budget_bytes", "gauge"),
    ("dagpane_apps_compiled_total", "counter"),
    ("dagpane_apps_evicted_total", "counter"),
];

fn has_exactly(page: &Exposition, families: &[&[(&str, &str)]]) {
    let expected: BTreeSet<(&str, &str)> = families
        .iter()
        .flat_map(|f| f.iter().copied())
        .filter(|(name, _)| cfg!(target_os = "linux") || !name.starts_with("process_"))
        .collect();
    let found: BTreeSet<(&str, &str)> = page
        .families
        .iter()
        .map(|(name, kind)| (name.as_str(), kind.as_str()))
        .collect();
    assert_eq!(found, expected);
}

// ── the page ──────────────────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_first_scrape_has_every_family_with_every_reason_at_nought() {
    // An alert on a rate of a series that appears with its first failure never sees that failure:
    // it has nothing to be a rate from. So everything whose labels are known beforehand is there
    // beforehand.
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), 40);
    let before = now();
    let served = serve(dir.path(), LIVE, quiet()).await;
    let page = scrape(served.admin).await;
    has_exactly(&page, &[&SERVING, &PROCESS, &SOURCE]);

    let build = [("version", "9.8.7"), ("role", "serve")];
    assert_eq!(page.value("dagpane_build_info", &build), 1.0);
    assert_eq!(page.value("dagpane_ready", &[]), 1.0);
    for (counter, label, values) in [
        ("dagpane_connections_closed_total", "reason", 8),
        ("dagpane_requests_refused_total", "reason", 9),
        ("dagpane_passes_total", "kind", 3),
        ("dagpane_cells_total", "outcome", 5),
        ("dagpane_source_failures_total", "reason", 6),
    ] {
        assert_eq!(page.values_of(counter, label).len(), values, "{counter}");
        assert_eq!(page.sum(counter), 0.0, "{counter}");
    }
    // The source, from the app as it was compiled: nobody has viewed it and nothing has checked
    // it since.
    assert_eq!(sales(&page, "live", "rows"), Some(40.0));
    assert_eq!(sales(&page, "live", "failing"), Some(0.0));
    assert_eq!(sales(&page, "live", "scheduled"), Some(0.0));
    assert_eq!(sales(&page, "live", "refresh_interval_seconds"), Some(1.0));
    assert_eq!(checks(&page, "live", "reloaded"), 1.0);
    assert_eq!(page.sum("dagpane_source_checks_total"), 1.0);
    let read = sales(&page, "live", "data_timestamp_seconds").unwrap();
    assert!(before - 1.0 < read && read < now() + 1.0, "{read}");
    assert_eq!(
        sales(&page, "live", "last_check_timestamp_seconds"),
        Some(read)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_page_is_on_the_probe_listener_in_the_text_format_to_be_read_and_not_written() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), 4);
    let served = serve(dir.path(), LIVE, quiet()).await;
    let (status, head, _) = ask(served.admin, "GET", "/metrics", "p").await;
    assert_eq!(status, 200);
    assert!(
        head.contains("content-type: text/plain; version=0.0.4; charset=utf-8"),
        "{head}"
    );
    let (status, _, body) = ask(served.admin, "HEAD", "/metrics", "p").await;
    assert_eq!((status, body.as_str()), (200, ""));
    for method in ["POST", "PUT", "DELETE"] {
        let (status, ..) = ask(served.admin, method, "/metrics", "p").await;
        assert_eq!(status, 405, "{method}");
    }
    assert_eq!(ask(served.app, "GET", "/metrics", "p").await.0, 404);

    let source = Arc::new(MemAppSource::new());
    let (hosting, _) = host(source, roomy(), None).await;
    assert_eq!(ask(hosting.app, "GET", "/metrics", "p").await.0, 404);
    let page = scrape(hosting.admin).await;
    // Nothing is held, so there is no source to say anything of; and the rest is all there.
    has_exactly(&page, &[&SERVING, &PROCESS, &HOSTING]);
    assert_eq!(
        page.values_of("dagpane_build_info", "role"),
        ["host"].into()
    );
    assert_eq!(page.sum("dagpane_apps_evicted_total"), 0.0);
    assert_eq!(page.of("dagpane_apps_evicted_total").len(), 3);
    assert_eq!(page.sum("dagpane_apps_compiled_total"), 0.0);
    assert_eq!(page.value("dagpane_budget_bytes", &[]), (64 << 20) as f64);
}

// ── connections ───────────────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_is_open_until_it_ends_and_ends_once_by_whichever_way_it_went() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), 4);
    let served = serve(dir.path(), LIVE, quiet()).await;
    let name = served.app.to_string();

    let mut polite = open(served.app, &name).await;
    let vanishing = open(served.app, &name).await;
    let page = scrape(served.admin).await;
    assert_eq!(page.value("dagpane_connections", &[]), 2.0);
    assert_eq!(page.sum("dagpane_connections_closed_total"), 0.0);

    polite.close(None).await.unwrap();
    let page = until(served.admin, "the closed one closed", |page| {
        closed(page, "client_closed") == 1.0
    })
    .await;
    assert_eq!(page.value("dagpane_connections", &[]), 1.0);

    // The socket goes, with no close: a laptop's lid, a killed tab.
    drop(vanishing);
    let page = until(served.admin, "the lost one lost", |page| {
        closed(page, "connection_lost") == 1.0
    })
    .await;
    assert_eq!(page.value("dagpane_connections", &[]), 0.0);

    // Still open when the server stops.
    let mut staying = open(served.app, &name).await;
    served.lifecycle.request_stop();
    while let Some(Ok(_)) = staying.next().await {}
    served.joined.await.unwrap().unwrap();
    // The listener has closed, so this is the page a scrape would have got.
    let page = Exposition::parse(&served.lifecycle.metrics().render(false));
    assert_eq!(closed(&page, "going_away"), 1.0);
    assert_eq!(page.value("dagpane_connections_opened_total", &[]), 3.0);
    assert_eq!(page.sum("dagpane_connections_closed_total"), 3.0);
    assert_eq!(page.value("dagpane_connections", &[]), 0.0);
    assert_eq!(page.value("dagpane_ready", &[]), 0.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_stops_reading_is_counted_by_the_deadline_it_missed() {
    // It answers no ping.
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), 4);
    let options = Options {
        heartbeat: Some(Duration::from_millis(100)),
        ping_timeout: Some(Duration::from_millis(300)),
        ..quiet()
    };
    let served = serve(dir.path(), LIVE, options).await;
    let _silent = open(served.app, &served.app.to_string()).await;
    let page = until(served.admin, "a ping unanswered", |page| {
        closed(page, "ping_timeout") == 1.0
    })
    .await;
    assert_eq!(page.sum("dagpane_connections_closed_total"), 1.0);

    // It takes no more frames: a table of every row, asked for again and again and never read.
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), 400);
    let wide = "[app]\ntitle = \"Wide\"\n[[source]]\nname = \"sales\"\ncsv = \"sales.csv\"\n\
                [[cell]]\nname = \"rows\"\nfrom = \"sales\"\n\
                [[pane]]\ncell = \"rows\"\ntable = { max_rows = 400 }\n";
    let options = Options {
        write_timeout: Some(Duration::from_millis(300)),
        ..quiet()
    };
    let served = serve(dir.path(), wide, options).await;
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(4_096).unwrap();
    let stream = socket.connect(served.app).await.unwrap();
    let request = format!("ws://{}/ws", served.app)
        .into_client_request()
        .unwrap();
    let (mut stuck, _) = tokio_tungstenite::client_async(request, stream)
        .await
        .unwrap();
    for seq in 0..600 {
        let ask = serde_json::json!({"type": "refresh", "seq": seq}).to_string();
        // Dropped already, on a machine slow enough to take that long over asking.
        if stuck.send(Message::Text(ask.into())).await.is_err() {
            break;
        }
    }
    let page = until(served.admin, "a frame unwritten", |page| {
        closed(page, "write_timeout") == 1.0
    })
    .await;
    assert_eq!(page.sum("dagpane_connections_closed_total"), 1.0);
    assert_eq!(page.value("dagpane_connections", &[]), 0.0);
}

// ── the door ──────────────────────────────────────────────────────────────────────────────

/// A throwaway P-256 key: an identity provider's, or the minting service's.
struct Key {
    pkcs8: Vec<u8>,
    jwks: String,
}

impl Key {
    fn new() -> Key {
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let point = pair.public_key().as_ref().to_vec();
        Key {
            pkcs8: pkcs8.as_ref().to_vec(),
            jwks: format!(
                r#"{{"keys":[{{"kty":"EC","crv":"P-256","use":"sig","kid":"k1","x":"{}","y":"{}"}}]}}"#,
                b64.encode(&point[1..33]),
                b64.encode(&point[33..65])
            ),
        }
    }

    fn sign(&self, claims: serde_json::Value) -> String {
        let mut header = Header::new(jsonwebtoken::Algorithm::ES256);
        header.kid = Some("k1".into());
        encode(&header, &claims, &EncodingKey::from_ec_der(&self.pkcs8)).unwrap()
    }

    /// `Authorization` for alice, who may open `app`, for `secs` from now.
    fn bearer(&self, app: &str, secs: u64) -> String {
        let token = self.sign(serde_json::json!({
            "sub": "alice", "iss": "https://idp.test", "aud": "dagpane",
            "exp": now() as u64 + secs, "dagpane_apps": [app],
        }));
        format!("Bearer {token}")
    }
}

/// A sign-in door with `idp`'s keys, and an embed door with `minter`'s.
fn door(idp: &Key, minter: &Key) -> Arc<Auth> {
    let algorithms = BTreeSet::from([Algorithm::ES256]);
    Arc::new(Auth {
        jwks: Jwks::parse(&idp.jwks).unwrap(),
        policy: Policy {
            issuer: "https://idp.test".into(),
            audience: "dagpane".into(),
            algorithms: algorithms.clone(),
            leeway_seconds: 0,
            access: Access::Claim("dagpane_apps".into()),
        },
        login: None,
        embed: Some(Embed {
            jwks: Jwks::parse(&minter.jwks).unwrap(),
            policy: EmbedPolicy {
                issuer: "https://control.test".into(),
                audience: "dagpane-embed".into(),
                algorithms,
                leeway_seconds: 0,
                max_lifetime_seconds: 900,
            },
        }),
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_upgrade_is_counted_by_why_and_is_no_connection() {
    let idp = Key::new();
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), 4);
    let options = Options {
        auth: Some(door(&idp, &Key::new())),
        ..quiet()
    };
    let served = serve(dir.path(), LIVE, options).await;
    let name = served.app.to_string();

    let elsewhere = [("origin", "https://evil.example")];
    let tried = upgrade(served.app, &name, &elsewhere).await;
    assert_eq!(tried.err(), Some(403));
    assert_eq!(upgrade(served.app, &name, &[]).await.err(), Some(401));
    let forged = Key::new().bearer("live", 300);
    let forged = [("authorization", forged.as_str())];
    let tried = upgrade(served.app, &name, &forged).await;
    assert_eq!(tried.err(), Some(401));
    let bobs = idp.bearer("another", 300);
    let bobs = [("authorization", bobs.as_str())];
    assert_eq!(upgrade(served.app, &name, &bobs).await.err(), Some(403));

    let page = scrape(served.admin).await;
    assert_eq!(refused(&page, "origin"), 1.0);
    assert_eq!(refused(&page, "unauthenticated"), 2.0);
    assert_eq!(refused(&page, "forbidden"), 1.0);
    assert_eq!(page.sum("dagpane_requests_refused_total"), 4.0);
    assert_eq!(page.value("dagpane_connections_opened_total", &[]), 0.0);
    assert_eq!(page.sum("dagpane_connections_closed_total"), 0.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_closed_because_its_token_ran_out_is_counted_as_that() {
    let idp = Key::new();
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), 4);
    let options = Options {
        auth: Some(door(&idp, &Key::new())),
        ..quiet()
    };
    let served = serve(dir.path(), LIVE, options).await;
    let token = idp.bearer("live", 3);
    let headers = [("authorization", token.as_str())];
    let mut socket = upgrade(served.app, &served.app.to_string(), &headers)
        .await
        .expect("a token that holds");
    next(&mut socket).await;
    tokio::time::sleep(Duration::from_millis(3_200)).await;
    write(dir.path(), 8);
    let page = until(served.admin, "the expired one closed", |page| {
        closed(page, "token_expired") == 1.0
    })
    .await;
    // And the rows it was closed instead of being sent were not a pass of its.
    assert_eq!(passes(&page, "refresh"), 0.0);
}

/// A source that hands back other bytes than the ones it said it would: a manifest replaced
/// between being named and being read.
#[derive(Debug)]
struct Swapped;

impl AppSource for Swapped {
    fn resolve(&self, _: &str) -> Result<AppKey, HostError> {
        Ok(AppKey::new(
            AppId::parse("swapped").unwrap(),
            dagpane_host::manifest_digest("one"),
        ))
    }
    fn fetch(&self, _: &AppKey) -> Result<ManifestBytes, HostError> {
        Ok(ManifestBytes::new("another", "."))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_counts_a_page_it_would_not_serve_by_why() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), 200);
    std::fs::write(dir.path().join("live.toml"), LIVE).unwrap();
    std::fs::write(dir.path().join("broken.toml"), "[app]\ntitle = 3\n").unwrap();
    let (idp, minter) = (Key::new(), Key::new());
    // Room for nothing: every app that compiles is over it.
    let tight = Budget::new(16, Duration::from_secs(3600));
    let source = Arc::new(DirAppSource::new(dir.path()));
    let (served, _) = host(source, tight, Some(door(&idp, &minter))).await;

    assert_eq!(get(served.app, "nobody.localhost").await, 404);
    assert_eq!(get(served.app, "live.attacker.example").await, 404);
    assert_eq!(get(served.app, "broken.localhost").await, 500);
    assert_eq!(get(served.app, "live.localhost").await, 503);
    let (status, ..) = ask(served.app, "GET", "/?embed=nonsense", "live.localhost").await;
    assert!((400..500).contains(&status), "{status}");
    let embed = [("sec-websocket-protocol", "dagpane, dagpane.embed.nonsense")];
    let tried = upgrade(served.app, "live.localhost", &embed).await;
    assert!(tried.is_err());
    let elsewhere = [("origin", "https://evil.example")];
    let tried = upgrade(served.app, "live.localhost", &elsewhere).await;
    assert_eq!(tried.err(), Some(403));
    let tried = upgrade(served.app, "live.localhost", &[]).await;
    assert_eq!(tried.err(), Some(401));

    let page = scrape(served.admin).await;
    for (why, times) in [
        ("unknown_app", 1.0),
        ("outside_domains", 1.0),
        ("compile_failed", 1.0),
        ("over_budget", 1.0),
        ("embed", 2.0),
        ("origin", 1.0),
        ("unauthenticated", 1.0),
        ("forbidden", 0.0),
        ("digest_mismatch", 0.0),
    ] {
        assert_eq!(refused(&page, why), times, "{why}: {page:#?}");
    }
    assert_eq!(page.value("dagpane_connections_opened_total", &[]), 0.0);
    // The two that were compiled and came to nothing, and nobody was told their names.
    let failed = [("outcome", "failed")];
    assert_eq!(page.value("dagpane_apps_compiled_total", &failed), 2.0);
    assert_eq!(page.value("dagpane_apps_resident", &[]), 0.0);
    assert!(page.of("dagpane_source_rows").is_empty());

    let (served, _) = host(Arc::new(Swapped), roomy(), None).await;
    assert_ne!(get(served.app, "swapped.localhost").await, 200);
    let page = scrape(served.admin).await;
    assert_eq!(refused(&page, "digest_mismatch"), 1.0);
    assert_eq!(page.sum("dagpane_apps_compiled_total"), 0.0);
}

// ── passes ────────────────────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn passes_cells_refusals_and_bytes_are_what_a_page_saw() {
    // The bundled example: eleven cells.
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(examples.join("sales.csv"), dir.path().join("sales.csv")).unwrap();
    let manifest = std::fs::read_to_string(examples.join("sales.toml")).unwrap();
    let served = serve(dir.path(), &manifest, quiet()).await;
    let mut socket = upgrade(served.app, &served.app.to_string(), &[])
        .await
        .unwrap();
    let mut sent = vec![next(&mut socket).await];

    let page = scrape(served.admin).await;
    assert_eq!(passes(&page, "open"), 1.0);
    assert_eq!(page.sum("dagpane_cells_total"), 11.0);
    // Two controls and a source start with the values they have; the other eight ran.
    let evaluated = [("outcome", "evaluated")];
    let untouched = [("outcome", "untouched")];
    assert_eq!(page.value("dagpane_cells_total", &evaluated), 8.0);
    assert_eq!(page.value("dagpane_cells_total", &untouched), 3.0);

    let set = |seq: u64, input: &str, value: serde_json::Value| serde_json::json!({"type": "set", "seq": seq, "values": {input: value}});
    let moved = serde_json::json!({"kind": "float", "v": 200.0});
    say(&mut socket, set(1, "min_amount", moved)).await;
    sent.push(next(&mut socket).await);
    assert!(sent[1].contains("\"patch\""), "{}", sent[1]);
    let page = scrape(served.admin).await;
    assert_eq!((passes(&page, "open"), passes(&page, "input")), (1.0, 1.0));
    assert_eq!(page.sum("dagpane_cells_total"), 22.0);
    // The slider itself, what reads it, and nothing beside: `all_time_revenue` for one.
    assert_eq!(
        page.value("dagpane_cells_total", &[("outcome", "set")]),
        1.0
    );
    assert!(page.value("dagpane_cells_total", &untouched) > 3.0);
    let took = [("kind", "input")];
    assert_eq!(
        page.value("dagpane_pass_duration_seconds_count", &took),
        1.0
    );
    assert!(page.value("dagpane_pass_duration_seconds_sum", &took) > 0.0);

    // A value the control has not got, an input there is none of, and no message at all. None of
    // them is a pass.
    let nowhere = serde_json::json!({"kind": "text", "v": "atlantis"});
    say(&mut socket, set(2, "region", nowhere.clone())).await;
    sent.push(next(&mut socket).await);
    say(&mut socket, set(3, "no_such_input", nowhere)).await;
    sent.push(next(&mut socket).await);
    say(&mut socket, serde_json::json!({"type": "what"})).await;
    sent.push(next(&mut socket).await);
    let page = scrape(served.admin).await;
    assert_eq!(page.value("dagpane_inputs_rejected_total", &[]), 3.0);
    assert_eq!(passes(&page, "input"), 1.0);
    assert_eq!(page.sum("dagpane_cells_total"), 22.0);

    let bytes: usize = sent.iter().map(String::len).sum();
    assert_eq!(page.value("dagpane_sent_frames_total", &[]), 5.0);
    assert_eq!(page.value("dagpane_sent_bytes_total", &[]), bytes as f64);
}

// ── sources ───────────────────────────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
async fn a_source_is_shown_as_it_stands_while_it_is_watched_moved_lost_and_left() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), 40);
    let served = serve(dir.path(), LIVE, quiet()).await;
    let of = |page: &Exposition, figure: &str| sales(page, "live", figure);
    let loaded = of(&scrape(served.admin).await, "data_timestamp_seconds").unwrap();

    // Nobody is viewing, so nothing is checked, and a page that says so is one an alert can ask.
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let page = scrape(served.admin).await;
    assert_eq!(of(&page, "scheduled"), Some(0.0));
    assert_eq!(page.sum("dagpane_source_checks_total"), 1.0);

    // Somebody is: checked every second, found where it was, and the rows no newer for it.
    let mut viewer = open(served.app, &served.app.to_string()).await;
    let page = until(served.admin, "checked and unmoved", |page| {
        checks(page, "live", "unchanged") >= 1.0
    })
    .await;
    assert_eq!(of(&page, "scheduled"), Some(1.0));
    assert_eq!(of(&page, "data_timestamp_seconds"), Some(loaded));
    assert!(of(&page, "last_check_timestamp_seconds").unwrap() > loaded);

    // New rows, for a viewer whose control lets none of them through: the page is told their age
    // and sent no pane, and the pass that found that out was run.
    let top = serde_json::json!({"min_amount": {"kind": "float", "v": 1000.0}});
    let set = serde_json::json!({"type": "set", "seq": 1, "values": top});
    say(&mut viewer, set).await;
    next(&mut viewer).await;
    write(dir.path(), 100);
    let page = until(served.admin, "a pass over the new rows", |page| {
        passes(page, "refresh") == 1.0
    })
    .await;
    assert_eq!(of(&page, "rows"), Some(100.0));
    assert_eq!(checks(&page, "live", "reloaded"), 2.0);
    let reread = of(&page, "data_timestamp_seconds").unwrap();
    assert!(reread > loaded);
    let said = next(&mut viewer).await;
    assert!(said.contains("\"source_status\""), "{said}");

    // Gone. The rows it had are still shown and are as old as they were, and the last good check
    // stays where it was while the failures go on.
    std::fs::remove_file(dir.path().join("sales.csv")).unwrap();
    let failures = |page: &Exposition| page.sum("dagpane_source_failures_total");
    let first = until(served.admin, "failing", |page| failures(page) >= 1.0).await;
    let page = until(served.admin, "failing again", |page| failures(page) >= 2.0).await;
    let why = [
        ("app", "live"),
        ("source", "sales"),
        ("reason", "unreachable"),
    ];
    assert_eq!(
        page.value("dagpane_source_failures_total", &why),
        failures(&page)
    );
    assert_eq!(checks(&page, "live", "failed"), failures(&page));
    assert_eq!(of(&page, "failing"), Some(1.0));
    assert_eq!(of(&page, "rows"), Some(100.0));
    assert_eq!(of(&page, "data_timestamp_seconds"), Some(reread));
    assert_eq!(
        of(&page, "last_check_timestamp_seconds"),
        of(&first, "last_check_timestamp_seconds")
    );

    write(dir.path(), 60);
    let page = until(served.admin, "recovered", |page| {
        of(page, "failing") == Some(0.0)
    })
    .await;
    assert_eq!(of(&page, "rows"), Some(60.0));

    // And nobody is viewing again.
    viewer.close(None).await.unwrap();
    let page = until(served.admin, "left", |page| {
        of(page, "scheduled") == Some(0.0)
    })
    .await;
    assert_eq!(of(&page, "rows"), Some(60.0), "the rows are still held");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_never_read_has_no_rows_and_no_age_rather_than_none_of_each() {
    // Nought rows is a table that is empty and nought seconds is 1970, and a source that could not
    // be read is neither. What it is, is failing.
    let dir = tempfile::tempdir().unwrap();
    let declared = LIVE.replacen(
        "refresh_secs = 1\n",
        "refresh_secs = 1\n\n[[source.column]]\nname = \"region\"\ntype = \"text\"\n\n\
         [[source.column]]\nname = \"amount\"\ntype = \"float\"\n",
        1,
    );
    let served = serve(dir.path(), &declared, quiet()).await;
    let page = scrape(served.admin).await;
    let of = |page: &Exposition, figure: &str| sales(page, "live", figure);
    for absent in [
        "rows",
        "data_timestamp_seconds",
        "last_check_timestamp_seconds",
    ] {
        assert_eq!(of(&page, absent), None, "{absent}");
    }
    assert_eq!(of(&page, "failing"), Some(1.0));
    assert_eq!(checks(&page, "live", "failed"), 1.0);
    let why = [
        ("app", "live"),
        ("source", "sales"),
        ("reason", "unreachable"),
    ];
    assert_eq!(page.value("dagpane_source_failures_total", &why), 1.0);

    // An empty table is a table.
    write(dir.path(), 0);
    let _viewer = open(served.app, &served.app.to_string()).await;
    let page = until(served.admin, "read", |page| {
        of(page, "failing") == Some(0.0)
    })
    .await;
    assert_eq!(of(&page, "rows"), Some(0.0));
    assert!(of(&page, "data_timestamp_seconds").is_some());
}

// ── the host ──────────────────────────────────────────────────────────────────────────────

fn publish(source: &MemAppSource, app: &str, manifest: &str, dir: &Path) {
    let id = AppId::parse(app).unwrap();
    source.publish(&format!("{app}.test"), &id, manifest.to_string(), dir);
}

fn evicted(page: &Exposition, reason: &str) -> f64 {
    page.value("dagpane_apps_evicted_total", &[("reason", reason)])
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_counts_what_it_compiled_and_why_it_let_go() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), 400);
    let source = Arc::new(MemAppSource::new());
    publish(&source, "alpha", LIVE, dir.path());
    publish(&source, "beta", LIVE, dir.path());
    // Room for one of the two and not for both.
    let app = dagpane_app::manifest::parse(LIVE).unwrap();
    let app = dagpane_app::compile(&app, dir.path()).unwrap();
    let one = dagpane_host::Footprint::of(&app).source_bytes;
    let budget = Budget::new(one + one / 2, Duration::ZERO);
    let (served, hosting) = host(source.clone(), budget, None).await;
    let compiled =
        |page: &Exposition| page.value("dagpane_apps_compiled_total", &[("outcome", "ok")]);

    // A page compiles an app and starts nothing checking it.
    assert_eq!(get(served.app, "alpha.test").await, 200);
    assert_eq!(get(served.app, "alpha.test").await, 200);
    let page = scrape(served.admin).await;
    assert_eq!(compiled(&page), 1.0, "the second page found it resident");
    assert_eq!(page.value("dagpane_apps_resident", &[]), 1.0);
    assert_eq!(page.value("dagpane_resident_bytes", &[]), one as f64);
    assert_eq!(sales(&page, "alpha", "rows"), Some(400.0));
    assert_eq!(sales(&page, "alpha", "scheduled"), Some(0.0));
    assert_eq!(checks(&page, "alpha", "reloaded"), 1.0);
    let read = sales(&page, "alpha", "data_timestamp_seconds").unwrap();
    assert!((now() - read).abs() < 60.0, "{read}");
    let again = scrape(served.admin).await;
    assert_eq!(
        sales(&again, "alpha", "data_timestamp_seconds"),
        Some(read),
        "rows nobody read again moved in time"
    );

    // Beta does not fit beside it.
    assert_eq!(get(served.app, "beta.test").await, 200);
    let page = scrape(served.admin).await;
    assert_eq!(evicted(&page, "over_budget"), 1.0);
    assert_eq!(page.value("dagpane_apps_resident", &[]), 1.0);
    // What alpha is, is gone with it; what happened to it is not.
    assert_eq!(sales(&page, "alpha", "rows"), None);
    assert_eq!(checks(&page, "alpha", "reloaded"), 1.0);

    // Deployed over.
    publish(&source, "beta", &format!("{LIVE}\n# v2\n"), dir.path());
    assert_eq!(get(served.app, "beta.test").await, 200);
    let page = scrape(served.admin).await;
    assert_eq!(evicted(&page, "redeployed"), 1.0);
    assert_eq!(compiled(&page), 3.0);
    assert_eq!(
        checks(&page, "beta", "reloaded"),
        2.0,
        "read by each compile"
    );

    // Left alone. Idle for longer than nought is idle.
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(hosting.sweep_idle().len(), 1);
    let page = scrape(served.admin).await;
    assert_eq!(evicted(&page, "idle"), 1.0);
    assert_eq!(page.sum("dagpane_apps_evicted_total"), 3.0);
    assert_eq!(page.value("dagpane_apps_resident", &[]), 0.0);
    assert_eq!(page.value("dagpane_resident_bytes", &[]), 0.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_held_twice_is_one_series_and_the_copy_a_new_viewer_would_get() {
    // Deployed over while somebody was looking at it: their copy is still kept current for them,
    // under the same app's name.
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), 40);
    std::fs::rename(dir.path().join("sales.csv"), dir.path().join("old.csv")).unwrap();
    write(dir.path(), 70);
    let source = Arc::new(MemAppSource::new());
    publish(
        &source,
        "alpha",
        &LIVE.replace("sales.csv", "old.csv"),
        dir.path(),
    );
    let (served, _) = host(source.clone(), roomy(), None).await;
    let scheduled = |page: &Exposition| sales(page, "alpha", "scheduled") == Some(1.0);
    let mut early = open(served.app, "alpha.test").await;
    let page = until(served.admin, "the first copy checked", scheduled).await;
    assert_eq!(sales(&page, "alpha", "rows"), Some(40.0));

    publish(&source, "alpha", LIVE, dir.path());
    let mut late = open(served.app, "alpha.test").await;
    let page = until(served.admin, "the second copy checked", |page| {
        sales(page, "alpha", "rows") == Some(70.0)
    })
    .await;
    assert!(scheduled(&page));
    assert_eq!(page.of("dagpane_source_rows").len(), 1);
    assert_eq!(page.value("dagpane_connections", &[]), 2.0);
    assert_eq!(page.value("dagpane_apps_resident", &[]), 1.0);

    // With nobody on the new one, the copy still being checked is the one somebody sees.
    late.close(None).await.unwrap();
    let page = until(served.admin, "the new copy left", |page| {
        sales(page, "alpha", "rows") == Some(40.0)
    })
    .await;
    assert!(scheduled(&page));
    early.close(None).await.unwrap();
    let page = until(served.admin, "both left", |page| !scheduled(page)).await;
    assert_eq!(sales(&page, "alpha", "rows"), Some(70.0));
}
