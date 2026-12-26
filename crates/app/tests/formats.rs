//! The formats a manifest's sources read besides CSV and Parquet: JSON, and text that arrives
//! compressed. An app over JSON is the app over the CSV of the same rows, pane for pane; and each
//! key that says how to read a source is read, kept or refused.

use std::path::Path;
use std::sync::Arc;

use dagpane_app::manifest::{self, text_source};
use dagpane_app::{App, AppSession, Source};
use dagpane_core::frame::TableBuilder;

const CSV: &str = "id,region,user.plan,amount,ok\n\
                   1,north,pro,10.5,true\n2,south,,-2.25,false\n3,north,free,,\n4,,pro,7,true\n";

const NDJSON: &str = r#"{"id":1,"region":"north","user":{"plan":"pro"},"amount":10.5,"ok":true}
{"id":2,"region":"south","user":null,"amount":-2.25,"ok":false}
{"id":3,"region":"north","user":{"plan":"free"}}
{"id":4,"user":{"plan":"pro"},"amount":7,"ok":true}
"#;

fn manifest(source: &str) -> String {
    format!(
        r#"
[app]
title = "Formats"

[[source]]
name = "sales"
{source}

[[cell]]
name = "by_plan"
from = "sales"
[[cell.step]]
group_by = {{ by = ["user.plan"], agg = [
  {{ agg = "count", as = "orders" }},
  {{ column = "amount", agg = "sum", as = "revenue" }},
] }}

[[pane]]
cell = "by_plan"
bar = {{ label_column = "user.plan", value_column = "revenue" }}

[[pane]]
cell = "sales"
table = {{ max_rows = 50 }}
"#
    )
}

fn load(dir: &Path, source: &str) -> Result<App, String> {
    let path = dir.join("app.toml");
    std::fs::write(&path, manifest(source)).unwrap();
    dagpane_app::load(&path).map_err(|e| e.to_string())
}

fn refused(dir: &Path, source: &str) -> String {
    let why = load(dir, source).map(drop).unwrap_err();
    assert!(why.contains("sales"), "an error names its source: {why}");
    why
}

/// Every pane, as the bytes a browser would be sent.
fn rendered(app: App) -> serde_json::Value {
    let (mut session, _) = AppSession::open(Arc::new(app));
    serde_json::to_value(session.full_views()).unwrap()
}

#[test]
fn an_app_over_json_is_the_app_over_a_csv_of_the_same_rows() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    write("s.csv", CSV);
    write("s.ndjson", NDJSON);
    let rows: Vec<&str> = NDJSON.lines().collect();
    write("s.json", &format!("[{}]", rows.join(",\n")));
    write(
        "page.json",
        &format!(
            "{{\"data\":{{\"items\":[{}]}},\"next\":null}}",
            rows.join(",")
        ),
    );
    write("delivery", &rows.concat());

    let expected = rendered(load(dir.path(), "csv = \"s.csv\"").unwrap());
    for source in [
        r#"file = { path = "s.csv" }"#,
        r#"file = { path = "s.csv", max_rows = 4, max_bytes = 1000 }"#,
        r#"file = { path = "s.ndjson" }"#,
        r#"file = { path = "s.ndjson", format = "json" }"#,
        r#"file = { path = "s.json", format = "jsonl" }"#,
        r#"file = { path = "s.json", max_rows = 4 }"#,
        r#"file = { path = "page.json", records = "data.items" }"#,
        r#"file = { path = "delivery", format = "ndjson" }"#,
    ] {
        let app = load(dir.path(), source).unwrap_or_else(|e| panic!("{source}: {e}"));
        assert_eq!(rendered(app), expected, "{source}");
    }
}

#[cfg(feature = "compressed")]
#[test]
fn a_compressed_source_needs_nothing_said() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("s.csv"), CSV).unwrap();
    let packed = include_bytes!("../../connect/tests/fixtures/events.packed.json");
    std::fs::write(dir.path().join("events.json.gz"), packed).unwrap();
    std::fs::write(dir.path().join("events.csv"), packed).unwrap();
    let text = "[app]\ntitle = \"x\"\n[[source]]\nname = \"events\"\n\
                file = { path = \"events.json.gz\" }\n\
                [[pane]]\ncell = \"events\"\ntable = { max_rows = 50 }\n";
    std::fs::write(dir.path().join("app.toml"), text).unwrap();
    let app = dagpane_app::load(&dir.path().join("app.toml")).unwrap_or_else(|e| panic!("{e}"));
    assert!(rendered(app).to_string().contains("line\\nbreak"));
    // `csv` is a path to a CSV, compressed or not, and this is not one.
    assert!(load(dir.path(), "csv = \"events.csv\"").is_err());
}

#[test]
fn a_declared_column_says_how_json_is_read_and_is_what_an_empty_one_holds() {
    let dir = tempfile::tempdir().unwrap();
    let column =
        |name: &str, ty: &str| format!("[[source.column]]\nname = \"{name}\"\ntype = \"{ty}\"\n");
    let declared = [
        ("id", "int"),
        ("user.plan", "text"),
        ("amount", "float"),
        ("zip", "text"),
    ]
    .map(|(name, ty)| column(name, ty))
    .concat();
    let source = format!("file = {{ path = \"s.json\" }}\n{declared}");
    let write = |text: &str| std::fs::write(dir.path().join("s.json"), text).unwrap();

    // `01234` could not be a JSON number, and `1234` is one: kept as written either way. A plan
    // that is an object in one row is kept as the object it was.
    write(
        r#"[{"id":1,"user":{"plan":{"n":1}},"amount":2,"zip":1234},
            {"id":2,"user":{"plan":"pro"},"amount":3.5,"zip":"01234"}]"#,
    );
    let shown = rendered(load(dir.path(), &source).unwrap()).to_string();
    for cell in [r#""1234""#, r#""01234""#, r#""{\"n\":1}""#, r#""pro""#] {
        assert!(shown.contains(cell), "{cell}: {shown}");
    }
    // No rows: the columns are the ones declared, and the app opens on an empty table.
    write("[]");
    let app = load(dir.path(), &source).unwrap_or_else(|e| panic!("{e}"));
    assert!(!rendered(app).to_string().contains("pro"));
    // Undeclared, there is nothing to say what they are.
    let why = refused(dir.path(), "file = { path = \"s.json\" }");
    assert!(why.contains("`[[source.column]]`"), "{why}");
}

#[test]
fn a_key_that_would_do_nothing_is_refused_naming_it() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("s.csv"), CSV).unwrap();
    std::fs::write(dir.path().join("s.ndjson"), NDJSON).unwrap();
    std::fs::write(dir.path().join("one.json"), r#"{"items":[{"id":1}],"n":1}"#).unwrap();
    for (source, says) in [
        (
            r#"file = { path = "s.csv", records = "items" }"#,
            "says where the rows are in a JSON document, and this is csv",
        ),
        (
            r#"file = { path = "s.parquet", records = "items" }"#,
            "and this is parquet",
        ),
        (
            r#"file = { path = "s.ndjson", records = "a..b" }"#,
            "is not a path to the rows",
        ),
        (
            r#"file = { path = "s.ndjson", records = "rows" }"#,
            "names no field of a document",
        ),
        (
            r#"file = { path = "s.ndjson", columns = ["id"] }"#,
            "a JSON file is parsed whole",
        ),
        (
            r#"file = { path = "s.ndjson", max_rows = 0 }"#,
            "`max_rows = 0`",
        ),
        (
            r#"file = { path = "s.ndjson", max_rows = 3 }"#,
            "more than 3 rows",
        ),
        (
            r#"file = { path = "s.ndjson", max_bytes = 100 }"#,
            "limit of 100 bytes",
        ),
        (r#"file = { path = "s.xml" }"#, "`.ndjson`"),
        (
            r#"file = { path = "s.xml", format = "xml" }"#,
            "it reads json (or ndjson, jsonl), csv",
        ),
        // What an API's answer looks like, read as it is: refused, with what to say.
        (r#"file = { path = "one.json" }"#, "`records = \"items\"`"),
        (
            r#"file = { path = "s.csv", recordz = "items" }"#,
            "unknown field",
        ),
    ] {
        #[cfg(not(feature = "parquet"))]
        if source.contains("parquet") {
            continue;
        }
        let why = load(dir.path(), source).map(drop).unwrap_err();
        assert!(why.contains(says), "{source}: {why}");
    }
}

/// A page that holds its data as text reads it as the server it was exported from did.
#[test]
fn text_a_host_holds_is_read_as_the_source_describes_it() {
    let source = |spec: &str| {
        let parsed = manifest::parse(&manifest(spec)).unwrap_or_else(|e| panic!("{e}"));
        parsed.source[0].clone()
    };
    let read = |spec: &str, text: &str| {
        text_source(&source(spec), text)
            .map_err(|e| e.to_string())
            .and_then(|s| {
                s.load(Box::new(TableBuilder::new()))
                    .map_err(|e| e.to_string())
            })
    };
    for (spec, text) in [
        ("csv = \"s.csv\"", CSV),
        (r#"file = { path = "s.csv.gz" }"#, CSV),
        (r#"file = { path = "s.ndjson.zst" }"#, NDJSON),
        (r#"file = { path = "delivery", format = "json" }"#, NDJSON),
        (r#"http = { url = "https://x.example/s" }"#, CSV),
        (
            r#"http = { url = "https://x.example/s", format = "json" }"#,
            NDJSON,
        ),
        (
            r#"bucket = { uri = "s3://lake/s/", format = "json" }"#,
            NDJSON,
        ),
    ] {
        let frame = read(spec, text).unwrap_or_else(|e| panic!("{spec}: {e}"));
        assert_eq!((frame.rows(), frame.width()), (4, 5), "{spec}");
    }
    let page = r#"{"data":{"items":[{"id":1},{"id":2}]}}"#;
    let at = r#"file = { path = "p.json", records = "data.items" }"#;
    assert_eq!(read(at, page).unwrap().rows(), 2);
    let declared = "file = { path = \"p.json\" }\n[[source.column]]\nname = \"id\"\ntype = \"int\"";
    assert_eq!(read(declared, "[]").unwrap().schema().len(), 1);
    // Held to the same limits, and refusing the same things in the same words.
    for (spec, text, says) in [
        (
            r#"file = { path = "s.csv", max_rows = 3 }"#,
            CSV,
            "more than 3 rows",
        ),
        (
            r#"file = { path = "s.ndjson", max_bytes = 9 }"#,
            NDJSON,
            "limit of 9 bytes",
        ),
        (
            r#"file = { path = "s.csv", records = "x" }"#,
            CSV,
            "and this is csv",
        ),
        (r#"file = { path = "s.parquet" }"#, "PAR1", "Parquet"),
        (r#"file = { path = "s.xml" }"#, "", "s.xml"),
        (
            r#"file = { path = "one.json" }"#,
            r#"{"items":[{"id":1}]}"#,
            "`records = \"items\"`",
        ),
        // Read as CSV, which nobody said it is, this is a table of no rows.
        (
            r#"http = { url = "https://x.example/s" }"#,
            r#"[{"id":1},{"id":2}]"#,
            "add `format = \"json\"`",
        ),
        (
            r#"bucket = { uri = "s3://lake/s/" }"#,
            NDJSON,
            "add `format = \"json\"`",
        ),
    ] {
        let why = read(spec, text).map(drop).unwrap_err();
        assert!(why.contains(says), "{spec}: {why}");
    }
}

/// A manifest that uses none of these writes itself out as it did before there were any, which is
/// what an app's identity is a digest of.
#[test]
fn a_manifest_without_the_new_keys_is_written_without_them() {
    let written = |source: &str| {
        let parsed = manifest::parse(&manifest(source)).unwrap_or_else(|e| panic!("{e}"));
        serde_json::to_string(&parsed).unwrap()
    };
    for source in [
        r#"file = { path = "s.csv" }"#,
        r#"http = { url = "https://x.example/s.csv" }"#,
        r#"bucket = { uri = "s3://lake/s/" }"#,
    ] {
        let text = written(source);
        assert!(
            !text.contains("records") && !text.contains("header_env") && !text.contains("pages"),
            "{text}"
        );
    }
    let text = written(
        r#"http = { url = "https://x.example/s", format = "json", records = "a.b", header_env = { name = "X-Api-Key", env = "KEY" } }"#,
    );
    assert!(
        text.contains(r#""records":"a.b""#)
            && text.contains(r#""header_env":{"name":"X-Api-Key","env":"KEY"}"#),
        "{text}"
    );
}

#[cfg(feature = "http")]
mod http {
    use super::*;
    use std::io::{BufRead, BufReader, Write};

    /// Answers every request with `body`, and hands back the headers of each.
    fn serve(body: &'static str) -> (String, std::sync::mpsc::Receiver<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/rows", listener.local_addr().unwrap());
        let (send, seen) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let headers: Vec<String> = BufReader::new(stream.try_clone().unwrap())
                    .lines()
                    .map_while(Result::ok)
                    .take_while(|line| !line.is_empty())
                    .collect();
                let body = if headers[0].starts_with("HEAD") {
                    ""
                } else {
                    body
                };
                // Before the answer, so that whoever has the answer finds these.
                if send.send(headers).is_err() {
                    break;
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (url, seen)
    }

    #[test]
    fn an_api_that_takes_its_key_in_a_header_and_answers_in_json_is_a_source() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("s.csv"), CSV).unwrap();
        let (url, seen) = serve(
            r#"{"data":[{"id":1,"region":"north","user":{"plan":"pro"},"amount":10.5,"ok":true},
                {"id":2,"region":"south","user":null,"amount":-2.25,"ok":false},
                {"id":3,"region":"north","user":{"plan":"free"}},
                {"id":4,"user":{"plan":"pro"},"amount":7,"ok":true}]}"#,
        );
        // A variable every test process has, so that no test has to set one.
        let source = format!(
            "http = {{ url = \"{url}\", format = \"json\", records = \"data\", \
             header_env = {{ name = \"X-Api-Key\", env = \"CARGO_PKG_NAME\" }} }}"
        );
        let app = load(dir.path(), &source).unwrap_or_else(|e| panic!("{e}"));
        let csv = load(dir.path(), "csv = \"s.csv\"").unwrap();
        assert_eq!(rendered(app), rendered(csv));
        let asked: Vec<_> = seen.try_iter().collect();
        let lines: Vec<&str> = asked.iter().map(|headers| headers[0].as_str()).collect();
        assert_eq!(lines, ["HEAD /rows HTTP/1.1", "GET /rows HTTP/1.1"]);
        for headers in asked {
            assert!(
                headers
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case("x-api-key: dagpane-app")),
                "{headers:?}"
            );
        }
        let limited = source.replace("records", "max_rows = 3, records");
        assert!(refused(dir.path(), &limited).contains("more than 3 rows"));
        let unset = source.replace("CARGO_PKG_NAME", "DAGPANE_TEST_IS_NOT_SET");
        assert!(refused(dir.path(), &unset).contains("`DAGPANE_TEST_IS_NOT_SET`"));
    }

    #[test]
    fn an_api_of_pages_is_the_app_over_all_of_them() {
        let dir = tempfile::tempdir().unwrap();
        let (url, seen) = serve(r#"{"data":[{"id":1}],"next":null}"#);
        let pages = |how: &str| {
            format!(
                "http = {{ url = \"{url}\", format = \"json\", records = \"data\", \
                 pages = {{ {how} }} }}\n[[source.column]]\nname = \"id\"\ntype = \"int\""
            )
        };
        let asked = |how: &str| -> Vec<String> {
            let app = "[app]\ntitle = \"T\"\n\n[[source]]\nname = \"s\"\n";
            let path = dir.path().join("pages.toml");
            let count = "\n[[cell]]\nname = \"n\"\nfrom = \"s\"\n[[cell.step]]\ncount = true\n\
                         [[pane]]\ncell = \"n\"\nmetric = { label = \"n\" }\n";
            std::fs::write(&path, format!("{app}{}{count}", pages(how))).unwrap();
            let said = dagpane_app::load(&path)
                .map(drop)
                .map_err(|e| e.to_string());
            let mut lines: Vec<String> = seen.try_iter().map(|h| h[0].clone()).collect();
            lines.extend(said.err());
            lines
        };
        // One page, and no `HEAD`: what the first says of itself is nothing of the others.
        for how in [
            "next = \"next\"",
            "cursor = \"next\", param = \"after\"",
            "link = true, max = 1",
        ] {
            assert_eq!(asked(how), ["GET /rows HTTP/1.1"], "{how}");
        }
        // Each key reaches the request, and a server that answers every page alike is told on.
        for (how, first, second) in [
            ("number = \"p\"", "/rows?p=1", "/rows?p=2"),
            ("number = \"p\", from = 0", "/rows?p=0", "/rows?p=1"),
            ("offset = \"o\"", "/rows", "/rows?o=1"),
        ] {
            let said = asked(how);
            assert_eq!(said[0], format!("GET {first} HTTP/1.1"), "{how}");
            assert_eq!(said[1], format!("GET {second} HTTP/1.1"), "{how}");
            assert!(said[2].contains("page 2 is the page before it"), "{said:?}");
        }
        let few = asked("number = \"p\", max = 1");
        assert!(few[1].contains("more than 1 page,"), "{few:?}");
        for (how, says) in [
            ("", "is one of"),
            ("max = 3", "is one of"),
            ("next = \"a\", link = true", "is one of"),
            ("cursor = \"a\"", "`param` is the parameter"),
            ("next = \"a\", param = \"b\"", "goes with `cursor`"),
            ("offset = \"a\", from = 1", "goes with `number`"),
            ("link = true, max = 0", "`pages.max = 0`"),
            ("next = \"a..b\"", "names no field"),
            ("page = 1", "unknown field `page`"),
        ] {
            let said = asked(how);
            assert_eq!(said.len(), 1, "{how}: {said:?}");
            assert!(said[0].contains(says), "{how}: {said:?}");
        }
    }

    #[test]
    fn a_body_makes_the_request_a_post_and_the_page_is_never_sent_it() {
        let dir = tempfile::tempdir().unwrap();
        let (url, seen) = serve(r#"[{"id":1,"region":"n","user":{"plan":"p"},"amount":1.5}]"#);
        for body in [
            "{ metric = \"orders\", since = 2026-12-01, in = [1, 2.5, true, { a = \"b\" }] }",
            "'''{\"metric\": \"orders\"}'''",
        ] {
            let source = format!("http = {{ url = \"{url}\", format = \"json\", body = {body} }}");
            let app = load(dir.path(), &source).unwrap_or_else(|e| panic!("{e}"));
            let asked: Vec<String> = seen.try_iter().map(|headers| headers[0].clone()).collect();
            assert_eq!(asked, ["POST /rows HTTP/1.1"], "{body}");
            assert!(!rendered(app).to_string().contains("metric"));
        }
    }

    /// A CSV body is held to a row limit somebody names, as a file is.
    #[test]
    fn an_http_sources_row_limit_is_kept_whatever_the_body_is() {
        let dir = tempfile::tempdir().unwrap();
        let (url, _seen) = serve(CSV);
        let source = |rows: u64| format!("http = {{ url = \"{url}\", max_rows = {rows} }}");
        assert!(load(dir.path(), &source(4)).is_ok());
        assert!(refused(dir.path(), &source(3)).contains("more than 3 rows"));
    }

    #[test]
    fn a_request_that_cannot_be_made_as_meant_is_refused_when_the_app_compiles() {
        let dir = tempfile::tempdir().unwrap();
        let http = |url: &str, rest: &str| format!("http = {{ url = \"{url}\", {rest} }}");
        let api = "https://api.example.com/rows";
        let header = |name: &str| format!("header_env = {{ name = \"{name}\", env = \"KEY\" }}");
        let oauth = |more: &str| {
            format!(
                "oauth = {{ token_url = \"https://login.example.com/token\", client_id = \"c\", \
                 client_secret_env = \"KEY\", {more} }}"
            )
            .replace(",  }", " }")
        };
        for (source, says) in [
            (http(api, &header("X Key")), "not a header name"),
            (http(api, &header("Host")), "how the request itself is sent"),
            (
                http("http://api.example.com/", &header("X-Key")),
                "clear text",
            ),
            (
                http(
                    api,
                    &format!("bearer_env = \"T\", {}", header("Authorization")),
                ),
                "name one of the two",
            ),
            (
                http(api, "header_env = { name = \"X-Key\", env = \"MY KEY\" }"),
                "not an environment variable name",
            ),
            (
                http(api, "header_env = { name = \"X-Key\" }"),
                "missing field `env`",
            ),
            (
                http(
                    api,
                    "header_env = { name = \"X-Key\", env = \"K\", value = \"v\" }",
                ),
                "unknown field `value`",
            ),
            (http(api, "records = \"data\""), "and this is csv"),
            (http(api, "body = \"{ not json\""), "is text and not JSON"),
            (
                http(api, "body = { n = nan }"),
                "a number that JSON does not have",
            ),
            (http(api, &oauth("send = \"s3cr3t\"")), "`basic` or `body`"),
            (
                http(api, &format!("bearer_env = \"T\", {}", oauth(""))),
                "leave one or the other out",
            ),
            (http("http://api.example.com/", &oauth("")), "clear text"),
            (
                http(api, "timeout_secs = 0"),
                "`timeout_secs = 0` would refuse every load; leave it out for the default of 30",
            ),
        ] {
            let why = load(dir.path(), &source).map(drop).unwrap_err();
            assert!(why.contains(says), "{source}: {why}");
        }
    }
}

#[test]
fn a_csv_written_another_way_is_the_same_app() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    write("s.csv", CSV);
    write("s.tsv", &CSV.replace(',', "\t"));
    write(
        "semi.csv",
        &CSV.replace(',', ";")
            .replace('.', ",")
            .replace("user,plan", "user.plan"),
    );
    let plain = rendered(load(dir.path(), "csv = \"s.csv\"").unwrap());
    for source in [
        "csv = \"s.tsv\"",
        "file = { path = \"s.tsv\" }",
        "file = { path = \"s.tsv\", separator = \"tab\" }",
        "file = { path = \"semi.csv\", separator = \";\", decimal = \",\" }",
    ] {
        assert_eq!(
            rendered(load(dir.path(), source).unwrap()),
            plain,
            "{source}"
        );
        // And what a host that is handed the text makes of it.
        let spec = manifest::parse(&manifest(source)).unwrap().source.remove(0);
        let path = spec
            .csv
            .clone()
            .or(spec.file.as_ref().map(|f| f.path.clone()));
        let text = std::fs::read_to_string(dir.path().join(path.unwrap())).unwrap();
        let columns = text_source(&spec, &text).unwrap().schema().unwrap();
        assert_eq!(columns.len(), 5, "{source}");
    }
    write("s.json", "[{\"a\":1}]");
    let why = refused(
        dir.path(),
        "file = { path = \"s.json\", separator = \";\" }",
    );
    assert!(why.contains("this is json"), "{why}");
    let why = refused(
        dir.path(),
        "file = { path = \"s.csv\", separator = \"and\" }",
    );
    assert!(why.contains("`separator = \"and\"` is not one"), "{why}");
}

#[test]
fn a_folder_is_read_as_one_table_and_only_when_it_is_said_which_files() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::write(dir.path().join("s.csv"), CSV).unwrap();
    let lines: Vec<&str> = CSV.lines().collect();
    for (name, rows) in [("1.csv", &lines[1..3]), ("2.csv", &lines[3..])] {
        let text = format!("{}\n{}\n", lines[0], rows.join("\n"));
        std::fs::write(data.join(name), text).unwrap();
    }
    let whole = rendered(load(dir.path(), "csv = \"s.csv\"").unwrap());
    for source in [
        "file = { path = \"data\", select = \"all\" }",
        "file = { path = \"data/\", select = \"all\", match = \"*.csv\", format = \"csv\" }",
        "file = { path = \"data\", select = \"all\", last = 9, separator = \",\" }",
    ] {
        assert_eq!(
            rendered(load(dir.path(), source).unwrap()),
            whole,
            "{source}"
        );
    }
    load(
        dir.path(),
        "file = { path = \"data\", select = \"newest\" }",
    )
    .unwrap();
    for (source, says) in [
        ("path = \"data\"", "is a folder; add `select"),
        ("path = \"data\", match = \"*\"", "say which of them"),
        ("path = \"data\", last = 2", "say which of them"),
        (
            "path = \"data\", select = \"newest\", last = 2",
            "reads one",
        ),
        (
            "path = \"data\", select = \"all\", last = 0",
            "would read nothing",
        ),
        ("path = \"data\", select = \"key\"", "is not a selection"),
        (
            "path = \"s.csv\", select = \"all\"",
            "leave it out to read the one file",
        ),
        (
            "path = \"data\", select = \"all\", records = \"a\"",
            "this is csv",
        ),
        (
            "path = \"data\", select = \"all\", records = \"a\", separator = \";\"",
            "this is json",
        ),
    ] {
        let why = refused(dir.path(), &format!("file = {{ {source} }}"));
        assert!(why.contains(says), "{source}: {why}");
    }
}
