//! `HttpSource`, against a server this test starts.
//!
//! A hand-written responder rather than a mock library, and a real socket rather than a
//! stubbed client. The thing being tested is what happens to *bytes off a network* — a
//! header that is absent, a status that is not 200, a body larger than the cap — and a mock
//! of the client would be asserting about this author's model of the client.

#![cfg(feature = "http")]

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dagpane_connect::file::FileFormat;
use dagpane_connect::{HttpSource, Source, SourceError};
use dagpane_core::frame::{FrameBuilder, TableBuilder};
use dagpane_core::ColumnType;

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

const SALES: &str = "region,amount\nnorth,10\nsouth,20\n";

/// What one request should be answered with.
#[derive(Clone)]
struct Reply {
    status: &'static str,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn ok(body: impl AsRef<[u8]>) -> Reply {
        Reply {
            status: "200 OK",
            headers: Vec::new(),
            body: body.as_ref().to_vec(),
        }
    }

    fn with(mut self, name: &'static str, value: &str) -> Reply {
        self.headers.push((name, value.to_string()));
        self
    }
}

/// A server that answers every request the same way, counts them, and keeps the
/// `Authorization` header each one carried.
struct Server {
    addr: SocketAddr,
    requests: Arc<AtomicUsize>,
    authorization: Arc<Mutex<Vec<Option<String>>>>,
}

impl Server {
    fn start(reply: Reply) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        let authorization = Arc::new(Mutex::new(Vec::new()));
        let seen = authorization.clone();

        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                counter.fetch_add(1, Ordering::Relaxed);

                // Read the request line and the headers, so the client's write completes
                // before this end starts writing — a server that replies without draining
                // can give the client a broken pipe on a large request.
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).is_err() {
                    continue;
                }
                let mut auth = None;
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(0) => break,
                        Ok(_) if line == "\r\n" || line == "\n" => break,
                        Ok(_) => {
                            if let Some((name, value)) = line.split_once(':') {
                                if name.eq_ignore_ascii_case("authorization") {
                                    auth = Some(value.trim().to_string());
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                seen.lock().unwrap().push(auth);

                // A HEAD gets the headers and no body, which is the whole point of asking.
                let head = request_line.starts_with("HEAD");
                let mut out = format!("HTTP/1.1 {}\r\n", reply.status);
                out.push_str(&format!("content-length: {}\r\n", reply.body.len()));
                out.push_str("content-type: text/csv\r\n");
                for (name, value) in &reply.headers {
                    out.push_str(&format!("{name}: {value}\r\n"));
                }
                out.push_str("connection: close\r\n\r\n");
                let _ = stream.write_all(out.as_bytes());
                if !head {
                    let _ = stream.write_all(&reply.body);
                }
                let _ = stream.flush();
            }
        });

        Server {
            addr,
            requests,
            authorization,
        }
    }

    fn authorization(&self) -> Vec<Option<String>> {
        self.authorization.lock().unwrap().clone()
    }

    fn url(&self) -> String {
        format!("http://{}/data.csv", self.addr)
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::Relaxed)
    }
}

#[test]
fn without_bearer_env_no_authorization_is_sent() {
    let server = Server::start(Reply::ok(SALES));
    HttpSource::new(server.url())
        .unwrap()
        .load(builder())
        .unwrap();
    assert_eq!(server.authorization(), vec![None]);
}

/// Its first line is a header like any other to a CSV reader, so an API's answer would be a table
/// of no rows, which `check` calls ok.
#[test]
fn json_is_not_read_as_csv_because_nobody_said_what_it_is() {
    for body in [
        r#"[{"id": 1, "total": 2.5}, {"id": 2, "total": 4}]"#,
        "{\"id\": 1}\n{\"id\": 2}\n",
        "\u{feff}{\n  \"rows\": [\n    {\"id\": 1}\n  ]\n}\n",
        // One after another with nothing between, as Firehose writes them, or each laid out.
        r#"{"id": 1, "total": 2.5}{"id": 2, "total": 4}"#,
        "[{\"id\": 1}] [{\"id\": 2}]\n",
        "{\n  \"id\": 1\n}\n{\n  \"id\": 2\n}\n",
    ] {
        let source = HttpSource::new(Server::start(Reply::ok(body)).url()).unwrap();
        for refused in [
            source.schema().unwrap_err(),
            source.load(builder()).unwrap_err(),
        ] {
            let said = refused.to_string();
            assert!(said.contains("add `format = \"json\"`"), "{said}");
        }
    }

    // Any other JSON value is a CSV too, of one column and no rows, and a CSV is what it is read as.
    for (body, column) in [("42", "42"), ("\"text\"\n", "text"), ("null", "null")] {
        let source = HttpSource::new(Server::start(Reply::ok(body)).url()).unwrap();
        let frame = source.load(builder()).unwrap();
        assert_eq!(frame.schema(), [(column.to_string(), ColumnType::Text)]);
        assert_eq!(frame.rows(), 0);
    }

    // A header may begin with the same characters, and whoever writes `csv` is taken at their word.
    for body in ["[id],{total}\n1,2\n", "[1],[2]\n1,2\n", "[1] 2\n1\n"] {
        let source = HttpSource::new(Server::start(Reply::ok(body)).url()).unwrap();
        assert_eq!(source.load(builder()).unwrap().rows(), 1, "{body}");
    }
    let server = Server::start(Reply::ok("[1]\n2\n"));
    let named = HttpSource::new(server.url())
        .unwrap()
        .with_format(dagpane_connect::file::FileFormat::Csv)
        .unwrap();
    assert_eq!(named.load(builder()).unwrap().rows(), 1);
}

#[test]
fn a_url_returning_csv_loads_like_a_file_does() {
    let server = Server::start(Reply::ok(SALES).with("etag", "\"v1\""));
    let source = HttpSource::new(server.url()).unwrap();

    assert_eq!(
        source.schema().unwrap(),
        vec![
            ("region".to_string(), ColumnType::Text),
            ("amount".to_string(), ColumnType::Int),
        ]
    );

    let frame = source.load(builder()).unwrap();
    assert_eq!(frame.rows(), 2);
    assert_eq!(frame.value_at(0, 0).as_text(), Some("north"));
    assert_eq!(frame.value_at(1, 1).as_int(), Some(20));
}

#[test]
fn an_etag_is_the_version_and_an_unchanged_one_costs_a_head_and_no_body() {
    let server = Server::start(Reply::ok(SALES).with("etag", "\"v1\""));
    let source = HttpSource::new(server.url()).unwrap();

    let first = source.version().unwrap();
    assert_eq!(
        first,
        source.version().unwrap(),
        "the same ETag moved the version"
    );
    assert_eq!(
        server.requests(),
        2,
        "two versions should be two HEADs and nothing else"
    );

    // A different ETag on an identical body still moves the version — the cheap check is
    // allowed to over-report, and the engine's digest is what stops a repaint.
    let other = Server::start(Reply::ok(SALES).with("etag", "\"v2\""));
    let moved = HttpSource::new(other.url()).unwrap().version().unwrap();
    assert_ne!(first, moved);
}

#[test]
fn a_last_modified_alone_is_enough_to_version_by() {
    let server =
        Server::start(Reply::ok(SALES).with("last-modified", "Wed, 17 Sep 2026 00:00:00 GMT"));
    let source = HttpSource::new(server.url()).unwrap();
    assert_eq!(source.version().unwrap(), source.version().unwrap());
}

#[test]
fn a_server_with_no_validator_is_reloaded_every_time_rather_than_assumed_unchanged() {
    // The dangerous case. Two identical responses with no `ETag` and no `Last-Modified` tell
    // us nothing, and reporting "unchanged" because the lengths matched is how a dashboard
    // shows yesterday's number with today's timestamp on it.
    let server = Server::start(Reply::ok(SALES));
    let source = HttpSource::new(server.url()).unwrap();
    assert_ne!(
        source.version().unwrap(),
        source.version().unwrap(),
        "a source with no validator claimed it was unchanged"
    );
}

#[test]
fn a_status_is_never_rows_and_is_split_by_whether_waiting_could_help() {
    // The split a refresh schedule backs off on. A 503 is "not now"; a 404 is the
    // configuration being wrong, and retrying it every minute until somebody notices is how
    // a source deleted last quarter is still generating traffic today.
    let cases = [
        ("404 Not Found", false),
        ("401 Unauthorized", false),
        ("403 Forbidden", false),
        ("429 Too Many Requests", true),
        ("500 Internal Server Error", true),
        ("503 Service Unavailable", true),
    ];

    for (status, retryable) in cases {
        let server = Server::start(Reply {
            status,
            headers: Vec::new(),
            body: b"<html>nope</html>".to_vec(),
        });
        let source = HttpSource::new(server.url()).unwrap();
        let err = source.load(builder()).unwrap_err();

        assert_eq!(
            err.is_retryable(),
            retryable,
            "{status} classified wrong: {err:?}"
        );
        assert!(
            err.to_string().contains(status.split(' ').next().unwrap()),
            "the error should name the status: {err}"
        );
        assert!(
            !err.to_string().contains("<html>"),
            "an error body is not rows and must not be quoted at a viewer: {err}"
        );
    }
}

#[test]
fn a_server_that_refuses_head_is_reloaded_rather_than_failed() {
    // Some servers answer 405 or 501 to a HEAD. That tells us nothing about staleness, and
    // failing the refresh over it would strand the source entirely.
    for status in ["405 Method Not Allowed", "501 Not Implemented"] {
        let server = Server::start(Reply {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        });
        let source = HttpSource::new(server.url()).unwrap();
        let first = source.version().expect(status);
        assert_ne!(first, source.version().unwrap(), "{status}");
    }
}

#[test]
fn a_body_past_the_cap_is_refused_rather_than_read_into_memory() {
    let big = format!("region,amount\n{}", "north,1\n".repeat(20_000));
    let server = Server::start(Reply::ok(&big));
    let source = HttpSource::new(server.url()).unwrap().with_max_bytes(1024);

    let err = source.load(builder()).unwrap_err();
    assert!(matches!(err, SourceError::Unreadable { .. }), "{err:?}");
    assert!(err.to_string().contains("1024"), "{err}");
}

#[test]
fn a_body_of_exactly_the_cap_is_read() {
    let server = Server::start(Reply::ok(SALES));
    let capped = |max| {
        HttpSource::new(server.url())
            .unwrap()
            .with_max_bytes(max)
            .load(builder())
    };
    assert_eq!(capped(SALES.len() as u64).unwrap().rows(), 2);
    let one_past = capped(SALES.len() as u64 - 1).unwrap_err();
    assert!(!one_past.is_retryable(), "{one_past:?}");
}

/// Never the rows that did arrive, and an outage rather than a file nobody can read: what a
/// scheduler does next goes by which of the two it is.
#[test]
fn a_body_cut_off_before_its_end_is_an_error_worth_retrying() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut line = String::new();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            while reader.read_line(&mut line).unwrap() > 2 {
                line.clear();
            }
            let declared = SALES.len() + 9;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {declared}\r\n\r\n{SALES}"
            )
            .unwrap();
        }
    });
    let err = HttpSource::new(format!("http://{addr}/x.csv"))
        .unwrap()
        .load(builder())
        .unwrap_err();
    assert!(err.is_retryable(), "{err:?}");
    assert!(err.to_string().contains("before its end"), "{err}");
}

#[test]
fn nothing_listening_is_unreachable_and_retryable() {
    // Bind and drop, so the port is almost certainly free and nothing is behind it.
    let addr = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let source = HttpSource::new(format!("http://{addr}/x.csv")).unwrap();
    let err = source.load(builder()).unwrap_err();
    assert!(matches!(err, SourceError::Unreachable { .. }), "{err:?}");
    assert!(err.is_retryable());
}

#[test]
fn an_error_never_carries_the_query_string() {
    let addr = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let source = HttpSource::new(format!("http://{addr}/x.csv?token=hunter2")).unwrap();
    let err = source.load(builder()).unwrap_err();
    assert!(!err.to_string().contains("hunter2"), "{err}");
    assert!(err.to_string().contains("?***"), "{err}");
}

/// ureq quotes a `Location` it cannot parse, and a redirect is how a signed URL is handed out.
#[test]
fn an_error_never_carries_the_query_string_of_where_a_server_redirects_to() {
    for location in [
        "/signed file.csv?sig=hunter2",
        "ht tp://files.example/x.csv?sig=hunter2",
    ] {
        let mut reply = Reply::ok("").with("Location", location);
        reply.status = "302 Found";
        let server = Server::start(reply);
        let source = HttpSource::new(server.url()).unwrap();
        for err in [
            source.load(builder()).unwrap_err(),
            source.version().unwrap_err(),
        ] {
            assert!(!err.to_string().contains("hunter2"), "{location}: {err}");
            assert!(!format!("{err:?}").contains("hunter2"), "{err:?}");
            assert!(!err.is_retryable(), "{location}: {err}");
        }
    }
}

/// A Lakeleto export says which table and version its rows are in two headers, and the load
/// that read the rows reads them: the label is the label of the rows it came with.
#[test]
fn a_lakeleto_export_labels_the_rows_it_sent() {
    let server = Server::start(
        Reply::ok(SALES)
            .with(
                "lakeleto-provenance",
                r#"name="marts/revenue/v20261130T040000Z", created_at_ms=1795996800000, rows=2"#,
            )
            .with(
                "lakeleto-mart",
                r#"version="v20261130T040000Z", state="promoted""#,
            ),
    );
    let source = HttpSource::new(server.url()).unwrap();
    let loaded = source.load_labelled(builder()).unwrap();
    assert_eq!(loaded.frame.rows(), 2);
    assert_eq!(
        loaded.label,
        Some(dagpane_connect::Label {
            table: Some("marts/revenue".into()),
            version: Some("v20261130T040000Z".into()),
            withdrawn: false,
            made_unix_ms: Some(1_795_996_800_000),
        })
    );
    assert_eq!(
        server.requests(),
        1,
        "one request for the rows and their label"
    );

    // A server that says nothing of itself: rows, and no label.
    let plain = Server::start(Reply::ok(SALES));
    let loaded = HttpSource::new(plain.url())
        .unwrap()
        .load_labelled(builder())
        .unwrap();
    assert_eq!(loaded.frame.rows(), 2);
    assert_eq!(loaded.label, None);

    // A header that will not parse is no label, and never a failed load.
    let garbled = Server::start(Reply::ok(SALES).with("lakeleto-mart", r#"version="unterminated"#));
    let loaded = HttpSource::new(garbled.url())
        .unwrap()
        .load_labelled(builder())
        .unwrap();
    assert_eq!(loaded.frame.rows(), 2);
    assert_eq!(loaded.label, None);
}

/// An API's answer: JSON because the source says so, its rows where `records` says they are.
#[test]
fn a_url_returning_json_reads_the_rows_it_is_told_of() {
    let page = r#"{"page":1,"data":{"items":[
        {"region":"north","user":{"id":12345678901234567890}},
        {"region":"south","user":null}
    ]}}"#;
    let server = Server::start(Reply::ok(page).with("content-type", "application/json"));
    let source = HttpSource::new(server.url())
        .unwrap()
        .with_format(FileFormat::Json)
        .unwrap();
    // Read as it is, one object holding rows, it is refused with what to say.
    let err = source.load(builder()).unwrap_err();
    assert!(matches!(err, SourceError::Unreadable { .. }), "{err:?}");
    assert!(
        err.to_string().contains("`records = \"data.items\"`"),
        "{err}"
    );
    let source = source.with_records("data.items").unwrap();
    let frame = source.load(builder()).unwrap();
    assert_eq!(source.schema().unwrap(), frame.schema());
    assert_eq!(
        frame.schema(),
        vec![
            ("region".to_string(), ColumnType::Text),
            ("user.id".to_string(), ColumnType::Text),
        ]
    );
    assert_eq!(frame.value_at(0, 1).as_text(), Some("12345678901234567890"));
    assert!(frame.is_null(1, 1));

    // The format is never guessed, from the body or from its content type: this is a CSV source.
    let guess = HttpSource::new(server.url()).unwrap();
    assert_eq!(guess.format(), FileFormat::Csv);
    assert!(guess.load(builder()).is_err());
    // A path into a CSV would be ignored, so it is refused.
    let err = guess.with_records("data.items").unwrap_err();
    assert!(matches!(err, SourceError::Misconfigured { .. }), "{err:?}");
}

#[test]
fn a_json_body_is_held_to_the_limits() {
    let rows = "{\"n\":1}\n".repeat(100);
    let server = Server::start(Reply::ok(&rows));
    let source = HttpSource::new(server.url())
        .unwrap()
        .with_format(FileFormat::Json)
        .unwrap();
    assert_eq!(source.load(builder()).unwrap().rows(), 100);
    let err = source.clone().with_max_rows(99).load(builder());
    let why = err.map(drop).unwrap_err().to_string();
    assert!(why.contains("more than 99 rows"), "{why}");
    let err = source.with_max_bytes(500).load(builder());
    let why = err.map(drop).unwrap_err().to_string();
    assert!(why.contains("500 bytes"), "{why}");
}

#[cfg(feature = "compressed")]
fn gzip(text: &str) -> Vec<u8> {
    let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    out.write_all(text.as_bytes()).unwrap();
    out.finish().unwrap()
}

/// What the body is once decompressed is what a CSV reader would misread, and that is no further
/// than the source's limit.
#[cfg(feature = "compressed")]
#[test]
fn compressed_json_is_not_read_as_csv_because_nobody_said_what_it_is() {
    let one_line = r#"[{"id": 1, "total": 2.5}, {"id": 2, "total": 4}]"#;
    let laid_out = "{\n  \"rows\": [\n    {\"id\": 1}\n  ]\n}\n";
    for body in [
        gzip(one_line),
        gzip(laid_out),
        zstd::encode_all(one_line.as_bytes(), 3).unwrap(),
        zstd::encode_all(laid_out.as_bytes(), 3).unwrap(),
    ] {
        let source = HttpSource::new(Server::start(Reply::ok(body)).url()).unwrap();
        for refused in [
            source.schema().unwrap_err(),
            source.load(builder()).unwrap_err(),
        ] {
            assert!(
                matches!(refused, SourceError::Misconfigured { .. }),
                "{refused:?}"
            );
            let said = refused.to_string();
            assert!(said.contains("add `format = \"json\"`"), "{said}");
        }
    }

    // More than the source may hold is refused for that, unread.
    let long = format!("[{}{{\"id\": 1}}]", "{\"id\": 1},".repeat(5_000));
    let source = HttpSource::new(Server::start(Reply::ok(gzip(&long))).url()).unwrap();
    let source = source.with_max_bytes(10_000);
    let why = source.load(builder()).unwrap_err().to_string();
    assert!(why.contains("decompresses to more than"), "{why}");

    // And whoever writes `csv` is taken at their word.
    let named = HttpSource::new(Server::start(Reply::ok(gzip("[1]\n2\n"))).url())
        .unwrap()
        .with_format(FileFormat::Csv)
        .unwrap();
    assert_eq!(named.load(builder()).unwrap().rows(), 1);
}

/// A `.csv.gz` on a static host is served as the bytes it is, and an encoding a server applied
/// without being asked is undone the same way: the bytes say.
#[cfg(feature = "compressed")]
#[test]
fn a_compressed_body_is_read_and_bounded_by_what_it_becomes() {
    for reply in [
        Reply::ok(gzip(SALES)),
        Reply::ok(gzip(SALES)).with("content-encoding", "gzip"),
    ] {
        let server = Server::start(reply);
        let frame = HttpSource::new(server.url()).unwrap().load(builder());
        assert_eq!(frame.unwrap().value_at(1, 1).as_int(), Some(20));
    }
    let server = Server::start(Reply::ok(gzip(&format!("n\n{}", "1\n".repeat(50_000)))));
    let source = HttpSource::new(server.url()).unwrap();
    assert_eq!(source.load(builder()).unwrap().rows(), 50_000);
    let why = source
        .with_max_bytes(10_000)
        .load(builder())
        .map(drop)
        .unwrap_err()
        .to_string();
    assert!(
        why.contains("decompresses to more than this source's limit of 10000 bytes"),
        "{why}"
    );
}
