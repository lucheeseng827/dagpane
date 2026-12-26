//! Pie, donut, rings and gauge: the rows a page is sent for a part of a whole.

mod charts;

use std::sync::Arc;

use charts::{sent, view};
use dagpane_app::chart::Axis;
use dagpane_app::{compile, manifest, AppSession, ChartView, View};

fn rows(view: &ChartView) -> Vec<(&str, Option<f64>)> {
    let Axis::Names(names) = &view.x else {
        panic!("not names: {:?}", view.x)
    };
    let y = view.series[0].y.iter().map(|n| n.0);
    names.iter().map(String::as_str).zip(y).collect()
}

/// What a page is told of `chart` over the first `n`, or what `dagpane check` says instead.
fn over_one_number(chart: &str, numbers: &str) -> Result<View, String> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("rows.csv"), format!("n,who\n{numbers}")).unwrap();
    let text = format!(
        "[app]\ntitle = \"t\"\n[[source]]\nname = \"rows\"\ncsv = \"rows.csv\"\n\
         [[cell]]\nname = \"load\"\nfrom = \"rows\"\n\
         [[cell.step]]\nscalar = {{ column = \"n\" }}\n\
         [[pane]]\ncell = \"load\"\nchart = {chart}\n"
    );
    let manifest = manifest::parse(&text).map_err(|e| e.to_string())?;
    let app = compile(&manifest, dir.path()).map_err(|e| e.to_string())?;
    let (mut session, _) = AppSession::open(Arc::new(app));
    Ok(session.full_views().remove(0).view)
}

#[test]
fn a_pie_keeps_the_five_largest_and_other_is_the_rest_of_every_row() {
    let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let csv: String = names
        .iter()
        .zip([3, 90, 1, 40, 20, 30, 10, 6])
        .map(|(name, n)| format!("{name},{n}\n"))
        .collect();
    let csv = format!("who,n\n{csv}");
    let pie = view(r#"{ kind = "pie", x = "who", y = "n" }"#, &csv).unwrap();
    assert_eq!(
        rows(&pie),
        [
            ("b", Some(90.0)),
            ("d", Some(40.0)),
            ("e", Some(20.0)),
            ("f", Some(30.0)),
            ("g", Some(10.0)),
            ("Other (3)", Some(10.0)),
        ]
    );
    let all: f64 = rows(&pie).iter().filter_map(|(_, n)| *n).sum();
    assert_eq!(all, 200.0, "the shares are of every row, drawn or folded");

    let two = view(r#"{ kind = "donut", x = "who", y = "n", top = 2 }"#, &csv).unwrap();
    assert_eq!(rows(&two)[2], ("Other (6)", Some(70.0)));
    assert!(two.other_row);
}

#[test]
fn a_part_that_is_missing_is_not_a_part_of_nothing() {
    assert_eq!(
        sent(
            r#"{ kind = "pie", x = "who", y = "n" }"#,
            "who,n\nnorth,3\nsouth,\neast,0\n"
        ),
        r#"{"view":"chart","x":{"names":["north","south","east"]},"series":[{"name":"n","y":[3,null,0]}]}"#
    );
}

#[test]
fn a_ring_past_its_maximum_is_sent_as_the_number_it_is() {
    let rings = view(
        r#"{ kind = "radial", x = "who", y = "n", max = 100 }"#,
        "who,n\nnorth,86\nsouth,112.5\n",
    )
    .unwrap();
    assert_eq!(
        rows(&rings),
        [("north", Some(86.0)), ("south", Some(112.5))]
    );

    let many: String = (0..12).map(|i| format!("r{i},{i}\n")).collect();
    let first = view(
        r#"{ kind = "radial", x = "who", y = "n", max = 100 }"#,
        &format!("who,n\n{many}"),
    )
    .unwrap();
    assert_eq!(rows(&first).len(), 8);
    assert_eq!(first.note.as_deref(), Some("The first 8 of 12."));
}

#[test]
fn no_part_of_a_whole_is_below_zero_and_a_gauge_with_a_low_end_may_be() {
    for kind in ["pie", "donut", "radial"] {
        let max = if kind == "radial" { ", max = 10" } else { "" };
        assert_eq!(
            view(
                &format!(r#"{{ kind = "{kind}", x = "who", y = "n"{max} }}"#),
                "who,n\nrefunds,-1250.5\n"
            )
            .unwrap_err(),
            format!(
                "`refunds` is -1250.5: a `{kind}` has no way to show a number below zero. A `bar` \
                 draws one"
            )
        );
    }
    let cold = over_one_number(r#"{ kind = "gauge", min = -20, max = 40 }"#, "-7.25,a\n").unwrap();
    assert_eq!(
        serde_json::to_string(&cold).unwrap(),
        r#"{"view":"chart","x":{"names":["load"]},"series":[{"name":"load","y":[-7.25]}]}"#
    );
}

#[test]
fn a_mark_that_is_not_on_the_gauge_is_refused_and_one_partly_on_it_is_not() {
    let gauge = |marks: &str| {
        let chart = format!(r#"{{ kind = "gauge", max = 100, marks = [{marks}] }}"#);
        over_one_number(&chart, "62,a\n").map(|_| ())
    };
    let refused = |marks: &str| {
        let said = gauge(marks).unwrap_err();
        said.split_once(": ").unwrap().1.to_string()
    };
    assert_eq!(
        refused("{ y = 120, label = \"Target\" }"),
        "a mark at 120 is not on this `gauge`, which ends at 100: it would not be seen"
    );
    assert_eq!(
        refused("{ y = [-20, -5], label = \"Cold\" }"),
        "a mark at -5 is not on this `gauge`, which starts at 0: it would not be seen"
    );
    assert_eq!(
        gauge("{ y = [90, 200], label = \"High\" }, { y = 100 }"),
        Ok(())
    );
}
