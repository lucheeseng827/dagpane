//! A source whose first read fails — `SAAS-DESIGN.md` §9's B1, the case with no last good value
//! to show: *"a source whose first fetch ever fails renders 'never loaded' with no value and no
//! spinner."*
//!
//! The app is compiled without its rows when, and only when, two things stand in for them: a
//! declaration to check the app against, and a schedule to read it again. Without either, a
//! first read that fails fails the compile, as it always has; and a source configured in a way
//! no retry can fix fails it whatever it declares.

use std::collections::BTreeMap;
use std::sync::Arc;

use dagpane_app::refresh::{read, RefreshOutcome};
use dagpane_app::{
    compile_with, manifest, App, AppSession, ManifestError, Source, SourceError, Sources,
};
use dagpane_core::frame::{Frame, FrameBuilder, TableBuilder};
use dagpane_core::{ColumnType, Value};

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

/// `refresh` and `declare` say whether the source has a schedule and a declaration.
fn manifest(refresh: bool, declare: bool) -> String {
    let every = if refresh { "refresh_secs = 60" } else { "" };
    let columns = if declare {
        "[[source.column]]\nname = \"region\"\ntype = \"text\"\n\n\
         [[source.column]]\nname = \"revenue\"\ntype = \"float\"\n"
    } else {
        ""
    };
    format!(
        r#"
[app]
title = "Unread"

[[source]]
name = "sales"
csv = "sales.csv"
{every}

{columns}

[[cell]]
name = "total"
from = "sales"
[[cell.step]]
group_by = {{ agg = [{{ column = "revenue", agg = "sum", as = "t" }}] }}
[[cell.step]]
scalar = {{ column = "t" }}

[[pane]]
cell = "total"
metric = {{ label = "Revenue" }}
"#
    )
}

/// A source that fails with `error` until it is handed rows, and then reads them.
#[derive(Debug)]
struct Failing {
    error: SourceError,
    rows: std::sync::Mutex<Option<String>>,
}

impl Failing {
    fn new(error: SourceError) -> Arc<Failing> {
        Arc::new(Failing {
            error,
            rows: std::sync::Mutex::new(None),
        })
    }

    fn rows(&self) -> Option<dagpane_app::BytesSource> {
        self.rows.lock().unwrap().clone().map(|text| {
            dagpane_app::BytesSource::new("sales.csv", dagpane_app::FileFormat::Csv, text)
        })
    }
}

impl Source for Failing {
    fn describe(&self) -> String {
        "https://reports.internal.example/sales.csv".to_string()
    }
    fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
        self.rows().map_or(Err(self.error.clone()), |r| r.schema())
    }
    fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
        self.rows()
            .map_or(Err(self.error.clone()), |r| r.load(into))
    }
    fn version(&self) -> Result<dagpane_app::Version, SourceError> {
        self.rows().map_or(Err(self.error.clone()), |r| r.version())
    }
}

fn unreachable() -> SourceError {
    SourceError::Unreachable {
        source: "https://reports.internal.example/sales.csv".to_string(),
        reason: "connection refused".to_string(),
    }
}

fn compile(text: &str, source: &Arc<Failing>) -> Result<App, ManifestError> {
    let sources: BTreeMap<String, Arc<dyn Source>> =
        BTreeMap::from([("sales".to_string(), Arc::clone(source) as Arc<dyn Source>)]);
    compile_with(
        &manifest::parse(text).unwrap(),
        Sources::Bound {
            sources: &sources,
            renderers: &BTreeMap::new(),
        },
    )
}

#[test]
fn a_scheduled_declared_source_that_cannot_be_read_compiles_with_no_value_below_it() {
    let source = Failing::new(unreachable());
    let app = Arc::new(compile(&manifest(true, true), &source).expect("it compiles"));
    let bound = &app.sources[0];
    assert!(
        matches!(bound.unread, Some(SourceError::Unreachable { .. })),
        "{:?}",
        bound.unread
    );

    // No value below it — not a zero, not an empty table's sum.
    let (session, _) = AppSession::open(Arc::clone(&app));
    let total = session.session().get("total").unwrap();
    assert_eq!(
        total.value().and_then(Value::as_float),
        None,
        "a source never read showed a number: {total:?}"
    );

    // Its schedule reads it as soon as it can be read: the first check is never "unchanged".
    *source.rows.lock().unwrap() = Some("region,revenue\nnorth,10\nsouth,32.5\n".to_string());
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
    assert!(next.sources[0].unread.is_none(), "it has rows now");
    let (session, _) = AppSession::open(next);
    assert_eq!(
        session
            .session()
            .get("total")
            .unwrap()
            .value()
            .and_then(Value::as_float),
        Some(42.5)
    );
}

#[test]
fn without_a_schedule_or_a_declaration_a_first_read_that_fails_fails_the_compile() {
    for (refresh, declare) in [(false, true), (true, false), (false, false)] {
        let error = compile(&manifest(refresh, declare), &Failing::new(unreachable()))
            .expect_err("compiled with rows it never read");
        assert!(
            matches!(error, ManifestError::Source { ref name, .. } if name == "sales"),
            "refresh {refresh}, declare {declare}: {error}"
        );
    }
}

#[test]
fn a_source_no_retry_can_fix_fails_the_compile_whatever_it_declares() {
    let misconfigured = Failing::new(SourceError::Misconfigured {
        source: "sales.xyz".to_string(),
        reason: "no reader for this format".to_string(),
    });
    let error = compile(&manifest(true, true), &misconfigured).expect_err("compiled");
    assert!(
        error.to_string().contains("no reader for this format"),
        "{error}"
    );

    // An answer it could not read is the far end's to fix, and waits like an unreachable one.
    let unreadable = Failing::new(SourceError::Unreadable {
        source: "sales.csv".to_string(),
        reason: "status 503".to_string(),
    });
    let app = compile(&manifest(true, true), &unreadable).expect("it waits");
    assert!(matches!(
        app.sources[0].unread,
        Some(SourceError::Unreadable { .. })
    ));
}
