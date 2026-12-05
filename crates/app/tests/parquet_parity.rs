//! The exit criterion for the Parquet source (decision D2): **an app over a Parquet file behaves
//! identically to the same app over a CSV of the same rows** — pane for pane, rendered, before
//! and after an interaction. The same standard `sql_parity.rs` holds the SQL source to.
//!
//! The fixture is written with arrow-rs's own writer, typed the way a mart is (64-bit ints,
//! doubles, booleans, dates, nullable text) — never by the reader under test.

#![cfg(feature = "parquet")]

use std::sync::Arc;

use arrow_array::builder::{ListBuilder, StringBuilder};
use arrow_array::{
    ArrayRef, BinaryArray, BooleanArray, Date32Array, Float64Array, Int64Array, RecordBatch,
    StringArray,
};
use dagpane_app::{App, AppSession};
use dagpane_core::Value;
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;

/// Deliberately awkward, as in `sql_parity.rs`: nulls in every column type, a negative, a zero,
/// a float that is not exact in binary, and regions that order differently from their totals.
type Row = (
    i64,
    Option<&'static str>,
    Option<f64>,
    Option<bool>,
    Option<i32>,
);

const ROWS: &[Row] = &[
    (1, Some("north"), Some(10.5), Some(true), Some(20_666)),
    (2, Some("south"), Some(-2.25), Some(false), Some(20_667)),
    (3, Some("north"), None, None, None),
    (4, None, Some(0.0), Some(true), Some(20_668)),
    (5, Some("east"), Some(1e-3), Some(false), Some(20_669)),
    (6, Some("west"), Some(99999.125), None, Some(20_670)),
];

fn csv() -> String {
    // The same values as text: days as ISO dates (what the Parquet reader writes a date as), a
    // null as an empty field, floats in Rust's shortest round-trip form.
    let day = |d: i32| {
        // 20_666 is 2026-08-01; the fixture's days are consecutive.
        format!("2026-08-{:02}", d - 20_666 + 1)
    };
    let mut out = String::from("id,region,amount,ok,day\n");
    for (id, region, amount, ok, d) in ROWS {
        out.push_str(&format!(
            "{id},{},{},{},{}\n",
            region.unwrap_or(""),
            amount.map(|a| a.to_string()).unwrap_or_default(),
            ok.map(|b| b.to_string()).unwrap_or_default(),
            d.map(day).unwrap_or_default(),
        ));
    }
    out
}

fn parquet() -> Vec<u8> {
    write(sales())
}

fn sales() -> RecordBatch {
    RecordBatch::try_from_iter(vec![
        (
            "id",
            Arc::new(Int64Array::from(
                ROWS.iter().map(|r| r.0).collect::<Vec<_>>(),
            )) as ArrayRef,
        ),
        (
            "region",
            Arc::new(StringArray::from(
                ROWS.iter().map(|r| r.1).collect::<Vec<_>>(),
            )),
        ),
        (
            "amount",
            Arc::new(Float64Array::from(
                ROWS.iter().map(|r| r.2).collect::<Vec<_>>(),
            )),
        ),
        (
            "ok",
            Arc::new(BooleanArray::from(
                ROWS.iter().map(|r| r.3).collect::<Vec<_>>(),
            )),
        ),
        (
            "day",
            Arc::new(Date32Array::from(
                ROWS.iter().map(|r| r.4).collect::<Vec<_>>(),
            )),
        ),
    ])
    .unwrap()
}

fn write(batch: RecordBatch) -> Vec<u8> {
    let props = WriterProperties::builder()
        .set_compression(Compression::SNAPPY)
        .build();
    let mut out = Vec::new();
    let mut w = ArrowWriter::try_new(&mut out, batch.schema(), Some(props)).unwrap();
    w.write(&batch).unwrap();
    w.close().unwrap();
    out
}

/// The same rows with two columns dagpane does not map — a list and a binary column, as an
/// export from a lake often has — in front of the ones the app uses.
fn wide_parquet() -> Vec<u8> {
    let mut tags = ListBuilder::new(StringBuilder::new());
    for _ in ROWS {
        tags.values().append_value("t");
        tags.append(true);
    }
    let blob: Vec<&[u8]> = ROWS.iter().map(|_| b"x".as_ref()).collect();
    let mut columns: Vec<(String, ArrayRef)> = vec![
        ("tags".to_string(), Arc::new(tags.finish()) as ArrayRef),
        ("blob".to_string(), Arc::new(BinaryArray::from(blob))),
    ];
    let sales = sales();
    for (field, column) in sales.schema().fields().iter().zip(sales.columns()) {
        columns.push((field.name().clone(), Arc::clone(column)));
    }
    write(RecordBatch::try_from_iter(columns).unwrap())
}

fn manifest(source: &str) -> String {
    format!(
        r#"
[app]
title = "Parity"

{source}

[[input]]
name = "min_amount"
slider = {{ min = -10.0, max = 100.0, step = 0.5, default = -10.0 }}

[[cell]]
name = "filtered"
from = "sales"
[[cell.step]]
filter = {{ column = "amount", op = "ge", param = "min_amount" }}

[[cell]]
name = "by_region"
from = "filtered"
[[cell.step]]
group_by = {{ by = ["region"], agg = [
  {{ agg = "count", as = "orders" }},
  {{ column = "amount", agg = "sum", as = "revenue" }},
] }}
[[cell.step]]
sort = {{ column = "revenue", descending = true }}

[[cell]]
name = "rows"
from = "filtered"
[[cell.step]]
count = true

[[cell]]
name = "top"
from = "filtered"
[[cell.step]]
sort = {{ column = "amount", descending = true }}
[[cell.step]]
select = ["id", "region", "amount", "ok", "day"]

[[pane]]
cell = "rows"
metric = {{ label = "Rows" }}

[[pane]]
cell = "by_region"
title = "By region"
bar = {{ label_column = "region", value_column = "revenue" }}

[[pane]]
cell = "top"
title = "Every row"
table = {{ max_rows = 50 }}
"#
    )
}

/// Every pane's rendered view, as JSON — the bytes a browser would receive.
fn rendered(app: Arc<App>, set: Option<(&str, Value)>) -> serde_json::Value {
    let (mut session, _) = AppSession::open(app);
    if let Some((name, value)) = set {
        let mut values = std::collections::BTreeMap::new();
        values.insert(name.to_string(), value);
        session.set(&values).unwrap();
        session.commit();
    }
    serde_json::to_value(session.full_views()).unwrap()
}

fn app(dir: &std::path::Path, name: &str, source: &str) -> Arc<App> {
    let path = dir.join(name);
    std::fs::write(&path, manifest(source)).unwrap();
    Arc::new(dagpane_app::load(&path).unwrap_or_else(|e| panic!("{name} compiles: {e}")))
}

#[test]
fn a_parquet_file_and_a_csv_of_the_same_rows_render_the_same_panes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sales.csv"), csv()).unwrap();
    std::fs::write(dir.path().join("sales.parquet"), parquet()).unwrap();

    let csv_app = app(
        dir.path(),
        "csv.toml",
        "[[source]]\nname = \"sales\"\ncsv = \"sales.csv\"",
    );
    // By extension, and by an explicit format: both are the Parquet reader.
    let by_ext = app(
        dir.path(),
        "ext.toml",
        "[[source]]\nname = \"sales\"\nfile = { path = \"sales.parquet\" }",
    );
    let named = app(
        dir.path(),
        "named.toml",
        "[[source]]\nname = \"sales\"\nfile = { path = \"sales.parquet\", format = \"parquet\" }",
    );

    let first = rendered(csv_app.clone(), None);
    assert_eq!(first, rendered(by_ext.clone(), None), "first paint differs");
    assert_eq!(
        first,
        rendered(named, None),
        "first paint differs (named format)"
    );

    // After an interaction too: a filter is where a null or a float that read differently
    // first shows itself.
    for floor in [-10.0, 0.0, 1.0, 100.0] {
        assert_eq!(
            rendered(csv_app.clone(), Some(("min_amount", Value::float(floor)))),
            rendered(by_ext.clone(), Some(("min_amount", Value::float(floor)))),
            "the two sources diverge at min_amount = {floor}"
        );
    }
}

#[test]
fn a_format_the_manifest_names_wrongly_is_an_error_that_lists_what_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad.toml");
    std::fs::write(
        &path,
        manifest(
            "[[source]]\nname = \"sales\"\nfile = { path = \"sales.xlsx\", format = \"excel\" }",
        ),
    )
    .unwrap();
    let err = dagpane_app::load(&path).unwrap_err().to_string();
    assert!(
        err.contains("excel") && err.contains("csv and parquet"),
        "{err}"
    );
}

#[test]
fn a_file_that_is_not_parquet_is_refused_by_name_when_the_app_loads() {
    let dir = tempfile::tempdir().unwrap();
    // Four bytes of Parquet magic and nothing else: the extension says Parquet, the bytes do not.
    std::fs::write(dir.path().join("broken.parquet"), b"PAR1").unwrap();
    let path = dir.path().join("broken.toml");
    std::fs::write(
        &path,
        manifest("[[source]]\nname = \"sales\"\nfile = { path = \"broken.parquet\" }"),
    )
    .unwrap();
    let err = dagpane_app::load(&path).unwrap_err().to_string();
    assert!(
        err.contains("broken.parquet") && err.contains("Parquet"),
        "{err}"
    );
}

/// What a manifest says about one source, compiled, and the error if it does not compile.
fn compile_error(dir: &std::path::Path, source: &str) -> String {
    let path = dir.join("limits.toml");
    std::fs::write(&path, manifest(source)).unwrap();
    dagpane_app::load(&path).unwrap_err().to_string()
}

/// A Parquet source's limits are set in the manifest, where the person who knows the mart
/// sets them — and refused where they would be ignored, rather than promising a bound nothing
/// keeps.
#[test]
fn a_parquet_sources_limits_are_set_in_the_manifest() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sales.parquet"), parquet()).unwrap();
    std::fs::write(dir.path().join("sales.csv"), csv()).unwrap();
    let rows = ROWS.len();

    // Room enough, and the app loads.
    app(
        dir.path(),
        "roomy.toml",
        &format!(
            "[[source]]\nname = \"sales\"\nfile = {{ path = \"sales.parquet\", max_rows = {rows}, \
             max_bytes = 1_000_000 }}"
        ),
    );
    // One row short, and the source is refused by name when the app loads.
    let err = compile_error(
        dir.path(),
        &format!(
            "[[source]]\nname = \"sales\"\nfile = {{ path = \"sales.parquet\", max_rows = {} }}",
            rows - 1
        ),
    );
    assert!(err.contains(&format!("{rows} rows")), "{err}");
    // Bytes the same way: the file alone is over 64.
    let err = compile_error(
        dir.path(),
        "[[source]]\nname = \"sales\"\nfile = { path = \"sales.parquet\", max_bytes = 64 }",
    );
    assert!(
        err.contains("over this source's limit of 64 bytes"),
        "{err}"
    );
    // On a CSV they would bound nothing.
    let err = compile_error(
        dir.path(),
        "[[source]]\nname = \"sales\"\nfile = { path = \"sales.csv\", max_rows = 10 }",
    );
    assert!(err.contains("bound a Parquet file"), "{err}");
    // Zero is a typo.
    let err = compile_error(
        dir.path(),
        "[[source]]\nname = \"sales\"\nfile = { path = \"sales.parquet\", max_bytes = 0 }",
    );
    assert!(err.contains("`max_bytes = 0`"), "{err}");
}

#[cfg(feature = "http")]
#[test]
fn an_http_sources_row_limit_is_parquet_only() {
    let dir = tempfile::tempdir().unwrap();
    let err = compile_error(
        dir.path(),
        "[[source]]\nname = \"sales\"\nhttp = { url = \"http://127.0.0.1:9/sales.csv\", \
         max_rows = 10 }",
    );
    assert!(err.contains("bounds a Parquet body"), "{err}");
}

/// A source that names its columns reads only those (USER-JOURNEY A3): a file with columns
/// dagpane does not map renders exactly as the CSV of the same rows does, columns named in any
/// order — and every mistake in the list is refused when the app compiles, by name.
#[test]
fn a_parquet_source_that_names_its_columns_reads_only_those() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sales.csv"), csv()).unwrap();
    std::fs::write(dir.path().join("sales.parquet"), parquet()).unwrap();
    std::fs::write(dir.path().join("wide.parquet"), wide_parquet()).unwrap();

    // Whole, the file is refused for the columns it cannot map — saying how to read around them.
    let err = compile_error(
        dir.path(),
        "[[source]]\nname = \"sales\"\nfile = { path = \"wide.parquet\" }",
    );
    assert!(
        err.contains("`tags`") && err.contains("`blob`") && err.contains("`columns`"),
        "{err}"
    );

    let csv_app = app(
        dir.path(),
        "csv.toml",
        "[[source]]\nname = \"sales\"\ncsv = \"sales.csv\"",
    );
    let narrow = app(
        dir.path(),
        "narrow.toml",
        "[[source]]\nname = \"sales\"\nfile = { path = \"wide.parquet\", \
         columns = [\"day\", \"ok\", \"amount\", \"region\", \"id\"] }",
    );
    for floor in [-10.0, 1.0] {
        assert_eq!(
            rendered(csv_app.clone(), Some(("min_amount", Value::float(floor)))),
            rendered(narrow.clone(), Some(("min_amount", Value::float(floor)))),
            "the two sources diverge at min_amount = {floor}"
        );
    }

    let error = |columns: &str, file: &str| {
        compile_error(
            dir.path(),
            &format!(
                "[[source]]\nname = \"sales\"\nfile = {{ path = \"{file}\", columns = {columns} }}"
            ),
        )
    };
    // A column the app needs and the list leaves out: the cell that reads it says so.
    let err = error(r#"["id", "region", "ok", "day"]"#, "sales.parquet");
    assert!(err.contains("no column `amount`"), "{err}");
    // A name the file does not have.
    let err = error(r#"["id", "amont"]"#, "sales.parquet");
    assert!(
        err.contains("no column `amont`") && err.contains("did you mean `amount`?"),
        "{err}"
    );
    // A list that reads nothing, or names a column twice.
    assert!(error("[]", "sales.parquet").contains("`columns = []`"));
    assert!(error(r#"["id", "id"]"#, "sales.parquet").contains("names `id` twice"));
    // On a CSV, which is parsed whole, it would narrow nothing.
    let err = error(r#"["id"]"#, "sales.csv");
    assert!(err.contains("parsed whole"), "{err}");
}

/// A Parquet source that names its `columns` never sees one added upstream: a refresh of a file
/// rewritten with two more — of types dagpane cannot even map — reads the named columns only,
/// drops nothing because it read nothing more, and is the data the app already holds.
#[test]
fn a_parquet_source_that_names_its_columns_does_not_see_one_added() {
    use dagpane_app::refresh::{read, RefreshOutcome, SourceRefresh};

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sales.parquet"), parquet()).unwrap();
    let app = app(
        dir.path(),
        "named.toml",
        "[[source]]\nname = \"sales\"\nfile = { path = \"sales.parquet\", \
         columns = [\"id\", \"region\", \"amount\", \"ok\", \"day\"] }",
    );

    std::fs::write(dir.path().join("sales.parquet"), wide_parquet()).unwrap();
    let reading = read(
        &app,
        &std::collections::BTreeMap::new(),
        RefreshOutcome::Force,
        |_| true,
        dagpane_app::source_builder,
    );
    match &reading.sources[..] {
        [(_, SourceRefresh::Reloaded { undeclared, .. })] => {
            assert!(undeclared.is_empty(), "{undeclared:?}")
        }
        other => panic!("{other:?}"),
    }
    assert!(app.with_sources(&reading).unwrap().is_none());
}

#[cfg(feature = "http")]
#[test]
fn an_http_sources_columns_are_parquet_only() {
    let dir = tempfile::tempdir().unwrap();
    let err = compile_error(
        dir.path(),
        "[[source]]\nname = \"sales\"\nhttp = { url = \"http://127.0.0.1:9/sales.csv\", \
         columns = [\"id\"] }",
    );
    assert!(err.contains("a CSV body is parsed whole"), "{err}");
}
