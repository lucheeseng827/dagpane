//! `dagpane new` and `dagpane export` over the formats a `file` source reads, through the binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn dagpane(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dagpane"))
        .args(args)
        .output()
        .expect("the binary was built by the test harness")
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

const NDJSON: &str = r#"{"day":"2026-12-01","user":{"plan":"pro","country":"SE"},"amount":10.5}
{"day":"2026-12-02","user":{"plan":"free","country":"DE"},"amount":20}
{"day":"2026-12-03","user":{"plan":"pro","country":"SE"},"amount":3.25}
{"day":"2026-12-04","user":{"plan":"free","country":"US"},"amount":7}
"#;

/// Rows as `make.py` wrote them beside the connect crate's tests: gzip, in two members, with
/// nothing between the objects.
const PACKED: &[u8] = include_bytes!("../../connect/tests/fixtures/events.packed.json");

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Dir {
        Dir(tempfile::tempdir().unwrap())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn put(&self, name: &str, bytes: impl AsRef<[u8]>) -> String {
        let path = self.path(name);
        std::fs::write(&path, bytes).unwrap();
        text(&path)
    }

    /// `dagpane new` from `file`: what it said, and the manifest if it wrote one.
    fn made(&self, file: &str, more: &[&str]) -> (Output, Option<String>) {
        let dash = text(&self.path("dash"));
        let mut args = vec!["new", &dash, "--from", file];
        args.extend(more);
        let out = dagpane(&args);
        let app = self.path("dash/app.toml");
        let manifest = std::fs::read_to_string(&app).ok();
        assert_eq!(out.status.success(), manifest.is_some(), "{}", said(&out));
        if manifest.is_some() {
            let checked = dagpane(&["check", &text(&app)]);
            assert!(checked.status.success(), "{}", said(&checked));
            std::fs::remove_dir_all(self.path("dash")).unwrap();
        }
        (out, manifest)
    }
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_string()
}

#[test]
fn a_dashboard_starts_from_json_as_it_does_from_a_csv() {
    let dir = Dir::new();
    let rows = dir.put("daily_orders.ndjson", NDJSON);
    let (out, manifest) = dir.made(&rows, &[]);
    let manifest = manifest.unwrap_or_else(|| panic!("{}", said(&out)));
    for want in [
        "title = \"Daily orders\"",
        "file = { path = \"../daily_orders.ndjson\" }",
        "column = \"user.plan\"",
        "x_column = \"day\"",
    ] {
        assert!(manifest.contains(want), "{want}:\n{manifest}");
    }

    // A name that says nothing: JSON is told by how it begins, and said in the manifest.
    let rows = dir.put("delivery", NDJSON.replace('\n', ""));
    let (_, manifest) = dir.made(&rows, &[]);
    assert!(manifest
        .unwrap()
        .contains("file = { path = \"../delivery\", format = \"json\" }"));
    let rows = dir.put("orders.txt", "region,n\nnorth,1\nsouth,2\n");
    let (_, manifest) = dir.made(&rows, &[]);
    assert!(manifest.unwrap().contains("csv = \"../orders.txt\""));
}

#[test]
fn an_answer_with_its_rows_inside_says_where_to_look_for_them() {
    let dir = Dir::new();
    let rows: Vec<&str> = NDJSON.lines().collect();
    let page = format!(
        "{{\"data\":{{\"items\":[{}]}},\"next\":null}}",
        rows.join(",")
    );
    let file = dir.put("page.json", page);
    let (out, manifest) = dir.made(&file, &[]);
    assert!(manifest.is_none());
    assert!(
        said(&out).contains("`records = \"data.items\"` reads those as the rows"),
        "{}",
        said(&out)
    );
    let (_, manifest) = dir.made(&file, &["--records", "data.items"]);
    assert!(manifest
        .unwrap()
        .contains("file = { path = \"../page.json\", records = \"data.items\" }"));
    // Of a file that has no such place, nothing is written.
    let csv = dir.put("s.csv", "n\n1\n");
    let (out, manifest) = dir.made(&csv, &["--records", "data.items"]);
    assert!(
        manifest.is_none() && said(&out).contains("and this is csv"),
        "{}",
        said(&out)
    );
}

#[cfg(feature = "compressed")]
#[test]
fn a_dashboard_starts_from_a_compressed_file() {
    let dir = Dir::new();
    let file = dir.put("events.json.gz", PACKED);
    let (out, manifest) = dir.made(&file, &[]);
    let manifest = manifest.unwrap_or_else(|| panic!("{}", said(&out)));
    assert!(
        manifest.contains("title = \"Events\"")
            && manifest.contains("file = { path = \"../events.json.gz\" }"),
        "{manifest}"
    );
    let file = dir.put("events", PACKED);
    let (_, manifest) = dir.made(&file, &[]);
    assert!(manifest.unwrap().contains("format = \"json\""));
}

/// A bundle over `source`, and the text its page carries for it.
fn exported(dir: &Dir, source: &str) -> Result<String, String> {
    let app = dir.put(
        "app.toml",
        format!(
            "[app]\ntitle = \"x\"\n\n[[source]]\nname = \"rows\"\n{source}\n\n\
             [[pane]]\ncell = \"rows\"\ntable = {{}}\n"
        ),
    );
    let module = dir.put("module.wasm", "not run by this test");
    let bundle = dir.path("bundle");
    let out = dagpane(&["export", &app, "--out", &text(&bundle), "--wasm", &module]);
    if !out.status.success() {
        assert!(!bundle.exists(), "a refused export writes nothing");
        return Err(said(&out));
    }
    let page = std::fs::read_to_string(bundle.join("index.html")).unwrap();
    std::fs::remove_dir_all(&bundle).unwrap();
    let config = page
        .split_once("window.DAGPANE_LOCAL = ")
        .and_then(|(_, rest)| rest.split_once(";</script>"))
        .map(|(config, _)| serde_json::from_str::<serde_json::Value>(config).unwrap())
        .expect("the page carries its data");
    Ok(config["sources"]["rows"].as_str().unwrap().to_string())
}

#[test]
fn an_exported_page_carries_the_text_its_sources_read() {
    let dir = Dir::new();
    dir.put("rows.ndjson", NDJSON);
    let json = exported(&dir, "file = { path = \"rows.ndjson\" }").unwrap();
    assert_eq!(json, NDJSON);
    let odd = "a,b\r\n\"x \"\"y\"\"\",\"</script>\"\r\n";
    dir.put("rows.csv", odd);
    assert_eq!(exported(&dir, "csv = \"rows.csv\"").unwrap(), odd);
    // A bound is kept before anything is written.
    let why = exported(&dir, "file = { path = \"rows.csv\", max_bytes = 9 }").unwrap_err();
    assert!(why.contains("limit of 9 bytes"), "{why}");
}

/// Decompressed: the module in the page reads text, and has no codec to make text of anything
/// else with.
#[cfg(feature = "compressed")]
#[test]
fn an_exported_page_carries_a_compressed_source_decompressed() {
    let dir = Dir::new();
    dir.put("events.json.gz", PACKED);
    let text = exported(&dir, "file = { path = \"events.json.gz\" }").unwrap();
    assert!(
        text.starts_with('{') && text.ends_with("{\"last\": true}"),
        "{text}"
    );
}

#[cfg(feature = "parquet")]
fn parquet() -> Vec<u8> {
    use arrow_array::{ArrayRef, Float64Array, RecordBatch, StringArray};
    use std::sync::Arc;
    let batch = RecordBatch::try_from_iter([
        (
            "region",
            Arc::new(StringArray::from(vec!["north", "south", "north"])) as ArrayRef,
        ),
        ("amount", Arc::new(Float64Array::from(vec![1.5, 2.0, 7.25]))),
    ])
    .unwrap();
    let mut out = Vec::new();
    let mut to = parquet::arrow::ArrowWriter::try_new(&mut out, batch.schema(), None).unwrap();
    to.write(&batch).unwrap();
    to.close().unwrap();
    out
}

/// Parquet is not text, so there is no page to put it in: said by name, and never as text.
#[cfg(feature = "parquet")]
#[test]
fn an_export_of_a_parquet_source_is_refused_by_name() {
    let dir = Dir::new();
    dir.put("rows.parquet", parquet());
    let why = exported(&dir, "file = { path = \"rows.parquet\" }").unwrap_err();
    assert!(
        why.contains("source `rows` reads Parquet") && why.contains("CSV or JSON"),
        "{why}"
    );
    // The same file is one to start from.
    let (out, manifest) = dir.made(&text(&dir.path("rows.parquet")), &[]);
    let manifest = manifest.unwrap_or_else(|| panic!("{}", said(&out)));
    assert!(
        manifest.contains("file = { path = \"../rows.parquet\" }"),
        "{manifest}"
    );
}
