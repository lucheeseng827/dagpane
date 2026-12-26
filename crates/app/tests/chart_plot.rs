//! Stacks, combinations and the looks of a plot: what the page is sent for them, and what an author
//! is told.

mod charts;

use std::sync::Arc;

use charts::{compiled, view};
use dagpane_app::view::{metric_text, NumberFormat};
use dagpane_app::{AppSession, ChartView};
use dagpane_core::Value;

fn numbers(view: &ChartView, series: &str) -> Vec<Option<f64>> {
    let found = view.series.iter().find(|s| s.name == series);
    found.expect(series).y.iter().map(|n| n.0).collect()
}

/// The sum of what is sent for row `r`, as somebody adding it up on paper has it.
fn sum(view: &ChartView, r: usize) -> f64 {
    let sum: f64 = view.series.iter().filter_map(|s| s.y[r].0).sum();
    format!("{sum:.14e}").parse().unwrap()
}

/// The same numbers every time: a failure that cannot be had again is no use to anybody.
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> f64 {
        self.0 = self.0 * 16_807 % 2_147_483_647;
        self.0 as f64 / 2_147_483_647.0
    }
}

/// What `dagpane check` says of `chart`, without the pane's name before it.
fn told(chart: &str, csv: &str) -> String {
    let error = compiled(chart, csv).expect_err(chart);
    error.split_once(": ").unwrap().1.to_string()
}

// ── stacks add up ──────────────────────────────────────────────────────────────────────

#[test]
fn three_thirds_are_a_whole() {
    let csv = "x,a,b,c\nk,0.333333,0.333333,0.333334\nm,33.3333,33.3333,33.3334\n";
    let piled = view(
        r#"{ kind = "column", x = "x", y = ["a", "b", "c"], stack = true }"#,
        csv,
    )
    .unwrap();
    assert_eq!(sum(&piled, 0), 1.0);
    assert_eq!(sum(&piled, 1), 100.0);
    // Side by side they are three numbers, and each is the nearest to its own.
    let beside = view(r#"{ kind = "column", x = "x", y = ["a", "b", "c"] }"#, csv).unwrap();
    assert_eq!(numbers(&beside, "a"), [Some(0.333), Some(33.33)]);
}

/// Whoever adds up what the page is sent gets the number that all of the digits come to, however
/// the chart writes its numbers and whatever size they are.
#[test]
fn the_parts_of_a_stack_add_up_to_the_total_as_it_is_written() {
    let mut dice = Dice(20_260_801);
    let mut uneven = 0;
    for size in [0.0001, 0.3, 7.0, 4_000.0, 2.5e6, 1e12] {
        for (options, decimals, format) in [
            (", decimals = 0", Some(0), NumberFormat::Grouped),
            (", decimals = 2", Some(2), NumberFormat::Grouped),
            (", decimals = 6", Some(6), NumberFormat::Plain),
            (
                r#", decimals = 2, format = "compact""#,
                Some(2),
                NumberFormat::Compact,
            ),
            (
                r#", stack = "percent", decimals = 1"#,
                Some(1),
                NumberFormat::Grouped,
            ),
        ] {
            if size > 1e6 && decimals == Some(6) {
                continue; // more digits than an f64 has
            }
            let (mut csv, mut rows) = ("at,a,b,c,d,e".to_string(), Vec::new());
            for r in 0..150 {
                let parts: Vec<f64> = (0..5)
                    .map(|_| {
                        if dice.roll() < 0.1 {
                            0.0
                        } else {
                            dice.roll() * size
                        }
                    })
                    .collect();
                rows.push(parts.clone());
                let cells: Vec<String> = parts.iter().map(f64::to_string).collect();
                csv += &format!("\n{r},{}", cells.join(","));
            }
            let stack = if options.contains("stack") {
                ""
            } else {
                ", stack = true"
            };
            let view = view(
                &format!(
                    r#"{{ kind = "column", x = "at", y = ["a", "b", "c", "d", "e"]{stack}{options} }}"#
                ),
                &csv,
            )
            .unwrap();
            let text = |v: f64| metric_text(&Value::float(v), decimals, format, "", "");
            for (r, parts) in rows.iter().enumerate() {
                let total: f64 = parts.iter().sum();
                assert_eq!(
                    text(sum(&view, r)),
                    text(total),
                    "{options}: {total} in row {r}"
                );
                for (series, part) in view.series.iter().zip(parts) {
                    let sent = series.y[r].0.unwrap();
                    assert!(
                        (sent - part).abs() <= total * 0.01 && (*part != 0.0 || sent == 0.0),
                        "{options}: {part} is sent as {sent} in row {r}"
                    );
                }
                uneven += usize::from(sum(&view, r) != total);
            }
        }
    }
    assert!(uneven > 3_000, "nearly every row was rounded: {uneven}");
}

/// Which one it is may not depend on anything but the rows, or the same rows would be sent twice.
#[test]
fn of_parts_that_lose_the_same_the_first_is_moved() {
    let view = view(
        r#"{ kind = "column", x = "x", y = ["a", "b", "c"], stack = true }"#,
        "x,a,b,c\nk,33.333333,33.333333,33.333333\n",
    )
    .unwrap();
    assert_eq!(numbers(&view, "a"), [Some(33.34)]);
    assert_eq!(numbers(&view, "b"), [Some(33.33)]);
    assert_eq!(numbers(&view, "c"), [Some(33.33)]);
}

#[test]
fn what_is_folded_away_is_still_in_the_sum() {
    let mut csv = "x,who,n\n".to_string();
    for s in 0..12 {
        csv += &format!("k,s{s},{}\n", 1.0 / f64::from(s + 3));
    }
    let view = view(
        r#"{ kind = "bar", x = "x", y = "n", by = "who", stack = true }"#,
        &csv,
    )
    .unwrap();
    assert_eq!(view.series.len(), 8);
    let total: f64 = (0..12).map(|s| 1.0 / f64::from(s + 3)).sum();
    assert_eq!(format!("{:.2}", sum(&view, 0)), format!("{total:.2}"));
}

// ── shares ─────────────────────────────────────────────────────────────────────────────

#[test]
fn a_stack_of_shares_is_sent_the_amounts() {
    // A small row beside a huge one: its shares are as fine as the other's.
    let view = view(
        r#"{ kind = "column", x = "x", y = ["a", "b"], stack = "percent", decimals = 0 }"#,
        "x,a,b\nhuge,4000000,1000000\nsmall,0.012,0.004\n",
    )
    .unwrap();
    assert_eq!(numbers(&view, "a"), [Some(4_000_000.0), Some(0.012)]);
    assert_eq!(numbers(&view, "b"), [Some(1_000_000.0), Some(0.004)]);
    assert_eq!(view.note, None);
}

#[test]
fn a_row_of_nothing_has_no_shares_and_that_is_said() {
    let chart = r#"{ kind = "area", x = "day", y = ["a", "b"], stack = "percent" }"#;
    let note = |csv: &str| view(chart, csv).unwrap().note;
    assert_eq!(note("day,a,b\n2026-08-01,1,2\n2026-08-02,3,4\n"), None);
    assert_eq!(
        note("day,a,b\n2026-08-01,1,2\n2026-08-02,0,0\n").as_deref(),
        Some("`2026-08-02` adds up to 0, so it has no shares.")
    );
    assert_eq!(
        note("day,a,b\n2026-08-01,0,0\n2026-08-02,0,0\n2026-08-03,1,2\n").as_deref(),
        Some("2 of 3 rows add up to 0, so they have no shares.")
    );
    // A row with no number is a gap, and that is another thing.
    assert_eq!(note("day,a,b\n2026-08-01,1,2\n2026-08-02,,\n"), None);
    let amounts = chart.replace(r#""percent""#, "true");
    let view = view(&amounts, "day,a,b\n2026-08-01,1,2\n2026-08-02,0,0\n");
    assert_eq!(view.unwrap().note, None, "a stack of amounts shows a zero");
}

/// A sum with a part missing from it is a smaller one than it should be, and looks like any other.
#[test]
fn a_sum_with_a_number_missing_is_said_to_be_one() {
    let note = |stack: &str, csv: &str| {
        let chart = format!(r#"{{ kind = "column", x = "day", y = ["a", "b"], stack = {stack} }}"#);
        view(&chart, csv).unwrap().note
    };
    let one = "day,a,b\n2026-08-01,1,2\n2026-08-02,3,\n";
    assert_eq!(
        note("true", one).as_deref(),
        Some("`2026-08-02` has a number missing, so its total is of the others.")
    );
    assert_eq!(
        note(r#""percent""#, one).as_deref(),
        Some("`2026-08-02` has a number missing, so its shares are of the others.")
    );
    let two = "day,a,b\n2026-08-01,1,\n2026-08-02,,4\n2026-08-03,1,2\n";
    assert_eq!(
        note("true", two).as_deref(),
        Some("2 of 3 rows have a number missing, so their totals are of the others.")
    );
    assert_eq!(note("false", two), None, "side by side nothing is added up");
    // A part with no row at all is not missing: there was none.
    let long = "day,who,n\n2026-08-01,a,1\n2026-08-02,a,1\n2026-08-02,b,2\n";
    let chart = r#"{ kind = "column", x = "day", y = "n", by = "who", stack = true }"#;
    assert_eq!(view(chart, long).unwrap().note, None);
}

// ── what a stack cannot show ───────────────────────────────────────────────────────────

#[test]
fn a_loss_piles_below_zero_in_columns_and_nowhere_else() {
    let csv = "week,won,lost\n2026-08-03,5,-2\n2026-08-10,4,-1\n";
    let chart = |kind: &str, stack: &str| {
        format!(r#"{{ kind = "{kind}", x = "week", y = ["won", "lost"], stack = {stack} }}"#)
    };
    for kind in ["column", "bar"] {
        let view = view(&chart(kind, "true"), csv).unwrap();
        assert_eq!(numbers(&view, "lost").iter().flatten().sum::<f64>(), -3.0);
    }
    for (kind, stack, who) in [
        ("area", "true", "a stacked `area`"),
        ("area", r#""percent""#, "a stack of shares"),
        ("column", r#""percent""#, "a stack of shares"),
    ] {
        assert_eq!(
            view(&chart(kind, stack), csv).unwrap_err(),
            format!("`2026-08-03` is -2: {who} has no way to show a number below zero. A `bar` draws one")
        );
    }
}

#[test]
fn the_line_of_a_combo_is_no_part_of_its_stack() {
    let csv = "week,won,lost,net\n2026-08-03,10,30,-20\n2026-08-10,20,20,0.123456\n";
    let shares = view(
        r#"{ kind = "combo", x = "week", y = ["won", "lost"], line = "net", stack = "percent" }"#,
        csv,
    )
    .expect("a line may go below zero over a stack of shares");
    assert_eq!(numbers(&shares, "net"), [Some(-20.0), Some(0.123)]);
    // And it does not count towards the sum: a row of nothing but a line has no shares.
    let empty = view(
        r#"{ kind = "combo", x = "week", y = ["won", "lost"], line = "net", stack = "percent" }"#,
        "week,won,lost,net\n2026-08-03,0,0,7\n2026-08-10,1,1,7\n",
    );
    assert!(empty
        .unwrap()
        .note
        .unwrap()
        .starts_with("`2026-08-03` adds up to 0"));
}

// ── gaps in a stack ────────────────────────────────────────────────────────────────────

/// A stacked area goes on without a part that has no row there, and stops at a number that is
/// missing. The page has to be told which it is at the ends as well, where a line needs no telling.
#[test]
fn a_part_that_is_not_there_yet_is_told_from_a_number_that_is_missing() {
    let csv = "day,who,n\n2026-08-01,old,5\n2026-08-02,old,6\n2026-08-02,new,1\n\
               2026-08-03,old,\n2026-08-03,new,2\n2026-08-04,old,7\n";
    let chart = |stack: &str| {
        let chart = format!(r#"{{ kind = "area", x = "day", y = "n", by = "who"{stack} }}"#);
        let view = view(&chart, csv).unwrap();
        let absent = view
            .series
            .iter()
            .map(|s| (s.name.clone(), s.absent.clone()));
        absent.collect::<Vec<_>>()
    };
    let named = |old: &[usize], new: &[usize]| {
        vec![
            ("old".to_string(), old.to_vec()),
            ("new".to_string(), new.to_vec()),
        ]
    };
    assert_eq!(chart(", stack = true"), named(&[], &[0, 3]));
    assert_eq!(chart(""), named(&[], &[]));
}

/// Neither series is at its highest where the two of them are.
#[test]
fn a_thinned_stack_keeps_the_peaks_of_what_it_adds_up_to() {
    let mut csv = "at,a,b".to_string();
    for i in 0..20_000 {
        let (a, b) = match i % 40 {
            _ if i == 12_345 => (80, 80),
            0..=19 => (100, 10),
            _ => (10, 100),
        };
        csv += &format!("\n{i},{a},{b}");
    }
    let chart = r#"{ kind = "area", x = "at", y = ["a", "b"], stack = true }"#;
    let view = view(chart, &csv).unwrap();
    let rows = view.series[0].y.len();
    assert!(rows <= 1000);
    let peak = (0..rows).map(|r| sum(&view, r)).fold(0.0, f64::max);
    assert_eq!(peak, 160.0);
}

// ── looks ──────────────────────────────────────────────────────────────────────────────

#[test]
fn the_customised_line_of_the_guide_is_sent_as_it_is_written() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("rows.csv"),
        "day,region,revenue\n2026-08-11,north,4100\n2026-08-11,west,900\n2026-08-12,north,5200\n",
    )
    .unwrap();
    let text = r#"
[app]
title = "Chart"

[[source]]
name = "revenue_by_region"
csv = "rows.csv"

[[pane]]
cell = "revenue_by_region"
title = "Revenue by region"
layout = { height = 320 }

[pane.chart]
kind = "line"
x = "day"
y = "revenue"
by = "region"
order = ["north", "south", "east", "west"]
curve = "smooth"
dots = "last"
prefix = "$"
provisional = true
marks = [
  { y = 5000, label = "Goal" },
  { x = "2026-08-12", label = "Price change" },
  { x = ["2026-08-20", "2026-08-22"], label = "Outage" },
]
series.north = "blue"
series.south = ["blue", "violet"]
series.west = { color = "grey", label = "West (closed)", dashed = true }
"#;
    let manifest = dagpane_app::manifest::parse(text).unwrap();
    let app = Arc::new(dagpane_app::compile(&manifest, dir.path()).unwrap());
    let (mut session, trace) = AppSession::open(app);
    let init = serde_json::to_value(session.init_message(&trace, None)).unwrap();
    let chart = &init["panes"][0]["chart"];
    for (key, value) in [
        ("curve", serde_json::json!("smooth")),
        ("dots", serde_json::json!("last")),
        ("provisional", serde_json::json!(true)),
    ] {
        assert_eq!(chart[key], value, "{chart}");
    }
    assert_eq!(
        chart["series"]["south"]["color"],
        serde_json::json!(["blue", "violet"])
    );
    assert_eq!(chart["series"]["west"]["dashed"], serde_json::json!(true));
}

#[test]
fn a_look_for_the_other_half_of_a_combo_is_refused() {
    let csv = "week,won,lost\n2026-08-03,5,2\n";
    let chart = |look: &str| {
        format!(
            r#"{{ kind = "combo", x = "week", y = "won", line = "lost", series = {{ {look} }} }}"#
        )
    };
    assert_eq!(
        told(&chart("lost = { fill = \"dotted\" }"), csv),
        "`series.lost.fill` does nothing: a `combo` draws `lost` as a line, which has nothing to fill"
    );
    assert_eq!(
        told(&chart("won = { dashed = true }"), csv),
        "`series.won.dashed` does nothing: a `combo` draws `won` as columns, which have no line to dash"
    );
    compiled(
        &chart(r#"won = { fill = "hatched" }, lost = { color = "grey", dashed = true }"#),
        csv,
    )
    .expect("the other way round");
}
