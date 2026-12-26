//! B6's exit criteria (`ee/docs/USER-JOURNEY.md` §8), as tests, in its order: a source that
//! declares `revenue: float` refuses a version missing it, naming the column and what was
//! present; the previous version keeps serving; an *added* column is accepted, and reported,
//! rather than refused; and `dagpane check` fails on a declaration the data already violates.
//!
//! The declaration is held in the app, not in any one reader, so the file used here stands for
//! every source — `http`, `sql` and `bucket` reads meet the same check at the same two places.

use std::collections::BTreeMap;
use std::sync::Arc;

use dagpane_app::refresh::{read, refresh, RefreshOutcome, SourceRefresh};
use dagpane_app::{
    App, AppSession, BytesSource, FileFormat, ManifestError, SchemaSource, Source, Version,
};
use dagpane_core::frame::{FrameBuilder, TableBuilder};
use dagpane_core::{ColumnType, Session, Value};

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

const MANIFEST: &str = r#"
[app]
title = "Declared"

[[source]]
name = "sales"
csv = "sales.csv"

[[source.column]]
name = "region"
type = "text"

[[source.column]]
name = "revenue"
type = "float"

[[cell]]
name = "total"
from = "sales"
[[cell.step]]
group_by = { agg = [{ column = "revenue", agg = "sum", as = "t" }] }
[[cell.step]]
scalar = { column = "t" }

[[pane]]
cell = "total"
metric = { label = "Revenue" }
"#;

/// A URL can hold a key, and the build that cannot fetch it has no use for one in its message.
#[cfg(not(feature = "http"))]
#[test]
fn a_build_without_http_refuses_a_url_without_quoting_it() {
    let manifest = MANIFEST.replace(
        "csv = \"sales.csv\"",
        "http = { url = \"https://key:hunter2@example.com/sales.csv?sig=hunter2\" }",
    );
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("app.toml"), manifest).unwrap();
    let error = dagpane_app::load(&dir.path().join("app.toml")).unwrap_err();
    let said = error.to_string();
    assert!(said.contains("the `http` feature"), "{said}");
    assert!(said.contains("sales"), "{said}");
    assert!(!said.contains("hunter2"), "{said}");
}

/// A compiled app over `csv`, in a directory the test can rewrite it in.
fn fixture(csv: &str) -> (tempfile::TempDir, Result<App, ManifestError>) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sales.csv"), csv).unwrap();
    std::fs::write(dir.path().join("app.toml"), MANIFEST).unwrap();
    let app = dagpane_app::load(&dir.path().join("app.toml"));
    (dir, app)
}

fn versions_of(app: &App) -> BTreeMap<String, Version> {
    app.sources
        .iter()
        .map(|b| (b.cell.clone(), b.loaded_version))
        .collect()
}

fn total(session: &Session) -> f64 {
    session
        .get("total")
        .unwrap()
        .value()
        .and_then(Value::as_float)
        .expect("a total")
}

fn sales_schema(app: &App) -> Vec<(String, ColumnType)> {
    let id = app.graph.id("sales").unwrap();
    app.graph
        .initial(id)
        .and_then(|v| v.value())
        .and_then(Value::as_frame)
        .unwrap()
        .schema()
}

fn declared() -> Vec<(String, ColumnType)> {
    vec![
        ("region".to_string(), ColumnType::Text),
        ("revenue".to_string(), ColumnType::Float),
    ]
}

/// Exit criteria 1 and 2: the version without `revenue` is refused by name, with the columns
/// it did have, and the rows the app had keep serving.
#[test]
fn a_version_missing_a_declared_column_is_refused_by_name_and_the_old_rows_keep_serving() {
    let (dir, app) = fixture("region,revenue\nn,1.5\ns,2.5\n");
    let app = app.unwrap();
    let mut session = Session::new(app.graph.clone());
    session.refresh();
    assert_eq!(total(&session), 4.0);

    std::fs::write(
        dir.path().join("sales.csv"),
        "region,units,orders\nn,3,1\ns,4,2\n",
    )
    .unwrap();
    let result = refresh(
        &app,
        &mut session,
        &versions_of(&app),
        RefreshOutcome::Force,
        builder,
    );
    let (name, error) = result.failed().next().expect("a refusal");
    assert_eq!(name, "sales");
    let said = error.to_string();
    assert!(
        said.contains(
            "column `revenue` is missing — declared float; the source has 3 columns: region: \
             text, units: int, orders: int"
        ),
        "{said}"
    );
    assert!(!error.is_retryable(), "a refusal is not an outage: {said}");
    assert_eq!(total(&session), 4.0, "the old rows stopped serving");
    assert_eq!(
        result.versions.get("sales"),
        versions_of(&app).get("sales"),
        "a refused version was recorded, so the next refresh would not read it again"
    );

    // A retyped column is refused the same way.
    std::fs::write(dir.path().join("sales.csv"), "region,revenue\nn,lots\n").unwrap();
    let reading = read(
        &app,
        &versions_of(&app),
        RefreshOutcome::Force,
        |_| true,
        builder,
    );
    let said = reading.failed().next().expect("a refusal").1.to_string();
    assert!(
        said.contains("column `revenue` is text — declared float"),
        "{said}"
    );
    assert!(app.with_sources(&reading).unwrap().is_none());
}

/// Exit criterion 3: a column the producer added is dropped, said to have been, and the rest
/// of the version is taken — where a source that declares nothing refuses any change at all.
#[test]
fn an_added_column_is_accepted_and_reported_rather_than_refused() {
    let (dir, app) = fixture("region,revenue\nn,1.5\ns,2.5\n");
    let app = Arc::new(app.unwrap());
    let (mut viewer, _) = AppSession::open(Arc::clone(&app));
    viewer.full_views();

    std::fs::write(
        dir.path().join("sales.csv"),
        "channel,region,revenue\nweb,n,10.0\nshop,s,20.0\n",
    )
    .unwrap();
    let reading = read(
        &app,
        &versions_of(&app),
        RefreshOutcome::Force,
        |_| true,
        builder,
    );
    assert!(reading.failed().next().is_none(), "{:?}", reading.sources);
    let (_, outcome) = &reading.sources[0];
    let SourceRefresh::Reloaded { undeclared, .. } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(undeclared, &vec!["channel".to_string()]);
    assert!(
        outcome
            .to_string()
            .ends_with("; dropped 1 undeclared column(s): channel"),
        "{outcome}"
    );

    let next = Arc::new(app.with_sources(&reading).unwrap().expect("new rows"));
    assert_eq!(
        sales_schema(&next),
        declared(),
        "the added column reached the app"
    );
    assert_eq!(next.sources[0].undeclared, vec!["channel".to_string()]);
    viewer.rebase(Arc::clone(&next)).unwrap();
    let total = viewer
        .session()
        .get("total")
        .unwrap()
        .value()
        .and_then(Value::as_float);
    assert_eq!(total, Some(30.0));
}

/// Exit criterion 4: the data the app compiles against already breaks its declaration, so the
/// compile — which is `dagpane check` — fails, naming the column.
#[test]
fn a_declaration_the_data_already_violates_fails_the_compile() {
    let (_dir, app) = fixture("region,units\nn,3\n");
    let error = app.expect_err("a compile over data its declaration refuses");
    assert!(matches!(error, ManifestError::Source { ref name, .. } if name == "sales"));
    assert!(
        error.to_string().contains(
            "column `revenue` is missing — declared float; the source has 2 columns: region: \
             text, units: int"
        ),
        "{error}"
    );
}

/// What a declaration is for, past the exit criteria: the app sees the declared columns in
/// the declared order whatever order a read has them in, and a CSV whose `revenue` happens to
/// be whole numbers — inferred as `int` — is read as the floats it was declared.
#[test]
fn a_read_is_put_in_declared_order_and_whole_numbers_are_read_as_declared_floats() {
    let (dir, app) = fixture("revenue,region,note\n3,n,\n4,s,\n");
    let app = app.unwrap();
    assert_eq!(sales_schema(&app), declared());
    assert_eq!(app.sources[0].undeclared, vec!["note".to_string()]);
    let mut session = Session::new(app.graph.clone());
    session.refresh();
    assert_eq!(total(&session), 7.0);

    std::fs::write(dir.path().join("sales.csv"), "region,revenue\nn,0.5\n").unwrap();
    let result = refresh(
        &app,
        &mut session,
        &versions_of(&app),
        RefreshOutcome::Force,
        builder,
    );
    assert!(result.complete(), "{:?}", result.sources);
    assert_eq!(total(&session), 0.5);
}

/// The declaration is the app's, so a host that supplies its own rows — a browser, a test —
/// is held to it the same as a file.
#[test]
fn rows_a_host_supplies_are_held_to_the_declaration_too() {
    let manifest = dagpane_app::manifest::parse(MANIFEST).unwrap();
    let supplied = |csv: &str| -> BTreeMap<String, Arc<dyn Source>> {
        BTreeMap::from([(
            "sales".to_string(),
            Arc::new(BytesSource::new("sales", FileFormat::Csv, csv)) as Arc<dyn Source>,
        )])
    };
    let renderers = BTreeMap::new();
    let ok = supplied("region,revenue,extra\nn,1.0,x\n");
    let app = dagpane_app::compile_with(
        &manifest,
        dagpane_app::Sources::Bound {
            sources: &ok,
            renderers: &renderers,
        },
    )
    .unwrap();
    assert_eq!(sales_schema(&app), declared());

    let bad = supplied("region\nn\n");
    let error = dagpane_app::compile_with(
        &manifest,
        dagpane_app::Sources::Bound {
            sources: &bad,
            renderers: &renderers,
        },
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("column `revenue` is missing"),
        "{error}"
    );
}

/// A column declared twice is the manifest's mistake, found before anything is read — here
/// the file does not even exist.
#[test]
fn a_column_declared_twice_is_refused_before_the_source_is_read() {
    let manifest = MANIFEST.replace("name = \"revenue\"", "name = \"region\"");
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("app.toml"), manifest).unwrap();
    let error = dagpane_app::load(&dir.path().join("app.toml")).unwrap_err();
    assert_eq!(
        error.to_string(),
        "source `sales`: column `region` is declared twice"
    );

    let unknown = MANIFEST.replace("type = \"float\"", "type = \"money\"");
    std::fs::write(dir.path().join("app.toml"), unknown).unwrap();
    let error = dagpane_app::load(&dir.path().join("app.toml")).unwrap_err();
    assert!(matches!(error, ManifestError::Parse(_)), "{error}");
}

/// An `order_by` on a declared source names declared columns, once each: the key has to be in
/// every frame every later read hands over, and only the declared columns are.
#[test]
fn an_order_by_outside_the_declaration_or_naming_a_column_twice_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("sales.csv"),
        "region,revenue,channel\nn,1.5,web\n",
    )
    .unwrap();
    let load = |key: &str| {
        let manifest = MANIFEST.replace(
            "csv = \"sales.csv\"\n",
            &format!("csv = \"sales.csv\"\norder_by = {key}\n"),
        );
        std::fs::write(dir.path().join("app.toml"), manifest).unwrap();
        dagpane_app::load(&dir.path().join("app.toml"))
    };

    assert_eq!(
        load(r#"["channel"]"#).unwrap_err().to_string(),
        "source `sales`: `order_by` names `channel`, which is not one of its declared columns"
    );
    assert_eq!(
        load(r#"["region", "region"]"#).unwrap_err().to_string(),
        "source `sales`: `order_by` names `region` twice"
    );
    let app = load(r#"["region", "revenue"]"#).unwrap();
    assert_eq!(app.sources[0].order_by, ["region", "revenue"]);
}

/// The page compiles its half from the manifest the server re-emits and the columns the server
/// read, with no rows. A declaration has to survive the first and pass over the second.
#[test]
fn a_declaration_survives_the_manifest_the_page_compiles() {
    let manifest = dagpane_app::manifest::parse(MANIFEST).unwrap();
    let text = toml::to_string(&manifest).unwrap();
    assert!(text.contains("[[source.column]]"), "{text}");
    let again = dagpane_app::manifest::parse(&text).unwrap();
    let columns: Vec<(String, ColumnType)> = again.source[0]
        .column
        .iter()
        .map(|c| (c.name.clone(), c.ty))
        .collect();
    assert_eq!(columns, declared());

    let schema: BTreeMap<String, Arc<dyn Source>> = BTreeMap::from([(
        "sales".to_string(),
        Arc::new(SchemaSource::new("sales", declared())) as Arc<dyn Source>,
    )]);
    let renderers = BTreeMap::new();
    let page = dagpane_app::compile_with(
        &again,
        dagpane_app::Sources::Bound {
            sources: &schema,
            renderers: &renderers,
        },
    )
    .unwrap();
    assert_eq!(sales_schema(&page), declared());

    // A manifest that declares nothing re-emits as it always did, byte for byte.
    let plain = dagpane_app::manifest::parse(
        "[app]\ntitle = \"t\"\n[[source]]\nname = \"s\"\ncsv = \"s.csv\"\n",
    )
    .unwrap();
    assert!(!toml::to_string(&plain).unwrap().contains("column"));
}

/// A Parquet source that declares its columns and names no `columns` reads only the declared
/// ones: a column it does not declare is never read, so one the reader would refuse — a list,
/// here — no longer refuses the file.
#[cfg(feature = "parquet")]
mod parquet_reads {
    use super::*;
    use arrow_array::builder::{ListBuilder, StringBuilder};
    use arrow_array::{ArrayRef, Float64Array, RecordBatch, StringArray};
    use parquet::arrow::ArrowWriter;

    fn file(dir: &std::path::Path, with_revenue: bool) {
        let mut tags = ListBuilder::new(StringBuilder::new());
        for _ in 0..2 {
            tags.values().append_value("a");
            tags.append(true);
        }
        let mut columns: Vec<(&str, ArrayRef)> = vec![
            ("tags", Arc::new(tags.finish()) as ArrayRef),
            (
                "region",
                Arc::new(StringArray::from(vec!["n", "s"])) as ArrayRef,
            ),
        ];
        if with_revenue {
            columns.push((
                "revenue",
                Arc::new(Float64Array::from(vec![1.5, 2.5])) as ArrayRef,
            ));
        }
        let batch = RecordBatch::try_from_iter(columns).unwrap();
        let mut out = Vec::new();
        let mut w = ArrowWriter::try_new(&mut out, batch.schema(), None).unwrap();
        w.write(&batch).unwrap();
        w.close().unwrap();
        std::fs::write(dir.join("sales.parquet"), out).unwrap();
    }

    fn compiled(dir: &std::path::Path, columns: &str) -> Result<App, ManifestError> {
        let manifest = MANIFEST.replace(
            "csv = \"sales.csv\"",
            &format!("file = {{ path = \"sales.parquet\"{columns} }}"),
        );
        std::fs::write(dir.join("app.toml"), manifest).unwrap();
        dagpane_app::load(&dir.join("app.toml"))
    }

    #[test]
    fn a_declared_parquet_source_reads_only_its_declared_columns() {
        let dir = tempfile::tempdir().unwrap();
        file(dir.path(), true);
        let app = compiled(dir.path(), "").unwrap();
        assert_eq!(sales_schema(&app), declared());
        // Never read, so never dropped either: nothing to report.
        assert!(app.sources[0].undeclared.is_empty());
        let mut session = Session::new(app.graph.clone());
        session.refresh();
        assert_eq!(total(&session), 4.0);

        // Without the declaration the list column refuses the file: the case this replaces.
        let plain = MANIFEST
            .split("[[source.column]]")
            .next()
            .unwrap()
            .replace("csv = \"sales.csv\"", "file = { path = \"sales.parquet\" }");
        std::fs::write(dir.path().join("plain.toml"), plain).unwrap();
        assert!(dagpane_app::load(&dir.path().join("plain.toml")).is_err());
    }

    #[test]
    fn a_declared_column_the_file_lacks_or_columns_leaves_out_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        file(dir.path(), false);
        let error = compiled(dir.path(), "").unwrap_err().to_string();
        assert!(error.contains("`revenue`"), "{error}");

        file(dir.path(), true);
        let error = compiled(dir.path(), ", columns = [\"region\"]")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("`revenue` is declared, and `columns` leaves it out"),
            "{error}"
        );
        // Naming every declared column is enough.
        let app = compiled(dir.path(), ", columns = [\"region\", \"revenue\"]").unwrap();
        assert_eq!(sales_schema(&app), declared());
    }
}

/// A CSV column declared `text` is read as written, so a column of zip codes keeps its leading
/// zeros — on the compile and on every refresh — rather than being inferred as integers and
/// refused, or worse, read as `1234`.
#[test]
fn a_csv_column_declared_text_keeps_its_leading_zeros() {
    let manifest = MANIFEST.replace("name = \"region\"", "name = \"zip\"");
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("app.toml"), manifest).unwrap();
    std::fs::write(
        dir.path().join("sales.csv"),
        "zip,revenue\n01234,1.5\n00042,2\n",
    )
    .unwrap();
    let app = dagpane_app::load(&dir.path().join("app.toml")).unwrap();
    fn frame(app: &App) -> &dyn dagpane_core::frame::Frame {
        let id = app.graph.id("sales").unwrap();
        app.graph
            .initial(id)
            .and_then(|v| v.value())
            .and_then(Value::as_frame)
            .unwrap()
    }
    assert_eq!(
        frame(&app).schema()[0],
        ("zip".to_string(), ColumnType::Text)
    );
    assert_eq!(frame(&app).value_at(0, 0).as_text(), Some("01234"));

    std::fs::write(dir.path().join("sales.csv"), "zip,revenue\n00007,3.5\n").unwrap();
    let reading = read(
        &app,
        &versions_of(&app),
        RefreshOutcome::Force,
        |_| true,
        builder,
    );
    assert!(reading.failed().next().is_none(), "{:?}", reading.sources);
    let next = app.with_sources(&reading).unwrap().expect("new rows");
    assert_eq!(frame(&next).value_at(0, 0).as_text(), Some("00007"));
}
