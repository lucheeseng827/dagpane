//! `HttpSource::with_header_env`, against servers this test starts.
//!
//! One test function in a binary of its own, for the reason `http_bearer.rs` gives: it changes
//! the process environment, which nothing else may be reading.

#![cfg(feature = "http")]

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};

use dagpane_connect::{HttpSource, Source, SourceError};
use dagpane_core::frame::{FrameBuilder, TableBuilder};

const SALES: &str = "region,amount\nnorth,10\nsouth,20\n";

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

/// One request as it arrived: its first line, and its headers with their names in lower case.
#[derive(Clone, Debug)]
struct Seen {
    line: String,
    headers: Vec<(String, String)>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        let found = self.headers.iter().find(|(n, _)| n == name);
        found.map(|(_, value)| value.as_str())
    }
}

/// A server that answers `/data.csv` with `SALES`, redirects `/moved…` to `location`, and keeps
/// every request.
struct Server {
    addr: SocketAddr,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Server {
    fn start(location: &str) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (keep, location) = (seen.clone(), location.to_string());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut lines = BufReader::new(stream.try_clone().unwrap())
                    .lines()
                    .map_while(Result::ok);
                let line = lines.next().unwrap_or_default();
                let headers = lines
                    .take_while(|l| !l.is_empty())
                    .filter_map(|l| {
                        let (name, value) = l.split_once(':')?;
                        Some((name.to_ascii_lowercase(), value.trim().to_string()))
                    })
                    .collect();
                let reply = if line.contains(" /moved") {
                    format!(
                        "HTTP/1.1 302 Found\r\nlocation: {location}\r\ncontent-length: 0\r\n\
                         connection: close\r\n\r\n"
                    )
                } else {
                    let body = if line.starts_with("HEAD") { "" } else { SALES };
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\netag: \"v1\"\r\n\
                         connection: close\r\n\r\n{body}",
                        SALES.len()
                    )
                };
                keep.lock().unwrap().push(Seen { line, headers });
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        Server { addr, seen }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    /// The requests since this was last asked.
    fn seen(&self) -> Vec<Seen> {
        std::mem::take(&mut *self.seen.lock().unwrap())
    }
}

fn misconfigured<T: std::fmt::Debug>(result: Result<T, SourceError>) -> String {
    let err = result.unwrap_err();
    assert!(matches!(err, SourceError::Misconfigured { .. }), "{err:?}");
    assert!(!err.is_retryable());
    err.to_string()
}

#[test]
fn a_header_comes_from_the_environment_and_goes_to_the_url_alone() {
    let var = "DAGPANE_TEST_HEADER";
    let keyed = |url: String| {
        let source = HttpSource::new(url).unwrap();
        source.with_header_env("X-Api-Key", var).unwrap()
    };

    // ── read at each request, sent on the HEAD and on the GET, and nowhere to be seen ─────
    std::env::set_var(var, " k3y-one\n");
    let server = Server::start("/data.csv");
    let source = keyed(server.url("/data.csv"));
    source.version().unwrap();
    assert_eq!(source.load(builder()).unwrap().rows(), 2);
    std::env::set_var(var, "k3y-two");
    source.load(builder()).unwrap();
    let sent: Vec<_> = server.seen();
    assert!(sent[0].line.starts_with("HEAD ") && sent[1].line.starts_with("GET "));
    let keys: Vec<_> = sent.iter().map(|r| r.header("x-api-key")).collect();
    assert_eq!(keys, [Some("k3y-one"), Some("k3y-one"), Some("k3y-two")]);
    assert!(sent.iter().all(|r| r.header("authorization").is_none()));
    // Nothing offers to be sent what this would then have to undo.
    assert!(sent.iter().all(|r| r.header("accept-encoding").is_none()));
    assert!(!source.describe().contains("k3y") && !format!("{source:?}").contains("k3y"));

    // ── beside a bearer token, both are sent ──────────────────────────────────────────────
    let token = "DAGPANE_TEST_HEADER_BEARER";
    std::env::set_var(token, "t0ken");
    let both = keyed(server.url("/data.csv"))
        .with_bearer_env(token)
        .unwrap();
    both.load(builder()).unwrap();
    let sent = server.seen();
    assert_eq!(sent[0].header("x-api-key"), Some("k3y-two"));
    assert_eq!(sent[0].header("authorization"), Some("Bearer t0ken"));

    // ── a redirect is followed without it, on this server and to another ──────────────────
    let elsewhere = Server::start("/data.csv");
    for (location, target) in [
        ("/data.csv?at=2".to_string(), None),
        ("data.csv".to_string(), None),
        (elsewhere.url("/data.csv"), Some(&elsewhere)),
        // And from there on, wherever that leads.
        (elsewhere.url("/moved"), Some(&elsewhere)),
    ] {
        let from = Server::start(&location);
        let source = keyed(from.url("/moved")).with_bearer_env(token).unwrap();
        assert!(source.version().is_ok(), "{location}");
        assert_eq!(source.load(builder()).unwrap().rows(), 2, "{location}");
        let sent = from.seen();
        let (asked, followed): (Vec<_>, Vec<_>) =
            sent.into_iter().partition(|r| r.line.contains("/moved"));
        assert_eq!(asked.len(), 2);
        assert!(asked
            .iter()
            .all(|r| r.header("x-api-key") == Some("k3y-two")));
        let arrived = target.map_or(followed, Server::seen);
        assert!(arrived.len() >= 2, "{location}: {arrived:?}");
        for request in arrived {
            assert_eq!(request.header("x-api-key"), None, "{request:?}");
            assert_eq!(request.header("authorization"), None, "{request:?}");
        }
    }
    // In circles, it stops.
    let round = Server::start("/moved");
    let err = keyed(round.url("/moved")).load(builder()).unwrap_err();
    assert!(err.to_string().contains("redirect"), "{err}");
    assert!(round.seen().len() < 20);
    // And only to what this reads.
    let file = Server::start("file:///etc/passwd");
    let err = keyed(file.url("/moved")).load(builder()).unwrap_err();
    assert!(matches!(err, SourceError::Unreadable { .. }), "{err:?}");
    assert!(
        err.to_string().contains("not an http:// or https:// URL"),
        "{err}"
    );

    // ── a proxy in the environment never sees a value sent over plain http ────────────────
    let proxy = Server::start("/");
    let names = ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"];
    for name in names {
        std::env::set_var(name, proxy.url(""));
    }
    for name in ["NO_PROXY", "no_proxy"] {
        std::env::remove_var(name);
    }
    keyed(server.url("/data.csv")).load(builder()).unwrap();
    assert!(proxy.seen().is_empty(), "the proxy was never asked");
    for name in names {
        std::env::remove_var(name);
    }

    // ── nothing to send, or nothing a header can hold: an error, and no request ───────────
    server.seen();
    let source = keyed(server.url("/data.csv"));
    for (value, says) in [
        (None, "it is not set (or is empty)"),
        (Some("  "), "it is not set (or is empty)"),
        (Some("k3y\nX-Admin: 1"), "holds a character a header cannot"),
    ] {
        match value {
            Some(value) => std::env::set_var(var, value),
            None => std::env::remove_var(var),
        }
        for why in [
            misconfigured(source.load(builder()).map(drop)),
            misconfigured(source.version()),
        ] {
            assert!(why.contains(var) && why.contains(says), "{why}");
            assert!(!why.contains("k3y") && !why.contains("Admin"), "{why}");
        }
    }
    assert!(server.seen().is_empty(), "no request goes without its key");

    // ── what is refused before there is a request to make ─────────────────────────────────
    let url = "https://api.example.com/rows";
    let with = |name: &str, var: &str| HttpSource::new(url).unwrap().with_header_env(name, var);
    assert!(misconfigured(with("X Api Key", var)).contains("not a header name"));
    assert!(misconfigured(with("", var)).contains("not a header name"));
    for name in ["Host", "content-length", "Transfer-Encoding", "Connection"] {
        assert!(misconfigured(with(name, var)).contains("how the request itself is sent"));
    }
    for name in ["", "2KEYS", "API-KEY", "$API_KEY"] {
        assert!(misconfigured(with("X-Api-Key", name)).contains("environment variable name"));
    }
    let far = HttpSource::new("http://api.example.com/rows").unwrap();
    let why = misconfigured(far.with_header_env("X-Api-Key", var));
    assert!(why.contains("clear text"), "{why}");
    // `Authorization` is one header, named in either order.
    let why = misconfigured(
        with("authorization", var)
            .unwrap()
            .with_bearer_env(token)
            .map(drop),
    );
    assert!(why.contains("name one of the two"), "{why}");
    let bearer = HttpSource::new(url)
        .unwrap()
        .with_bearer_env(token)
        .unwrap();
    let why = misconfigured(bearer.with_header_env("Authorization", var).map(drop));
    assert!(why.contains("name one of the two"), "{why}");
    // Alone it is a header like any other: `Token …`, `Basic …`.
    std::env::set_var(var, "Token abc");
    let source = HttpSource::new(server.url("/data.csv")).unwrap();
    let source = source.with_header_env("Authorization", var).unwrap();
    source.load(builder()).unwrap();
    assert_eq!(server.seen()[0].header("authorization"), Some("Token abc"));
}
