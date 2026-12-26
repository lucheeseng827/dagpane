//! The same app answers with the same bytes on every machine.
//!
//! `same/app.toml` over `same/rows.csv` gives `same/init.json` when it opens and `same/patch.json`
//! when its control moves. This compares them on the architecture the tests run on, of which CI has
//! two, and `smoke.mjs` compares what the module says in a WebAssembly engine with the same files:
//! an app that is split between a server and a page has one answer, and so has one served by an
//! x86-64 host and an arm64 one. `same/charts.toml` is held to `charts.init.json` and
//! `charts.patch.json` in the same way: one pane of every kind of chart.
//!
//! The files are what the engine said on x86-64, read through by a person. To write them again after
//! a change that is meant to move them, and then read what moved:
//!
//! ```text
//! DAGPANE_WRITE_SAME=1 cargo test -p dagpane-wasm --test same
//! ```

use std::path::Path;

use dagpane_wasm::open_json;

/// What moves the app's one control. `smoke.mjs` sends the same.
const SET: &str = r#"{"type":"set","seq":1,"values":{"rate":{"kind":"float","v":0.7}}}"#;

#[test]
fn an_app_answers_with_the_bytes_written_down() {
    answers_with(["app.toml", "rows.csv", "init.json", "patch.json"]);
}

#[test]
fn every_chart_answers_with_the_bytes_written_down() {
    answers_with([
        "charts.toml",
        "charts.csv",
        "charts.init.json",
        "charts.patch.json",
    ]);
}

fn answers_with([manifest, rows, opened, moved]: [&str; 4]) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/same");
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
    let config = serde_json::json!({
        "manifest": read(manifest),
        "sources": { "rows": read(rows) },
    });
    let (engine, init) = open_json(&config.to_string());
    let patch = engine.unwrap_or_else(|| panic!("{init}")).handle(SET);
    for (name, said) in [(opened, init), (moved, patch)] {
        if std::env::var_os("DAGPANE_WRITE_SAME").is_some() {
            std::fs::write(dir.join(name), format!("{said}\n")).unwrap();
        }
        assert_eq!(said, read(name).trim_end(), "{name}");
    }
}
