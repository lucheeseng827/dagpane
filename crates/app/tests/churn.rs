//! What an open page costs when the data under it keeps changing (ROADMAP.md item 8).
//!
//! `examples/apps/21-orders-churn.toml` over `examples/data/orders.csv` (20,000 orders, made by
//! `examples/tools/generate_data.py`), one viewer open with the floor at its default of 400.
//! Each case rewrites the file the way an upstream team does, then takes the path a scheduled
//! refresh takes — `refresh::read` → `App::with_sources` → `AppSession::rebase` — and counts the
//! cells whose compute ran and the panes sent. The counts are the claim, so they are asserted:
//! a change to the engine that moves one fails here, and the roadmap's figures move with it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dagpane_app::refresh::{read, RefreshOutcome, SourceRefresh};
use dagpane_app::{App, AppSession};
fn examples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

/// The orders file as rows of fields, header first. No field in it is quoted.
type Rows = Vec<Vec<String>>;

fn parse(text: &str) -> Rows {
    text.lines()
        .map(|l| l.split(',').map(str::to_string).collect())
        .collect()
}

fn render(rows: &Rows) -> String {
    let mut out = String::new();
    for r in rows {
        out.push_str(&r.join(","));
        out.push('\n');
    }
    out
}

fn col(rows: &Rows, name: &str) -> usize {
    rows[0].iter().position(|c| c == name).unwrap()
}

/// What one rewrite cost the open page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cost {
    /// Cells whose compute ran.
    cells: usize,
    /// Panes sent to the viewer.
    panes: usize,
    /// Whether the refresh was refused (the app kept its rows).
    refused: bool,
}

/// The app over a copy of the orders this case can rewrite, and a viewer open on it — with
/// `order_by = ["order_id"]` on the source when `ordered`.
fn open(ordered: bool) -> (tempfile::TempDir, Arc<App>, AppSession, Rows) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("apps")).unwrap();
    std::fs::create_dir(dir.path().join("data")).unwrap();
    let manifest = std::fs::read_to_string(examples().join("apps/21-orders-churn.toml")).unwrap();
    let csv = "csv = \"../data/orders.csv\"\n";
    assert!(manifest.contains(csv));
    let manifest = if ordered {
        manifest.replace(csv, &format!("{csv}order_by = [\"order_id\"]\n"))
    } else {
        manifest
    };
    std::fs::write(dir.path().join("apps/21-orders-churn.toml"), manifest).unwrap();
    let text = std::fs::read_to_string(examples().join("data/orders.csv")).unwrap();
    std::fs::write(dir.path().join("data/orders.csv"), &text).unwrap();
    let app = Arc::new(dagpane_app::load(&dir.path().join("apps/21-orders-churn.toml")).unwrap());
    let (session, _) = AppSession::open(Arc::clone(&app));
    (dir, app, session, parse(&text))
}

/// Rewrite the orders with `change`, refresh, and report what the open page paid.
fn churn(change: impl FnOnce(&mut Rows)) -> Cost {
    churn_over(false, change).0
}

/// As [`churn`], over the app with or without `order_by` on its source, and whether the
/// refresh built a new graph at all — it does not when every row it read is one the app holds.
fn churn_over(ordered: bool, change: impl FnOnce(&mut Rows)) -> (Cost, bool) {
    let (dir, app, mut session, mut rows) = open(ordered);
    change(&mut rows);
    std::fs::write(dir.path().join("data/orders.csv"), render(&rows)).unwrap();

    let versions = app
        .sources
        .iter()
        .map(|b| (b.cell.clone(), b.loaded_version))
        .collect();
    // The builder a server refresh uses, so the counts are the ones a deployed page pays.
    let reading = read(
        &app,
        &versions,
        RefreshOutcome::Force,
        |_| true,
        dagpane_app::source_builder,
    );
    let refused = reading.failed().next().is_some();
    match app.with_sources(&reading).unwrap() {
        None => (
            Cost {
                cells: 0,
                panes: 0,
                refused,
            },
            false,
        ),
        Some(next) => {
            let (trace, panes) = session.rebase(Arc::new(next)).unwrap();
            (
                Cost {
                    cells: trace.evaluated(),
                    panes: panes.len(),
                    refused,
                },
                true,
            )
        }
    }
}

fn first(rows: &Rows, pred: impl Fn(&[String]) -> bool) -> usize {
    (1..rows.len()).find(|&i| pred(&rows[i])).unwrap()
}

fn amount(r: &[String], at: usize) -> f64 {
    r[at].parse().unwrap()
}

/// The cases, each with the cost it is asserted to have.
/// One case: what the upstream did, the rewrite that does it, and what it should cost.
type Case = (&'static str, Box<dyn FnOnce(&mut Rows)>, Cost);

fn cases() -> Vec<Case> {
    let c = |cells, panes| Cost {
        cells,
        panes,
        refused: false,
    };
    vec![
        (
            "re-exported identical bytes",
            Box::new(|_: &mut Rows| {}),
            c(0, 0),
        ),
        (
            "restamped updated_at on every row (read by no cell)",
            Box::new(|rows: &mut Rows| {
                let at = col(rows, "updated_at");
                for r in rows.iter_mut().skip(1) {
                    r[at] = "2026-12-05T00:00:00Z".into();
                }
            }),
            c(0, 0),
        ),
        (
            "rescaled the ranking column x1000 on every row",
            Box::new(|rows: &mut Rows| {
                let at = col(rows, "score");
                for r in rows.iter_mut().skip(1) {
                    let v: f64 = r[at].parse().unwrap();
                    r[at] = format!("{}", v * 1000.0);
                }
            }),
            c(0, 0),
        ),
        (
            "fixed fee on one row the filters exclude",
            Box::new(|rows: &mut Rows| {
                let (region, fee) = (col(rows, "region"), col(rows, "fee"));
                let i = first(rows, |r| r[region] == "east");
                let v: f64 = rows[i][fee].parse().unwrap();
                rows[i][fee] = format!("{}", v + 1.0);
            }),
            c(2, 0),
        ),
        (
            "flipped one status pending -> paid",
            Box::new(|rows: &mut Rows| {
                let status = col(rows, "status");
                let i = first(rows, |r| r[status] == "pending");
                rows[i][status] = "paid".into();
            }),
            c(1, 1),
        ),
        (
            "edited one amount below the floor",
            Box::new(|rows: &mut Rows| {
                let at = col(rows, "amount");
                let i = first(rows, |r| amount(r, at) < 300.0);
                let v = amount(&rows[i], at);
                rows[i][at] = format!("{}", v + 10.0);
            }),
            c(3, 0),
        ),
        (
            "edited one amount across the floor",
            Box::new(|rows: &mut Rows| {
                let at = col(rows, "amount");
                let i = first(rows, |r| amount(r, at) < 300.0);
                rows[i][at] = "450".into();
            }),
            // `top_orders` shows `amount` too, so it reruns; its ten are the same ten.
            c(4, 3),
        ),
        (
            "raised every amount 1%",
            Box::new(|rows: &mut Rows| {
                let at = col(rows, "amount");
                for r in rows.iter_mut().skip(1) {
                    let v = amount(r, at);
                    r[at] = format!("{:.2}", v * 1.01);
                }
            }),
            c(4, 4),
        ),
        (
            "appended one row that changes nothing shown",
            Box::new(|rows: &mut Rows| {
                rows.push(
                    "20001,2026-10-31,east,paid,100.00,5.00,0.0001,2026-11-01T00:00:00Z"
                        .split(',')
                        .map(str::to_string)
                        .collect(),
                );
            }),
            c(7, 0),
        ),
        (
            "appended 100 rows",
            Box::new(|rows: &mut Rows| {
                let regions = ["north", "south", "east", "west"];
                let statuses = ["paid", "pending", "paid", "refunded"];
                for n in 0..100 {
                    rows.push(vec![
                        format!("{}", 20_001 + n),
                        "2026-11-01".into(),
                        regions[n % 4].into(),
                        statuses[(n / 4) % 4].into(),
                        format!("{}.00", 50 + n * 17),
                        format!("{}.50", 1 + n % 20),
                        format!("{}", (n * 7) % 100),
                        "2026-11-01T00:00:00Z".into(),
                    ]);
                }
            }),
            c(7, 6),
        ),
        (
            "wrote the same rows in another order",
            Box::new(|rows: &mut Rows| rows[1..].reverse()),
            // Every cell's digest is order-sensitive, and a float sum taken in another order
            // can differ in its last bits, so the totals repaint too. `order_by` is the fix:
            // see `order_by_makes_a_reorder_cost_nothing`.
            c(7, 5),
        ),
        (
            "slid a rolling window (103 out, 103 in)",
            Box::new(|rows: &mut Rows| {
                let gone: Rows = rows.drain(1..104).collect();
                for (k, mut r) in gone.into_iter().enumerate() {
                    r[0] = format!("{}", 30_001 + k);
                    r[1] = "2026-11-01".into();
                    rows.push(r);
                }
            }),
            c(7, 5),
        ),
        // A column added upstream is dropped and named, and a reorder of columns is absorbed:
        // the rows are put in the shape the app holds, which is then the same data.
        (
            "added a column",
            Box::new(|rows: &mut Rows| {
                rows[0].push("channel".into());
                for r in rows.iter_mut().skip(1) {
                    r.push("web".into());
                }
            }),
            c(0, 0),
        ),
        (
            "swapped two columns",
            Box::new(|rows: &mut Rows| {
                let (fee, score) = (col(rows, "fee"), col(rows, "score"));
                for r in rows.iter_mut() {
                    r.swap(fee, score);
                }
            }),
            c(0, 0),
        ),
        // What the app holds cannot move under it: a column gone, or one read as a type it
        // cannot be read as, is refused, and the page keeps the rows it had.
        (
            "dropped a column",
            Box::new(|rows: &mut Rows| {
                let score = col(rows, "score");
                for r in rows.iter_mut() {
                    r.remove(score);
                }
            }),
            Cost {
                cells: 0,
                panes: 0,
                refused: true,
            },
        ),
        (
            "blanked every amount",
            Box::new(|rows: &mut Rows| {
                let amount = col(rows, "amount");
                for r in rows.iter_mut().skip(1) {
                    r[amount] = String::new();
                }
            }),
            Cost {
                cells: 0,
                panes: 0,
                refused: true,
            },
        ),
        (
            "wrote one amount as text",
            Box::new(|rows: &mut Rows| {
                let amount = col(rows, "amount");
                rows[1][amount] = "n/a".into();
            }),
            Cost {
                cells: 0,
                panes: 0,
                refused: true,
            },
        ),
    ]
}

/// The table, printed: `cargo test -p dagpane-app --test churn -- --nocapture`.
#[test]
fn each_kind_of_upstream_change_costs_what_the_table_says() {
    let mut wrong = Vec::new();
    for (what, change, expected) in cases() {
        let got = churn(change);
        println!(
            "{what:55} cells {:>2}  panes {:>2}{}",
            got.cells,
            got.panes,
            if got.refused { "  refused" } else { "" }
        );
        if got != expected {
            wrong.push(format!("{what}: expected {expected:?}, got {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "counts moved:\n{}", wrong.join("\n"));
}

/// With `order_by = ["order_id"]` on the source, the rows are sorted at every read before
/// anything weighs them, so the same rows in any order are the same data: the reorder that
/// reran every cell and repainted five panes above costs nothing. What does change still costs
/// what it did — `order_by` removes the order, not the data.
#[test]
fn order_by_makes_a_reorder_cost_nothing() {
    let none = Cost {
        cells: 0,
        panes: 0,
        refused: false,
    };
    type Reorder = (&'static str, Box<dyn FnOnce(&mut Rows)>);
    let reorders: Vec<Reorder> = vec![
        ("reversed", Box::new(|rows: &mut Rows| rows[1..].reverse())),
        (
            "interleaved",
            Box::new(|rows: &mut Rows| {
                // Every odd row, then every even one: no row keeps its neighbours.
                let body: Rows = rows.drain(1..).collect();
                rows.extend(body.iter().skip(1).step_by(2).cloned());
                rows.extend(body.iter().step_by(2).cloned());
            }),
        ),
    ];
    for (what, change) in reorders {
        // No new graph either: every value read is the data the app already holds.
        assert_eq!(churn_over(true, change), (none, false), "{what}");
    }

    // The table's status flip, written out in reverse: what the edit costs, and nothing for
    // the order it came in.
    let flipped = churn_over(true, |rows: &mut Rows| {
        let status = col(rows, "status");
        let i = first(rows, |r| r[status] == "pending");
        rows[i][status] = "paid".into();
        rows[1..].reverse();
    });
    assert_eq!(
        flipped,
        (
            Cost {
                cells: 1,
                panes: 1,
                refused: false,
            },
            true
        )
    );
}

/// A column added upstream is not silently lost: the refresh that dropped it names it, and the
/// app keeps the shape it was checked against.
#[test]
fn an_added_column_is_ignored_and_named() {
    let (dir, app, _session, mut rows) = open(false);
    rows[0].push("channel".into());
    for r in rows.iter_mut().skip(1) {
        r.push("web".into());
    }
    std::fs::write(dir.path().join("data/orders.csv"), render(&rows)).unwrap();
    let reading = read(
        &app,
        &BTreeMap::new(),
        RefreshOutcome::Force,
        |_| true,
        dagpane_app::source_builder,
    );
    let said: Vec<String> = reading
        .sources
        .iter()
        .map(|(cell, outcome)| format!("{cell}: {outcome}"))
        .collect();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].ends_with("; dropped 1 undeclared column(s): channel"),
        "{said:?}"
    );
    match &reading.sources[0].1 {
        SourceRefresh::Reloaded { undeclared, .. } => assert_eq!(undeclared, &["channel"]),
        other => panic!("{other:?}"),
    }
}
