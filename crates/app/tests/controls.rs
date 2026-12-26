//! The controls that hold a list — `multi_select` and `date_range` — the filters that read one,
//! and choices read from the data: from the manifest to what a page is sent.

use std::collections::BTreeMap;
use std::sync::Arc;

use dagpane_app::embed::{admits, check, LockRefused};
use dagpane_app::refresh::{read, RefreshOutcome, SourceRefresh};
use dagpane_app::{
    compile, compile_with, manifest, App, AppSession, SchemaSource, ServerMessage, Source, Sources,
    WidgetKind,
};
use dagpane_core::frame::{FrameBuilder, TableBuilder};
use dagpane_core::Value;

const SALES: &str = "region,day,amount\n\
    north,2026-12-01,10\n\
    south,2026-12-15T09:30:00Z,20\n\
    east,2026-12-31T17:20:00Z,40\n\
    north,2027-01-01,80\n\
    ,,160\n";

const INPUTS: &str = r#"
[[input]]
name = "regions"
multi_select = { options_from = { source = "sales", column = "region" } }

[[input]]
name = "days"
date_range = {}
"#;

const TOTAL: &str = r#"
[[cell]]
name = "picked"
from = "sales"
[[cell.step]]
filter = { column = "region", op = "in", param = "regions", skip_when = [] }
[[cell.step]]
filter = { column = "day", op = "between", param = "days" }

[[cell]]
name = "total"
from = "picked"
[[cell.step]]
group_by = { agg = [{ column = "amount", agg = "sum", as = "t" }] }
[[cell.step]]
scalar = { column = "t" }

[[pane]]
cell = "total"
metric = { label = "Total" }
"#;

fn try_app(csv: &str, inputs: &str, rest: &str) -> Result<(tempfile::TempDir, App), String> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sales.csv"), csv).unwrap();
    let text = format!(
        "[app]\ntitle = \"Controls\"\n\n[[source]]\nname = \"sales\"\ncsv = \"sales.csv\"\n\
         {inputs}\n{rest}"
    );
    let app = manifest::parse(&text)
        .and_then(|m| compile(&m, dir.path()))
        .map_err(|e| e.to_string())?;
    Ok((dir, app))
}

fn app(csv: &str, inputs: &str, rest: &str) -> (tempfile::TempDir, App) {
    try_app(csv, inputs, rest).unwrap()
}

fn refused(inputs: &str, rest: &str) -> String {
    try_app(SALES, inputs, rest).map(|_| ()).unwrap_err()
}

fn list(items: &[&str]) -> Value {
    Value::List {
        v: items.iter().map(|t| Value::text(*t)).collect(),
    }
}

fn set(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

fn total(session: &AppSession) -> Option<f64> {
    session.session().get("total").unwrap().value()?.as_float()
}

fn options<'a>(app: &'a App, input: &str) -> &'a [String] {
    match &app.widget(input).unwrap().kind {
        WidgetKind::Select { options, .. } | WidgetKind::MultiSelect { options, .. } => options,
        other => panic!("{other:?} has no options"),
    }
}

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

#[test]
fn picking_values_and_days_filters_and_picking_none_does_not() {
    let (_dir, app) = app(SALES, INPUTS, TOTAL);
    let (mut session, _) = AppSession::open(Arc::new(app));
    let mut with = |pairs: &[(&str, Value)]| {
        session.set(&set(pairs)).unwrap();
        session.commit();
        total(&session)
    };
    assert_eq!(
        with(&[]),
        Some(310.0),
        "nothing picked is every row, nulls too"
    );
    assert_eq!(with(&[("regions", list(&["north"]))]), Some(90.0));
    assert_eq!(with(&[("regions", list(&["south", "north"]))]), Some(110.0));
    assert_eq!(
        with(&[("days", list(&["2026-12-01", "2026-12-31"]))]),
        Some(30.0),
        "both at once"
    );
    assert_eq!(
        with(&[("regions", list(&[]))]),
        Some(70.0),
        "all of the 31st, whose rows carry a time, and none of the first"
    );
    assert_eq!(with(&[("days", list(&["2026-12-31", ""]))]), Some(120.0));
    assert_eq!(with(&[("days", list(&["", ""]))]), Some(310.0));
}

#[test]
fn a_saved_state_and_a_view_carry_a_list() {
    let view = "[[view]]\nname = \"North in December\"\n\
                set = { regions = [\"north\"], days = [\"2026-12-01\", \"2026-12-31\"] }\n";
    let (_dir, app) = app(SALES, INPUTS, &format!("{TOTAL}{view}"));
    let state = app.presets[0].set.clone();
    let state = dagpane_app::resume::decode(&dagpane_app::resume::encode(&state)).unwrap();
    let (session, _, dropped) = AppSession::resume(Arc::new(app), &state);
    assert!(dropped.is_empty(), "{dropped:?}");
    assert_eq!(total(&session), Some(10.0));

    for (value, says) in [
        ("regions = \"north\"", "a list of its options"),
        ("regions = [1]", "a list of text"),
        ("days = [\"2026-12-01\"]", "takes two days"),
        ("days = [\"2026-12-31\", \"2026-12-01\"]", "backwards"),
    ] {
        let view = format!("[[view]]\nname = \"v\"\nset = {{ {value} }}\n");
        let why = refused(INPUTS, &format!("{TOTAL}{view}"));
        assert!(why.contains(says), "{value}: {why}");
    }
}

#[test]
fn a_manifest_that_pairs_a_list_with_the_wrong_thing_is_refused_by_name() {
    let cell =
        |step: &str| format!("[[cell]]\nname = \"c\"\nfrom = \"sales\"\n[[cell.step]]\n{step}\n");
    let inputs = format!(
        "{INPUTS}\n[[input]]\nname = \"one\"\nselect = {{ options = [\"north\"], default = \"north\" }}\n"
    );
    for (step, says) in [
        (
            r#"filter = { column = "region", op = "eq", param = "regions" }"#,
            "`op = \"in\"`",
        ),
        (
            r#"filter = { column = "day", op = "ge", param = "days" }"#,
            "`op = \"between\"`",
        ),
        (
            r#"filter = { column = "day", op = "in", param = "days" }"#,
            "`op = \"between\"`",
        ),
        (
            r#"filter = { column = "region", op = "between", param = "regions" }"#,
            "`op = \"in\"`",
        ),
        (
            r#"filter = { column = "region", op = "in", param = "one" }"#,
            "holds a text",
        ),
        (
            r#"filter = { column = "day", op = "between", param = "one" }"#,
            "holds a text",
        ),
        (
            r#"filter = { column = "amount", op = "in", param = "regions" }"#,
            "`amount` is int",
        ),
        (
            r#"filter = { column = "amount", op = "between", param = "days" }"#,
            "`amount` is int",
        ),
        (
            r#"filter = { column = "region", op = "in", param = "sales" }"#,
            "holds a table",
        ),
        (
            r#"filter = { column = "region", op = "in", value = "north" }"#,
            "take a list",
        ),
        (
            r#"filter = { column = "amount", op = "between", value = [1] }"#,
            "two ends",
        ),
        (
            r#"filter = { column = "region", op = "eq", value = ["north"] }"#,
            "not a value",
        ),
        (
            r#"filter = { column = "region", op = "in", param = "regions", skip_when = "all" }"#,
            "`skip_when = []`",
        ),
        (
            r#"filter = { column = "day", op = "between", param = "days", skip_when = [] }"#,
            "open at both ends",
        ),
        (
            r#"derive = { name = "x", expr = "contains(region, $regions)" }"#,
            "picked values",
        ),
        (
            r#"filter = "contains(region, $regions) or amount > 1""#,
            "`filter = { column = \"…\", op = \"in\", param = \"regions\" }`",
        ),
        (
            r#"join = { with = "days", on = "day", how = "inner" }"#,
            "a range of days",
        ),
    ] {
        let why = refused(&inputs, &cell(step));
        assert!(why.contains(says), "{step}\n  {why}");
    }
    let sql =
        "[[cell]]\nname = \"c\"\nsql = \"select region from sales where region in (:regions)\"\n";
    let why = refused(INPUTS, sql);
    assert!(why.contains("for a SQL cell"), "{why}");
    let why = refused(
        INPUTS,
        "[[cell]]\nname = \"c\"\nfrom = \"days\"\n[[cell.step]]\nlimit = 1\n",
    );
    assert!(why.contains("a range of days"), "{why}");
}

#[test]
fn a_control_that_cannot_be_what_it_says_is_refused_by_name() {
    let input = |kind: &str| refused(&format!("[[input]]\nname = \"i\"\n{kind}\n"), "");
    for (kind, says) in [
        (
            r#"multi_select = { options = ["a"], default = ["b"] }"#,
            "no option `b`",
        ),
        (r#"date_range = { from = "2026-02-30" }"#, "not a day"),
        (
            r#"date_range = { from = "2026-02-03", to = "2026-02-01" }"#,
            "backwards",
        ),
        (
            r#"select = { options_from = { source = "sale", column = "region" }, default = "" }"#,
            "`sale`, which is not a `[[source]]`",
        ),
        (
            r#"select = { options_from = { source = "sales", column = "regoin" }, default = "" }"#,
            "no such column",
        ),
        (
            r#"multi_select = { options_from = { source = "sales", column = "amount" } }"#,
            "is int",
        ),
    ] {
        let why = input(kind);
        assert!(why.contains("`i`") && why.contains(says), "{kind}\n  {why}");
    }
}

/// The literal forms, which need no control at all.
#[test]
fn a_list_can_be_written_in_the_filter() {
    let rest = r#"
[[cell]]
name = "total"
from = "sales"
[[cell.step]]
filter = { column = "region", op = "in", value = ["north", "south"] }
[[cell.step]]
filter = { column = "amount", op = "between", value = [20, 80] }
[[cell.step]]
group_by = { agg = [{ column = "amount", agg = "sum", as = "t" }] }
[[cell.step]]
scalar = { column = "t" }
"#;
    let (_dir, app) = app(SALES, "", rest);
    let (session, _) = AppSession::open(Arc::new(app));
    assert_eq!(total(&session), Some(100.0));
}

#[test]
fn choices_follow_the_rows_and_a_page_is_told_only_when_they_move() {
    let inputs = r#"
[[input]]
name = "region"
select = { options = ["all"], options_from = { source = "sales", column = "region" }, default = "all" }
"#;
    let rest = TOTAL
        .replace(
            "op = \"in\", param = \"regions\", skip_when = []",
            "op = \"eq\", param = \"region\", skip_when = \"all\"",
        )
        .replace(
            "[[cell.step]]\nfilter = { column = \"day\", op = \"between\", param = \"days\" }\n",
            "",
        );
    let (dir, first) = app(SALES, inputs, &rest);
    let first = Arc::new(first);
    assert_eq!(options(&first, "region"), ["all", "east", "north", "south"]);

    let refresh = |app: &App, csv: &str| {
        std::fs::write(dir.path().join("sales.csv"), csv).unwrap();
        read(
            app,
            &BTreeMap::new(),
            RefreshOutcome::Force,
            |_| true,
            builder,
        )
    };

    // The same regions, other amounts: rows move and choices do not.
    let reading = refresh(&first, &SALES.replace(",10\n", ",11\n"));
    let second = Arc::new(first.with_sources(&reading).unwrap().unwrap());
    let (mut session, _) = AppSession::open(Arc::clone(&first));
    session
        .set(&set(&[("region", Value::text("south"))]))
        .unwrap();
    session.commit();
    session.rebase(Arc::clone(&second)).unwrap();
    assert!(session.options_moved_since(&first).is_empty());

    // South is gone and west is new. The viewer keeps what they chose, over no rows.
    let reading = refresh(&second, &SALES.replace("south", "west"));
    let third = Arc::new(second.with_sources(&reading).unwrap().unwrap());
    session.rebase(Arc::clone(&third)).unwrap();
    let moved = session.options_moved_since(&second);
    assert_eq!(moved["region"], ["all", "east", "north", "west"]);
    assert_eq!(moved.len(), 1);
    assert_eq!(total(&session), None, "no south, so no total");
    // And a link that says south still opens: it is no option today, and no mistake either.
    let (_, _, dropped) = AppSession::resume(
        Arc::clone(&third),
        &set(&[("region", Value::text("south"))]),
    );
    assert!(dropped.is_empty(), "{dropped:?}");

    // Rows that are no list of choices are a failed read, by name, and the last rows stay.
    let mut wild = String::from("region,day,amount\n");
    for i in 0..1001 {
        wild.push_str(&format!("r{i},2026-12-01,1\n"));
    }
    let reading = refresh(&third, &wild);
    let SourceRefresh::Failed { error } = &reading.sources[0].1 else {
        panic!("{:?}", reading.sources);
    };
    let error = error.to_string();
    assert!(
        error.contains("`region`") && error.contains("more than 1000"),
        "{error}"
    );
    assert!(reading.values.is_empty() && reading.options.is_empty());
}

/// The list of every region is what a holder locked to one of them must not be given: not when
/// the page opens, and not when the rows move.
#[test]
fn a_locked_embed_is_never_sent_the_choices_the_data_gives() {
    let inputs = r#"
[[input]]
name = "regions"
multi_select = { options_from = { source = "sales", column = "region" } }
[[input]]
name = "day"
select = { options = ["any"], options_from = { source = "sales", column = "day" }, default = "any" }
"#;
    let rest = TOTAL.replace(
        "[[cell.step]]\nfilter = { column = \"day\", op = \"between\", param = \"days\" }\n",
        "",
    );
    let (dir, app) = app(SALES, inputs, &rest);
    let app = Arc::new(app);

    // An `in` holds a lock as an `eq` does, and nothing picked is the value it steps aside at.
    let checked = check(&app, "regions").unwrap();
    assert!(checked.passed(), "{checked:?}");
    assert_eq!(checked.skipped, [("picked".to_string(), list(&[]))]);
    let why = admits(&app, "regions", &list(&[])).unwrap_err();
    assert!(matches!(why, LockRefused::Skipped { .. }));
    assert!(why.to_string().contains("locked to []"), "{why}");

    let locks = set(&[("regions", list(&["north"]))]);
    let (mut session, trace, _) =
        AppSession::resume_locked(Arc::clone(&app), &BTreeMap::new(), &locks).unwrap();
    assert_eq!(total(&session), Some(90.0));
    let opening = serde_json::to_string(&session.init_message(&trace, None)).unwrap();
    for other in ["south", "east", "2026-12-15"] {
        assert!(
            !opening.contains(other),
            "{other} was sent to a holder locked to north"
        );
    }
    assert!(opening.contains("\"any\""), "the written choices still are");

    std::fs::write(dir.path().join("sales.csv"), SALES.replace("south", "west")).unwrap();
    let reading = read(
        &app,
        &BTreeMap::new(),
        RefreshOutcome::Force,
        |_| true,
        builder,
    );
    let next = Arc::new(app.with_sources(&reading).unwrap().unwrap());
    session.rebase(next).unwrap();
    assert!(session.options_moved_since(&app).is_empty());

    // An unlocked page is sent them all.
    let (mut open, trace) = AppSession::open(app);
    let ServerMessage::Init { widgets, .. } = open.init_message(&trace, None) else {
        panic!("not an opening frame");
    };
    assert!(serde_json::to_string(&widgets).unwrap().contains("south"));
}

/// A split app's page compiles its half from the manifest and the shapes of the sources, with no
/// rows: a control that reads its choices has to compile there, and take what the server's does.
#[test]
fn a_page_that_runs_half_the_app_compiles_these_controls_without_the_rows() {
    let inputs = INPUTS.replace(
        "name = \"regions\"",
        "name = \"regions\"\nplace = \"client\"",
    );
    let rest = TOTAL.replace(
        "[[cell.step]]\nfilter = { column = \"day\", op = \"between\", param = \"days\" }\n",
        "",
    );
    let rest = rest
        .replace("name = \"picked\"", "name = \"picked\"\nplace = \"client\"")
        .replace("name = \"total\"", "name = \"total\"\nplace = \"client\"");
    let (_dir, app) = app(SALES, &inputs, &rest);
    let half = app.client_half.as_ref().expect("a split app");
    let shown = manifest::parse(&half.manifest).unwrap();
    let from = &shown.input[0].multi_select.as_ref().unwrap().options_from;
    assert_eq!(from.as_ref().unwrap().source, "sales");

    // The page has the shape of the rows and none of them, and compiles all the same: with no
    // choices, until it is told them.
    let mut sources: BTreeMap<String, Arc<dyn Source>> = BTreeMap::new();
    for bound in &app.sources {
        let schema = bound.source.schema().unwrap();
        sources.insert(
            bound.cell.clone(),
            Arc::new(SchemaSource::new(bound.cell.clone(), schema)),
        );
    }
    let page = compile_with(
        &shown,
        Sources::Bound {
            sources: &sources,
            renderers: &BTreeMap::new(),
        },
    )
    .unwrap();
    assert!(options(&page, "regions").is_empty());
}

#[test]
fn a_pane_can_be_clicked_to_set_a_control_that_can_hold_what_it_shows() {
    let bar = |on: &str| {
        format!("{TOTAL}\n[[pane]]\ncell = \"sales\"\nid = \"bars\"\non_click = \"{on}\"\n")
            + "bar = { label_column = \"region\", value_column = \"amount\" }\n"
    };
    let (_dir, app) = app(SALES, INPUTS, &bar("regions"));
    let pane = app.panes.iter().find(|p| p.id == "bars").unwrap();
    assert_eq!(pane.on_click.as_deref(), Some("regions"));
    // The page is told, on the pane it is for and on no other.
    let sent = serde_json::to_string(&app.panes).unwrap();
    assert_eq!(sent.matches("on_click").count(), 1, "{sent}");

    let said = refused(INPUTS, &bar("region"));
    assert!(
        said.contains("not an input") && said.contains("`regions`"),
        "{said}"
    );
    let most = format!(
        "{INPUTS}\n[[input]]\nname = \"most\"\nslider = {{ min = 0.0, max = 9.0, default = 1.0 }}\n"
    );
    let said = refused(&most, &bar("most"));
    assert!(said.contains("multi_select"), "{said}");

    let pane = |shown: &str| {
        format!(
            "{TOTAL}\n[[pane]]\ncell = \"sales\"\nid = \"p\"\non_click = \"regions\"\n{shown}\n"
        )
    };
    let said = refused(INPUTS, &pane("table = {}"));
    assert!(said.contains("`bar` or a `chart`"), "{said}");
    let said = refused(
        INPUTS,
        &pane("chart = { kind = \"histogram\", x = \"amount\" }"),
    );
    assert!(said.contains("histogram"), "{said}");
    try_app(
        SALES,
        INPUTS,
        &pane("chart = { kind = \"column\", x = \"region\", y = \"amount\" }"),
    )
    .unwrap();
}

#[test]
fn whether_rows_can_be_saved_is_sent_only_where_the_app_says() {
    let opening = |says: &str| {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("sales.csv"), SALES).unwrap();
        let text = format!(
            "[app]\ntitle = \"C\"\n{says}\n[[source]]\nname = \"sales\"\ncsv = \"sales.csv\"\n\
             [[pane]]\ncell = \"sales\"\ntable = {{}}\n"
        );
        let app = compile(&manifest::parse(&text).unwrap(), dir.path()).unwrap();
        let (mut session, trace) = AppSession::open(Arc::new(app));
        serde_json::to_value(session.init_message(&trace, None)).unwrap()
    };
    assert_eq!(opening("").get("download"), None);
    assert_eq!(opening("download = true")["download"], true);
    assert_eq!(opening("download = false")["download"], false);
}

/// It compiles, and what it does is what it says; the page it opens is of nothing.
#[test]
fn a_page_that_opens_on_nothing_picked_and_no_rows_is_warned_of() {
    let said = |picks: &str, filter: &str| {
        let text = format!(
            "[app]\ntitle = \"T\"\n[[source]]\nname = \"s\"\ncsv = \"s.csv\"\n\
             [[input]]\nname = \"regions\"\nmulti_select = {{ options = [\"a\", \"b\"]{picks} }}\n\
             [[cell]]\nname = \"view\"\nfrom = \"s\"\n[[cell.step]]\n\
             filter = {{ column = \"region\", op = \"in\", param = \"regions\"{filter} }}\n"
        );
        dagpane_app::manifest::cautions(&dagpane_app::manifest::parse(&text).unwrap())
    };
    let warned = said("", "");
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains("cell `view`") && warned[0].contains("`skip_when = []`"));
    assert!(said("", ", skip_when = []").is_empty());
    assert!(said(", default = [\"a\"]", "").is_empty());
}
