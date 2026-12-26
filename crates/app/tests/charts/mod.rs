//! What every chart test starts from: a `chart` over a CSV, compiled and opened as a page would
//! open it.

// Each test file uses some of these.
#![allow(dead_code)]

use std::sync::Arc;

use dagpane_app::{compile, manifest, App, AppSession, ChartView, View};

/// One pane showing `chart` over the rows of `csv`, compiled. The `Err` is what `dagpane check`
/// prints.
pub fn compiled(chart: &str, csv: &str) -> Result<Arc<App>, String> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("rows.csv"), csv).unwrap();
    let text = format!(
        "[app]\ntitle = \"Chart\"\n\n[[source]]\nname = \"rows\"\ncsv = \"rows.csv\"\n\n\
         [[pane]]\ncell = \"rows\"\nid = \"shown\"\nchart = {chart}\n"
    );
    let manifest = manifest::parse(&text).map_err(|e| e.to_string())?;
    compile(&manifest, dir.path())
        .map(Arc::new)
        .map_err(|e| e.to_string())
}

/// What the page is sent for `chart` over the rows of `csv`: the view, or the sentence of a refusal
/// — of the manifest, or in place of the chart.
pub fn view(chart: &str, csv: &str) -> Result<ChartView, String> {
    let (mut session, _) = AppSession::open(compiled(chart, csv)?);
    match session.full_views().remove(0).view {
        View::Chart(view) => Ok(view),
        View::Error { message, cause } => {
            assert_eq!(cause, "rows", "the error names the cell it came from");
            Err(message)
        }
        other => panic!("a chart pane is a chart or an error, not {other:?}"),
    }
}

/// [`view`] as the bytes a browser is sent.
pub fn sent(chart: &str, csv: &str) -> String {
    serde_json::to_string(&View::Chart(view(chart, csv).unwrap())).unwrap()
}
