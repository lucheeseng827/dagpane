//! `HttpSource::with_bearer_env`, against servers this test starts.
//!
//! One test function, in a binary of its own, on purpose. The behaviour under test is reading
//! the process environment, so the test has to change it — and changing the environment while
//! another thread reads it is a data race (`setenv` against `getenv` on glibc). Cargo runs each
//! file in `tests/` as its own process, and a process with a single `#[test]` runs no other test
//! beside it, so nothing here reads the environment while it changes.

#![cfg(feature = "http")]

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dagpane_connect::http::oauth::{ClientCredentials, SignIn};
use dagpane_connect::{HttpSource, Source, SourceError};
use dagpane_core::frame::{FrameBuilder, TableBuilder};

const SALES: &str = "region,amount\nnorth,10\nsouth,20\n";

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

/// A server that answers every request with `SALES`, counts the connections it accepts, and
/// keeps the `Authorization` header each request carried.
struct Server {
    addr: SocketAddr,
    connections: Arc<AtomicUsize>,
    authorization: Arc<Mutex<Vec<Option<String>>>>,
}

impl Server {
    fn start() -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let authorization = Arc::new(Mutex::new(Vec::new()));
        let (count, seen) = (connections.clone(), authorization.clone());

        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                count.fetch_add(1, Ordering::Relaxed);
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() {
                    continue;
                }
                let mut auth = None;
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) if line == "\r\n" || line == "\n" => break,
                        Ok(_) => {
                            if let Some((name, value)) = line.split_once(':') {
                                if name.eq_ignore_ascii_case("authorization") {
                                    auth = Some(value.trim().to_string());
                                }
                            }
                        }
                    }
                }
                seen.lock().unwrap().push(auth);
                let head = request_line.starts_with("HEAD");
                let mut out = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\ncontent-type: text/csv\r\n\
                     etag: \"v1\"\r\nconnection: close\r\n\r\n",
                    SALES.len()
                );
                if !head {
                    out.push_str(SALES);
                }
                let _ = stream.write_all(out.as_bytes());
                let _ = stream.flush();
            }
        });

        Server {
            addr,
            connections,
            authorization,
        }
    }

    fn url(&self) -> String {
        format!("http://{}/data.csv", self.addr)
    }

    fn authorization(&self) -> Vec<Option<String>> {
        self.authorization.lock().unwrap().clone()
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::Relaxed)
    }
}

#[test]
fn a_bearer_token_comes_from_the_environment_and_never_leaves_this_machine() {
    let var = "DAGPANE_TEST_BEARER";

    // ── read per request, sent on the HEAD and on the GET ─────────────────────────────────
    std::env::set_var(var, "s3cret");
    let server = Server::start();
    let source = HttpSource::new(server.url())
        .unwrap()
        .with_bearer_env(var)
        .unwrap();
    source.version().unwrap();
    assert_eq!(source.load(builder()).unwrap().rows(), 2);
    assert_eq!(
        server.authorization(),
        vec![Some("Bearer s3cret".to_string()); 2],
        "the HEAD and the GET both carry it"
    );
    // The token is nowhere a person or a log can see it.
    assert!(!source.describe().contains("s3cret"));
    assert!(!format!("{source:?}").contains("s3cret"));

    // ── rotated: the next request sends the new one, nothing rebuilt ──────────────────────
    std::env::set_var(var, "rotated");
    source.load(builder()).unwrap();
    assert_eq!(
        server.authorization().last().cloned().flatten().as_deref(),
        Some("Bearer rotated")
    );

    // ── a proxy in the environment never sees a token sent over plain http ───────────────
    // Plain http is allowed only to this machine. A proxy from HTTP_PROXY/ALL_PROXY would be
    // somewhere else, and would receive the token in clear text; the request goes direct.
    let proxy = Server::start();
    let proxy_url = format!("http://{}", proxy.addr);
    for name in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        std::env::set_var(name, &proxy_url);
    }
    for name in ["NO_PROXY", "no_proxy"] {
        std::env::remove_var(name);
    }
    let before = server.authorization().len();
    source.load(builder()).unwrap();
    assert_eq!(
        proxy.connections(),
        0,
        "the proxy was never connected to: {:?}",
        proxy.authorization()
    );
    assert_eq!(server.authorization().len(), before + 1, "it went direct");

    // Nor the secret that a token is asked for with, when it is the API and not the endpoint that
    // is https. This endpoint gives none, so the API is never asked.
    let endpoint = Server::start();
    let source = HttpSource::new("https://api.example.com/data.csv")
        .unwrap()
        .with_oauth(ClientCredentials {
            token_url: endpoint.url(),
            client_id: "dash".into(),
            client_secret_env: var.into(),
            scope: None,
            audience: None,
            sign_in: SignIn::Basic,
        })
        .unwrap();
    source.load(builder()).unwrap_err();
    assert_eq!(proxy.connections(), 0, "{:?}", proxy.authorization());
    assert_eq!(endpoint.connections(), 1, "it went direct");
    for name in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        std::env::remove_var(name);
    }

    // ── unset: an error naming the variable, and nothing sent in its place ────────────────
    std::env::remove_var(var);
    let quiet = Server::start();
    let source = HttpSource::new(quiet.url())
        .unwrap()
        .with_bearer_env(var)
        .unwrap();
    let err = source.load(builder()).unwrap_err();
    assert!(matches!(err, SourceError::Misconfigured { .. }), "{err:?}");
    assert!(!err.is_retryable());
    assert!(err.to_string().contains(var), "{err}");
    assert_eq!(
        quiet.connections(),
        0,
        "an unauthenticated request is never sent in its place"
    );
}
