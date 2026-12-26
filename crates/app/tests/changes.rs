//! `changes = { … }` in a manifest: a source whose rows are a feed of changes, which the app sees
//! as the rows they leave. The fold is tested beside itself, in `dagpane_connect::changes`; this
//! is what the manifest adds — that the declaration, `order_by` and `columns` are about the rows
//! while the reader is told of the feed, and that a refresh and a swapped file are folded too.

use std::path::Path;

use dagpane_app::refresh::{refresh, RefreshOutcome};
use dagpane_app::{manifest, App, ManifestError};
use dagpane_core::{Session, Value};

/// A Debezium feed: customer 1 moved, 2 left, 3 joined after the snapshot.
const FEED: &str = "\
op,source.lsn,before.id,before.city,after.id,after.city
r,10,,,01,Oslo
r,10,,,02,Rome
c,11,,,03,Bern
u,12,01,Oslo,01,Bergen
d,13,02,Rome,,
";

/// A source of `feed.csv`, with these lines in its `[[source]]`.
fn source(lines: &str) -> String {
    format!("[app]\ntitle = \"Customers\"\n\n[[source]]\nname = \"customers\"\ncsv = \"feed.csv\"\n{lines}\n")
}

const DEBEZIUM: &str = "changes = { preset = \"debezium-postgres\", key = [\"id\"] }\n";

const DECLARED: &str = "
[[source.column]]
name = \"id\"
type = \"text\"
[[source.column]]
name = \"city\"
type = \"text\"
";

fn compiled(dir: &Path, manifest: &str) -> Result<App, ManifestError> {
    std::fs::write(dir.join("app.toml"), manifest).unwrap();
    dagpane_app::load(&dir.join("app.toml"))
}

fn refusal(manifest: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("feed.csv"), FEED).unwrap();
    let said = compiled(dir.path(), manifest).unwrap_err().to_string();
    assert!(said.starts_with("source `customers`: "), "{said}");
    said
}

/// The rows a value holds, a line each.
fn lines(value: &Value) -> Vec<String> {
    let frame = value.as_frame().expect("a table");
    (0..frame.rows())
        .map(|row| {
            (0..frame.schema().len())
                .map(|col| match frame.value_at(row, col) {
                    Value::Text { v } => v,
                    Value::Int { v } => v.to_string(),
                    other => format!("{other:?}"),
                })
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

fn rows(app: &App) -> Vec<String> {
    let id = app.graph.id("customers").unwrap();
    lines(app.graph.initial(id).and_then(|v| v.value()).unwrap())
}

#[test]
fn an_app_over_a_feed_sees_the_rows_as_they_stand() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("feed.csv"), FEED).unwrap();
    let app = compiled(dir.path(), &source(DEBEZIUM)).unwrap();
    assert_eq!(rows(&app), ["1|Bergen", "3|Bern"]);

    // Spelt out, it is the same thing.
    let spelt = "changes = { op = \"op\", insert = [\"c\", \"r\"], update = [\"u\"], \
                 delete = [\"d\"], row = \"after\", key_from = \"before\", \
                 order_by = [\"source.lsn\"], key = [\"id\"] }";
    let app = compiled(dir.path(), &source(spelt)).unwrap();
    assert_eq!(rows(&app), ["1|Bergen", "3|Bern"]);
}

/// The declaration names the rows' columns, and the reader has to read the feed's: a key declared
/// `text` keeps its zeros under `after.` and under `before.`, or no delete would find its row.
#[test]
fn a_declared_column_is_read_as_declared_on_both_sides_of_a_change() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("feed.csv"), FEED).unwrap();
    let app = compiled(dir.path(), &source(&format!("{DEBEZIUM}{DECLARED}"))).unwrap();
    assert_eq!(rows(&app), ["01|Bergen", "03|Bern"]);
    assert!(app.sources[0].undeclared.is_empty());

    // Undeclared, a key that is a number in one column and not in the other is refused, and the
    // fix it names is the declaration above.
    let mixed = "op,source.lsn,before.id,after.id\nc,1,,A1\nc,2,,07\nd,3,07,\n";
    std::fs::write(dir.path().join("feed.csv"), mixed).unwrap();
    let said = compiled(dir.path(), &source(DEBEZIUM))
        .unwrap_err()
        .to_string();
    assert!(
        said.contains("declare `id` with `[[source.column]]`"),
        "{said}"
    );
    let id = "\n[[source.column]]\nname = \"id\"\ntype = \"text\"\n";
    let app = compiled(dir.path(), &source(&format!("{DEBEZIUM}{id}"))).unwrap();
    assert_eq!(rows(&app), ["A1"]);
}

#[test]
fn a_source_is_ordered_by_its_rows_and_its_fold_by_the_feed() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("feed.csv"), FEED).unwrap();
    let sorted = format!("order_by = [\"city\"]\n{DEBEZIUM}{DECLARED}");
    let app = compiled(dir.path(), &source(&sorted)).unwrap();
    assert_eq!(rows(&app), ["01|Bergen", "03|Bern"]);

    let feed_column = format!("order_by = [\"source.lsn\"]\n{DEBEZIUM}{DECLARED}");
    assert!(refusal(&source(&feed_column)).contains("`source.lsn`"));
}

#[test]
fn a_refresh_folds_the_feed_as_it_has_grown() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("feed.csv"), FEED).unwrap();
    let app = compiled(dir.path(), &source(DEBEZIUM)).unwrap();
    let mut session = Session::new(app.graph.clone());
    session.refresh();

    let grown = format!("{FEED}d,14,01,Bergen,,\nc,15,,,04,Lima\n");
    std::fs::write(dir.path().join("feed.csv"), grown).unwrap();
    let held = app
        .sources
        .iter()
        .map(|b| (b.cell.clone(), b.loaded_version))
        .collect();
    let result = refresh(
        &app,
        &mut session,
        &held,
        RefreshOutcome::IfChanged,
        manifest::source_builder,
    );
    assert_eq!(result.failed().count(), 0);
    let now = session.get("customers").unwrap();
    assert_eq!(lines(now.value().unwrap()), ["3|Bern", "4|Lima"]);
}

#[test]
fn what_contradicts_the_rest_of_the_source_is_refused_when_it_compiles() {
    let undeclared_key =
        format!("changes = {{ preset = \"debezium-postgres\", key = [\"uid\"] }}\n{DECLARED}");
    let said = refusal(&source(&undeclared_key));
    assert!(
        said.contains("`changes`: `key` names `uid`, which is not one of the source's declared"),
        "{said}"
    );

    let marker = "changes = { key = [\"id\"], op = \"op\", delete = [\"d\"] }\n\n\
                  [[source.column]]\nname = \"id\"\ntype = \"text\"\n\
                  [[source.column]]\nname = \"op\"\ntype = \"text\"\n";
    let said = refusal(&source(marker));
    assert!(
        said.contains("`op` is declared, and the rows do not have it"),
        "{said}"
    );

    let said = refusal(&source("changes = { preset = \"debezium-postgres\" }"));
    assert!(
        said.contains("`changes`: `key` names the columns"),
        "{said}"
    );

    let said = refusal(&source("changes = { preset = \"dms\", key = [\"id\"] }"));
    assert!(
        said.contains("needs an `order_by`") && said.contains("`LOAD…`"),
        "{said}"
    );

    let dir = tempfile::tempdir().unwrap();
    let said = compiled(dir.path(), &source("changes = { keys = [\"id\"] }"))
        .unwrap_err()
        .to_string();
    assert!(said.contains("unknown field `keys`"), "{said}");
}

/// The default selection is one object, which for a feed is some of its rows and no sign of it.
#[test]
fn a_feed_in_a_bucket_says_which_objects_it_is() {
    let feed = |select: &str| {
        let bucket = format!("bucket = {{ uri = \"s3://lake/orders/\"{select} }}\n");
        source(DEBEZIUM).replace("csv = \"feed.csv\"\n", &bucket)
    };
    let said = refusal(&feed(""));
    assert!(said.contains("write `select = \"all\"`"), "{said}");
    // With one named, what is wrong is what this build says of any bucket, or the bucket itself.
    for select in [
        ", select = \"all\", last = 0",
        ", select = \"newest\", max_rows = 0",
    ] {
        let said = refusal(&feed(select));
        assert!(!said.contains("every object of it"), "{said}");
    }
}

#[test]
fn a_pushed_source_cannot_be_a_feed() {
    let pushed = source(&format!("{DEBEZIUM}{DECLARED}")).replace(
        "csv = \"feed.csv\"",
        "push = { window = \"24h\", max_rows = 100 }",
    );
    let said = refusal(&pushed);
    assert!(
        said.contains("a pushed source cannot have `changes`"),
        "{said}"
    );
}

/// A manifest is re-emitted to a page as it was written, so one that uses none of the new keys
/// says nothing of them.
#[test]
fn a_manifest_without_changes_is_written_as_it_was() {
    let plain = source("[[source.column]]\nname = \"id\"\ntype = \"text\"");
    let written = toml::to_string(&manifest::parse(&plain).unwrap()).unwrap();
    assert!(!written.contains("changes"), "{written}");

    let feed = manifest::parse(&source(DEBEZIUM)).unwrap();
    let written = toml::to_string(&feed).unwrap();
    let again = manifest::parse(&written).unwrap();
    let changes = again.source[0].changes.as_ref().unwrap();
    assert_eq!(changes.preset.as_deref(), Some("debezium-postgres"));
    assert_eq!(changes.key, ["id"]);
    assert!(!written.contains("order_by"), "{written}");
}

#[cfg(feature = "parquet")]
mod parquet_feeds {
    use std::sync::Arc;

    use arrow_array::{ArrayRef, Int64Array, RecordBatch, StringArray};
    use parquet::arrow::ArrowWriter;

    use super::*;

    /// A DMS task's Parquet, change files first and the load last, as they are listed.
    fn written(dir: &Path) {
        let columns: Vec<(&str, ArrayRef)> = vec![
            (
                "Op",
                Arc::new(StringArray::from(vec![
                    Some("U"),
                    Some("D"),
                    None,
                    None,
                    None,
                ])),
            ),
            (
                "ts",
                Arc::new(StringArray::from(vec![
                    "09:01", "09:02", "10:00", "10:00", "10:00",
                ])),
            ),
            ("id", Arc::new(Int64Array::from(vec![1, 2, 1, 2, 3]))),
            (
                "city",
                Arc::new(StringArray::from(vec![
                    "Bergen", "Rome", "Oslo", "Rome", "Bern",
                ])),
            ),
            ("internal", Arc::new(StringArray::from(vec!["x"; 5]))),
        ];
        let batch = RecordBatch::try_from_iter(columns).unwrap();
        let mut out = Vec::new();
        let mut writer = ArrowWriter::try_new(&mut out, batch.schema(), None).unwrap();
        writer.write(&batch).unwrap();
        writer.close().unwrap();
        std::fs::write(dir.join("feed.parquet"), out).unwrap();
    }

    fn dms(file: &str, declared: &str) -> String {
        source(&format!(
            "changes = {{ preset = \"dms\", key = [\"id\"], order_by = [\"ts\"] }}\n{declared}"
        ))
        .replace(
            "csv = \"feed.csv\"",
            &format!("file = {{ path = \"feed.parquet\"{file} }}"),
        )
    }

    /// A declared Parquet source reads its declared columns and no others — and for a feed, the
    /// ones the fold reads as well, which the app then does not see.
    #[test]
    fn a_declared_feed_reads_what_the_fold_needs_and_shows_what_was_declared() {
        let dir = tempfile::tempdir().unwrap();
        written(dir.path());
        let declared = DECLARED.replacen("\"text\"", "\"int\"", 1);
        let app = compiled(dir.path(), &dms("", &declared)).unwrap();
        assert_eq!(rows(&app), ["1|Bergen", "3|Bern"]);
        assert_eq!(app.sources[0].undeclared, ["ts"], "read, and not declared");
    }

    #[test]
    fn a_columns_list_that_leaves_out_what_the_fold_reads_is_refused_by_name() {
        let dir = tempfile::tempdir().unwrap();
        written(dir.path());
        for (list, missing) in [
            ("[\"ts\", \"id\", \"city\"]", "`Op`"),
            ("[\"Op\", \"id\", \"city\"]", "`ts`"),
            ("[\"Op\", \"ts\", \"city\"]", "`id`"),
        ] {
            let manifest = dms(&format!(", columns = {list}"), "");
            let said = compiled(dir.path(), &manifest).unwrap_err().to_string();
            assert!(
                said.contains(&format!("reads the feed's {missing}")) && said.contains("`columns`"),
                "{said}"
            );
        }
        let manifest = dms(", columns = [\"Op\", \"ts\", \"id\", \"city\"]", "");
        let app = compiled(dir.path(), &manifest).unwrap();
        assert_eq!(rows(&app), ["09:01|1|Bergen", "10:00|3|Bern"]);
    }
}

/// What Debezium itself writes: a JSON document a change, with `null` for the side that is not
/// there and a `null` line after a delete, and, unless it is told not to, every document inside
/// a `payload` beside its schema.
#[test]
fn a_feed_of_json_documents_folds_as_the_table_it_is_of() {
    const SNAPSHOT: &str = r#"
{"before":null,"after":{"id":1,"city":"Oslo"},"source":{"lsn":10,"snapshot":"true"},"op":"r"}
{"before":null,"after":{"id":2,"city":"Rome"},"source":{"lsn":10,"snapshot":"last"},"op":"r"}
"#;
    const CHANGES: &str = r#"
{"before":null,"after":{"id":3,"city":"Bern"},"source":{"lsn":11,"snapshot":"false"},"op":"c"}
{"before":null,"after":{"id":1,"city":"Bergen"},"source":{"lsn":12,"snapshot":"false"},"op":"u"}
{"before":{"id":2,"city":null},"after":null,"source":{"lsn":13,"snapshot":"false"},"op":"d"}
null
"#;
    let dir = tempfile::tempdir().unwrap();
    let source = |file: &str| {
        source(DEBEZIUM).replace("csv = \"feed.csv\"", &format!("file = {{ {file} }}"))
    };

    // The snapshot alone has no `before` in any document.
    std::fs::write(dir.path().join("feed.ndjson"), SNAPSHOT).unwrap();
    let app = compiled(dir.path(), &source("path = \"feed.ndjson\"")).unwrap();
    assert_eq!(rows(&app), ["1|Oslo", "2|Rome"]);

    let all = format!("{SNAPSHOT}{CHANGES}");
    std::fs::write(dir.path().join("feed.ndjson"), &all).unwrap();
    let app = compiled(dir.path(), &source("path = \"feed.ndjson\"")).unwrap();
    assert_eq!(rows(&app), ["1|Bergen", "3|Bern"]);

    let enveloped: String = all
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| match line {
            "null" => "null\n".to_string(),
            line => format!("{{\"schema\":{{\"type\":\"struct\"}},\"payload\":{line}}}\n"),
        })
        .collect();
    std::fs::write(dir.path().join("feed.ndjson"), enveloped).unwrap();
    let wrapped = source("path = \"feed.ndjson\", records = \"payload\"");
    let app = compiled(dir.path(), &wrapped).unwrap();
    assert_eq!(rows(&app), ["1|Bergen", "3|Bern"]);
}
