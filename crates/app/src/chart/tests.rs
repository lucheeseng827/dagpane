//! What can only be asked from inside: the rule table, what a check says without a cell to ask it of,
//! and the arithmetic. What a manifest and a page can see is in `tests/chart.rs`.

use dagpane_core::{Column as Values, Table};

use super::*;
use crate::view::metric_text;

/// The columns the sentences of these tests are about.
fn schema() -> Vec<(String, ColumnType)> {
    [
        ("week", ColumnType::Text),
        ("region", ColumnType::Text),
        ("plan", ColumnType::Text),
        ("revenue", ColumnType::Float),
        ("cost", ColumnType::Float),
    ]
    .map(|(name, ty)| (name.to_string(), ty))
    .to_vec()
}

fn parsed(text: &str) -> Chart {
    #[derive(Deserialize)]
    struct Pane {
        chart: Chart,
    }
    let pane: Pane = toml::from_str(&format!("chart = {text}")).unwrap();
    pane.chart
}

/// What a chart over the cell `t` is told.
fn told(chart: &str, holds: Holds<'_>) -> Result<(), String> {
    parsed(chart).check("t", holds)
}

/// No manifest can say this, and whoever builds a `Chart` in Rust can.
#[test]
fn a_list_of_no_columns_is_refused() {
    let none = Some(Names(Vec::new()));
    let line = parsed(r#"{ kind = "line", x = "week", y = "revenue" }"#);
    let combo = parsed(r#"{ kind = "combo", x = "week", y = "revenue", line = "cost" }"#);
    let columns = schema();
    for (key, chart) in [
        (
            "x",
            Chart {
                x: none.clone(),
                ..line.clone()
            },
        ),
        (
            "y",
            Chart {
                y: none.clone(),
                ..line
            },
        ),
        (
            "line",
            Chart {
                line: none,
                ..combo
            },
        ),
    ] {
        let said = chart
            .check("t", Holds::Table(&columns, &|_| false))
            .unwrap_err();
        assert_eq!(said, format!("`{key}` names no column"));
    }
}

// ── the rules ──────────────────────────────────────────────────────────────────────────

#[test]
fn the_documents_list_exactly_the_keys_each_kind_takes() {
    let words = |keys: Vec<&str>| {
        let quoted: Vec<String> = keys.iter().map(|k| format!("`{k}`")).collect();
        quoted.join(" ")
    };
    let mut table = String::from("| kind | must have | may have |\n|---|---|---|\n");
    for kind in ChartKind::ALL {
        let needs: Vec<&str> = rules(*kind).needs.iter().map(|(key, _)| *key).collect();
        let may = Chart::KEYS
            .iter()
            .copied()
            .filter(|key| takes(*kind, key) && !needs.contains(key) && !EVERY.contains(key))
            .collect();
        table += &format!(
            "| `{}` | {} | {} |\n",
            kind.word(),
            words(needs),
            words(may)
        );
    }

    let documents = include_str!("../../../../docs/CHARTS.md");
    let (_, rest) = documents.split_once("<!-- kinds:begin -->").unwrap();
    let (listed, _) = rest.split_once("<!-- kinds:end -->").unwrap();
    assert_eq!(listed.trim(), table.trim());
}

#[test]
fn every_key_is_used_by_some_kind_and_every_rule_names_a_key() {
    for key in Chart::KEYS {
        assert!(
            ChartKind::ALL.iter().any(|kind| takes(*kind, key)),
            "no kind has a use for `{key}`"
        );
    }
    for kind in ChartKind::ALL {
        let rule = rules(*kind);
        let needs = rule.needs.iter().map(|(key, _)| key);
        for key in needs.chain(rule.takes.iter().flat_map(|group| group.iter())) {
            assert!(Chart::KEYS.contains(key), "`{key}` is no key");
        }
    }
}

#[test]
fn every_kind_is_told_what_is_wrong_with_it_in_the_same_words() {
    let schema = schema();
    let table = || Holds::Table(&schema, &|_| false);
    for (chart, sentence) in [
        (
            r#"{ kind = "radial", x = "region", y = "revenue" }"#,
            "a `radial` needs `max`, the value a full one stands for: scaled to its own largest \
             value, it always looks complete",
        ),
        (
            r#"{ kind = "combo", x = "week", y = "revenue" }"#,
            "a `combo` needs `line`, the column its line draws",
        ),
        (
            r#"{ kind = "heatmap", x = "week", y = "revenue" }"#,
            "a `heatmap` needs `by`, the column its rows are named from",
        ),
        (
            r#"{ kind = "sankey", x = "region", y = "revenue" }"#,
            "a `sankey` needs `x`, two or more columns in the order things flow: \
             `x = [\"channel\", \"plan\"]`",
        ),
        (
            r#"{ kind = "line", x = "week", y = "revenue", bins = 20 }"#,
            "`bins` does nothing to a `line`; it is for `histogram`",
        ),
        (
            r#"{ kind = "line", x = "week", y = "revenue", top = 5 }"#,
            "`top` does nothing to a `line`; it is for `bar`, `pie`, `donut`, `treemap`",
        ),
        (
            r#"{ kind = "pie", x = "plan", y = ["revenue", "cost"] }"#,
            "a `pie` takes one `y`, not 2",
        ),
        (
            r#"{ kind = "combo", x = "week", y = "revenue", line = "revenue" }"#,
            "`revenue` is in both `y` and `line`: it is drawn one way or the other",
        ),
        (
            r#"{ kind = "area", x = "week", y = "revenue", stack = "percent", max = 50 }"#,
            "`max` does nothing to `stack = \"percent\"`, which always ends at 100%",
        ),
        (
            r#"{ kind = "pie", x = "plan", y = "revenue", top = 12 }"#,
            "`top` on a `pie` is 1 to 8, not 12",
        ),
        (
            r#"{ kind = "histogram", x = "revenue", bins = 0 }"#,
            "`bins` on a `histogram` is 1 to 60, not 0",
        ),
        (
            r#"{ kind = "waterfall", x = "plan", y = "revenue", series.up = "blue" }"#,
            "`series.up` names no series; the series here are `rise`, `fall`, `total`",
        ),
        (
            r#"{ kind = "pie", x = "plan", y = "revenue", series.pro = { fill = "hatched" } }"#,
            "`series.pro.fill` does nothing to a `pie`; it is for `area`, `column`, `bar`, \
             `combo`, `histogram`",
        ),
        (
            r#"{ kind = "bar", x = "plan", y = "revenue", series.revenue = { dashed = true } }"#,
            "`series.revenue.dashed` does nothing to a `bar`; it is for `line`, `area`, `combo`, \
             `radar`",
        ),
        (
            r#"{ kind = "gauge", max = 10, marks = [{ y = [0, 5] }] }"#,
            "a band on a `gauge` needs a `label`: colour alone cannot say what it means",
        ),
        (
            r#"{ kind = "gauge", max = 10 }"#,
            "a `gauge` draws one number, and cell `t` produces a table: end the cell with `scalar`",
        ),
        (
            r#"{ kind = "histogram", x = "region" }"#,
            "column `region` is text, and a `histogram` counts numbers",
        ),
        (
            r#"{ kind = "calendar", x = "cost", y = "revenue" }"#,
            "column `cost` is float, and a `calendar` needs a date along `x`",
        ),
        (
            // The longer sentence is about bars.
            r#"{ kind = "pie", x = "revenue", y = "region" }"#,
            "column `region` is text, and a chart draws numbers",
        ),
    ] {
        assert_eq!(told(chart, table()), Err(sentence.to_string()), "{chart}");
    }
}

#[test]
fn a_gauge_is_over_one_number() {
    let gauge = r#"{ kind = "gauge", max = 10 }"#;
    assert_eq!(told(gauge, Holds::One("float")), Ok(()));
    assert_eq!(told(gauge, Holds::One("null")), Ok(()), "no value yet");
    assert_eq!(
        told(gauge, Holds::One("text")),
        Err("a `gauge` draws one number, and cell `t` does not produce one".to_string())
    );
}

#[test]
fn a_source_that_was_not_read_yet_is_said_to_be_that() {
    let line = parsed(r#"{ kind = "line", x = "week", y = "revenue" }"#);
    assert_eq!(
        line.view("orders", &Value::Null).unwrap_err(),
        "cell `orders` has no rows yet: what it is made from has not been read"
    );
}

// ── the rows, for what every kind shares ───────────────────────────────────────────────

/// What `chart` makes of these names and numbers, whether or not its drawing is there.
fn shaped(chart: &str, names: &[&str], numbers: &[f64]) -> Result<ChartView, String> {
    let table = Table::new(vec![
        Values::text("name", names.iter().map(|n| Some(n.to_string())).collect()),
        Values::float("much", numbers.iter().copied().map(Some).collect()),
    ])
    .unwrap();
    parsed(chart).shape(&table)
}

fn names(view: &ChartView) -> Vec<&str> {
    match &view.x {
        Axis::Names(names) => names.iter().map(String::as_str).collect(),
        other => panic!("not names: {other:?}"),
    }
}

fn numbers(view: &ChartView) -> Vec<Option<f64>> {
    view.series[0].y.iter().map(|n| n.0).collect()
}

#[test]
fn a_pie_of_many_names_keeps_the_largest_and_adds_up_the_rest() {
    let pie = r#"{ kind = "pie", x = "name", y = "much" }"#;
    let view = shaped(
        pie,
        &["a", "b", "c", "d", "e", "f", "g"],
        &[1.0, 70.0, 5.0, 40.0, 5.0, 30.0, 5.0],
    )
    .unwrap();
    // `c`, `e` and `g` are alike: the earlier two stay.
    assert_eq!(names(&view), ["b", "c", "d", "e", "f", "Other (2)"]);
    assert_eq!(numbers(&view), [70.0, 5.0, 40.0, 5.0, 30.0, 6.0].map(Some));
    assert!(view.other_row);
    assert_eq!(view.note, None, "its name says what it is");

    let six = shaped(pie, &["a", "b", "c", "d", "e", "f"], &[1.0; 6]).unwrap();
    assert_eq!(names(&six).len(), 6, "\"Other\" is never one name");
    assert!(!six.other_row);
}

#[test]
fn a_kind_that_cannot_show_a_loss_or_leave_a_part_out_says_so() {
    assert_eq!(
        shaped(
            r#"{ kind = "pie", x = "name", y = "much" }"#,
            &["sales", "refunds"],
            &[9000.0, -1250.5]
        )
        .unwrap_err(),
        "`refunds` is -1250.5: a `pie` has no way to show a number below zero. A `bar` draws one"
    );
    let many: Vec<String> = (0..30).map(|i| format!("step {i}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    assert_eq!(
        shaped(
            r#"{ kind = "funnel", x = "name", y = "much" }"#,
            &many,
            &[1.0; 30]
        )
        .unwrap_err(),
        "30 rows, and a `funnel` draws at most 20: part of it would be a different answer"
    );
    assert_eq!(
        shaped(
            r#"{ kind = "calendar", x = "name", y = "much" }"#,
            &["north"],
            &[1.0]
        )
        .unwrap_err(),
        "column `name` is text, and a `calendar` needs a date along `x`: row 0 is `north`"
    );
}

#[test]
fn a_heatmap_names_its_columns_and_still_runs_them_upward() {
    let view = shaped(
        r#"{ kind = "heatmap", x = "name", by = "name", y = "much" }"#,
        &["2026-08-04", "2026-08-03"],
        &[2052.0, 1769.0],
    )
    .unwrap();
    assert_eq!(names(&view), ["2026-08-03", "2026-08-04"]);
}

#[test]
fn a_stack_of_many_series_folds_the_smallest_into_an_eighth() {
    let (mut place, mut who, mut much) = (Vec::new(), Vec::new(), Vec::new());
    for row in ["2026-08-01", "2026-08-02"] {
        for s in 0..10 {
            place.push(Some(row.to_string()));
            who.push(Some(format!("s{s}")));
            much.push(Some(f64::from(s)));
        }
    }
    let table = Table::new(vec![
        Values::text("day", place),
        Values::text("who", who),
        Values::float("much", much),
    ])
    .unwrap();
    let chart = |stack: &str| {
        parsed(&format!(
            r#"{{ kind = "column", x = "day", y = "much", by = "who"{stack} }}"#
        ))
        .shape(&table)
        .unwrap()
    };
    let named =
        |view: &ChartView| -> Vec<String> { view.series.iter().map(|s| s.name.clone()).collect() };

    let piled = chart(", stack = true");
    assert_eq!(
        named(&piled),
        ["s3", "s4", "s5", "s6", "s7", "s8", "s9", "Other (3)"]
    );
    assert_eq!(piled.series[7].y, [Num(Some(3.0)), Num(Some(3.0))]);
    assert!(piled.other_series);
    assert_eq!(piled.note, None);

    let beside = chart("");
    assert_eq!(named(&beside)[..2], ["s0", "s1"], "the first, side by side");
    assert_eq!(beside.note.as_deref(), Some("8 of 10 series."));
}

// ── thinning ───────────────────────────────────────────────────────────────────────────

/// A series with a row at every place.
fn column(name: &str, y: Vec<Option<f64>>) -> Column {
    Column {
        name: name.to_string(),
        absent: vec![false; y.len()],
        y,
    }
}

/// Numbers that wander, with a gap wherever `gap` says: no random source, so a failure repeats.
fn wander(rows: usize, seed: u64, gap: impl Fn(u64) -> bool) -> Vec<Option<f64>> {
    let mut state = seed;
    (0..rows)
        .map(|_| {
            // Knuth's multiplier; the high bits are the good ones.
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let bits = state >> 33;
            (!gap(bits)).then(|| (bits % 10_000) as f64 / 7.0)
        })
        .collect()
}

/// The widest gap under each line drawn between two of the `kept` rows, in rows.
fn drawn_over(columns: &[Column], kept: &[usize]) -> Vec<usize> {
    let mut out = Vec::new();
    for column in columns {
        // Only the rows this series is in: the line knows of no others.
        let own: Vec<usize> = (0..column.y.len()).filter(|r| !column.absent[*r]).collect();
        let y: Vec<Option<f64>> = own.iter().map(|r| column.y[*r]).collect();
        let kept: Vec<usize> = (0..own.len())
            .filter(|i| kept.binary_search(&own[*i]).is_ok())
            .collect();
        for pair in kept.windows(2) {
            let between = &y[pair[0]..=pair[1]];
            if between[0].is_some() && between[between.len() - 1].is_some() {
                let gaps = between.split(Option::is_some).map(<[_]>::len);
                out.extend(gaps.max().filter(|widest| *widest > 0));
            }
        }
    }
    out
}

/// The rows kept of one table, held to everything that is true whatever is in it.
fn kept_of(columns: &[Column], most: usize) -> Vec<usize> {
    let rows = columns[0].y.len();
    let kept = thin(columns, most);
    assert!(kept.len() <= most, "{} rows of {most}", kept.len());
    assert!(kept.windows(2).all(|w| w[0] < w[1]), "in order, once each");
    assert_eq!((kept[0], kept[kept.len() - 1]), (0, rows - 1));
    let ends = |numbers: Vec<f64>| {
        let low = numbers.iter().copied().fold(f64::INFINITY, f64::min);
        let high = numbers.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        (low, high)
    };
    for Column { name, y, .. } in columns {
        assert_eq!(
            ends(kept.iter().filter_map(|r| y[*r]).collect()),
            ends(y.iter().copied().flatten().collect()),
            "`{name}` lost its lowest or its highest"
        );
    }
    // A gap is drawn over only for want of room.
    let over = drawn_over(columns, &kept);
    assert!(over.is_empty() || kept.len() == most, "{over:?}");
    kept
}

/// `n` series of `rows` rows, one value in `every` missing from each on its own.
fn dropping(rows: usize, n: u64, every: u64) -> Vec<Column> {
    (0..n)
        .map(|s| {
            let y = wander(rows, 40 + s, |bits| every > 0 && bits % every == 0);
            column(&format!("s{s}"), y)
        })
        .collect()
}

#[test]
fn a_thinned_line_keeps_its_ends_its_peaks_and_its_gaps() {
    for rows in [1001, 1500, 5000, 86_400] {
        for n in [1, 3, 8] {
            for every in [0, 2, 10, 50, 5000] {
                kept_of(&dropping(rows, n, every), 1000);
            }
        }
    }
    let drawn = kept_of(&dropping(86_400, 1, 5000), 1000);
    assert_eq!(drawn_over(&dropping(86_400, 1, 5000), &drawn), [0; 0]);
    // A line with nothing in it is its two ends.
    assert_eq!(thin(&[column("none", vec![None; 5000])], 1000), [0, 4999]);
}

/// A day of measurements every second, from three machines that each lose one in fifty on its own,
/// and one of which was off for ten minutes. There is no room for the thousands of lost seconds, and
/// the ten minutes are what a reader must see. The line is still as fine as one with nothing lost.
#[test]
fn an_outage_is_a_gap_however_many_single_values_are_missing_around_it() {
    let mut columns = dropping(86_400, 3, 50);
    columns[1].y[40_000..40_600].fill(None);
    let kept = kept_of(&columns, 1000);

    let widest = drawn_over(&columns, &kept).into_iter().max();
    assert_eq!(
        widest,
        Some(1),
        "a line passes over more than a lost second"
    );
    let furthest = kept.windows(2).map(|w| w[1] - w[0]).max().unwrap();
    assert!(
        furthest < 86_400 / 50,
        "{furthest} seconds with nothing drawn"
    );
}

#[test]
fn a_spike_of_one_row_survives_thinning() {
    let mut y: Vec<Option<f64>> = vec![Some(1.0); 86_400];
    y[51_234] = Some(900.0);
    y[70_001] = Some(-3.0);
    let kept = thin(&[column("p95", y)], 1000);
    assert!(kept.contains(&51_234) && kept.contains(&70_001));
}

/// Two sensors read in turn: at every place one of them has no row, which is not a gap and takes no
/// room from the peaks. A number the sensor lost is one, and so is its outage.
#[test]
fn a_series_measured_at_other_moments_is_thinned_as_if_it_were_alone() {
    let mut columns = dropping(20_000, 2, 0);
    for (s, column) in columns.iter_mut().enumerate() {
        for r in (0..20_000).filter(|r| r % 2 != s) {
            column.y[r] = None;
            column.absent[r] = true;
        }
    }
    let whole = kept_of(&columns, 1000);
    assert_eq!(drawn_over(&columns, &whole), [0; 0]);
    assert!(whole.len() < 700, "{} rows for peaks alone", whole.len());

    for r in (8000..8400).step_by(2) {
        columns[0].y[r] = None;
    }
    let kept = kept_of(&columns, 1000);
    assert_eq!(drawn_over(&columns, &kept), [0; 0], "the outage is a gap");
}

// ── numbers ────────────────────────────────────────────────────────────────────────────

#[test]
fn a_number_is_rounded_to_its_text_or_to_what_the_drawing_can_place() {
    for (v, text, span, out) in [
        // The noise at the end of a sum is not sent.
        (589_693.590_000_000_1, 2, 600_000.0, 589_693.59),
        (0.1 + 0.2, 2, 0.0, 0.3),
        // A chart a hundred high can place a tenth, whatever its text says.
        (45.27, 0, 100.0, 45.3),
        // One that is a million high cannot, and its text is enough.
        (45.27, 0, 1_000_000.0, 45.0),
        (131_255.7, -3, 1e9, 131_000.0),
        (-131_255.7, -3, 1e9, -131_000.0),
        (1.234_567_89e-12, 14, 0.0, 1.23e-12),
        (9.876_5e300, -298, 0.0, 9.88e300),
        (0.0, 2, 10.0, 0.0),
        (-0.0, 2, 10.0, 0.0),
        (-0.001, 2, 1e6, 0.0),
        // Past 2^53 there is nothing finer to take away.
        (9_007_199_254_740_992.0, 2, 1e16, 9_007_199_254_740_992.0),
        (1e300, 2, 1e300, 1e300),
    ] {
        let got = rounded(v, text, span);
        assert_eq!(got, out, "{v} to {text} over {span}");
        assert!(got != 0.0 || got.is_sign_positive(), "{v} became -0");
    }
}

#[test]
fn what_is_sent_is_written_as_the_number_it_was() {
    // `45.45` is written "45", and is drawn at 45.5, which would be written "46".
    assert_eq!(rounded(45.45, 0, 100.0), 45.4);
    assert_eq!(rounded(-45.45, 0, 100.0), -45.4);
    assert_eq!(rounded(44.52, 0, 100.0), 44.6);
    // One that really is halfway stays where it is.
    assert_eq!(rounded(44.5, 0, 100.0), 44.5);

    // The page writes with JavaScript's `toFixed`: the nearer, and up from halfway.
    let page = |v: f64, places: usize| {
        let text = format!("{:.*}", places + 25, v.abs());
        let (kept, rest) = text.split_at(text.len() - 25);
        let up = rest.as_bytes()[0] >= b'5';
        let unit = 10_f64.powi(-(places as i32));
        format!(
            "{:.*}",
            places,
            kept.parse::<f64>().unwrap() + if up { unit } else { 0.0 }
        )
    };
    let mut finer = 0;
    for v in wander(20_000, 7, |_| false).into_iter().flatten() {
        for (places, span) in [(0, 1500.0), (0, 90.0), (1, 40.0), (2, 1.0)] {
            let sent = rounded(v, places, span);
            finer += usize::from(sent.fract() != 0.0);
            assert_eq!(
                page(sent, places as usize),
                page(v, places as usize),
                "{v} was sent as {sent}"
            );
            let unit = 10_f64.powi((3 - power(span).unwrap()).max(places));
            assert!((sent - v).abs() <= 1.0 / unit, "{v} was sent as {sent}");
        }
    }
    assert!(finer > 1000, "some of them needed the finer digits");
}

/// The page writes what it is sent as a metric writes it (`number_words.json` holds the two to
/// each other), so what matters here is that rounding a number first does not change its text.
#[test]
fn a_number_in_a_chart_reads_as_a_metric_of_it_does() {
    let mut numbers = vec![
        // Halfway between two texts, and drawn beside a bar ten times as tall or more.
        77_850.0,
        77_950.0,
        12_250_000.0,
        12_350_000.0,
        122_500.0,
        // Past the largest unit, where a metric writes whole trillions.
        9_787_123_456_789_012.0,
        1_234_567_890_123_456.0,
    ];
    let seeds = wander(4000, 11, |_| false).into_iter().flatten();
    for (i, v) in seeds.enumerate() {
        // From thousandths to thousands of trillions, half of them ending in a 5.
        let scale = format!("1e{}", i % 18).parse::<f64>().unwrap();
        numbers.push(v * scale / 1000.0);
        numbers.push(((v / 5.0).round() * 10.0 + 5.0) * scale / 1000.0);
    }
    for (format, decimals) in [
        ("compact", None),
        ("compact", Some(1)),
        ("grouped", Some(0)),
        ("grouped", Some(2)),
    ] {
        let places = decimals.map_or(String::new(), |d| format!(", decimals = {d}"));
        let chart = parsed(&format!(
            r#"{{ kind = "bar", x = "a", y = "b", format = "{format}"{places} }}"#
        ));
        let text = |v: f64| {
            let format = chart.format.unwrap();
            metric_text(&Value::float(v), decimals, format, "", "")
        };
        // With no `decimals` a metric writes a small number in full, and a chart does not.
        let least = if decimals.is_none() { 10_000.0 } else { 0.0 };
        for v in numbers.iter().filter(|v| **v >= least) {
            for taller in [1.0, 10.0, 24.0, 1000.0, 1e6] {
                let Num(Some(sent)) = chart.shown(Some(*v), v * taller) else {
                    panic!("{v} was sent as nothing");
                };
                assert_eq!(
                    text(sent),
                    text(*v),
                    "{v}, sent as {sent}, {taller} times as tall"
                );
            }
        }
    }
}

#[test]
fn only_a_slip_of_the_finger_is_taken_for_one() {
    for (said, meant) in [
        ("nroth", "north"),
        ("soth", "sotuh"),
        ("nort", "north"),
        ("p95", "p99"),
        ("2024", "2026"),
        ("Q1", "Q4"),
        ("v1", "v2"),
        ("eu-west", "us-west"),
        ("team-a", "team-c"),
        ("team-1", "team-2"),
        ("release 10", "release 01"),
        ("west", "east"),
        ("plan", "plan b"),
        ("", "north"),
        ("north", "north"),
    ] {
        assert_eq!(slip(said, meant), said == "nroth", "{said} for {meant}");
        assert_eq!(slip(meant, said), said == "nroth", "{meant} for {said}");
    }
    for (said, meant) in [
        ("souths", "south"),
        ("North", "north"),
        ("enterprize", "enterprise"),
        ("fomr", "form"),
        ("eu-wset", "eu-west"),
        ("München", "Munchen"),
    ] {
        assert!(slip(said, meant) && slip(meant, said), "{said} for {meant}");
    }
}
