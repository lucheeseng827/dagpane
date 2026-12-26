//! An API that is asked in a `POST`, and one that gives its tokens to a client that signs in,
//! against a server that keeps what it was sent.

#![cfg(feature = "http")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dagpane_connect::file::FileFormat;
use dagpane_connect::http::oauth::{ClientCredentials, SignIn};
use dagpane_connect::http::pages::Follow;
use dagpane_connect::{HttpSource, Source, SourceError};
use dagpane_core::frame::TableBuilder;
use serde_json::{json, Value};

#[derive(Clone, Debug, Default)]
struct Sent {
    method: String,
    path: String,
    authorization: String,
    kind: String,
    body: String,
}

struct Api {
    at: SocketAddr,
    sent: Arc<Mutex<Vec<Sent>>>,
}

impl Api {
    /// A server that answers with a status, more headers and a body, told how many requests of the
    /// same path came before.
    fn start(answer: impl Fn(&Sent, usize) -> (u16, String, String) + Send + 'static) -> Api {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let sent = Arc::new(Mutex::new(Vec::<Sent>::new()));
        let kept = sent.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let mut words = line.split(' ');
                let mut one = Sent {
                    method: words.next().unwrap().into(),
                    path: words.next().unwrap().into(),
                    ..Sent::default()
                };
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let Some((name, value)) = line.trim().split_once(':') else {
                        break;
                    };
                    let value = value.trim();
                    match name.to_ascii_lowercase().as_str() {
                        "authorization" => one.authorization = value.into(),
                        "content-type" => one.kind = value.into(),
                        "content-length" => length = value.parse().unwrap(),
                        _ => {}
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                one.body = String::from_utf8(body).unwrap();
                let mut kept = kept.lock().unwrap();
                let before = kept.iter().filter(|s| s.path == one.path).count();
                let (status, headers, body) = answer(&one, before);
                kept.push(one);
                drop(kept);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Api { at, sent }
    }

    fn source(&self, path: &str) -> HttpSource {
        HttpSource::new(format!("http://{}{path}", self.at))
            .unwrap()
            .with_format(FileFormat::Json)
            .unwrap()
            .with_records("rows")
            .unwrap()
    }

    fn client(&self, var: &str, sign_in: SignIn) -> ClientCredentials {
        ClientCredentials {
            token_url: format!("http://{}/token", self.at),
            client_id: "dash:board".into(),
            client_secret_env: var.into(),
            scope: Some("reports.read orders.read".into()),
            audience: None,
            sign_in,
        }
    }

    fn sent(&self, path: &str) -> Vec<Sent> {
        let sent = self.sent.lock().unwrap();
        sent.iter().filter(|s| s.path == path).cloned().collect()
    }
}

fn ok(body: Value) -> (u16, String, String) {
    (200, String::new(), body.to_string())
}

fn rows(source: &HttpSource) -> Result<usize, SourceError> {
    source
        .load(Box::new(TableBuilder::new()))
        .map(|frame| frame.rows())
}

#[test]
fn a_body_is_posted_as_json_and_never_asked_about_with_a_head() {
    let api = Api::start(|_, _| ok(json!({"rows": [{"id": 1}, {"id": 2}]})));
    let body = json!({"metric": "orders", "days": 30});
    let source = api.source("/q").with_body(body.clone());
    let version = source.version().unwrap();
    assert!(!version.is_known());
    assert!(api.sent("/q").is_empty(), "nothing to ask about it");
    assert_eq!(rows(&source).unwrap(), 2);
    let sent = api.sent("/q");
    assert_eq!(sent.len(), 1);
    assert_eq!(
        (sent[0].method.as_str(), sent[0].kind.as_str()),
        ("POST", "application/json")
    );
    assert_eq!(serde_json::from_str::<Value>(&sent[0].body).unwrap(), body);
}

#[test]
fn a_page_of_a_posted_query_is_asked_for_in_the_body() {
    let api = Api::start(|sent, _| {
        let body: Value = serde_json::from_str(&sent.body).unwrap();
        ok(match body["variables"]["after"].as_str() {
            None => json!({"rows": [{"id": 1}], "page": {"end": "c2"}}),
            Some("c2") => json!({"rows": [{"id": 2}], "page": {"end": null}}),
            other => panic!("{other:?}"),
        })
    });
    let follow = Follow::Cursor {
        field: "page.end".into(),
        param: "variables.after".into(),
    };
    let source = api
        .source("/graphql")
        .with_body(json!({"query": "{ orders }", "variables": {"first": 1}}))
        .with_pages(follow, 9)
        .unwrap();
    assert_eq!(rows(&source).unwrap(), 2);

    let api = Api::start(|sent, _| {
        let body: Value = serde_json::from_str(&sent.body).unwrap();
        ok(match body["from"].as_u64() {
            None => json!({"rows": [{"id": 1}, {"id": 2}]}),
            Some(2) => json!({"rows": [{"id": 3}]}),
            Some(3) => json!({"rows": []}),
            other => panic!("{other:?}"),
        })
    });
    let follow = Follow::Offset {
        param: "from".into(),
    };
    let source = api.source("/_search").with_body(json!({"size": 2}));
    assert_eq!(rows(&source.with_pages(follow, 9).unwrap()).unwrap(), 3);
}

#[test]
fn a_redirect_of_a_post_is_refused_and_not_followed_with_a_get() {
    let api = Api::start(|sent, _| match sent.path.as_str() {
        "/old" => (307, "location: /new?sig=hunter2\r\n".into(), String::new()),
        _ => ok(json!({"rows": [{"id": 1}]})),
    });
    let e = rows(&api.source("/old").with_body(json!({}))).unwrap_err();
    assert!(matches!(e, SourceError::Unreadable { .. }), "{e}");
    assert!(e.to_string().contains("redirects a `POST`"), "{e}");
    assert!(!e.to_string().contains("hunter2"), "{e}");
    assert!(api.sent("/new?sig=hunter2").is_empty());
}

/// Each test's own variable: they run side by side in one process.
fn secret(var: &str) {
    std::env::set_var(var, "s3cr=t &");
}

#[test]
fn one_token_serves_every_request_until_it_is_about_to_expire() {
    secret("DAGPANE_T_OAUTH_KEEP");
    let api = Api::start(|sent, before| match sent.path.as_str() {
        "/token" => ok(json!({
            "access_token": format!("t{before}"), "token_type": "bearer", "expires_in": 3600
        })),
        _ => ok(json!({"rows": [{"id": 1}]})),
    });
    let client = api.client("DAGPANE_T_OAUTH_KEEP", SignIn::Basic);
    let source = api.source("/r").with_oauth(client).unwrap();
    for _ in 0..3 {
        rows(&source).unwrap();
        rows(&source.clone()).unwrap();
        source.version().unwrap();
    }
    let tokens = api.sent("/token");
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0].method, "POST");
    // `dash:board` and `s3cr=t &`, each as a form writes it, with a colon between.
    assert_eq!(
        tokens[0].authorization,
        "Basic ZGFzaCUzQWJvYXJkOnMzY3IlM0R0KyUyNg=="
    );
    assert_eq!(tokens[0].kind, "application/x-www-form-urlencoded");
    let form = &tokens[0].body;
    assert!(form.contains("grant_type=client_credentials"), "{form}");
    assert!(
        form.contains("scope=reports.read+orders.read")
            || form.contains("scope=reports.read%20orders.read"),
        "{form}"
    );
    assert!(!form.contains("client_id"), "only in the header: {form}");
    assert!(api
        .sent("/r")
        .iter()
        .all(|s| s.authorization == "Bearer t0"));
    assert!(!format!("{source:?}").contains("t0"));
}

#[test]
fn a_token_that_ran_out_is_replaced_and_one_that_is_refused_once() {
    secret("DAGPANE_T_OAUTH_RENEW");
    let api = Api::start(|sent, before| match sent.path.as_str() {
        // As text, as some send it.
        "/token" => ok(json!({"access_token": format!("t{before}"), "expires_in": "1"})),
        _ => ok(json!({"rows": [{"id": 1}]})),
    });
    let client = api.client("DAGPANE_T_OAUTH_RENEW", SignIn::Body);
    let source = api.source("/r").with_oauth(client).unwrap();
    rows(&source).unwrap();
    std::thread::sleep(Duration::from_millis(600));
    rows(&source).unwrap();
    let tokens = api.sent("/token");
    assert_eq!(tokens.len(), 2, "half of the second it lasts is over");
    assert!(tokens[0].authorization.is_empty());
    let form = &tokens[0].body;
    assert!(form.contains("client_id=dash%3Aboard"), "{form}");
    assert!(form.contains("client_secret=s3cr%3Dt"), "{form}");

    // Revoked while it was held: replaced and asked again, but only the once.
    let api = Api::start(|sent, before| match sent.path.as_str() {
        "/token" => ok(json!({"access_token": format!("t{before}")})),
        "/never" => (401, String::new(), String::new()),
        _ if sent.authorization == "Bearer t0" && before > 0 => (401, String::new(), String::new()),
        _ => ok(json!({"rows": [{"id": 1}]})),
    });
    let client = api.client("DAGPANE_T_OAUTH_RENEW", SignIn::Basic);
    let source = api.source("/r").with_oauth(client.clone()).unwrap();
    assert_eq!(rows(&source).unwrap(), 1);
    assert_eq!(rows(&source).unwrap(), 1);
    assert_eq!(api.sent("/token").len(), 2);
    let source = api.source("/never").with_oauth(client).unwrap();
    assert!(rows(&source).unwrap_err().to_string().contains("HTTP 401"));
    assert_eq!(api.sent("/never").len(), 1, "a new token was refused");
}

#[test]
fn what_is_wrong_with_getting_a_token_is_said_without_the_secret() {
    secret("DAGPANE_T_OAUTH_WRONG");
    let api = Api::start(|_, _| {
        (
            400,
            String::new(),
            json!({"error": "invalid_client", "error_description": "s3cr=t &"}).to_string(),
        )
    });
    let wrong = |client| rows(&api.source("/r").with_oauth(client).unwrap()).unwrap_err();
    let e = wrong(api.client("DAGPANE_T_OAUTH_WRONG", SignIn::Basic));
    assert!(matches!(e, SourceError::Misconfigured { .. }), "{e}");
    assert!(e.to_string().contains("HTTP 400: invalid_client"), "{e}");
    assert!(!e.to_string().contains("s3cr"), "{e}");
    let e = wrong(api.client("DAGPANE_T_OAUTH_UNSET", SignIn::Basic));
    assert!(e.to_string().contains("`DAGPANE_T_OAUTH_UNSET`"), "{e}");
    assert!(api.sent("/r").is_empty(), "never asked without one");

    // What a server says went wrong is repeated only when it is one of OAuth's own words.
    let api = Api::start(|_, _| (401, String::new(), json!({"error": "s3cr=t &"}).to_string()));
    let client = api.client("DAGPANE_T_OAUTH_WRONG", SignIn::Body);
    let e = rows(&api.source("/r").with_oauth(client).unwrap()).unwrap_err();
    assert!(e.to_string().contains("none of OAuth's"), "{e}");
    assert!(!e.to_string().contains("s3cr"), "{e}");

    for (status, body, later) in [
        (503, json!({}), true),
        (200, json!({"token": "s3cr"}), false),
        (200, json!({"access_token": "s3cr\nx"}), false),
        (
            200,
            json!({"access_token": "s3cr", "token_type": "mac"}),
            false,
        ),
        (302, json!({}), false),
    ] {
        let text = body.to_string();
        let api = Api::start(move |_, _| (status, "location: /else\r\n".into(), text.clone()));
        let client = api.client("DAGPANE_T_OAUTH_WRONG", SignIn::Body);
        let e = rows(&api.source("/r").with_oauth(client).unwrap()).unwrap_err();
        assert_eq!(matches!(e, SourceError::Unreachable { .. }), later, "{e}");
        assert!(!e.to_string().contains("s3cr"), "{e}");
        assert!(api.sent("/else").is_empty(), "the secret goes nowhere else");
    }
}

/// A line end is how a file or a mounted secret ends; a space may be part of the secret.
#[test]
fn a_secret_is_sent_whole() {
    std::env::set_var("DAGPANE_T_OAUTH_SPACED", " s3cret \r\n");
    let api = Api::start(|sent, _| match &*sent.path {
        "/token" => ok(json!({"access_token": "t", "expires_in": 3600})),
        _ => ok(json!({"rows": [{"id": 1}]})),
    });
    for (sign_in, says) in [
        (SignIn::Body, "client_secret=+s3cret+"),
        // `dash%3Aboard:+s3cret+`
        (SignIn::Basic, "Basic ZGFzaCUzQWJvYXJkOitzM2NyZXQr"),
    ] {
        let client = api.client("DAGPANE_T_OAUTH_SPACED", sign_in);
        rows(&api.source("/r").with_oauth(client).unwrap()).unwrap();
        let asked = api.sent("/token").pop().unwrap();
        let sent = format!("{} {}", asked.authorization, asked.body).replace("%20", "+");
        assert!(sent.contains(says), "{sent}");
    }
}

#[derive(Debug)]
struct Fixed;

impl dagpane_connect::network::Credential for Fixed {
    fn value(&self) -> Result<String, String> {
        Ok("t".into())
    }
}

#[test]
fn a_secret_is_only_ever_sent_where_nobody_can_read_it() {
    let client = |token_url: &str| ClientCredentials {
        token_url: token_url.into(),
        client_id: "a".into(),
        client_secret_env: "S".into(),
        scope: None,
        audience: None,
        sign_in: SignIn::Basic,
    };
    let source = |url: &str| HttpSource::new(url).unwrap();
    let good = "https://login.example.com/token";
    source("https://api.example.com/x")
        .with_oauth(client(good))
        .unwrap();
    for (url, token_url) in [
        (
            "https://api.example.com/x",
            "http://login.example.com/token",
        ),
        ("https://api.example.com/x", "login.example.com/token"),
        ("http://api.example.com/x", good),
    ] {
        let e = source(url).with_oauth(client(token_url)).unwrap_err();
        assert!(matches!(e, SourceError::Misconfigured { .. }), "{e}");
    }
    let both = source("https://api.example.com/x")
        .with_bearer_env("T")
        .unwrap()
        .with_oauth(client(good));
    assert!(both.unwrap_err().to_string().contains("leave one"));
    let with = || {
        source("https://api.example.com/x")
            .with_oauth(client(good))
            .unwrap()
    };
    let both = with().with_bearer_env("T");
    assert!(both.unwrap_err().to_string().contains("leave one"));
    let both = with().with_bearer(Arc::new(Fixed));
    assert!(both.unwrap_err().to_string().contains("leave one"));
    let both = with().with_header_env("Authorization", "T");
    assert!(both
        .unwrap_err()
        .to_string()
        .contains("name one of the two"));
}
