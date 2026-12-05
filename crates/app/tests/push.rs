//! A `push` source in a manifest — `SAAS-DESIGN.md` §9's B2, the part that is the app's: a
//! window an application appends batches to, bounded by `window` and `max_rows`, read by the
//! same refresh every other source is. The ingest that appends is the caller's; this is what it
//! appends to.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use dagpane_app::refresh::{read, RefreshOutcome};
use dagpane_app::{compile, manifest, App, AppSession, ManifestError, PushRefused};
use dagpane_core::frame::{Frame, FrameBuilder, TableBuilder};
use dagpane_core::{Column, Table, Value};

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

fn app(source: &str) -> Result<App, ManifestError> {
    let text = format!(
        r#"
[app]
title = "Live orders"

{source}

[[cell]]
name = "total"
from = "orders"
[[cell.step]]
group_by = {{ agg = [{{ column = "amount", agg = "sum", as = "t" }}] }}
[[cell.step]]
scalar = {{ column = "t" }}

[[pane]]
cell = "total"
metric = {{ label = "Total" }}
"#
    );
    compile(&manifest::parse(&text).unwrap(), std::path::Path::new("."))
}

const COLUMNS: &str = r#"
[[source.column]]
name = "region"
type = "text"

[[source.column]]
name = "amount"
type = "float"
"#;

fn orders(push: &str) -> String {
    format!("[[source]]\nname = \"orders\"\npush = {push}\n{COLUMNS}")
}

fn rows(pairs: &[(&str, f64)]) -> Arc<dyn Frame> {
    Arc::new(
        Table::new(vec![
            Column::text(
                "region",
                pairs.iter().map(|(r, _)| Some(r.to_string())).collect(),
            ),
            Column::float("amount", pairs.iter().map(|(_, a)| Some(*a)).collect()),
        ])
        .unwrap(),
    )
}

fn total(app: &Arc<App>) -> Option<f64> {
    let (session, _) = AppSession::open(Arc::clone(app));
    session
        .session()
        .get("total")
        .unwrap()
        .value()
        .and_then(Value::as_float)
}

#[test]
fn a_pushed_source_starts_empty_and_its_batches_arrive_through_a_refresh() {
    let app = Arc::new(
        app(&orders(
            r#"{ window = "24h", max_rows = 100, coalesce = "2s" }"#,
        ))
        .unwrap(),
    );
    let bound = &app.sources[0];
    assert_eq!(bound.refresh_secs, Some(2), "checked every `coalesce`");
    // Empty, and that is rows: a table of no orders in the declared columns, not a source that
    // never loaded.
    assert!(bound.unread.is_none());
    let id = app.graph.id("orders").unwrap();
    let held = app
        .graph
        .initial(id)
        .and_then(|outcome| outcome.value())
        .and_then(Value::as_frame)
        .expect("a table");
    assert_eq!(held.rows(), 0);
    assert_eq!(
        held.schema(),
        vec![
            ("region".to_string(), dagpane_core::ColumnType::Text),
            ("amount".to_string(), dagpane_core::ColumnType::Float),
        ]
    );

    let window = app.push("orders").expect("its window");
    assert_eq!(window.max_rows(), 100);
    assert_eq!(window.span(), Duration::from_secs(24 * 60 * 60));
    window
        .append(
            "b1",
            rows(&[("north", 10.0), ("south", 5.5)]),
            SystemTime::now(),
        )
        .unwrap();

    let previous = app
        .sources
        .iter()
        .map(|b| (b.cell.clone(), b.loaded_version))
        .collect();
    let reading = read(
        &app,
        &previous,
        RefreshOutcome::IfChanged,
        |_| true,
        builder,
    );
    assert!(reading.sources[0].1.reloaded(), "{:?}", reading.sources);
    let next = Arc::new(app.with_sources(&reading).unwrap().expect("new rows"));
    assert_eq!(total(&next), Some(15.5));
    // The next app over these rows holds the same window: a batch through either lands once.
    assert!(Arc::ptr_eq(
        next.push("orders").unwrap(),
        app.push("orders").unwrap()
    ));
    let refused = next
        .push("orders")
        .unwrap()
        .append("b1", rows(&[("north", 99.0)]), SystemTime::now())
        .unwrap_err();
    assert!(matches!(refused, PushRefused::Conflict { .. }), "{refused}");
}

#[test]
fn a_pushed_source_is_refused_without_its_bounds_or_its_columns() {
    let refused = |source: String, says: &str| {
        let error = app(&source).expect_err("compiled");
        assert!(error.to_string().contains(says), "{error}");
    };
    // No declaration: nothing says what a batch must hold.
    refused(
        r#"[[source]]
name = "orders"
push = { window = "24h", max_rows = 100 }"#
            .to_string(),
        "declares its columns",
    );
    // A window's order is its batches'; a sort belongs in a cell.
    refused(
        orders(r#"{ window = "24h", max_rows = 100 }"#)
            .replace("push = ", "order_by = [\"region\"]\npush = "),
        "a pushed source cannot name `order_by`",
    );
    // Both bounds are required, with no default to forget.
    let no_cap = orders(r#"{ window = "24h" }"#);
    assert!(manifest::parse(&format!("[app]\ntitle = \"x\"\n{no_cap}")).is_err());
    refused(
        orders(r#"{ window = "24h", max_rows = 0 }"#),
        "no batch could ever land",
    );
    refused(
        orders(r#"{ window = "a day", max_rows = 100 }"#),
        "`window`: \"a day\" is not a span",
    );
    refused(
        orders(r#"{ window = "24h", max_rows = 100, coalesce = "0s" }"#),
        "`coalesce`",
    );
    // A unit that is no unit, however many bytes its last character is, and a span longer
    // than can be counted: refused by name, never a panic.
    for (window, says) in [
        ("24ñ", "`window`: \"24ñ\" is not a span"),
        ("5秒", "`window`: \"5秒\" is not a span"),
        ("", "`window`: \"\" is not a span"),
        (
            "4611686018427387904d",
            "`window`: \"4611686018427387904d\" is longer than a span can be",
        ),
    ] {
        refused(
            orders(&format!(r#"{{ window = "{window}", max_rows = 100 }}"#)),
            says,
        );
    }
    refused(
        orders(r#"{ window = "24h", max_rows = 100, coalesce = "2d" }"#),
        "`coalesce` is \"2d\", and a pushed source is brought up to date at least daily",
    );
    // A window is a live page's, never a history: seven days at most, however it is written.
    for window in ["8d", "169h", "10081m", "604801s", "365d"] {
        refused(
            orders(&format!(r#"{{ window = "{window}", max_rows = 100 }}"#)),
            &format!("`window` is \"{window}\", and a pushed source holds at most seven days"),
        );
    }
    for window in ["7d", "168h", "10080m", "604800s"] {
        assert!(
            app(&orders(&format!(
                r#"{{ window = "{window}", max_rows = 100 }}"#
            )))
            .is_ok(),
            "{window} is seven days, and allowed"
        );
    }
    assert!(app(&orders(
        r#"{ window = "7d", max_rows = 100, coalesce = "1d" }"#
    ))
    .is_ok());
    // Its schedule is `coalesce`, and it is one kind of source.
    refused(
        format!(
            "[[source]]\nname = \"orders\"\npush = {{ window = \"1h\", max_rows = 10 }}\n\
             refresh_secs = 5\n{COLUMNS}"
        ),
        "`refresh_secs` does not apply",
    );
    refused(
        format!(
            "[[source]]\nname = \"orders\"\ncsv = \"orders.csv\"\npush = {{ window = \"1h\", \
             max_rows = 10 }}\n{COLUMNS}"
        ),
        "push",
    );
}

/// The push example in `docs/CUSTOMISING.md` compiles, with the bounds it shows — a reader
/// copies it.
#[test]
fn the_documented_push_example_compiles() {
    let doc = include_str!("../../../docs/CUSTOMISING.md");
    let example = doc
        .split("```toml")
        .map(|block| block.split("```").next().unwrap_or(""))
        .find(|block| block.contains("push = {"))
        .expect("CUSTOMISING.md shows a push source");
    let text = format!("[app]\ntitle = \"x\"\n{example}");
    let app = compile(
        &manifest::parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}")),
        std::path::Path::new("."),
    )
    .unwrap_or_else(|e| panic!("{e}\n{text}"));
    let window = app.push("orders").expect("a pushed source");
    assert_eq!(window.max_rows(), 100_000);
    assert_eq!(window.span(), Duration::from_secs(24 * 60 * 60));
    assert_eq!(app.sources[0].refresh_secs, Some(5));
}
