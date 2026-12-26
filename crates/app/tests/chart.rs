//! Charts end to end: a `chart` in a manifest, checked, and shaped into the table a page draws.

mod charts;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use charts::{compiled, sent, view};
use dagpane_app::view::{metric_text, NumberFormat};
use dagpane_app::{compile, load, manifest, AppSession, ChartView, PaneKind, ServerMessage, View};
use dagpane_core::{Column, Table, Value};

const KINDS: &str = "`line`, `area`, `column`, `bar`, `combo`, `pie`, `donut`, `radial`, `gauge`, \
                     `scatter`, `histogram`, `waterfall`, `heatmap`, `calendar`, `radar`, `funnel`, \
                     `treemap`, `sankey`";

/// The table the sentences are about.
const SALES: &str = "week,region,revenue\n2026-08-03,north,581914.71\n2026-08-10,north,602692\n";

/// What `dagpane check` says of `chart`, without the pane's name before it.
fn told(chart: &str, csv: &str) -> String {
    let error = compiled(chart, csv).expect_err(chart);
    let (pane, said) = error.split_once(": ").unwrap();
    assert_eq!(pane, "pane `shown`", "{error}");
    said.to_string()
}

fn series(view: &ChartView) -> Vec<(&str, Vec<Option<f64>>)> {
    view.series
        .iter()
        .map(|s| (s.name.as_str(), s.y.iter().map(|n| n.0).collect()))
        .collect()
}

fn note(chart: &str, csv: &str) -> Option<String> {
    view(chart, csv).unwrap().note
}

/// `x` as it is sent.
fn along(view: &ChartView) -> String {
    serde_json::to_string(&view.x).unwrap()
}

/// A CSV of `rows` rows, each made from its number.
fn many(header: &str, rows: usize, row: impl Fn(usize) -> String) -> String {
    let rows: Vec<String> = (0..rows).map(row).collect();
    format!("{header}\n{}\n", rows.join("\n"))
}

// ── the manifest ───────────────────────────────────────────────────────────────────────

/// The twenty of the guide, in its order: a kind, or a kind with one key that makes it another.
const TWENTY: [&str; 20] = [
    r#"{ kind = "line", x = "week", y = "revenue" }"#,
    r#"{ kind = "area", x = "week", y = "revenue" }"#,
    r#"{ kind = "area", x = "week", y = "revenue", by = "region", stack = true }"#,
    r#"{ kind = "column", x = "plan", y = "mrr" }"#,
    r#"{ kind = "bar", x = "team", y = "cost" }"#,
    r#"{ kind = "bar", x = "team", y = "points", by = "kind", stack = true }"#,
    r#"{ kind = "combo", x = "week", y = "won", line = "lost" }"#,
    r#"{ kind = "pie", x = "channel", y = "signups" }"#,
    r#"{ kind = "donut", x = "channel", y = "signups" }"#,
    r#"{ kind = "radial", x = "pool", y = "cpu", max = 100 }"#,
    r#"{ kind = "gauge", max = 100 }"#,
    r#"{ kind = "scatter", x = "spend", y = "signups" }"#,
    r#"{ kind = "histogram", x = "duration_sec" }"#,
    r#"{ kind = "waterfall", x = "step", y = "change" }"#,
    r#"{ kind = "heatmap", x = "day", by = "device", y = "visits" }"#,
    r#"{ kind = "calendar", x = "day", y = "errors" }"#,
    r#"{ kind = "radar", x = "pool", y = ["cpu", "memory"], max = 100 }"#,
    r#"{ kind = "funnel", x = "step", y = "sessions" }"#,
    r#"{ kind = "treemap", x = "warehouse", y = "cost" }"#,
    r#"{ kind = "sankey", x = ["team", "warehouse"], y = "cost" }"#,
];

/// Everything an author can say of a chart, a line at a time.
const FULL: &str = r##"
kind = "line"
x = "day"
y = "revenue"
by = "region"
order = ["north", "south", "east", "west"]
curve = "smooth"
dots = "last"
legend = "right"
grid = false
animate = false
format = "compact"
decimals = 0
prefix = "$"
min = 0.5
provisional = true
marks = [
  { y = 5000, label = "Goal" },
  { x = "2026-08-12", label = "Price change" },
  { x = ["2026-08-20", "2026-08-22"], label = "Outage", color = "grey" },
]
series.north = { color = "blue" }
series.south = { color = ["blue", "violet"] }
series.west = { color = "#0f62fe", label = "West (closed)", dashed = true }
"##;

#[test]
fn the_twenty_are_read_and_written_back_unchanged() {
    let twenty = TWENTY.map(|chart| format!("chart = {chart}\n"));
    for chart in twenty
        .iter()
        .cloned()
        .chain([format!("[pane.chart]{FULL}")])
    {
        let text = format!("[app]\ntitle = \"t\"\n[[pane]]\ncell = \"rows\"\n{chart}");
        let read = manifest::parse(&text).unwrap_or_else(|e| panic!("{chart}: {e}"));
        let written = toml::to_string(&read).unwrap();
        // The same keys and values, whatever the layout: nothing dropped and no default written.
        let mut asked: toml::Table = text.parse().unwrap();
        let mut given: toml::Table = written.parse().unwrap();
        let chart_of = |table: &mut toml::Table| table["pane"][0]["chart"].clone();
        assert_eq!(
            normal(chart_of(&mut given)),
            normal(chart_of(&mut asked)),
            "{chart}"
        );
        let again = manifest::parse(&written).unwrap();
        assert_eq!(toml::to_string(&again).unwrap(), written, "{chart}");
    }
}

#[test]
fn a_colour_alone_is_short_for_a_look_with_one() {
    let read = |look: &str| {
        let text = format!(
            "[app]\ntitle = \"t\"\n[[pane]]\ncell = \"rows\"\n[pane.chart]\nkind = \"line\"\n\
             x = \"day\"\ny = \"n\"\nby = \"who\"\nseries.north = {look}\n"
        );
        manifest::parse(&text).unwrap().pane[0].chart.clone()
    };
    assert_eq!(read(r#""blue""#), read(r#"{ color = "blue" }"#));
    assert_eq!(
        read(r#"["blue", "violet"]"#),
        read(r#"{ color = ["blue", "violet"] }"#)
    );
}

/// `min = 3` and `min = 3.0` are one number.
fn normal(value: toml::Value) -> toml::Value {
    match value {
        toml::Value::Integer(v) => toml::Value::Float(v as f64),
        toml::Value::Array(list) => toml::Value::Array(list.into_iter().map(normal).collect()),
        toml::Value::Table(table) => {
            toml::Value::Table(table.into_iter().map(|(k, v)| (k, normal(v))).collect())
        }
        other => other,
    }
}

/// Every kind, and every word that changes how one looks.
#[test]
fn the_twenty_compile_and_so_does_every_word_that_dresses_them() {
    // Every column the twenty name, with a value in it.
    let csv = "week,day,plan,team,region,channel,pool,warehouse,step,device,kind,revenue,mrr,cost,\
               points,won,lost,signups,cpu,memory,spend,duration_sec,change,visits,errors,sessions\n\
               2026-08-03,2026-08-03,pro,data,north,email,blue,small,visit,phone,bug,1,2,3,4,5,6,7,\
               8,9,10,11,12,13,14,15\n";
    for chart in TWENTY {
        // A gauge is over one number, and these are rows.
        if chart.contains("gauge") {
            let said = told(chart, csv);
            assert!(said.starts_with("a `gauge` draws one number"), "{said}");
        } else {
            compiled(chart, csv).unwrap();
        }
    }
    for word in [
        r#"curve = "smooth""#,
        r#"dots = "last""#,
        "glow = true",
        "provisional = true",
        "brush = true",
        "animate = false",
        "series.revenue = { dashed = true }",
    ] {
        let chart = format!(r#"{{ kind = "line", x = "week", y = "revenue", {word} }}"#);
        compiled(&chart, csv).unwrap();
    }
    let bins = r#"{ kind = "line", x = "week", y = "revenue", bins = 4 }"#;
    let elsewhere = "`bins` does nothing to a `line`; it is for `histogram`";
    assert_eq!(told(bins, csv), elsewhere);
}

#[test]
fn a_chart_beside_another_kind_of_pane_is_two_and_refused() {
    let text = r#"
[app]
title = "t"
[[source]]
name = "rows"
csv = "rows.csv"
[[pane]]
cell = "rows"
bar = { label_column = "region", value_column = "revenue" }
chart = { kind = "bar", x = "region", y = "revenue" }
"#;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("rows.csv"), SALES).unwrap();
    let error = compile(&manifest::parse(text).unwrap(), dir.path())
        .unwrap_err()
        .to_string();
    assert!(error.ends_with("found `bar`, `chart`"), "{error}");
}

#[test]
fn a_word_that_is_no_word_is_shown_where_it_is_and_what_was_meant() {
    let line = |rest: &str| format!(r#"{{ kind = "line", x = "week", y = "revenue", {rest} }}"#);
    for (chart, sentence) in [
        (
            r#"{ kind = "lien", x = "week", y = "revenue" }"#.to_string(),
            format!("`lien` is not one of {KINDS} — did you mean `line`?"),
        ),
        (
            r#"{ x = "week", y = "revenue" }"#.to_string(),
            format!("a chart needs `kind`, one of {KINDS}"),
        ),
        (
            line(r#"colour = "blue""#),
            "a chart has no `colour` — did you mean `color`?".to_string(),
        ),
        (
            line("tooltip = false"),
            "a chart has no `tooltip`".to_string(),
        ),
        (
            r#""line""#.to_string(),
            "invalid type: string \"line\", expected a table with a `kind`: \
             `chart = { kind = \"line\", x = …, y = … }`"
                .to_string(),
        ),
        (
            line(r#"color = "blu""#),
            "\"blu\" is not a colour — did you mean `blue`?: write `#rrggbb`, or one of `blue`, \
             `orange`, `aqua`, `yellow`, `magenta`, `green`, `violet`, `red`, `grey`, `accent`, \
             `good`, `bad`"
                .to_string(),
        ),
        (
            line(r#"color = ["blue"]"#),
            "a gradient is two to four colours, not 1".to_string(),
        ),
        (
            line(r#"stack = "percnt""#),
            "\"percnt\" is not one of `true`, `false`, `\"percent\"` — did you mean `percent`?"
                .to_string(),
        ),
        (
            line(r#"legend = "left""#),
            "\"left\" is not one of `true`, `false`, `\"top\"`, `\"right\"`, `\"bottom\"`"
                .to_string(),
        ),
        (
            r#"{ kind = "line", x = "week", y = [] }"#.to_string(),
            "name at least one column".to_string(),
        ),
        (
            line("marks = [{ x = 2026-10-01 }]"),
            "a number, a date or a name in quotes, or a pair of them".to_string(),
        ),
        (
            line("marks = { y = 5 }"),
            "invalid type: map, expected a list of marks: `marks = [{ y = 5000 }]`".to_string(),
        ),
        (
            line("marks = [5]"),
            "invalid type: integer `5`, expected a mark: `{ y = 5000, label = \"Goal\" }`"
                .to_string(),
        ),
        (
            line(r#"order = "north""#),
            "invalid type: string \"north\", expected a list of names".to_string(),
        ),
        (
            line(r#"order = ["south", "north", "south"]"#),
            "`south` is listed twice".to_string(),
        ),
        (
            line(r#"decimals = "2""#),
            "invalid type: string \"2\", expected a whole number".to_string(),
        ),
        (
            line(r#"min = "0""#),
            "invalid type: string \"0\", expected a number".to_string(),
        ),
        // Right, and in the wrong place: whatever is under `[pane.chart]` is the chart's.
        (
            line(r#"title = "Revenue""#),
            "a chart has no `title`: it is the pane's, and goes above `[pane.chart]`".to_string(),
        ),
        (
            line("height = 320"),
            "a chart has no `height`: it is part of the pane's `layout`, which goes above \
             `[pane.chart]`"
                .to_string(),
        ),
        (
            line(r#"y_column = "revenue""#),
            "a chart has no `y_column` — did you mean `y`?".to_string(),
        ),
    ] {
        let error = compiled(&chart, SALES).unwrap_err();
        assert_eq!(error.trim_end().lines().last(), Some(&*sentence), "{error}");
        // The pane's `chart` is on the eleventh line of the manifest these tests write.
        assert!(error.contains("at line 11, column "), "{error}");
        assert!(error.contains('^'), "{error}");
    }
}

#[test]
fn what_a_chart_cannot_draw_is_said_before_the_page_opens() {
    for (chart, sentence) in [
        (
            r#"{ kind = "line", x = "week", y = "revenu" }"#,
            "no column `revenu` — did you mean `revenue`?; the table here has `week`, `region`, \
             `revenue`",
        ),
        (
            r#"{ kind = "line", x = "week", y = "region" }"#,
            "column `region` is text, and a chart draws numbers",
        ),
        (
            r#"{ kind = "bar", x = "revenue", y = "region" }"#,
            "column `region` is text, and a chart draws numbers. `x` is what is compared and `y` \
             is the number, whichever way the bars point: `x = \"region\", y = \"revenue\"`",
        ),
        (
            r#"{ kind = "line", x = "week" }"#,
            "a `line` needs `y`, the column of numbers it draws",
        ),
        (
            r#"{ kind = "column", x = "week", y = "revenue", min = 3 }"#,
            "a `column` starts at zero, because its length is the number, so it has no `min`; a \
             `line` may start anywhere",
        ),
        (
            r#"{ kind = "line", x = "week", y = ["revenue", "week"], by = "region" }"#,
            "`by` splits one `y` column into several and `y` names 2: use one or the other",
        ),
        (
            r#"{ kind = "line", x = ["week", "region"], y = "revenue" }"#,
            "a `line` takes one `x`, not 2",
        ),
        (
            r#"{ kind = "line", x = "week", y = "revenue", min = 5, max = 3 }"#,
            "`min` (5) must be below `max` (3)",
        ),
        (
            r#"{ kind = "column", x = "week", y = "revenue", max = -3 }"#,
            "`max` (-3) must be above zero",
        ),
        (
            r#"{ kind = "line", x = "week", y = "revenue", max = nan }"#,
            "`max` must be a finite number",
        ),
        (
            r#"{ kind = "bar", x = "region", y = "revenue", top = 51 }"#,
            "`top` on a `bar` is 1 to 50, not 51",
        ),
        (
            r#"{ kind = "bar", x = "region", y = "revenue", top = 300 }"#,
            "`top` on a `bar` is 1 to 50, not 300",
        ),
        (
            r#"{ kind = "bar", x = "region", y = "revenue", top = -1 }"#,
            "`top` on a `bar` is 1 to 50, not -1",
        ),
        (
            r#"{ kind = "line", x = "week", y = "revenue", decimals = 300 }"#,
            "`decimals` is 0 to 10, not 300",
        ),
        (
            r#"{ kind = "line", x = "week", y = "revenue", decimals = 11 }"#,
            "`decimals` is 0 to 10, not 11",
        ),
        (
            r#"{ kind = "line", x = "week", y = "revenue", series.revenu = "blue" }"#,
            "`series.revenu` names no series — did you mean `revenue`?; the series here are \
             `revenue`",
        ),
        (
            r#"{ kind = "line", x = "week", y = "revenue", by = "region", color = "blue" }"#,
            "`color` paints a chart with one series, and this one has several: give each its own, \
             as in `series.north = \"blue\"`",
        ),
        (
            r#"{ kind = "line", x = "week", y = "revenue", marks = [{ label = "Goal" }] }"#,
            "a mark has exactly one of `y`, a level, or `x`, a moment or a name",
        ),
        (
            r#"{ kind = "line", x = "week", y = "revenue", marks = [{ y = [5, 3] }] }"#,
            "a band runs upward: `y = [3, 5]`, not `[5, 3]`",
        ),
        (
            r#"{ kind = "line", x = "week", y = "revenue", marks = [{ y = [5, 5] }] }"#,
            "a band needs two different ends: for one level write `y = 5`",
        ),
        (
            r#"{ kind = "column", x = "week", y = "revenue", marks = [{ x = ["2026-08-22", "2026-08-20"] }] }"#,
            "a band runs upward: `x = [\"2026-08-20\", \"2026-08-22\"]`, not `[\"2026-08-22\", \
             \"2026-08-20\"]`",
        ),
        (
            r#"{ kind = "line", x = "week", y = "revenue", marks = [{ y = "high" }] }"#,
            "a mark's `y` is a number, not \"high\"",
        ),
    ] {
        assert_eq!(told(chart, SALES), sentence, "{chart}");
    }
    // The width of one column, and names in whichever order their cell has them.
    for chart in [
        r#"{ kind = "column", x = "week", y = "revenue", marks = [{ x = ["2026-08-03", "2026-08-03"] }] }"#,
        r#"{ kind = "bar", x = "week", y = "revenue", marks = [{ x = ["2026-08-10", "2026-08-03"] }] }"#,
    ] {
        assert_eq!(view(chart, SALES).unwrap().note, None, "{chart}");
    }
    // Two columns, so that both can be named.
    assert_eq!(
        told(
            r#"{ kind = "line", x = "week", y = ["revenue", "cost"], series.revenu = "blue" }"#,
            "week,revenue,cost\n2026-08-03,1,2\n"
        ),
        "`series.revenu` names no series — did you mean `revenue`?; the series here are `revenue`, \
         `cost`"
    );
    let nine: Vec<String> = (0..9).map(|i| format!("c{i}")).collect();
    assert_eq!(
        told(
            &format!(r#"{{ kind = "line", x = "c0", y = {nine:?} }}"#),
            &format!("{}\n1,2,3,4,5,6,7,8,9\n", nine.join(","))
        ),
        "9 columns to draw; a chart has at most 8 series"
    );
}

/// A manifest over `rows`, whose cell `total` is one number.
fn with_total(chart: &str) -> String {
    format!(
        r#"
[app]
title = "t"
[[source]]
name = "rows"
csv = "rows.csv"
[[cell]]
name = "total"
from = "rows"
[[cell.step]]
group_by = {{ agg = [{{ column = "revenue", agg = "sum", as = "t" }}] }}
[[cell.step]]
scalar = {{ column = "t" }}
[[pane]]
cell = "total"
chart = {chart}
"#
    )
}

#[test]
fn a_line_over_one_number_is_told_what_the_cell_produces() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("rows.csv"), SALES).unwrap();
    let text = with_total(r#"{ kind = "line", x = "week", y = "revenue" }"#);
    let error = compile(&manifest::parse(&text).unwrap(), dir.path())
        .unwrap_err()
        .to_string();
    let told = "pane `total`: a `line` draws a table, and cell `total` produces one float";
    assert!(error.starts_with(told), "{error}");
}

/// An app over these files, each a source of its name, with whatever else is in `rest`.
fn over_files(files: &[(&str, &str)], rest: &str) -> Result<(), String> {
    let dir = tempfile::tempdir().unwrap();
    let mut text = "[app]\ntitle = \"t\"\n".to_string();
    for (file, rows) in files {
        std::fs::write(dir.path().join(file), rows).unwrap();
        let (name, format) = file.split_once('.').unwrap();
        text += &format!(
            "[[source]]\nname = \"{name}\"\nfile = {{ path = \"{file}\", format = \"{format}\" }}\n"
        );
    }
    let manifest = manifest::parse(&(text + rest)).unwrap();
    compile(&manifest, dir.path())
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// A column with nothing in it yet is an ordinary thing in a file that is, and an author who looks
/// sees an empty column and not text. So the sentence says why, and what to do.
#[test]
fn a_column_with_no_value_in_it_is_told_why_it_is_text() {
    let refunds = "[[pane]]\ncell = \"rows\"\n\
                   chart = { kind = \"line\", x = \"day\", y = [\"orders\", \"refunds\"] }\n";
    let why = "column `refunds` is text, and a chart draws numbers (a column with no values in it \
               is read as text; list the source's columns to say what each holds: \
               `column = [{ name = \"refunds\", type = \"float\" }, …]`)";
    for file in [
        (
            "rows.csv",
            "day,orders,refunds\n2026-08-01,3,\n2026-08-02,4,\n",
        ),
        (
            "rows.json",
            r#"[{ "day": "2026-08-01", "orders": 3, "refunds": null }]"#,
        ),
    ] {
        let error = over_files(&[file], refunds).unwrap_err();
        assert_eq!(error, format!("pane `rows`: {why}"), "{}", file.0);
        // And that is what to do.
        let listed = "column = [{ name = \"day\", type = \"text\" }, \
                      { name = \"orders\", type = \"int\" }, { name = \"refunds\", type = \"float\" }]\n";
        assert_eq!(over_files(&[file], &format!("{listed}{refunds}")), Ok(()));
    }

    // A file with no rows at all is the same, and so is what a cell makes of one.
    let sorted = "[[cell]]\nname = \"sorted\"\nfrom = \"rows\"\n[[cell.step]]\n\
                  sort = { column = \"week\" }\n[[pane]]\ncell = \"sorted\"\n\
                  chart = { kind = \"line\", x = \"week\", y = \"revenue\" }\n";
    let error = |rows: &str| over_files(&[("rows.csv", rows)], sorted).unwrap_err();
    let empty = "(a column with no values in it";
    assert!(error("week,region,revenue\n").contains(empty));
    assert!(!error("week,region,revenue\n2026-08-03,north,much\n").contains(empty));

    // Words are words, though another file that reached the cell has none of them.
    let joined = "[[cell]]\nname = \"both\"\nfrom = \"sales\"\n[[cell.step]]\n\
                  join = { with = \"targets\", on = \"rep\", how = \"left\" }\n[[pane]]\n\
                  cell = \"both\"\nchart = { kind = \"line\", x = \"day\", y = \"rep\" }\n";
    let sales = ("sales.csv", "day,rep\n2026-08-01,ann\n");
    let error = over_files(&[sales, ("targets.csv", "rep,target\n")], joined).unwrap_err();
    assert_eq!(
        error,
        "pane `both`: column `rep` is text, and a chart draws numbers"
    );
}

// ── the rows ───────────────────────────────────────────────────────────────────────────

#[test]
fn what_only_the_rows_can_show_takes_the_place_of_the_chart() {
    let by_day = r#"{ kind = "line", x = "day", y = "revenue", by = "region" }"#;
    assert_eq!(
        view(
            by_day,
            "day,region,revenue\n2026-08-07,north,1\n2026-08-07,south,2\n2026-08-07,north,3\n"
        )
        .unwrap_err(),
        "two rows for `2026-08-07` and `north`: a chart draws one number for each. Group the cell \
         first: `group_by = { by = [\"day\", \"region\"], … }`"
    );
    assert_eq!(
        view(
            r#"{ kind = "bar", x = "region", y = "revenue" }"#,
            "region,revenue\nnorth,1\nsouth,2\nnorth,3\n"
        )
        .unwrap_err(),
        "two rows for `north`: a chart draws one number for each. Group the cell first: \
         `group_by = { by = [\"region\"], … }`"
    );
    // Written two ways, where grouping by the text would change nothing.
    for (one, other) in [
        ("2026-08", "2026-08-01"),
        ("2026-08-01T00:00:00Z", "2026-08-01T02:00:00+02:00"),
    ] {
        assert_eq!(
            view(
                r#"{ kind = "line", x = "day", y = "revenue" }"#,
                &format!("day,revenue\n{one},1\n{other},2\n")
            )
            .unwrap_err(),
            format!(
                "`{one}` and `{other}` are the same moment, and a chart draws one number for \
                 each: write the dates in one way"
            )
        );
    }
    let stray = many("day,revenue", 20, |i| {
        if i == 12 {
            "n/a,1".to_string()
        } else {
            format!("2026-08-{:02},1", i + 1)
        }
    });
    assert_eq!(
        view(r#"{ kind = "line", x = "day", y = "revenue" }"#, &stray).unwrap_err(),
        "column `day` holds dates, and in row 12 `n/a`, which is not one (a date is 2026-11-09, \
         2026-11 or 2026-11-09T12:00:00Z)"
    );
}

#[test]
fn a_long_table_and_a_wide_one_make_the_same_view() {
    let long = view(
        r#"{ kind = "line", x = "time", y = "load", by = "part" }"#,
        "time,part,load\n\
         2026-08-01T10:00:00Z,cpu,41\n2026-08-01T10:00:00Z,memory,63\n\
         2026-08-01T10:01:00Z,cpu,44\n2026-08-01T10:01:00Z,memory,64\n",
    );
    let wide = view(
        r#"{ kind = "line", x = "time", y = ["cpu", "memory"] }"#,
        "time,cpu,memory\n2026-08-01T10:00:00Z,41,63\n2026-08-01T10:01:00Z,44,64\n",
    );
    assert_eq!(long, wide);
    let wide = wide.unwrap();
    assert_eq!(along(&wide), r#"{"seconds":[1785578400,1785578460]}"#);
    assert_eq!(series(&wide).len(), 2);
}

#[test]
fn a_scale_runs_upward_and_names_keep_the_order_of_the_cell() {
    for (kind, csv, x) in [
        ("line", "at,n\n3,1\n1,2\n2,3\n", r#"{"numbers":[1,2,3]}"#),
        (
            "column",
            "at,n\n2026-09,1\n2026-08,2\n",
            r#"{"months":[20666,20697]}"#,
        ),
        // One day is enough for the axis to be days.
        (
            "column",
            "at,n\n2026-09,1\n2026-08-31,2\n",
            r#"{"days":[20696,20697]}"#,
        ),
        // As PostgreSQL prints a moment.
        (
            "line",
            "at,n\n2026-08-02 10:00:00+00,1\n2026-08-01 10:00:00+00,2\n",
            r#"{"seconds":[1785578400,1785664800]}"#,
        ),
        // A place on a scale is written in full, but for what a sum left at the end of one.
        (
            "line",
            "at,n\n99,1\n99.9,2\n99.99,3\n99.999,4\n100,5\n0.30000000000000004,6\n",
            r#"{"numbers":[0.3,99,99.9,99.99,99.999,100]}"#,
        ),
        (
            "line",
            "at,n\n0.3,1\n0.30000000000000004,2\n",
            r#"{"numbers":[0.3,0.30000000000000004]}"#,
        ),
        // An offset is taken away, and half a second is a place of its own.
        (
            "line",
            "at,n\n2026-08-01T02:00:00.5+02:00,1\n2026-08-01T00:00:00Z,2\n",
            r#"{"seconds":[1785542400,1785542400.5]}"#,
        ),
        (
            "line",
            "at,n\nmid,1\nearly,2\n",
            r#"{"names":["mid","early"]}"#,
        ),
        // No calendar this page has, and no harm as a name.
        (
            "column",
            "at,n\n2026-W02,1\n2026-W01,2\n",
            r#"{"names":["2026-W02","2026-W01"]}"#,
        ),
        // A bar compares names, whatever they look like.
        ("bar", "at,n\n30,1\n4,2\n", r#"{"names":["30","4"]}"#),
    ] {
        let view = view(&format!(r#"{{ kind = "{kind}", x = "at", y = "n" }}"#), csv).unwrap();
        assert_eq!(along(&view), x, "{csv}");
    }
}

#[test]
fn order_sorts_names_and_series_and_what_it_leaves_out_follows() {
    let csv = "region,plan,n\neast,pro,1\nwest,free,2\nnorth,team,3\nsouth,pro,4\n";
    let bar = view(
        r#"{ kind = "bar", x = "region", y = "n", order = ["north", "west", "nowhere"] }"#,
        csv,
    )
    .unwrap();
    assert_eq!(along(&bar), r#"{"names":["north","west","east","south"]}"#);
    assert_eq!(
        bar.note, None,
        "a name that is not here today is no mistake"
    );
    let by = view(
        r#"{ kind = "bar", x = "region", y = "n", by = "plan", order = ["team"] }"#,
        csv,
    )
    .unwrap();
    let names: Vec<&str> = series(&by).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["team", "pro", "free"]);
    // Which has no say in where a date goes.
    let line = view(
        r#"{ kind = "line", x = "day", y = "n", order = ["2026-08-09"] }"#,
        "day,n\n2026-08-09,1\n2026-08-02,2\n",
    )
    .unwrap();
    assert_eq!(along(&line), r#"{"days":[20667,20674]}"#);
}

#[test]
fn a_missing_number_is_a_gap_and_a_missing_name_a_series() {
    let view = view(
        r#"{ kind = "line", x = "day", y = "n", by = "who" }"#,
        "day,who,n\n2026-08-01,ann,1\n2026-08-02,ann,\n2026-08-03,ann,3\n2026-08-03,,4\n",
    )
    .unwrap();
    assert_eq!(
        series(&view),
        [
            ("ann", vec![Some(1.0), None, Some(3.0)]),
            ("—", vec![None, None, Some(4.0)]),
        ]
    );
    assert_eq!(view.note, None);
}

/// Two sensors read in turn, one of which lost a reading: the line of each goes on over the moments
/// the other was read at, and stops only where its own number is missing.
#[test]
fn a_moment_that_is_another_series_own_is_not_a_gap() {
    let csv =
        "at,who,n\n1,west,20\n2,east,30\n3,west,\n4,east,31\n5,west,22\n6,east,32\n7,west,23\n";
    assert_eq!(
        sent(r#"{ kind = "line", x = "at", y = "n", by = "who" }"#, csv),
        r#"{"view":"chart","x":{"numbers":[1,2,3,4,5,6,7]},"series":["#.to_string()
            + r#"{"name":"west","y":[20,null,null,null,22,null,23],"absent":[1,3,5]},"#
            + r#"{"name":"east","y":[null,30,null,31,null,32,null],"absent":[2,4]}]}"#
    );
    // Nothing joins one column to the next.
    let columns = sent(r#"{ kind = "column", x = "at", y = "n", by = "who" }"#, csv);
    assert!(!columns.contains("absent"), "{columns}");
}

#[test]
fn one_row_is_a_chart_and_so_is_none() {
    let line = r#"{ kind = "line", x = "day", y = "n" }"#;
    assert_eq!(
        sent(line, "day,n\n2026-08-01,7\n"),
        r#"{"view":"chart","x":{"days":[20666]},"series":[{"name":"n","y":[7]}]}"#
    );

    // None at all, which a control can bring about at any time.
    let text = r#"
[app]
title = "t"
[[source]]
name = "rows"
csv = "rows.csv"
[[input]]
name = "least"
slider = { min = 0.0, max = 100.0, step = 1.0, default = 0.0 }
[[cell]]
name = "kept"
from = "rows"
[[cell.step]]
filter = { column = "n", op = "ge", param = "least" }
[[pane]]
cell = "kept"
chart = { kind = "line", x = "day", y = "n", marks = [{ x = "2026-08-01" }] }
"#;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("rows.csv"), "day,n\n2026-08-01,7\n").unwrap();
    let app = compile(&manifest::parse(text).unwrap(), dir.path()).unwrap();
    let (mut session, _) = AppSession::open(Arc::new(app));
    session.full_views();
    session
        .set(&BTreeMap::from([("least".to_string(), Value::float(50.0))]))
        .unwrap();
    let (_, patches) = session.commit();
    match &patches[0].view {
        View::Chart(view) => {
            assert_eq!(series(view), [("n", vec![])]);
            assert_eq!(view.note, None, "there is nothing for a mark to be off");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_empty_column_of_numbers_is_a_chart_of_gaps() {
    // At compile time the CSV has a number in it; the rows read later have none.
    let app = compiled(
        r#"{ kind = "line", x = "day", y = "n" }"#,
        "day,n\n2026-08-01,7\n",
    )
    .unwrap();
    let (mut session, _) = AppSession::open(app);
    session.full_views();
    let empty = Table::new(vec![
        Column::text("day", vec![Some("2026-08-01".to_string())]),
        Column::text("n", vec![None]),
    ])
    .unwrap();
    session
        .set_source("rows", Value::frame(Arc::new(empty)))
        .unwrap();
    let (_, patches) = session.commit();
    match &patches[0].view {
        View::Chart(view) => assert_eq!(series(view), [("n", vec![None])]),
        other => panic!("{other:?}"),
    }
}

// ── the limits ─────────────────────────────────────────────────────────────────────────

#[test]
fn past_what_a_kind_draws_a_sentence_says_what_is_left_out() {
    let numbers = many("at,n", 1340, |i| format!("{},{}", 1340 - i, i % 7));
    let names = many("at,n", 1340, |i| format!("name {i},{}", i % 7));
    let column = r#"{ kind = "column", x = "at", y = "n" }"#;
    let bar = r#"{ kind = "bar", x = "at", y = "n" }"#;
    let line = r#"{ kind = "line", x = "at", y = "n" }"#;
    assert_eq!(note(column, &numbers).unwrap(), "The last 200 of 1340.");
    let days = many("at,n", 209, |i| {
        format!("2026-{:02}-{:02},1", i / 28 + 1, i % 28 + 1)
    });
    assert_eq!(note(column, &days).unwrap(), "The newest 200 of 209.");
    assert_eq!(note(column, &names).unwrap(), "The first 200 of 1340.");
    assert_eq!(note(bar, &names).unwrap(), "The first 50 of 1340.");
    assert_eq!(note(line, &names).unwrap(), "The first 1000 of 1340.");

    let newest = view(column, &numbers).unwrap();
    let kept = series(&newest)[0].1.len();
    assert_eq!(kept, 200);
    assert!(
        along(&newest).starts_with(r#"{"numbers":[1141,"#),
        "the newest"
    );
    assert!(along(&newest).ends_with(",1340]}"));

    let crowd = many("day,who,n", 46, |i| {
        format!("2026-08-{:02},s{},{i}", i / 23 + 1, i % 23)
    });
    let crowded = view(
        r#"{ kind = "line", x = "day", y = "n", by = "who" }"#,
        &crowd,
    )
    .unwrap();
    assert_eq!(crowded.note.as_deref(), Some("8 of 23 series."));
    let drawn: Vec<&str> = series(&crowded).into_iter().map(|(name, _)| name).collect();
    assert_eq!(drawn, ["s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7"]);
}

/// A new version every few days, over most of a year. Only the newest days are drawn, so it is the
/// versions of those days that are, and not the eight oldest with nothing under any of them.
#[test]
fn the_series_drawn_are_those_with_a_number_in_the_rows_that_are_left() {
    let chart = r#"{ kind = "column", x = "day", y = "errors", by = "version" }"#;
    let days_each = |days: usize| {
        let csv = many("day,version,errors", 300, |i| {
            format!(
                "2026-{:02}-{:02},v{},{}",
                i / 28 + 1,
                i % 28 + 1,
                i / days,
                i + 1
            )
        });
        let view = view(chart, &csv).unwrap();
        for (name, y) in series(&view) {
            assert!(
                y.iter().any(Option::is_some),
                "`{name}` has nothing to draw"
            );
        }
        let names: Vec<String> = view.series.iter().map(|s| s.name.clone()).collect();
        (names, view.note.unwrap())
    };
    let (names, note) = days_each(10);
    assert_eq!(names, (10..18).map(|v| format!("v{v}")).collect::<Vec<_>>());
    assert_eq!(note, "The newest 200 of 300. 8 of 30 series.");
    // Ten versions, of which seven were running in those days.
    let (names, note) = days_each(30);
    assert_eq!(names, (3..10).map(|v| format!("v{v}")).collect::<Vec<_>>());
    assert_eq!(note, "The newest 200 of 300.");
}

/// More rows than a line is drawn from, and not one number: an export that has only its dates yet.
#[test]
fn a_long_table_with_no_numbers_in_it_is_a_line_with_nothing_on_it() {
    for chart in [
        r#"{ kind = "line", x = "at", y = "n" }"#,
        r#"{ kind = "line", x = "at", y = "n", by = "who" }"#,
        r#"{ kind = "area", x = "at", y = "n", by = "who", stack = true }"#,
        r#"{ kind = "area", x = "at", y = "n", by = "who", stack = "percent" }"#,
    ] {
        for who in [None, Some("a".to_string())] {
            let table = Table::new(vec![
                Column::int("at", (0..1500).map(Some).collect()),
                Column::text("who", vec![who; 1500]),
                Column::int("n", vec![None; 1500]),
            ]);
            let app = compiled(chart, "at,who,n\n1,a,1\n").unwrap();
            let (mut session, _) = AppSession::open(app);
            let rows = Value::frame(Arc::new(table.unwrap()));
            session.set_source("rows", rows).unwrap();
            session.commit();
            let View::Chart(view) = session.full_views().remove(0).view else {
                panic!("{chart} is no chart")
            };
            assert_eq!(view.series.len(), 1);
            assert!(view.series[0].y.iter().all(|y| y.0.is_none()), "{chart}");
        }
    }
}

#[test]
fn a_day_of_seconds_is_thinned_to_its_peaks_in_every_series() {
    let csv = many("at,p50,p95", 86_400, |i| {
        let spike = if i == 51_234 { 900 } else { i % 50 };
        let dip = if i == 70_001 { -40 } else { (i % 90) as i64 };
        format!("{i},{dip},{spike}")
    });
    let view = view(r#"{ kind = "line", x = "at", y = ["p50", "p95"] }"#, &csv).unwrap();
    let rows = series(&view)[0].1.len();
    assert!(rows <= 1000);
    assert_eq!(
        view.note,
        Some(format!(
            "Drawn from {rows} of 86,400 points, every peak kept."
        ))
    );
    assert!(series(&view)[0].1.contains(&Some(-40.0)));
    assert!(series(&view)[1].1.contains(&Some(900.0)));
    assert!(along(&view).starts_with(r#"{"numbers":[0,"#), "the first");
    assert!(along(&view).ends_with(",86399]}"), "and the last");
}

#[test]
fn top_keeps_the_largest_and_adds_up_the_rest_over_every_row() {
    let csv = many("region,plan,n", 120, |i| {
        format!(
            "r{},{},{}",
            i / 2,
            if i % 2 == 0 { "pro" } else { "free" },
            i / 2
        )
    });
    let view = view(
        r#"{ kind = "bar", x = "region", y = "n", by = "plan", top = 2 }"#,
        &csv,
    )
    .unwrap();
    // 0 to 57, for each plan: the sixty rows are more than a bar draws, and all of them count.
    assert_eq!(
        series(&view),
        [
            ("pro", vec![Some(58.0), Some(59.0), Some(1653.0)]),
            ("free", vec![Some(58.0), Some(59.0), Some(1653.0)]),
        ]
    );
    assert_eq!(along(&view), r#"{"names":["r58","r59","Other (58)"]}"#);
    assert!(view.other_row);
    assert_eq!(view.note, None);
}

#[test]
fn top_ranks_what_is_drawn_and_puts_nothing_after_every_loss() {
    let bar = |rest: &str, csv: &str| {
        let chart = format!(r#"{{ kind = "bar", x = "region", y = "n", {rest} }}"#);
        view(&chart, csv).unwrap()
    };
    let view = bar(
        "top = 2",
        "region,n\nnorth,-5\nsouth,-1\neast,-100\nwest,\n",
    );
    assert_eq!(along(&view), r#"{"names":["north","south","Other (2)"]}"#);
    assert_eq!(
        series(&view),
        [("n", vec![Some(-5.0), Some(-1.0), Some(-100.0)])]
    );

    // `a` has its thousand in a ninth series, which is left out: it is not the largest drawn.
    let mut csv = many("region,plan,n", 40, |i| {
        format!(
            "{},p{},{}",
            ["b", "c", "d", "e", "f"][i / 8],
            i % 8,
            50 - i / 8
        )
    });
    csv += "a,p8,1000\n";
    let view = bar(r#"by = "plan", top = 1"#, &csv);
    assert_eq!(along(&view), r#"{"names":["b","Other (5)"]}"#);
    assert_eq!(view.note.as_deref(), Some("8 of 9 series."));
}

#[test]
fn what_has_no_place_on_the_axis_is_said_under_the_chart() {
    let line =
        |rest: &str| format!(r#"{{ kind = "line", x = "day", y = "n", by = "who", {rest} }}"#);
    let csv = "day,who,n\n2026-08-01,north,1\n2026-08-02,south,2\n,south,3\n,south,4\n,north,5\n";
    assert_eq!(
        note(&line(r#"legend = true"#), csv).unwrap(),
        "3 rows with no `day` left out."
    );
    let csv = "day,who,n\n2026-08-01,north,1\n2026-08-02,south,2\n";
    for rest in [
        r#"series.nroth = "blue""#,
        r#"order = ["nroth"]"#,
        r#"order = ["nroth"], series.nroth = "blue""#,
    ] {
        assert_eq!(
            note(&line(rest), csv).unwrap(),
            "No series named `nroth` — did you mean `north`?",
            "{rest}"
        );
    }
    // Filtered away, or the other half of a pair that differs by a letter: neither is a mistake.
    for rest in [
        r#"series.west = "blue""#,
        r#"series.north = "red", series.nroth = "blue""#,
    ] {
        assert_eq!(note(&line(rest), csv), None, "{rest}");
    }
    // Names that differ by as little as a slip and are different things. Whoever filters a page
    // would be told of a mistake that nobody made.
    for (written, here) in [
        ("2024", ["2025", "2026"]),
        ("Q1", ["Q2", "Q4"]),
        ("p95", ["p50", "p99"]),
        ("eu-west", ["us-west", "us-east"]),
        ("team-a", ["team-b", "team-c"]),
        ("team-1", ["team-2", "team-3"]),
    ] {
        let [one, two] = here;
        let csv = format!("day,who,n\n2026-08-01,{one},1\n2026-08-02,{two},2\n");
        for rest in [
            format!(r#"series."{written}" = "blue""#),
            format!(r#"order = ["{written}", "{one}"]"#),
        ] {
            assert_eq!(note(&line(&rest), &csv), None, "{rest}");
        }
    }
    // `order` sorts the names along the axis too, and there it is a name of that column.
    let bar = r#"{ kind = "bar", x = "who", y = "n", order = ["nroth", "south"] }"#;
    assert_eq!(
        note(bar, csv).unwrap(),
        "No `who` named `nroth` — did you mean `north`?"
    );
    // An axis goes from its first row to its last. What touches it is drawn, and the rest is said:
    // a mark nobody sees and nobody mentions would look like a mistake of the page.
    for (x, off) in [
        (r#""2026-08-01""#, false),
        (r#""2026-08-02""#, false),
        (r#"["2026-07-01", "2026-08-01"]"#, false),
        (r#"["2026-07-01", "2026-09-01"]"#, false),
        (r#""2026-07-31""#, true),
        (r#""2026-08-03""#, true),
        (r#"["2026-08-03", "2026-09-01"]"#, true),
        (r#""soon""#, true),
        ("7", true),
    ] {
        let mark = format!(r#"marks = [{{ x = {x}, label = "Price change" }}]"#);
        let said = "The mark `Price change` is not on this axis.";
        assert_eq!(
            note(&line(&mark), csv).as_deref(),
            off.then_some(said),
            "{x}"
        );
    }
    // Numbers are a scale as well.
    for (x, off) in [
        ("4", false),
        ("[0, 1]", false),
        ("5", true),
        (r#""4""#, true),
    ] {
        let chart = format!(r#"{{ kind = "column", x = "at", y = "n", marks = [{{ x = {x} }}] }}"#);
        let note = note(&chart, "at,n\n1,1\n4,2\n");
        assert_eq!(note.is_some(), off, "{x}: {note:?}");
    }
    assert_eq!(
        note(
            r#"{ kind = "bar", x = "who", y = "n", marks = [{ x = ["north", "east"] }] }"#,
            csv
        )
        .unwrap(),
        "The mark `north to east` is not on this axis."
    );
}

// ── the numbers ────────────────────────────────────────────────────────────────────────

/// A chart of `n` against names, over one column of values as they are.
fn over(options: &str, column: Column) -> Result<ChartView, String> {
    let app = compiled(
        &format!(r#"{{ kind = "bar", x = "at", y = "n"{options} }}"#),
        "at,n\na,1\n",
    )?;
    let (mut session, _) = AppSession::open(app);
    let names = (0..column.data.len())
        .map(|i| Some(format!("r{i}")))
        .collect();
    let table = Table::new(vec![Column::text("at", names), column]).unwrap();
    session.set_source("rows", Value::frame(Arc::new(table)))?;
    session.commit();
    match session.full_views().remove(0).view {
        View::Chart(view) => Ok(view),
        View::Error { message, .. } => Err(message),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_number_that_is_not_one_is_a_gap_and_the_largest_int_is_still_a_number() {
    let floats = Column::float(
        "n",
        vec![
            Some(f64::NAN),
            Some(f64::INFINITY),
            Some(f64::NEG_INFINITY),
            None,
            Some(-0.0),
            Some(1.5),
        ],
    );
    let view = over("", floats).unwrap();
    assert_eq!(
        serde_json::to_string(&view.series).unwrap(),
        r#"[{"name":"n","y":[null,null,null,null,0,1.5]}]"#
    );
    let ints = Column::int(
        "n",
        vec![
            Some(i64::MAX),
            Some(i64::MIN),
            Some(9_007_199_254_740_993),
            None,
        ],
    );
    let view = over("", ints).unwrap();
    let numbers = &series(&view)[0].1;
    assert_eq!(numbers[0], Some(i64::MAX as f64));
    assert_eq!(numbers[1], Some(i64::MIN as f64));
    assert_eq!(numbers[2], Some(9_007_199_254_740_992.0));
    assert_eq!(numbers[3], None);
}

#[test]
fn two_ints_an_f64_cannot_tell_apart_are_two_places() {
    let view = view(
        r#"{ kind = "line", x = "id", y = "n" }"#,
        "id,n\n9007199254740993,1\n9007199254740992,2\n",
    )
    .unwrap();
    assert_eq!(series(&view), [("n", vec![Some(2.0), Some(1.0)])]);
}

#[test]
fn nothing_finer_than_the_text_or_the_drawing_needs_is_sent() {
    let numbers = || Column::float("n", vec![Some(589_693.590_000_000_1), Some(123.456_789)]);
    let y = |options| series(&over(options, numbers()).unwrap())[0].1.clone();
    assert_eq!(y(""), [Some(589_693.59), Some(123.46)]);
    assert_eq!(y(", decimals = 0"), [Some(589_694.0), Some(123.0)]);
    assert_eq!(
        y(r#", format = "compact""#),
        [Some(589_700.0), Some(123.46)]
    );
    // When the text says less than the drawing can place, the drawing decides.
    let small = Column::float("n", vec![Some(4.271_828), Some(1.0)]);
    let view = over(", decimals = 0", small).unwrap();
    assert_eq!(series(&view)[0].1, [Some(4.272), Some(1.0)]);
    // As `docs/CHARTS.md` tells whoever thinks of `decimals` as a way to keep a number.
    let whole = Column::float("n", vec![Some(45.32)]);
    let view = over(", decimals = 0, max = 100", whole).unwrap();
    assert_eq!(series(&view)[0].1, [Some(45.3)]);
}

#[test]
fn a_change_nobody_could_see_sends_nothing_and_options_are_sent_once() {
    let app = compiled(
        r#"{ kind = "bar", x = "at", y = "n", prefix = "$" }"#,
        "at,n\na,100\nb,250.5\n",
    )
    .unwrap();
    let (mut session, trace) = AppSession::open(app);
    let init = serde_json::to_string(&session.init_message(&trace, None)).unwrap();
    assert!(
        init.contains(r#""pane":"chart","chart":{"kind":"bar","x":"at","y":"n","prefix":"$"}"#),
        "{init}"
    );

    let mut refreshed = |a: f64| {
        let names = vec![Some("a".to_string()), Some("b".to_string())];
        let table = Table::new(vec![
            Column::text("at", names),
            Column::float("n", vec![Some(a), Some(250.5)]),
        ])
        .unwrap();
        session
            .set_source("rows", Value::frame(Arc::new(table)))
            .unwrap();
        serde_json::to_string(&session.commit().1).unwrap()
    };
    assert_eq!(refreshed(100.000_001), "[]");
    let patch = refreshed(101.0);
    assert!(patch.contains(r#""y":[101,250.5]"#), "{patch}");
    assert!(
        !patch.contains("prefix") && !patch.contains("kind"),
        "{patch}"
    );
}

// ── on the wire ────────────────────────────────────────────────────────────────────────

#[test]
fn every_shape_of_view_is_read_and_written_back_unchanged() {
    for frame in [
        r#"{"view":"chart","x":{"days":[20668,20675]},"series":[{"name":"north","y":[581914.71,null]},{"name":"south","y":[602692,611003.5]}]}"#,
        r#"{"view":"chart","x":{"months":[20635,20666]},"series":[{"name":"orders","y":[3,0]}]}"#,
        r#"{"view":"chart","x":{"seconds":[1785542400,1785546000.5]},"series":[{"name":"orders","y":[3,0]}]}"#,
        r#"{"view":"chart","x":{"names":["email","search","social","partner","display","Other (3)"]},"series":[{"name":"signups","y":[23330,10042,7764,3976,2210,1804]}],"other_row":true}"#,
        r#"{"view":"chart","x":{"names":["cluster_cpu"]},"series":[{"name":"cluster_cpu","y":[62.4]}]}"#,
        r#"{"view":"chart","x":{"numbers":[1200.5,840,96]},"series":[{"name":"signups","y":[310,205,18]}],"points":{"names":["spring","brand","test"],"size":[91000,64000,4100],"groups":["search","social"],"group":[0,1,0]}}"#,
        r#"{"view":"chart","x":{"edges":[0,60,120,180]},"series":[{"name":"rows","y":[41,212,97]}]}"#,
        r#"{"view":"chart","x":{"names":["Opening","New","Churn","Total"]},"series":[{"name":"change","y":[null,18200,-6400,null]},{"name":"Total","y":[120000,138200,131800,131800]}]}"#,
        r#"{"view":"chart","x":{"names":["search","social","free","pro"]},"series":[],"flow":{"stages":[2,2],"links":[[0,2,310],[0,3,92],[1,2,205]],"through":[[0,402,0],[0,205,0],[515,0,0],[92,0,0]]}}"#,
        r#"{"view":"chart","x":{"days":[20668,20675]},"series":[{"name":"p95","y":[118.4,240]}],"note":"Drawn from 1000 of 86,400 points, every peak kept."}"#,
    ] {
        let view: View = serde_json::from_str(frame).unwrap();
        assert!(matches!(view, View::Chart(_)));
        assert_eq!(serde_json::to_string(&view).unwrap(), frame);
    }
}

#[test]
fn a_page_that_computes_its_own_half_is_given_its_charts() {
    let app = |chart: &str| {
        let text = format!(
            r#"
[app]
title = "t"
[[source]]
name = "rows"
csv = "rows.csv"
[[input]]
name = "least"
slider = {{ min = 0.0, max = 100.0, step = 1.0, default = 0.0 }}
[[cell]]
name = "kept"
from = "rows"
place = "client"
[[cell.step]]
filter = {{ column = "revenue", op = "ge", param = "least" }}
[[pane]]
cell = "kept"
{chart}
"#
        );
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("rows.csv"), SALES).unwrap();
        compile(&manifest::parse(&text).unwrap(), dir.path()).unwrap()
    };
    let with = app(r#"chart = { kind = "column", x = "week", y = "revenue", max = 9 }"#);
    let half = manifest::parse(&with.client_half.unwrap().manifest).unwrap();
    assert_eq!(
        serde_json::to_string(&half.pane[0].chart).unwrap(),
        r#"{"kind":"column","x":"week","y":"revenue","max":9.0}"#
    );
    let without = app("table = {}");
    assert!(!without.client_half.unwrap().manifest.contains("chart"));
}

#[test]
fn an_app_without_a_chart_never_mentions_one() {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let app = load(&examples.join("sales.toml")).unwrap();
    assert!(!app
        .panes
        .iter()
        .any(|pane| matches!(pane.kind, PaneKind::Chart { .. })));
    let (mut session, trace) = AppSession::open(Arc::new(app));
    let init = session.init_message(&trace, None);
    assert!(matches!(init, ServerMessage::Init { .. }));
    assert!(!serde_json::to_string(&init).unwrap().contains("chart"));
}

/// The page writes a chart's numbers in its own script and a metric's are written here. Both read
/// this one list, so the same number beside itself reads the same.
#[test]
fn a_number_is_written_as_the_page_writes_it() {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Case {
        value: Option<f64>,
        options: Options,
        text: String,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields, default)]
    #[derive(Default)]
    struct Options {
        format: NumberFormat,
        decimals: Option<usize>,
        prefix: String,
        suffix: String,
    }

    let cases: Vec<Case> = serde_json::from_str(include_str!("number_words.json")).unwrap();
    assert!(cases.len() > 20, "the list was read");
    for Case {
        value,
        options: o,
        text,
    } in cases
    {
        let number = value.map_or(Value::Null, Value::float);
        assert_eq!(
            metric_text(&number, o.decimals, o.format, &o.prefix, &o.suffix),
            text,
            "{value:?}"
        );
    }
}

// ── the guide ──────────────────────────────────────────────────────────────────────────

/// Every chart in docs/CHARTS.md, over one table that has all the columns they name.
#[test]
fn every_sample_of_the_guide_is_drawn() {
    const ROWS: &str = "\
day,time,week,month,region,plan,segment,team,channel,campaign,pipeline,skill,step,from,to,kind,\
revenue,cpu,memory,cost,orders,signups,spend,impressions,points,won,lost,moved,goal,late,errors,\
score,people,visitors,done,duration,amount
2026-08-01,2026-08-01T10:00:00Z,2026-W31,2026-08,north,team,smb,ml,search,s-1,raw,speed,Opening,\
search,home,bug,9,41,63,4,12,5,8,900,3,7,2,1,6,0,3,4,900,4200,80,120,100
2026-08-02,2026-08-02T10:00:00Z,2026-W32,2026-09,south,enterprise,mid,data,social,s-2,clean,quality,\
New,home,pricing,chore,8,44,63,5,9,6,7,700,2,9,1,2,7,2.5,0,3,400,2900,60,340,20
2026-08-03,2026-08-03T10:00:00Z,2026-W33,2026-10,west,starter,large,web,email,s-3,load,uptime,\
Closing,home,left,feature,7,52,64,6,11,4,9,800,5,8,3,1,8,1,7,5,200,1300,130,90,120
";
    let guide = include_str!("../../../docs/CHARTS.md");
    let mut samples = Vec::new();
    for block in guide.split("```toml\n").skip(1) {
        let (block, _) = block.split_once("```").unwrap();
        if let Some((_, keys)) = block.split_once("[pane.chart]\n") {
            samples.push(format!("[pane.chart]\n{keys}"));
        }
        let short = block.lines().filter(|l| l.starts_with("chart = "));
        samples.extend(short.map(str::to_string));
    }
    for kind in KINDS.split(", ").map(|word| word.trim_matches('`')) {
        let shown = samples
            .iter()
            .any(|sample| sample.contains(&format!("kind = \"{kind}\"")));
        assert!(shown, "the guide has no `{kind}` to copy");
    }

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("rows.csv"), ROWS).unwrap();
    for sample in samples {
        let text = format!(
            "[app]\ntitle = \"The guide\"\n[[source]]\nname = \"rows\"\ncsv = \"rows.csv\"\n\
             [[cell]]\nname = \"one\"\nfrom = \"rows\"\n[[cell.step]]\nscalar = {{ column = \"points\" }}\n\
             [[pane]]\ncell = \"{}\"\n{sample}\n",
            if sample.contains("kind = \"gauge\"") { "one" } else { "rows" }
        );
        let app = manifest::parse(&text)
            .map_err(|e| e.to_string())
            .and_then(|m| compile(&m, dir.path()).map_err(|e| e.to_string()))
            .unwrap_or_else(|told| panic!("{sample}\n{told}"));
        let (mut session, _) = AppSession::open(Arc::new(app));
        match session.full_views().remove(0).view {
            View::Chart(_) => {}
            other => panic!("{sample}\n{other:?}"),
        }
    }
}
