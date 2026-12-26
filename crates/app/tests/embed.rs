//! `SAAS-DESIGN.md` §9's B3 exit criteria, in order: the bundled app fails on `region` naming
//! `all_time_revenue` (no path at all); a graph carrying both `region → filtered_sales →
//! revenue` and `sales → revenue` fails naming the bypassing path — the case a reachability
//! check would pass; both pass once the bypass and the unprotected pane are gone. Then what
//! counts as passing through a lock, case by case.

use std::path::Path;

use dagpane_app::embed::{admits, check, Finding, LockRefused};
use dagpane_app::{compile, load, manifest, App};
use dagpane_core::Value;

fn path(cells: &[&str]) -> Vec<String> {
    cells.iter().map(|c| c.to_string()).collect()
}

/// `cells` and `panes` compiled over a `sales` source and a `region` control.
fn app(cells: &str, panes: &str) -> App {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("sales.csv"),
        "region,amount\nnorth,10\nsouth,20\nnorth,5\n",
    )
    .unwrap();
    let text = format!(
        r#"
[app]
title = "Locked"

[[source]]
name = "sales"
csv = "sales.csv"

[[input]]
name = "region"
select = {{ options = ["north", "south"], default = "north" }}

[[input]]
name = "floor"
slider = {{ min = 0.0, max = 100.0, step = 1.0, default = 0.0 }}

{cells}

{panes}
"#
    );
    compile(&manifest::parse(&text).unwrap(), dir.path()).unwrap()
}

const FILTERED_SALES: &str = r#"
[[cell]]
name = "filtered_sales"
from = "sales"
[[cell.step]]
filter = { column = "region", op = "eq", param = "region" }
"#;

#[test]
fn the_bundled_app_fails_on_region_naming_all_time_revenue() {
    let app =
        load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/sales.toml")).unwrap();
    let checked = check(&app, "region").unwrap();
    assert_eq!(
        checked.findings,
        vec![Finding::NotDownstream {
            pane: "all_time_revenue".to_string(),
            path: path(&["all_time_revenue", "sales"]),
        }]
    );
    assert_eq!(checked.exposed, 7, "every pane of it shows the sales rows");
    // Its filter on `region` steps aside at "all": said, so nobody mints that token.
    assert_eq!(
        checked.skipped,
        vec![("filtered".to_string(), Value::text("all"))]
    );
}

/// `revenue` is downstream of `region` — reachability passes it — and still sums every region,
/// because its join brings the whole of `sales` in around the lock.
#[test]
fn a_pane_with_a_way_around_the_lock_fails_naming_it() {
    let app = app(
        &format!(
            r#"{FILTERED_SALES}
[[cell]]
name = "revenue"
from = "filtered_sales"
[[cell.step]]
join = {{ with = "sales", on = "region", how = "inner", suffix = "_all", multiple = true }}
"#
        ),
        "[[pane]]\ncell = \"revenue\"\ntable = {}\n",
    );
    let checked = check(&app, "region").unwrap();
    assert_eq!(
        checked.findings,
        vec![Finding::Bypassed {
            pane: "revenue".to_string(),
            through: path(&["revenue", "filtered_sales", "region"]),
            bypass: path(&["revenue", "sales"]),
        }]
    );
}

#[test]
fn both_pass_once_the_bypass_and_the_unprotected_pane_are_gone() {
    let app = app(
        &format!(
            r#"{FILTERED_SALES}
[[cell]]
name = "revenue"
from = "filtered_sales"
[[cell.step]]
group_by = {{ agg = [{{ column = "amount", agg = "sum", as = "t" }}] }}
[[cell.step]]
scalar = {{ column = "t" }}

[[cell]]
name = "shown_floor"
from = "floor"
"#
        ),
        "[[pane]]\ncell = \"revenue\"\nmetric = { label = \"Revenue\" }\n\n\
         [[pane]]\ncell = \"filtered_sales\"\ntable = {}\n\n\
         [[pane]]\ncell = \"shown_floor\"\nmetric = { label = \"Floor\" }\n",
    );
    let checked = check(&app, "region").unwrap();
    assert!(checked.passed(), "{:?}", checked.findings);
    // The control's own pane shows no source's rows, so it has nothing to keep from anybody.
    assert_eq!(checked.exposed, 2);
    assert!(checked.skipped.is_empty());
}

/// A join brings rows in at its step: one before the lock's filter is restricted with
/// everything else, one after it is not.
#[test]
fn a_join_is_restricted_only_when_the_lock_filters_after_it() {
    let joined = |join_first: bool| {
        let join = r#"[[cell.step]]
join = { with = "sales", on = "region", how = "inner", suffix = "_all", multiple = true }
"#;
        let filter = r#"[[cell.step]]
filter = { column = "region", op = "eq", param = "region" }
"#;
        let steps = if join_first {
            format!("{join}{filter}")
        } else {
            format!("{filter}{join}")
        };
        app(
            &format!("[[cell]]\nname = \"both\"\nfrom = \"sales\"\n{steps}"),
            "[[pane]]\ncell = \"both\"\ntable = {}\n",
        )
    };
    assert!(check(&joined(true), "region").unwrap().passed());
    let after = check(&joined(false), "region").unwrap();
    assert!(
        matches!(&after.findings[..], [Finding::Bypassed { bypass, .. }] if *bypass == path(&["both", "sales"])),
        "{:?}",
        after.findings
    );
}

/// Only equality keeps a holder to their own rows; `ne` keeps everybody else's.
#[test]
fn only_an_equality_filter_on_the_lock_counts() {
    let app = app(
        r#"[[cell]]
name = "others"
from = "sales"
[[cell.step]]
filter = { column = "region", op = "ne", param = "region" }
"#,
        "[[pane]]\ncell = \"others\"\ntable = {}\n",
    );
    let checked = check(&app, "region").unwrap();
    assert!(
        matches!(&checked.findings[..], [Finding::Bypassed { pane, .. }] if pane == "others"),
        "{:?}",
        checked.findings
    );
}

/// A value computed from every holder's rows has seen them all, whatever is filtered after it.
#[test]
fn a_value_read_from_unlocked_rows_goes_around_the_lock() {
    let app = app(
        &format!(
            r#"[[cell]]
name = "everyone"
from = "sales"
[[cell.step]]
group_by = {{ agg = [{{ column = "amount", agg = "sum", as = "t" }}] }}
[[cell.step]]
scalar = {{ column = "t" }}

{FILTERED_SALES}
[[cell.step]]
derive = {{ name = "share", expr = "amount / $everyone" }}
"#
        ),
        "[[pane]]\ncell = \"filtered_sales\"\ntable = {}\n",
    );
    let checked = check(&app, "region").unwrap();
    assert_eq!(
        checked.findings,
        vec![Finding::Bypassed {
            pane: "filtered_sales".to_string(),
            through: path(&["filtered_sales", "region"]),
            bypass: path(&["filtered_sales", "everyone", "sales"]),
        }]
    );
}

#[test]
fn a_lock_must_name_an_input() {
    let app = app(
        FILTERED_SALES,
        "[[pane]]\ncell = \"filtered_sales\"\ntable = {}\n",
    );
    for lock in ["sales", "filtered_sales", "nowhere"] {
        let error = check(&app, lock).unwrap_err();
        assert!(error.contains("is not an input"), "{lock}: {error}");
    }
}

/// A `sql` cell lowers to the same steps a `from` does, so it is checked the same way.
#[test]
fn a_sql_cell_is_held_to_the_same_rule() {
    let locked = |sql: &str| {
        app(
            &format!("[[cell]]\nname = \"mine\"\nsql = \"{sql}\"\n"),
            "[[pane]]\ncell = \"mine\"\ntable = {}\n",
        )
    };
    let keeps = locked("select region, amount from sales where region = :region");
    assert!(check(&keeps, "region").unwrap().passed());
    let ignores = locked("select region, amount from sales where amount >= :floor");
    assert_eq!(
        check(&ignores, "region").unwrap().findings,
        vec![Finding::NotDownstream {
            pane: "mine".to_string(),
            path: path(&["mine", "sales"]),
        }]
    );
}

/// A pane straight over a source is the most exposed pane there is — in an app with no cells
/// at all, which is still an app compiled from a manifest and still checked.
#[test]
fn a_pane_straight_over_a_source_is_not_downstream_even_with_no_cells() {
    let app = app("", "[[pane]]\ncell = \"sales\"\ntable = {}\n");
    assert_eq!(
        check(&app, "region").unwrap().findings,
        vec![Finding::NotDownstream {
            pane: "sales".to_string(),
            path: path(&["sales"]),
        }]
    );
}

/// The lock's filter may come anywhere after the rows enter: after a `group_by` by the locked
/// column, only the holder's group is kept.
#[test]
fn a_lock_filtered_after_a_group_by_still_protects() {
    let app = app(
        r#"[[cell]]
name = "by_region"
from = "sales"
[[cell.step]]
group_by = { by = ["region"], agg = [{ column = "amount", agg = "sum", as = "total" }] }
[[cell.step]]
filter = { column = "region", op = "eq", param = "region" }
"#,
        "[[pane]]\ncell = \"by_region\"\ntable = {}\n",
    );
    assert!(check(&app, "region").unwrap().passed());
}

/// An app built by hand has no recorded edges, and a check over none would pass every pane.
#[test]
fn an_app_built_by_hand_is_refused_rather_than_passed() {
    let mut builder = dagpane_core::Graph::builder();
    builder.source("sales", Value::Null);
    let graph = builder.build().unwrap();
    let app = App {
        theme: None,
        arrangement: None,
        presets: Vec::new(),
        download: None,
        title: "by hand".to_string(),
        subtitle: None,
        cut: dagpane_core::Cut::whole(&graph),
        graph,
        widgets: Vec::new(),
        panes: Vec::new(),
        sources: Vec::new(),
        renderers: Vec::new(),
        split: None,
        client_half: None,
        flow: Default::default(),
    };
    let error = check(&app, "region").unwrap_err();
    assert!(error.contains("not compiled from a manifest"), "{error}");
    // Nor is any lock on it admitted: nothing says what its filters skip.
    assert_eq!(
        admits(&app, "region", &Value::text("north")),
        Err(LockRefused::Unrecorded)
    );
}

/// The check passes over a filter that steps aside at "all" — the app may never lock anybody to
/// it — and [`admits`] refuses the lock itself: where the value exists, at mint and when a
/// locked session opens.
#[test]
fn a_lock_to_the_value_a_filter_skips_is_refused_and_any_other_admitted() {
    let app =
        load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/sales.toml")).unwrap();
    assert_eq!(admits(&app, "region", &Value::text("north")), Ok(()));
    let refused = admits(&app, "region", &Value::text("all")).unwrap_err();
    assert_eq!(
        refused,
        LockRefused::Skipped {
            lock: "region".to_string(),
            value: Value::text("all"),
            cells: vec!["filtered".to_string()],
        }
    );
    assert_eq!(
        refused.to_string(),
        "`region` may not be locked to \"all\": `filtered` skips its filter on it at that \
         value, so a holder could see rows it exists to keep out"
    );
    // Compared as the filter compares it: "All" is not "all", and is admitted.
    assert_eq!(admits(&app, "region", &Value::text("All")), Ok(()));
    // A name that is not an input is not a lock at all.
    assert_eq!(
        admits(&app, "sales", &Value::text("north")),
        Err(LockRefused::NotAnInput {
            lock: "sales".to_string()
        })
    );
}

/// `admits` refuses exactly the values at which a filter steps aside when it runs — compared by
/// `Value`'s own equality, as the filter compares them, with no conversion. A `skip_when` of
/// the integer `0` steps aside for the integer `0` and not for the float `0.0`, and `admits`
/// refuses the one and admits the other; a session set to each shows which one skipped.
#[test]
fn admits_refuses_exactly_the_values_the_running_filter_skips_at() {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let app = Arc::new(app(
        r#"
[[cell]]
name = "at_floor"
from = "sales"
[[cell.step]]
filter = { column = "amount", op = "eq", param = "floor", skip_when = 0 }
[[cell.step]]
count = true
"#,
        r#"
[[pane]]
cell = "at_floor"
metric = { label = "Rows" }
"#,
    ));
    let rows_at = |floor: Value| {
        let (mut session, _) = dagpane_app::AppSession::open(Arc::clone(&app));
        session
            .set(&BTreeMap::from([("floor".to_string(), floor)]))
            .unwrap();
        session.commit();
        session
            .session()
            .get("at_floor")
            .unwrap()
            .value()
            .and_then(Value::as_int)
    };
    // The integer: the filter steps aside, every row is counted — and the lock is refused.
    assert_eq!(rows_at(Value::int(0)), Some(3));
    assert!(matches!(
        admits(&app, "floor", &Value::int(0)),
        Err(LockRefused::Skipped { .. })
    ));
    // The float: the filter runs, no row has an amount of 0 — and the lock is admitted.
    assert_eq!(rows_at(Value::float(0.0)), Some(0));
    assert_eq!(admits(&app, "floor", &Value::float(0.0)), Ok(()));
}

/// C6, in the session: an input opened locked keeps its value for as long as the session
/// lasts. What its holder sees is computed from it; a resumed value for it is dropped and
/// said; and a `Set` naming it is refused whole, the other values in the batch with it.
#[test]
fn a_locked_input_keeps_its_value_and_a_set_on_it_is_refused() {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use dagpane_app::{AppSession, ServerMessage};

    let app = Arc::new(app(
        &format!(
            r#"{FILTERED_SALES}
[[cell]]
name = "revenue"
from = "filtered_sales"
[[cell.step]]
group_by = {{ agg = [{{ column = "amount", agg = "sum", as = "t" }}] }}
[[cell.step]]
scalar = {{ column = "t" }}
"#
        ),
        "[[pane]]\ncell = \"revenue\"\nmetric = { label = \"Revenue\" }\n",
    ));
    let revenue = |session: &AppSession| {
        session
            .session()
            .get("revenue")
            .unwrap()
            .value()
            .and_then(Value::as_float)
    };
    let floor = |session: &AppSession| session.session().get("floor").unwrap().value().cloned();

    let locks = BTreeMap::from([("region".to_string(), Value::text("south"))]);
    let brought_back = BTreeMap::from([
        ("region".to_string(), Value::text("north")),
        ("floor".to_string(), Value::float(5.0)),
    ]);
    let (mut session, trace, dropped) =
        AppSession::resume_locked(Arc::clone(&app), &brought_back, &locks).unwrap();
    assert_eq!(
        revenue(&session),
        Some(20.0),
        "the holder sees south's rows only"
    );
    assert_eq!(
        dropped.iter().map(|d| d.input.as_str()).collect::<Vec<_>>(),
        ["region"],
        "the lock holds over what the viewer brought back, and says so"
    );
    assert_eq!(floor(&session), Some(Value::float(5.0)), "the rest resumes");
    assert_eq!(session.locked(), &locks);
    match session.init_message(&trace, None) {
        ServerMessage::Init { locked, .. } => assert_eq!(locked, locks),
        other => panic!("not an opening frame: {other:?}"),
    }

    let refused = session
        .set(&BTreeMap::from([
            ("region".to_string(), Value::text("north")),
            ("floor".to_string(), Value::float(9.0)),
        ]))
        .unwrap_err();
    assert!(refused.contains("`region` is locked"), "{refused}");
    assert_eq!(
        floor(&session),
        Some(Value::float(5.0)),
        "a refused batch stages nothing"
    );
    session.commit();
    assert_eq!(revenue(&session), Some(20.0));

    // An unlocked session opens as it always did, and its opening frame carries no locks.
    let (mut open, trace) = AppSession::open(Arc::clone(&app));
    assert!(open.locked().is_empty());
    match open.init_message(&trace, None) {
        ServerMessage::Init { locked, .. } => assert!(locked.is_empty()),
        other => panic!("not an opening frame: {other:?}"),
    }
}

/// A lock is admitted before the session exists, or there is no session: not to a value one of
/// the app's filters steps aside at (`embed::admits`), not to one its control could never have
/// produced, and not on a name that is not an input.
#[test]
fn a_lock_that_is_not_admitted_opens_no_session() {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use dagpane_app::AppSession;

    let app = Arc::new(
        load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/sales.toml")).unwrap(),
    );
    let open = |lock: &str, value: Value| {
        AppSession::resume_locked(
            Arc::clone(&app),
            &BTreeMap::new(),
            &BTreeMap::from([(lock.to_string(), value)]),
        )
        .map(|_| ())
    };
    let skipped = open("region", Value::text("all")).unwrap_err();
    assert!(
        skipped.contains("may not be locked to \"all\""),
        "{skipped}"
    );
    let unknown = open("region", Value::text("nowhere")).unwrap_err();
    assert!(unknown.contains("has no option `nowhere`"), "{unknown}");
    let not_input = open("sales", Value::text("north")).unwrap_err();
    assert!(not_input.contains("is not an input"), "{not_input}");
    assert_eq!(open("region", Value::text("north")), Ok(()));
}

/// An embedded page is sent the digits its chart writes, or those its drawing needs where they are
/// finer, and not the rest of the number. That keeps a frame small and still while nothing that can be
/// seen changes. It hides nothing, as `docs/CHARTS.md` says: a number to keep is rounded in the cell.
#[test]
fn an_embedded_chart_is_sent_no_digit_that_nothing_on_it_needs() {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use dagpane_app::AppSession;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("sales.csv"),
        "region,rep,amount\n\
         north,ann,48213.123456\n\
         south,bob,1234.567891\nsouth,cat,98.765432\nsouth,dee,0.123456\n",
    )
    .unwrap();
    let frame = |options: &str| {
        let text = format!(
            r#"
[app]
title = "Locked"

[[source]]
name = "sales"
csv = "sales.csv"

[[input]]
name = "region"
select = {{ options = ["north", "south"], default = "north" }}

{FILTERED_SALES}

[[pane]]
cell = "filtered_sales"
chart = {{ kind = "bar", x = "rep", y = "amount"{options} }}
"#
        );
        let app = compile(&manifest::parse(&text).unwrap(), dir.path()).unwrap();
        assert!(check(&app, "region").unwrap().passed());
        let locks = BTreeMap::from([("region".to_string(), Value::text("south"))]);
        let (mut session, trace, _) =
            AppSession::resume_locked(Arc::new(app), &BTreeMap::new(), &locks).unwrap();
        serde_json::to_string(&session.init_message(&trace, None)).unwrap()
    };
    // Bars up to 1234 high can place no fraction, so their text decides. It writes two places, and
    // three digits of a number under one.
    for (options, sent) in [
        ("", "[1234.57,98.77,0.123]"),
        (", decimals = 1", "[1234.6,98.8,0.1]"),
        (", decimals = 0", "[1235,99,0]"),
        // Written "1235" and "99": a compact number is short from ten thousand up.
        (", format = \"compact\", decimals = 0", "[1235,99,0]"),
    ] {
        let frame = frame(options);
        assert!(frame.contains(&format!(r#""y":{sent}"#)), "{frame}");
        for held_back in ["1234.567", "98.765", "0.1234", "48213", "ann"] {
            assert!(!frame.contains(held_back), "{held_back} is in {frame}");
        }
    }
}
