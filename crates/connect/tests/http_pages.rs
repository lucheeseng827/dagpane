//! A JSON API that answers a page at a time, against a server that keeps what it was asked.

#![cfg(feature = "http")]

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};

use dagpane_connect::file::FileFormat;
use dagpane_connect::http::pages::Follow;
use dagpane_connect::{HttpSource, Source, SourceError};
use dagpane_core::frame::{FrameBuilder, TableBuilder};
use dagpane_core::ColumnType;

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

/// What a request for one path and query is answered with: a status, a `Link` header, with any
/// other on the lines after it, and a body.
type Answers = fn(&str, SocketAddr) -> (u16, String, String);

struct Api {
    at: SocketAddr,
    /// Each request's path and query, and its `Authorization`.
    asked: Arc<Mutex<Vec<(String, String)>>>,
}

impl Api {
    fn start(answers: Answers) -> Api {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let kept = asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let Some(Ok(first)) = lines.next() else {
                    continue;
                };
                let target = first.split(' ').nth(1).unwrap().to_string();
                let auth = lines
                    .map_while(Result::ok)
                    .take_while(|line| !line.is_empty())
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("authorization")
                            .then(|| value.trim().to_string())
                    });
                kept.lock()
                    .unwrap()
                    .push((target.clone(), auth.unwrap_or_default()));
                let (status, link, body) = answers(&target, at);
                let link = match link.is_empty() {
                    true => String::new(),
                    false => format!("link: {link}\r\n"),
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\n{link}content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Api { at, asked }
    }

    fn source(&self, target: &str, follow: Follow, max: u32) -> HttpSource {
        HttpSource::new(format!("http://{}{target}", self.at))
            .unwrap()
            .with_format(FileFormat::Json)
            .unwrap()
            .with_records("rows")
            .unwrap()
            .with_pages(follow, max)
            .unwrap()
    }

    /// The paths and queries asked for since the last time.
    fn asked(&self) -> Vec<String> {
        let asked = std::mem::take(&mut *self.asked.lock().unwrap());
        asked.into_iter().map(|(target, _)| target).collect()
    }
}

fn numbers(source: &HttpSource) -> Vec<i64> {
    let frame = source.load(builder()).unwrap();
    (0..frame.rows())
        .map(|row| frame.value_at(row, 0).as_int().unwrap())
        .collect()
}

/// Rows numbered from 1, five in all, two a page, from the parameter `name` in a query.
fn asked_for(target: &str, name: &str) -> Option<u64> {
    let (_, query) = target.split_once('?')?;
    query
        .split('&')
        .find_map(|part| part.strip_prefix(name)?.strip_prefix('='))
        .and_then(|value| value.parse().ok())
}

fn rows(skip: u64) -> String {
    let rows: Vec<String> = (skip + 1..=5)
        .take(2)
        .map(|n| format!("{{\"n\":{n}}}"))
        .collect();
    format!("[{}]", rows.join(","))
}

fn page(skip: u64, more: &str) -> (u16, String, String) {
    (
        200,
        String::new(),
        format!("{{\"rows\":{}{more}}}", rows(skip)),
    )
}

#[test]
fn a_link_header_is_followed_to_its_end() {
    let api = Api::start(|target, at| {
        let n = asked_for(target, "page").unwrap_or(1);
        // As an API that thinks it is somewhere else gives it.
        let link = match n < 3 {
            true => format!(
                "<http://{at}/x?per=2&page=1>; rel=\"first\", <https://api.internal/x?per=2&page={}>; rel=\"next\"",
                n + 1
            ),
            false => format!("<http://{at}/x?per=2&page=1>; rel=\"first\""),
        };
        let (status, _, body) = page((n - 1) * 2, "");
        (status, link, body)
    });
    let source = api.source("/x?per=2", Follow::Link, 100);
    assert_eq!(numbers(&source), [1, 2, 3, 4, 5]);
    assert_eq!(
        api.asked(),
        ["/x?per=2", "/x?per=2&page=2", "/x?per=2&page=3"]
    );
}

#[test]
fn an_address_in_the_body_is_followed_and_every_way_of_saying_no_more_ends_it() {
    let api = Api::start(|target, _| {
        let skip = asked_for(target, "skip").unwrap_or(0);
        let last = match target.split('?').next().unwrap() {
            "/null" => ",\"page\":{\"next\":null}",
            "/empty" => ",\"page\":{\"next\":\"\"}",
            "/false" => ",\"page\":{\"next\":false}",
            "/gone" => ",\"page\":null",
            _ => "",
        };
        match skip < 4 {
            true => page(
                skip,
                &format!(",\"page\":{{\"next\":\"?skip={}\"}}", skip + 2),
            ),
            false => page(skip, last),
        }
    });
    for target in ["/null", "/empty", "/false", "/gone", "/missing"] {
        let source = api.source(target, Follow::Next("page.next".into()), 100);
        assert_eq!(numbers(&source), [1, 2, 3, 4, 5], "{target}");
    }
}

#[test]
fn a_token_is_sent_back_escaped_in_its_parameter() {
    let api = Api::start(|target, _| match target {
        "/x?per=2" => page(0, ",\"next_cursor\":\"a+b/=&c\""),
        "/x?per=2&after=a%2Bb%2F%3D%26c" => page(2, ",\"next_cursor\":42"),
        "/x?per=2&after=42" => page(4, ""),
        _ => (404, String::new(), String::new()),
    });
    let follow = Follow::Cursor {
        field: "next_cursor".into(),
        param: "after".into(),
    };
    assert_eq!(numbers(&api.source("/x?per=2", follow, 3)), [1, 2, 3, 4, 5]);
}

#[test]
fn numbered_pages_and_offsets_end_at_an_empty_one() {
    let api = Api::start(|target, _| match asked_for(target, "page") {
        Some(n) => page(n * 2, ""),
        None => page(asked_for(target, "offset").unwrap_or(0), ""),
    });
    let number = Follow::Number {
        param: "page".into(),
        from: 0,
    };
    let source = api.source("/x?per=2", number, 100);
    assert_eq!(numbers(&source), [1, 2, 3, 4, 5]);
    assert_eq!(api.asked().len(), 4, "three pages and the empty one");

    let offset = Follow::Offset {
        param: "offset".into(),
    };
    let source = api.source("/x?per=2", offset, 100);
    assert_eq!(numbers(&source), [1, 2, 3, 4, 5]);
    // The rows there were, and not a page's length nobody said.
    assert_eq!(
        api.asked(),
        [
            "/x?per=2",
            "/x?per=2&offset=2",
            "/x?per=2&offset=4",
            "/x?per=2&offset=5"
        ]
    );
}

#[test]
fn an_offset_in_the_url_is_where_the_rows_start() {
    let api = Api::start(|target, _| page(asked_for(target, "offset").unwrap_or(0), ""));
    let offset = || Follow::Offset {
        param: "offset".into(),
    };
    for (target, rows) in [("/x?offset=4", vec![5]), ("/x?offset=1", vec![2, 3, 4, 5])] {
        assert_eq!(numbers(&api.source(target, offset(), 100)), rows);
    }
    let refused = api.source("/x?offset=", offset(), 100).load(builder());
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("not a number of rows"), "{refused}");
}

/// The first page is somewhere else, and its next page is beside it there.
#[test]
fn a_relative_address_is_beside_the_page_it_is_in() {
    let api = Api::start(|target, _| match target {
        "/start" => (302, "\r\nlocation: /v2/items".into(), String::new()),
        "/v2/items" => {
            let (status, _, body) = page(0, "");
            (status, "<more?page=2>; rel=\"next\"".into(), body)
        }
        "/v2/more?page=2" => page(2, ""),
        _ => (404, String::new(), String::new()),
    });
    std::env::set_var("DAGPANE_TEST_PAGES_KEY", "a-key");
    let source = api.source("/start", Follow::Link, 9);
    assert_eq!(numbers(&source), [1, 2, 3, 4]);
    // With a key in a header of its own, whose redirects are followed another way.
    let source = source
        .with_header_env("x-api-key", "DAGPANE_TEST_PAGES_KEY")
        .unwrap();
    assert_eq!(numbers(&source), [1, 2, 3, 4]);
}

#[test]
fn a_link_header_that_cannot_be_read_is_no_last_page() {
    let api = Api::start(|target, _| {
        let (status, _, body) = page(0, "");
        let link = match target {
            "/cut" => "</x?page=2; rel=\"next\"",
            _ => "</more>; title=\"caf\u{e9} < 10; all\"; rel=\"next\"",
        };
        match target {
            "/more" => page(2, ""),
            _ => (status, link.to_string(), body),
        }
    });
    let refused = api.source("/cut", Follow::Link, 9).load(builder());
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("`Link` header"), "{refused}");
    let source = api.source("/quoted", Follow::Link, 9);
    assert_eq!(numbers(&source), [1, 2, 3, 4]);
}

#[test]
fn pages_of_two_versions_have_the_label_of_neither() {
    let api = Api::start(|target, _| {
        let second = target.contains("p=2");
        let version = if second && target.starts_with("/moved") {
            "v2"
        } else {
            "v1"
        };
        let link = match second {
            true => String::from("</first>; rel=\"first\""),
            false => format!("<{target}?p=2>; rel=\"next\""),
        };
        let (status, _, body) = page(if second { 2 } else { 0 }, "");
        let label = format!("lakeleto-mart: version=\"{version}\", state=\"promoted\"");
        (status, format!("{link}\r\n{label}"), body)
    });
    let label = |target: &str| {
        let loaded = api.source(target, Follow::Link, 9).load_labelled(builder());
        let loaded = loaded.unwrap();
        assert_eq!(loaded.frame.rows(), 4);
        loaded.label.and_then(|label| label.version)
    };
    assert_eq!(label("/same").as_deref(), Some("v1"));
    assert_eq!(label("/moved"), None);
}

#[test]
fn a_type_is_decided_over_every_page() {
    let api = Api::start(|target, _| {
        let body = match target {
            "/x" => r#"{"rows":[{"n":1}],"next":"/x?p=2"}"#,
            _ => r#"{"rows":[{"n":1.5}]}"#,
        };
        (200, String::new(), body.to_string())
    });
    let source = api.source("/x", Follow::Next("next".into()), 100);
    assert_eq!(
        source.schema().unwrap(),
        [("n".to_string(), ColumnType::Float)]
    );
    assert_eq!(source.load(builder()).unwrap().rows(), 2);
    // And nothing says cheaply that none of them changed.
    assert_ne!(source.version().unwrap(), source.version().unwrap());
}

/// Whatever goes wrong half-way, there are no rows: some of them would look like all of them.
#[test]
fn a_read_that_does_not_reach_the_last_page_is_refused_whole() {
    let api = Api::start(|target, _| match target {
        "/fails" => page(0, ",\"next\":\"/busy\""),
        "/busy" => (429, String::new(), String::new()),
        "/breaks" => page(0, ",\"next\":\"/html\""),
        "/html" => (200, String::new(), "<html>".to_string()),
        "/typo" => page(0, ",\"nextPage\":\"/x\""),
        "/object" => page(0, ",\"next\":{\"href\":\"/x\"}"),
        // Pays no attention to what page it is asked for.
        _ => page(0, ",\"next\":\"/again\""),
    });
    let next = || Follow::Next("next".into());
    let refused = |source: HttpSource| source.load(builder()).unwrap_err();

    let busy = refused(api.source("/fails", next(), 9));
    assert!(matches!(busy, SourceError::Unreachable { .. }), "{busy:?}");
    let html = refused(api.source("/breaks", next(), 9)).to_string();
    assert!(html.contains("page 2: it is not JSON"), "{html}");
    let object = refused(api.source("/object", next(), 9)).to_string();
    assert!(
        object.contains("`pages.next = \"next\"` leads to an object"),
        "{object}"
    );
    let typo = refused(api.source("/typo", Follow::Next("next_page".into()), 9)).to_string();
    assert!(typo.contains("`nextPage`"), "{typo}");

    let number = |param: &str| Follow::Number {
        param: param.into(),
        from: 1,
    };
    let same = refused(api.source("/same", number("p"), 9)).to_string();
    assert!(same.contains("`p` may not be"), "{same}");
    assert_eq!(api.asked().len(), 8, "two requests were enough to tell");

    let many = Api::start(|target, _| {
        let n = asked_for(target, "page").unwrap();
        (200, String::new(), format!("{{\"rows\":[{{\"n\":{n}}}]}}"))
    });
    let most = refused(many.source("/x", number("page"), 3)).to_string();
    assert!(most.contains("more than 3 pages"), "{most}");
    assert_eq!(many.asked().len(), 3);
    let rows = refused(many.source("/x", number("page"), 100).with_max_rows(5)).to_string();
    assert!(rows.contains("more than 5 rows"), "{rows}");
    assert_eq!(many.asked().len(), 6);
    let bytes = refused(many.source("/x", number("page"), 100).with_max_bytes(60)).to_string();
    assert!(bytes.contains("60 bytes"), "{bytes}");
}

/// The token goes to the host the manifest names, for every page, and to no other one whatever a
/// body says.
#[test]
fn a_page_elsewhere_is_never_asked_for() {
    let elsewhere = Api::start(|_, _| page(4, ""));
    static ELSEWHERE: Mutex<Option<SocketAddr>> = Mutex::new(None);
    *ELSEWHERE.lock().unwrap() = Some(elsewhere.at);
    let api = Api::start(|target, _| match target {
        "/x" => {
            let at = ELSEWHERE.lock().unwrap().unwrap();
            page(0, &format!(",\"next\":\"http://{at}/more\""))
        }
        _ => page(2, ""),
    });
    std::env::set_var("DAGPANE_TEST_PAGES_TOKEN", "a-token");
    let source = api
        .source("/x", Follow::Next("next".into()), 9)
        .with_bearer_env("DAGPANE_TEST_PAGES_TOKEN")
        .unwrap();
    assert_eq!(numbers(&source), [1, 2, 3, 4]);
    let bearer = "Bearer a-token".to_string();
    assert_eq!(
        *api.asked.lock().unwrap(),
        [
            ("/x".to_string(), bearer.clone()),
            ("/more".to_string(), bearer)
        ]
    );
    assert!(elsewhere.asked().is_empty());
}

#[test]
fn an_api_with_no_rows_is_refused_as_one_page_of_none_is() {
    let api = Api::start(|_, _| (200, String::new(), "{\"rows\":[]}".to_string()));
    let number = Follow::Number {
        param: "page".into(),
        from: 1,
    };
    let source = api.source("/x", number, 9);
    let refused = source.load(builder()).unwrap_err().to_string();
    assert!(refused.contains("holds no rows"), "{refused}");
    let source = source.with_declared_columns(vec![("n".to_string(), ColumnType::Int)]);
    assert_eq!(source.load(builder()).unwrap().rows(), 0);
}

#[test]
fn pages_are_of_a_json_api_and_named_by_something() {
    let csv = HttpSource::new("https://example.com/x").unwrap();
    let refused = csv.clone().with_pages(Follow::Link, 9).unwrap_err();
    assert!(refused.to_string().contains("format"), "{refused}");
    let json = csv.with_format(FileFormat::Json).unwrap();
    assert!(json.clone().with_pages(Follow::Link, 0).is_err());
    let paged = json.clone().with_pages(Follow::Link, 9).unwrap();
    assert!(paged.clone().with_format(FileFormat::Json).is_ok());
    let refused = paged.with_format(FileFormat::Csv).unwrap_err();
    assert!(refused.to_string().contains("JSON API"), "{refused}");
    for follow in [
        Follow::Next("a..b".into()),
        Follow::Offset { param: " ".into() },
    ] {
        assert!(json.clone().with_pages(follow, 9).is_err());
    }
}
