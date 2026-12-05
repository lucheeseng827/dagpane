//! What an append costs, by size — the measurement ADR-0013 decides on (ROADMAP.md item 8,
//! "Appends, measured and decided").
//!
//! `examples/apps/21-orders-churn.toml` over its orders repeated to 20 thousand, 200 thousand and
//! a million rows, with one viewer open. Each case appends a tail — 1 row, then 100 — and takes
//! the path a scheduled refresh takes, timing its three parts apart, because each option the ADR
//! weighs removes a different one:
//!
//! * **read** — `refresh::read`: the file parsed into a frame, held to its shape. What reading
//!   only the tail would shrink.
//! * **weigh** — `App::with_sources`: the new frame's columns digested and the new graph built.
//!   What digests taken in row chunks would shrink.
//! * **pass** — `AppSession::rebase`: every cell the new rows reach, run. What folding only the
//!   tail into mergeable aggregates would shrink.
//!
//! Ignored by default: it is a measurement, not a check, and a million rows is a minute in a
//! debug build. In release, from the module root:
//!
//! ```text
//! cargo test --release -p dagpane-app --test appends -- --ignored --nocapture
//! APPENDS_SIZES=20000,200000 cargo test --release -p dagpane-app --test appends -- --ignored --nocapture
//! ```
//!
//! Each figure is the median of `APPENDS_REPEATS` runs (default 3), each on a fresh app.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dagpane_app::refresh::{read, RefreshOutcome};
use dagpane_app::AppSession;

fn examples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

/// The committed orders, header apart, as lines: the rows every size is made of.
fn base() -> (String, Vec<String>) {
    let text = std::fs::read_to_string(examples().join("data/orders.csv")).unwrap();
    let mut lines = text.lines().map(str::to_string);
    let header = lines.next().unwrap();
    (header, lines.collect())
}

/// Row `i` of an orders file of any size: the committed row `i % 20,000`, under order id `i + 1`.
fn row(base: &[String], i: usize) -> String {
    let line = &base[i % base.len()];
    let rest = line.split_once(',').unwrap().1;
    format!("{},{rest}\n", i + 1)
}

fn write(path: &Path, header: &str, base: &[String], rows: usize) {
    let mut text = String::with_capacity(rows * 72);
    text.push_str(header);
    text.push('\n');
    for i in 0..rows {
        text.push_str(&row(base, i));
    }
    std::fs::write(path, text).unwrap();
}

struct Cost {
    read: Duration,
    weigh: Duration,
    pass: Duration,
    cells: usize,
    panes: usize,
}

/// One append of `tail` rows to a file of `rows`, timed in its three parts.
fn append(header: &str, base: &[String], rows: usize, tail: usize) -> Cost {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("apps")).unwrap();
    std::fs::create_dir(dir.path().join("data")).unwrap();
    std::fs::copy(
        examples().join("apps/21-orders-churn.toml"),
        dir.path().join("apps/21-orders-churn.toml"),
    )
    .unwrap();
    let data = dir.path().join("data/orders.csv");
    write(&data, header, base, rows);
    let app = Arc::new(dagpane_app::load(&dir.path().join("apps/21-orders-churn.toml")).unwrap());
    let (mut session, _) = AppSession::open(Arc::clone(&app));
    write(&data, header, base, rows + tail);

    let versions = app
        .sources
        .iter()
        .map(|b| (b.cell.clone(), b.loaded_version))
        .collect();
    let started = Instant::now();
    let reading = read(
        &app,
        &versions,
        RefreshOutcome::Force,
        |_| true,
        dagpane_app::source_builder,
    );
    let read_done = Instant::now();
    let next = app.with_sources(&reading).unwrap().expect("new rows");
    let weighed = Instant::now();
    let (trace, panes) = session.rebase(Arc::new(next)).unwrap();
    let passed = Instant::now();
    Cost {
        read: read_done - started,
        weigh: weighed - read_done,
        pass: passed - weighed,
        cells: trace.evaluated(),
        panes: panes.len(),
    }
}

fn median(mut runs: Vec<Duration>) -> Duration {
    runs.sort();
    runs[runs.len() / 2]
}

fn ms(d: Duration) -> String {
    format!("{:.1}", d.as_secs_f64() * 1000.0)
}

#[test]
#[ignore = "a measurement: run in release with --ignored --nocapture"]
fn what_an_append_costs_by_size() {
    let sizes: Vec<usize> = std::env::var("APPENDS_SIZES")
        .map(|s| s.split(',').map(|n| n.trim().parse().unwrap()).collect())
        .unwrap_or_else(|_| vec![20_000, 200_000, 1_000_000]);
    let repeats: usize = std::env::var("APPENDS_REPEATS")
        .map(|s| s.parse().unwrap())
        .unwrap_or(3);
    let (header, base) = base();

    println!(
        "\n{:>9} {:>5} {:>9} {:>9} {:>9} {:>9} {:>6} {:>6}",
        "rows", "tail", "read ms", "weigh ms", "pass ms", "total ms", "cells", "panes"
    );
    for &rows in &sizes {
        for tail in [1, 100] {
            let runs: Vec<Cost> = (0..repeats)
                .map(|_| append(&header, &base, rows, tail))
                .collect();
            let (cells, panes) = (runs[0].cells, runs[0].panes);
            let read = median(runs.iter().map(|c| c.read).collect());
            let weigh = median(runs.iter().map(|c| c.weigh).collect());
            let pass = median(runs.iter().map(|c| c.pass).collect());
            println!(
                "{rows:>9} {tail:>5} {:>9} {:>9} {:>9} {:>9} {cells:>6} {panes:>6}",
                ms(read),
                ms(weigh),
                ms(pass),
                ms(read + weigh + pass)
            );
        }
    }
}
