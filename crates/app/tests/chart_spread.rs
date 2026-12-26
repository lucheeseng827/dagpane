//! Histogram, waterfall and scatter: what is worked out from the rows before a page draws them.

mod charts;

use charts::{compiled, sent, view};
use dagpane_app::chart::{Axis, Num};
use dagpane_app::ChartView;

fn numbers(list: &[Num]) -> Vec<f64> {
    list.iter().map(|n| n.0.unwrap()).collect()
}

/// Of a histogram: its edges, and how many rows are between them.
fn ranges(view: &ChartView) -> (Vec<f64>, Vec<f64>) {
    let Axis::Edges(edges) = &view.x else {
        panic!("not edges: {:?}", view.x)
    };
    assert_eq!(view.series.len(), 1);
    assert_eq!(view.series[0].name, "rows");
    (numbers(edges), numbers(&view.series[0].y))
}

fn histogram(options: &str, values: impl IntoIterator<Item = impl ToString>) -> ChartView {
    let rows: Vec<String> = values.into_iter().map(|v| v.to_string()).collect();
    view(
        &format!(r#"{{ kind = "histogram", x = "n"{options} }}"#),
        &format!("n,who\n{},a\n", rows.join(",a\n")),
    )
    .unwrap()
}

/// `error` without the pane's name before it.
fn told(chart: &str, csv: &str) -> String {
    let error = compiled(chart, csv).expect_err(chart);
    error
        .strip_prefix("pane `shown`: ")
        .unwrap_or(&error)
        .to_string()
}

// ── histogram ──────────────────────────────────────────────────────────────────────────

#[test]
fn the_edges_of_ranges_are_the_decimals_somebody_would_write() {
    // Counting up by 0.1 in an `f64` gives 0.30000000000000004 on the way.
    let tenths = histogram(", bins = 10", (0..100).map(|i| f64::from(i) / 100.0));
    let bytes = serde_json::to_string(&tenths.x).unwrap();
    assert_eq!(
        bytes,
        r#"{"edges":[0,0.1,0.2,0.3,0.4,0.5,0.6,0.7,0.8,0.9,1]}"#
    );
    assert_eq!(ranges(&tenths).1, [10.0; 10]);

    for (values, bins, edges) in [
        // A multiple of the step, and not the lowest number there is.
        (
            vec![37.0, 512.0, 260.0],
            5,
            vec![0., 100., 200., 300., 400., 500., 600.],
        ),
        (
            vec![-7.0, 12.0, 3.0],
            4,
            vec![-10.0, -5.0, 0.0, 5.0, 10.0, 15.0],
        ),
        (vec![-0.0312, -0.0101], 2, vec![-0.04, -0.02, 0.0]),
        (vec![2.1e12, 9.7e12], 4, vec![2e12, 4e12, 6e12, 8e12, 1e13]),
        (
            vec![0.00011, 0.00049],
            4,
            vec![0.0001, 0.0002, 0.0003, 0.0004, 0.0005],
        ),
    ] {
        let made = histogram(&format!(", bins = {bins}"), values.clone());
        assert_eq!(ranges(&made).0, edges, "{values:?} in {bins}");
    }
}

#[test]
fn a_number_at_an_edge_is_counted_in_the_range_that_starts_there() {
    // 0.3 / 0.1 is a little under 3, and 0.7 / 0.1 a little under 7.
    let made = histogram(", bins = 8", [0.1, 0.3, 0.3, 0.7, 0.8]);
    let (edges, rows) = ranges(&made);
    let at = |edge: f64| rows[edges.iter().position(|e| *e == edge).unwrap()];
    assert_eq!(
        (at(0.1), at(0.2), at(0.3), at(0.6), at(0.7)),
        (1., 0., 2., 0., 1.)
    );
}

#[test]
fn whole_numbers_get_whole_edges_and_every_value_a_range_when_there_are_few() {
    let made = histogram("", [1, 2, 2, 3, 5, 5, 5]);
    let (edges, rows) = ranges(&made);
    assert_eq!(edges, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
    assert_eq!(rows, [1.0, 2.0, 1.0, 0.0, 3.0]);
}

#[test]
fn a_histogram_has_about_as_many_ranges_as_were_asked_for() {
    // Every ratio of the span to the bins, so every step there is.
    for bins in 1..=60 {
        for top in [61, 77, 100, 130, 199, 250, 480, 999, 1000] {
            let made = histogram(
                &format!(", bins = {bins}"),
                (0..=top).map(|i| f64::from(i) + 0.5),
            );
            let (edges, rows) = ranges(&made);
            assert_eq!(rows.len() + 1, edges.len());
            assert_eq!(
                rows.iter().sum::<f64>(),
                f64::from(top + 1),
                "every row is counted"
            );
            assert!(rows.len() <= 60, "{} ranges", rows.len());
            let (n, want) = (rows.len() as f64, f64::from(bins));
            let off = (n / want).max(want / n);
            // The steps are at most 2.5 times each other, and one range more covers the ends.
            assert!(
                off <= 2.6 || (n - want).abs() <= 1.0 || (bins >= 40 && n >= 20.0),
                "{n} ranges for {bins} over {top}"
            );
            assert!(edges[0] <= 0.5 && edges[edges.len() - 1] > f64::from(top) + 0.5);
        }
    }
}

#[test]
fn left_alone_a_histogram_has_more_ranges_the_more_rows_there_are() {
    let of = |rows: i32| {
        let values = (0..rows).map(|i| f64::from(i) * 100.0 / f64::from(rows));
        ranges(&histogram("", values)).1.len()
    };
    assert_eq!([of(20), of(100), of(90_000)], [5, 10, 20]);
}

#[test]
fn one_value_is_a_range_of_its_size_between_two_empty_ones() {
    for (value, edges) in [
        ("120.5", [110.0, 120.0, 130.0, 140.0]),
        ("0.25", [0.24, 0.25, 0.26, 0.27]),
        ("7", [6.0, 7.0, 8.0, 9.0]),
        ("-5", [-6.0, -5.0, -4.0, -3.0]),
    ] {
        let made = histogram("", [value, value]);
        assert_eq!(
            ranges(&made),
            (edges.to_vec(), vec![0.0, 2.0, 0.0]),
            "{value}"
        );
    }
    // Nothing is under zero in a column of zeros, so no range is.
    let zeros = histogram("", [0, 0, 0]);
    assert_eq!(ranges(&zeros), (vec![0., 1., 2., 3.], vec![3., 0., 0.]));
}

/// Retries, a yes or a no as 1 and 0, a score of three or four: a range each is all there can be,
/// however many rows there are to count and however many ranges were asked for.
#[test]
fn whole_numbers_beside_each_other_have_a_range_each_however_many_were_asked_for() {
    for first in [-9, -1, 0, 7, 12_345] {
        for span in 1..=4 {
            let values = || (0..500).map(|i| first + i % (span + 1));
            for bins in ["", ", bins = 11", ", bins = 60"] {
                let (edges, rows) = ranges(&histogram(bins, values()));
                let each: Vec<f64> = (first..=first + span + 1).map(f64::from).collect();
                assert_eq!(edges, each, "{span} past {first}{bins}");
                assert_eq!(rows.iter().sum::<f64>(), 500.0);
            }
        }
    }
}

#[test]
fn a_histogram_counts_every_row_that_has_a_number_and_says_how_many_have_none() {
    let made = histogram("", ["4", "", "9", "", "6.5"]);
    assert_eq!(ranges(&made).1.iter().sum::<f64>(), 3.0);
    assert_eq!(made.note.as_deref(), Some("2 rows with no `n` left out."));

    // Past every limit a chart of points has.
    let many = histogram("", 0..5000);
    assert_eq!(ranges(&many).1.iter().sum::<f64>(), 5000.0);
    assert_eq!(many.note, None);

    let marked = histogram(
        ", marks = [{ x = 6, label = \"Goal\" }, { x = 90, label = \"Limit\" }]",
        [4, 9],
    );
    assert_eq!(
        marked.note.as_deref(),
        Some("The mark `Limit` is not on this axis.")
    );
}

#[test]
fn numbers_as_far_apart_as_they_come_are_counted_or_refused_and_nothing_stops() {
    let made = histogram("", ["0.0001", "1000000000000"]);
    assert_eq!(ranges(&made).1.iter().sum::<f64>(), 2.0);
    // Two that differ in their last digit only.
    let close = histogram("", ["1000000000000000.25", "1000000000000000.5"]);
    assert_eq!(ranges(&close).1.iter().sum::<f64>(), 2.0);
    for values in ["1e300\n2e300", "5e-324\n1e-310", "-1e300\n1e-300"] {
        let made = view(
            r#"{ kind = "histogram", x = "n" }"#,
            &format!("n\n{values}\n"),
        )
        .unwrap();
        assert_eq!(ranges(&made).1.iter().sum::<f64>(), 2.0, "{values}");
    }
    assert_eq!(
        view(
            r#"{ kind = "histogram", x = "n" }"#,
            "n\n-1.7e308\n1.7e308\n"
        )
        .unwrap_err(),
        "the numbers in `n` are too far apart to be counted in ranges"
    );
}

// ── scatter ────────────────────────────────────────────────────────────────────────────

#[test]
fn a_scatter_has_a_point_for_each_row_with_its_name_size_and_group() {
    let csv = "spend,signups,channel,campaign,impressions\n\
               1200.5,310,search,spring,91000\n\
               840,205,social,brand,64000\n\
               96,18,search,test,\n\
               840,205,email,twin,0\n";
    assert_eq!(
        sent(
            r#"{ kind = "scatter", x = "spend", y = "signups", by = "channel", size = "impressions", name = "campaign" }"#,
            csv
        ),
        r#"{"view":"chart","x":{"numbers":[96,840,840,1200.5]},"series":[{"name":"signups","y":[18,205,205,310]}],"points":{"names":["test","brand","twin","spring"],"size":[null,64000,0,91000],"groups":["search","social","email"],"group":[0,1,2,0]}}"#,
        "from left to right, and two in one place are two points"
    );
    assert_eq!(
        sent(r#"{ kind = "scatter", x = "spend", y = "signups" }"#, csv),
        r#"{"view":"chart","x":{"numbers":[96,840,840,1200.5]},"series":[{"name":"signups","y":[18,205,205,310]}]}"#
    );
}

#[test]
fn a_scatter_is_along_dates_as_well_as_numbers_and_never_along_names() {
    let chart = r#"{ kind = "scatter", x = "day", y = "n" }"#;
    assert_eq!(
        sent(chart, "day,n\n2026-08-04,2\n2026-08-03,1\n"),
        r#"{"view":"chart","x":{"days":[20668,20669]},"series":[{"name":"n","y":[1,2]}]}"#
    );
    assert_eq!(
        view(chart, "day,n\nnorth,2\n").unwrap_err(),
        "column `day` is text, and a `scatter` needs a date along `x`: row 0 is `north`"
    );
}

#[test]
fn a_row_with_no_place_on_either_axis_is_left_out_and_counted() {
    let made = view(
        r#"{ kind = "scatter", x = "a", y = "b" }"#,
        "a,b,c\n1,2,x\n,3,x\n4,,x\n5,,x\n6,7,x\n",
    )
    .unwrap();
    assert_eq!(numbers(&made.series[0].y), [2.0, 7.0]);
    assert_eq!(
        made.note.as_deref(),
        Some("2 rows with no `b` left out. 1 row with no `a` left out.")
    );
}

#[test]
fn past_a_thousand_points_one_in_so_many_is_drawn_and_more_rows_bring_back_none() {
    let drawn = |rows: usize| {
        let lines: Vec<String> = (0..rows)
            .map(|i| format!("{},{}", i * 7 % 5003, i))
            .collect();
        let csv = format!("a,b\n{}\n", lines.join("\n"));
        let made = view(r#"{ kind = "scatter", x = "a", y = "b" }"#, &csv).unwrap();
        let mut drawn = numbers(&made.series[0].y);
        drawn.sort_by(f64::total_cmp);
        (drawn, made.note)
    };
    let (points, note) = drawn(4100);
    assert_eq!(note.as_deref(), Some("513 of 4100 points, one in every 8."));
    let eighths: Vec<f64> = (0..513).map(|i| f64::from(i * 8)).collect();
    assert_eq!(points, eighths);
    assert_eq!(drawn(1000).1, None);

    // A file that grows. Past each of these there are too many again, and some have to go.
    let (mut had, mut before) = (900, drawn(900).0);
    for rows in [1000, 1001, 1990, 2000, 2001, 3001, 4000, 4001, 5003] {
        let (now, _) = drawn(rows);
        assert!(now.len() <= 1000 && now.len() * 2 >= rows.min(1000));
        let old = |y: &&f64| **y < had as f64;
        let back = now.iter().filter(old).find(|y| !before.contains(y));
        assert_eq!(back, None, "not drawn at {had} rows, and drawn at {rows}");
        (had, before) = (rows, now);
    }
}

#[test]
fn a_scatter_draws_eight_groups_in_the_order_it_was_given() {
    let rows: Vec<String> = (0..46).map(|i| format!("{i},{i},g{}", i % 23)).collect();
    let csv = format!("a,b,who\n{}\n", rows.join("\n"));
    let made = view(
        r#"{ kind = "scatter", x = "a", y = "b", by = "who", order = ["g9", "g20"] }"#,
        &csv,
    )
    .unwrap();
    assert_eq!(made.note.as_deref(), Some("8 of 23 series."));
    let points = made.points.unwrap();
    assert_eq!(
        points.groups,
        ["g9", "g20", "g0", "g1", "g2", "g3", "g4", "g5"]
    );
    assert_eq!(points.group.len(), 16);
    assert_eq!(made.series[0].y.len(), 16);
    // The first point from the left is row 0, of `g0`, which is third.
    assert_eq!(points.group[0], 2);
}

#[test]
fn the_area_of_a_point_cannot_be_less_than_nothing() {
    assert_eq!(
        view(
            r#"{ kind = "scatter", x = "a", y = "b", size = "c" }"#,
            "a,b,c\n1,2,3\n1,2,-4.5\n"
        )
        .unwrap_err(),
        "`c` is -4.5 in row 1: the area of a point has no way to show a number below zero"
    );
}

#[test]
fn a_misspelt_series_of_a_scatter_is_found_before_the_page_opens() {
    assert_eq!(
        told(
            r#"{ kind = "scatter", x = "a", y = "clicks", series.click = "blue" }"#,
            "a,clicks\n1,2\n"
        ),
        "`series.click` names no series — did you mean `clicks`?; the series here are `clicks`"
    );
    let made = view(
        r#"{ kind = "scatter", x = "a", y = "b", by = "who", series.nroth = "blue" }"#,
        "a,b,who\n1,2,north\n3,4,south\n",
    )
    .unwrap();
    assert_eq!(
        made.note.as_deref(),
        Some("No series named `nroth` — did you mean `north`?")
    );
}

#[test]
fn a_point_is_sent_no_finer_than_it_is_drawn() {
    let made = view(
        r#"{ kind = "scatter", x = "a", y = "b", size = "c" }"#,
        "a,b,c\n589693.5900000001,0.30000000000000004,2.718281828\n100000,1000,1\n",
    )
    .unwrap();
    assert_eq!(
        serde_json::to_string(&made).unwrap(),
        r#"{"x":{"numbers":[100000,589693.59]},"series":[{"name":"b","y":[1000,0.3]}],"points":{"size":[1,2.72]}}"#
    );
}

// ── waterfall ──────────────────────────────────────────────────────────────────────────

fn steps(view: &ChartView) -> Vec<(&str, Option<f64>, Option<f64>)> {
    let Axis::Names(names) = &view.x else {
        panic!("not names: {:?}", view.x)
    };
    let of = |s: usize| view.series[s].y.iter().map(|n| n.0);
    assert_eq!(view.series.len(), 2);
    names
        .iter()
        .zip(of(0).zip(of(1)))
        .map(|(name, (change, total))| (name.as_str(), change, total))
        .collect()
}

#[test]
fn a_waterfall_runs_from_a_stated_opening_to_a_stated_closing() {
    let made = view(
        r#"{ kind = "waterfall", x = "step", y = "mrr", totals = ["Opening", "Closing"] }"#,
        "step,mrr\nOpening,120000\nNew,18200\nChurn,-6400\nClosing,131800\n",
    )
    .unwrap();
    assert_eq!(
        steps(&made),
        [
            ("Opening", None, Some(120_000.0)),
            ("New", Some(18_200.0), Some(138_200.0)),
            ("Churn", Some(-6_400.0), Some(131_800.0)),
            ("Closing", None, Some(131_800.0)),
        ]
    );
    assert_eq!(made.series[0].name, "mrr");
    assert_eq!(made.series[1].name, "Total");
}

#[test]
fn a_waterfall_with_no_totals_starts_at_nothing_and_ends_in_one() {
    let made = view(
        r#"{ kind = "waterfall", x = "step", y = "change" }"#,
        "step,change\na,0.1\nb,0.2\nc,-0.05\n",
    )
    .unwrap();
    assert_eq!(
        steps(&made),
        [
            ("a", Some(0.1), Some(0.1)),
            ("b", Some(0.2), Some(0.3)),
            ("c", Some(-0.05), Some(0.25)),
            ("Total", None, Some(0.25)),
        ]
    );
}

#[test]
fn a_waterfall_that_does_not_add_up_is_refused_in_words() {
    let chart = |rest: &str| format!(r#"{{ kind = "waterfall", x = "step", y = "n"{rest} }}"#);
    let totals = r#", totals = ["Opening", "Closing"]"#;
    let of =
        |closing: &str| format!("step,n\nOpening,100\nNew,30.1\nChurn,-10.1\nClosing,{closing}\n");
    assert_eq!(
        view(&chart(totals), &of("125")).unwrap_err(),
        "`Closing` is 125, and the changes before it come to 120: this waterfall does not add up"
    );
    // Rounded before it was added up, to the digits that are written.
    assert!(view(&chart(totals), &of("120.004")).is_ok());
    assert!(view(&chart(totals), &of("120.006")).is_err());
    let whole = format!("{totals}, decimals = 0");
    assert!(view(&chart(&whole), &of("120.4")).is_ok());
    assert!(view(&chart(&whole), &of("121")).is_err());

    let short = "step,n\nOpening,12000000\nNew,340000\nClosing,12300000\n";
    let compact = format!(r#"{totals}, format = "compact""#);
    assert!(
        view(&chart(&compact), short).is_ok(),
        "12.3M is what it reads"
    );
    assert!(view(&chart(totals), short).is_err());

    // Cents, over so much money that an `f64` has none left.
    let large = "step,n\nOpening,90000000000000.1\nNew,0.2\nClosing,90000000000000.31\n";
    assert!(view(&chart(totals), large).is_ok());
}

#[test]
fn a_total_with_no_number_is_worked_out_and_a_change_with_none_is_refused() {
    let chart = r#"{ kind = "waterfall", x = "step", y = "n", totals = ["Half", "End"] }"#;
    let made = view(chart, "step,n\na,5\nHalf,\nb,2\nEnd,7\n").unwrap();
    assert_eq!(steps(&made)[1], ("Half", None, Some(5.0)));
    assert_eq!(
        view(chart, "step,n\na,5\nHalf,5\nb,\nEnd,7\n").unwrap_err(),
        "`b` has no number, and in a `waterfall` every total after it would be wrong"
    );
    assert_eq!(
        view(chart, "step,n\nHalf,\nb,2\nEnd,2\n").unwrap_err(),
        "`Half` has no number, and in a `waterfall` every total after it would be wrong"
    );
}

#[test]
fn a_total_no_row_is_called_and_one_nobody_named_are_both_said() {
    let csv = "step,n\nOpening,100\nNew,20\nClosing,120\n";
    assert_eq!(
        view(
            r#"{ kind = "waterfall", x = "step", y = "n", totals = ["Opening", "Closng"] }"#,
            csv
        )
        .unwrap_err(),
        "`totals` names `Closng`, and no row is called that — did you mean `Closing`?"
    );
    // Added up with the changes it is the sum of, it would double them.
    assert_eq!(
        view(
            r#"{ kind = "waterfall", x = "step", y = "n" }"#,
            "step,n\na,1\nTotal,1\n"
        )
        .unwrap_err(),
        "a row is called `Total`, and is added to the others as a change: write \
         `totals = [\"Total\"]`, or give it another name if it is one"
    );
}

#[test]
fn a_waterfall_with_no_rows_or_no_numbers_is_empty_and_not_wrong() {
    let chart = r#"{ kind = "waterfall", x = "step", y = "n", totals = ["Closing"] }"#;
    let filtered = r#"
[app]
title = "t"
[[source]]
name = "all"
csv = "rows.csv"
[[cell]]
name = "rows"
from = "all"
[[cell.step]]
filter = { column = "step", op = "eq", value = "nothing" }
[[pane]]
cell = "rows"
"#;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("rows.csv"), "step,n\nClosing,1\n").unwrap();
    let text = format!("{filtered}chart = {chart}\n");
    let app = dagpane_app::compile(&dagpane_app::manifest::parse(&text).unwrap(), dir.path());
    let (mut session, _) = dagpane_app::AppSession::open(std::sync::Arc::new(app.unwrap()));
    let sent = serde_json::to_string(&session.full_views()[0].view).unwrap();
    assert_eq!(
        sent,
        r#"{"view":"chart","x":{"names":[]},"series":[{"name":"n","y":[]},{"name":"Total","y":[]}]}"#
    );
}

#[test]
fn a_waterfall_too_long_to_read_is_refused_and_not_cut() {
    let rows: Vec<String> = (0..41).map(|i| format!("s{i},1")).collect();
    assert_eq!(
        view(
            r#"{ kind = "waterfall", x = "step", y = "n" }"#,
            &format!("step,n\n{}\n", rows.join("\n"))
        )
        .unwrap_err(),
        "41 rows, and a `waterfall` draws at most 40: part of it would be a different answer"
    );
}
