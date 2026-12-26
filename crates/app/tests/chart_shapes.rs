//! Radar, funnel, treemap and sankey: what their rows become, and what each will not draw.

mod charts;

use charts::{compiled, view};
use dagpane_app::ChartView;

const FLOW: &str = r#"{ kind = "sankey", x = ["from", "to"], y = "visits" }"#;

/// The names a view is over, in order.
fn names(view: &ChartView) -> Vec<String> {
    let x = serde_json::to_value(&view.x).unwrap();
    let names = x["names"].as_array().unwrap().iter();
    names.map(|n| n.as_str().unwrap().to_string()).collect()
}

fn numbers(view: &ChartView) -> Vec<(&str, Vec<Option<f64>>)> {
    let series = view.series.iter();
    series
        .map(|s| (s.name.as_str(), s.y.iter().map(|n| n.0).collect()))
        .collect()
}

/// The stages of a sankey over `rows` of from, to and visits, from the top of each.
fn stages_of(view: &ChartView) -> Vec<Vec<String>> {
    let mut names = names(view).into_iter();
    let flow = view.flow.as_ref().unwrap();
    let out = flow
        .stages
        .iter()
        .map(|n| names.by_ref().take(*n).collect());
    let out = out.collect();
    assert_eq!(names.next(), None, "every name is in a stage");
    out
}

/// The flows of a sankey, as `from>to number`.
fn flows(view: &ChartView) -> Vec<String> {
    let names = names(view);
    let links = view.flow.as_ref().unwrap().links.iter();
    links
        .map(|(from, to, much)| format!("{}>{} {}", names[*from], names[*to], much.0.unwrap()))
        .collect()
}

fn sankey(rows: &[&str]) -> Result<ChartView, String> {
    view(FLOW, &format!("from,to,visits\n{}\n", rows.join("\n")))
}

/// Which stage every name of `rows` is in, each as `name stage`.
fn placed(rows: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for (at, stage) in stages_of(&sankey(rows).unwrap()).iter().enumerate() {
        out.extend(stage.iter().map(|name| format!("{name} {at}")));
    }
    out.sort();
    out
}

// ── radar ──────────────────────────────────────────────────────────────────────────────

const RADAR: &str = r#"{ kind = "radar", x = "skill", y = "score" }"#;

#[test]
fn a_radar_of_fewer_than_three_places_says_that_it_has_no_shape() {
    let of = |rows| view(RADAR, &format!("skill,score\n{rows}"));
    assert_eq!(
        of("speed,3\n").unwrap_err(),
        "1 row, and a `radar` needs at least 3: each is a spoke, and fewer have no shape between \
         them. A `bar` compares them"
    );
    assert!(of("speed,3\nreach,4\n")
        .unwrap_err()
        .starts_with("2 rows, "));
    assert_eq!(names(&of("speed,3\nreach,4\nlength,1\n").unwrap()).len(), 3);
}

/// No rows are no mistake: a filter does that, and the page says it in its own words.
#[test]
fn a_radar_of_no_rows_is_an_empty_chart_and_not_a_refusal() {
    let chart = r#"{ kind = "radar", x = "skill", y = "score" }"#;
    let shown = view(chart, "skill,score\n,1\n").unwrap();
    assert!(names(&shown).is_empty(), "{shown:?}");
}

#[test]
fn a_radar_keeps_a_gap_and_draws_the_first_twelve() {
    let rows = "skill,team,score\nspeed,a,3\nspeed,b,2\nreach,a,\nreach,b,4\nlength,b,1\n";
    let chart = r#"{ kind = "radar", x = "skill", y = "score", by = "team" }"#;
    let shown = view(chart, rows).unwrap();
    assert_eq!(names(&shown), ["speed", "reach", "length"]);
    assert_eq!(
        numbers(&shown),
        [
            ("a", vec![Some(3.0), None, None]),
            ("b", vec![Some(2.0), Some(4.0), Some(1.0)])
        ],
        "a gap is no number, and never a zero"
    );

    let rows: String = (0..15).map(|i| format!("s{i},{i}\n")).collect();
    let shown = view(RADAR, &format!("skill,score\n{rows}")).unwrap();
    assert_eq!(names(&shown).len(), 12);
    assert_eq!(shown.note.as_deref(), Some("The first 12 of 15."));
}

// ── funnel ─────────────────────────────────────────────────────────────────────────────

const FUNNEL: &str = r#"{ kind = "funnel", x = "step", y = "people" }"#;

/// The steps are the author's: a funnel sorted by size would hide a step that grew.
#[test]
fn a_funnel_keeps_its_steps_in_the_order_of_its_rows() {
    let rows = "step,people\nvisit,40\nsignup,55\npay,5\n";
    let shown = view(FUNNEL, rows).unwrap();
    assert_eq!(names(&shown), ["visit", "signup", "pay"]);
    let tall = vec![Some(40.0), Some(55.0), Some(5.0)];
    assert_eq!(numbers(&shown), [("people", tall)]);

    let chart = r#"{ kind = "funnel", x = "step", y = "people", order = ["pay", "visit"] }"#;
    assert_eq!(
        names(&view(chart, rows).unwrap()),
        ["pay", "visit", "signup"]
    );
}

#[test]
fn a_funnel_is_refused_where_part_of_it_would_be_another_answer() {
    let below = view(FUNNEL, "step,people\nvisit,4\nsignup,-2\n").unwrap_err();
    assert!(below.starts_with("`signup` is -2: a `funnel` "), "{below}");
    let steps = |n: usize| {
        let rows: String = (0..n).map(|i| format!("s{i},{}\n", n - i)).collect();
        view(FUNNEL, &format!("step,people\n{rows}"))
    };
    assert_eq!(names(&steps(20).unwrap()).len(), 20);
    let many = steps(21).unwrap_err();
    assert!(many.contains("21") && many.contains("20"), "{many}");
}

// ── treemap ────────────────────────────────────────────────────────────────────────────

#[test]
fn a_treemap_adds_its_smallest_tiles_up_and_loses_nothing() {
    let rows: String = (1..=60).map(|i| format!("n{i},{i}\n")).collect();
    let csv = format!("name,cost\n{rows}");
    let shown = view(r#"{ kind = "treemap", x = "name", y = "cost" }"#, &csv).unwrap();
    let all = names(&shown);
    assert_eq!(all.len(), 40);
    assert_eq!(all.last().unwrap(), "Other (21)");
    assert!(shown.other_row);
    let sum: f64 = numbers(&shown)[0].1.iter().flatten().sum();
    assert_eq!(sum, 60.0 * 61.0 / 2.0);

    let chart = r#"{ kind = "treemap", x = "name", y = "cost", top = 2 }"#;
    let shown = view(chart, &csv).unwrap();
    let mut kept = names(&shown);
    kept.sort();
    assert_eq!(kept, ["Other (58)", "n59", "n60"]);
}

#[test]
fn a_treemap_has_one_level_of_groups() {
    let chart = r#"{ kind = "treemap", x = "campaign", y = "spend", by = "channel" }"#;
    let rows = "channel,campaign,spend\nsearch,brand,4\nsocial,video,3\nsearch,shoes,1\n";
    let shown = view(chart, rows).unwrap();
    assert_eq!(names(&shown), ["brand", "video", "shoes"]);
    assert_eq!(
        numbers(&shown),
        [
            ("search", vec![Some(4.0), None, Some(1.0)]),
            ("social", vec![None, Some(3.0), None])
        ]
    );
    let below = view(chart, "channel,campaign,spend\nsearch,brand,-4\n").unwrap_err();
    assert!(below.contains("below zero"), "{below}");
}

// ── sankey: which stage a name is in ───────────────────────────────────────────────────

#[test]
fn the_stages_of_a_list_of_steps_are_found_from_the_steps() {
    let rows = ["pay,ship,3", "cart,pay,5", "cart,left,4", "pay,left,2"];
    assert_eq!(placed(&rows), ["cart 0", "left 2", "pay 1", "ship 2"]);
    let shown = sankey(&rows).unwrap();
    let mut flows = flows(&shown);
    flows.sort();
    assert_eq!(
        flows,
        ["cart>left 4", "cart>pay 5", "pay>left 2", "pay>ship 3"]
    );
    assert!(shown.series.is_empty());
}

/// A flow that joins late is drawn where it joins, and not across the whole of the chart.
#[test]
fn a_name_that_nothing_leads_to_stands_just_before_where_it_goes() {
    let rows = ["a,b,5", "b,c,5", "c,d,5", "late,d,1"];
    assert_eq!(placed(&rows), ["a 0", "b 1", "c 2", "d 3", "late 2"]);
}

#[test]
fn a_circle_is_refused_with_the_names_in_it() {
    // `home` leads to it and `ship` comes after it: neither is in it.
    let rows = ["home,cart,9", "cart,pay,5", "pay,cart,2", "pay,ship,3"];
    assert_eq!(
        sankey(&rows).unwrap_err(),
        "`cart` → `pay` → `cart` goes in a circle, and a `sankey` runs one way. If `from` and `to` \
         are a before and an after, give the second names of its own: `derive = { name = \
         \"later\", expr = \"concat(to, ' after')\" }`"
    );

    let ring: Vec<String> = (0..30)
        .map(|i| format!("n{i},n{},1", (i + 1) % 30))
        .collect();
    let ring: Vec<&str> = ring.iter().map(String::as_str).collect();
    let said = sankey(&ring).unwrap_err();
    assert!(
        said.starts_with("`n0` → `n1` → `n2` → … → `n28` → `n29` → `n0` goes in a circle"),
        "{said}"
    );
}

/// What the sentence about a circle says to write.
#[test]
fn the_remedy_for_a_circle_is_one_the_expressions_know() {
    let csv = "from,to,visits\na,b,1\nb,a,2\n";
    assert!(view(FLOW, csv)
        .unwrap_err()
        .contains("concat(to, ' after')"));
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("rows.csv"), csv).unwrap();
    let text = r#"
[app]
title = "Steps"
[[source]]
name = "rows"
csv = "rows.csv"
[[cell]]
name = "steps"
from = "rows"
[[cell.step]]
derive = { name = "later", expr = "concat(to, ' after')" }
[[pane]]
cell = "steps"
chart = { kind = "sankey", x = ["from", "later"], y = "visits" }
"#;
    let manifest = dagpane_app::manifest::parse(text).unwrap();
    let app = dagpane_app::compile(&manifest, dir.path()).unwrap();
    let (mut session, _) = dagpane_app::AppSession::open(app.into());
    match session.full_views().remove(0).view {
        dagpane_app::View::Chart(shown) => {
            assert_eq!(flows(&shown), ["a>b after 1", "b>a after 2"]);
        }
        other => panic!("{other:?}"),
    }
}

/// `free` to `free` is who stayed. Read as a list of steps it would be a circle of one.
#[test]
fn a_row_from_a_name_to_itself_makes_two_columns_a_before_and_an_after() {
    let shown = sankey(&["free,free,50", "free,pro,12", "pro,free,4", "pro,pro,30"]).unwrap();
    assert_eq!(stages_of(&shown), [["free", "pro"], ["free", "pro"]]);
    assert_eq!(
        flows(&shown),
        ["free>free 50", "free>pro 12", "pro>free 4", "pro>pro 30"]
    );
}

#[test]
fn three_columns_are_three_stages_and_one_name_in_two_of_them_is_two_things() {
    let chart = r#"{ kind = "sankey", x = ["first", "second", "third"], y = "n" }"#;
    let csv = "first,second,third,n\nads,home,ads,3\nmail,home,ads,2\nmail,help,home,1\n";
    let shown = view(chart, csv).unwrap();
    assert_eq!(
        stages_of(&shown),
        [
            vec!["ads", "mail"],
            vec!["home", "help"],
            vec!["ads", "home"]
        ]
    );
    // What two rows share of their way is one flow.
    assert_eq!(
        flows(&shown),
        [
            "ads>home 3",
            "mail>home 2",
            "mail>help 1",
            "home>ads 5",
            "help>home 1"
        ]
    );
}

// ── sankey: what a flow is ─────────────────────────────────────────────────────────────

/// Thirty went no further than `free`, and are not sent on to make the two sides equal.
#[test]
fn a_row_that_ends_early_is_a_flow_as_far_as_it_goes() {
    let chart = r#"{ kind = "sankey", x = ["from", "plan", "later"], y = "n" }"#;
    let csv = "from,plan,later,n\nads,free,,30\nads,free,paid,12\n,free,paid,9\n,,paid,1\n";
    let shown = view(chart, csv).unwrap();
    assert_eq!(flows(&shown), ["ads>free 42", "free>paid 21"]);
    assert_eq!(
        shown.note.as_deref(),
        Some("1 row with no `from`, `plan`, `later` left out.")
    );
}

#[test]
fn rows_with_no_number_are_counted_and_flows_of_nothing_are_not_drawn() {
    let shown = sankey(&["a,b,5", "a,c,", "a,d,", "a,e,0"]).unwrap();
    assert_eq!(flows(&shown), ["a>b 5"]);
    assert_eq!(names(&shown), ["a", "b"]);
    let note = shown.note.unwrap();
    assert_eq!(note, "2 rows with no `visits` left out.");

    let nothing = sankey(&["a,b,0", "a,c,0"]).unwrap();
    assert_eq!(names(&nothing).len(), 0);
    assert_eq!(nothing.note.as_deref(), Some("Every flow is zero."));
}

#[test]
fn a_flow_said_twice_or_below_zero_is_refused() {
    let twice = sankey(&["a,b,5", "a,c,1", "a,b,2"]).unwrap_err();
    assert_eq!(
        twice,
        "two rows for `a`, `b`: a chart draws one number for each. Group the cell first: \
         `group_by = { by = [\"from\", \"to\"], … }`"
    );
    let below = sankey(&["a,b,5", "a,c,-1"]).unwrap_err();
    assert!(below.starts_with("`a → c` is -1: a `sankey` "), "{below}");
}

#[test]
fn a_sankey_too_large_to_read_is_refused_and_not_cut() {
    let flows =
        |n: usize| -> Vec<String> { (0..n).map(|i| format!("a{},b{},1", i % 8, i / 8)).collect() };
    let told = |rows: Vec<String>| sankey(&rows.iter().map(String::as_str).collect::<Vec<_>>());
    assert!(told(flows(60)).is_ok());
    assert_eq!(
        told(flows(61)).unwrap_err(),
        "61 flows, and a `sankey` draws at most 60: part of it would be a different answer"
    );
    let wide = |n: usize| (0..n).map(|i| format!("a{i},b,1")).collect();
    assert!(told(wide(30)).is_ok());
    assert_eq!(
        told(wide(31)).unwrap_err(),
        "31 names in one stage, and a `sankey` draws at most 30: part of it would be a different \
         answer"
    );
}

/// A flow is sent to a thousandth of what the drawing is high, like every other number of a chart.
#[test]
fn the_numbers_of_a_sankey_are_rounded_to_what_can_be_seen() {
    let shown = sankey(&["a,b,1000.123456", "a,c,0.1234567"]).unwrap();
    let sent = serde_json::to_string(&shown.flow).unwrap();
    assert_eq!(
        sent,
        r#"{"stages":[1,2],"links":[[0,1,1000.12],[0,2,0.123]],"through":[[0,1000.25,0],[1000.12,0,0],[0.123,0,0]]}"#
    );

    // What can be seen of a flow is a part of all of them, and not of itself.
    let chart = r#"{ kind = "sankey", x = ["from", "to"], y = "visits", format = "compact" }"#;
    let shown = view(chart, "from,to,visits\na,b,12345678\na,c,900000000\n").unwrap();
    assert_eq!(flows(&shown), ["a>b 12300000", "a>c 900000000"]);
}

/// What goes into `name`, out of it, and what of it is missing on the other side.
fn through(chart: &str, rows: &[&str], name: &str) -> [f64; 3] {
    let shown = view(chart, &format!("from,to,visits\n{}\n", rows.join("\n"))).unwrap();
    let at = names(&shown).iter().position(|n| n == name).unwrap();
    let (into, out, lost) = shown.flow.unwrap().through[at];
    [into, out, lost].map(|n| n.0.unwrap())
}

#[test]
fn a_name_that_lets_out_less_than_it_takes_in_says_how_much_less() {
    let home = |rows: &[&str]| through(FLOW, rows, "home");
    assert_eq!(
        home(&["a,home,100", "b,home,50", "home,x,90", "home,y,40"]),
        [150.0, 130.0, 20.0]
    );
    // More can come out than went in, which is said as well.
    assert_eq!(home(&["a,home,100", "home,x,130"]), [100.0, 130.0, -30.0]);
    assert_eq!(home(&["a,home,150000", "home,x,149999"])[2], 1.0);
    // One that nothing leaves is an end, and has lost nothing.
    assert_eq!(home(&["a,home,100", "b,home,50"]), [150.0, 0.0, 0.0]);
    // 0.1 and 0.2 are not 0.3 to a machine.
    assert_eq!(home(&["a,home,0.1", "b,home,0.2", "home,x,0.3"])[2], 0.0);
}

/// The flows of a page are rounded, and adding those up is out by as much as all of the roundings.
#[test]
fn what_goes_through_a_name_is_added_up_before_it_is_rounded() {
    let compact = r#"{ kind = "sankey", x = ["from", "to"], y = "visits", format = "compact" }"#;
    let rows = [
        "north,scale,265622.97",
        "south,scale,207092.92",
        "east,scale,168672.87",
        "west,scale,164104.74",
        "scale,strategic,805493.5",
    ];
    assert_eq!(
        through(compact, &rows, "scale"),
        [805_400.0, 805_400.0, 0.0],
        "805K, where the four of them are written 266K, 207K, 169K and 164K"
    );
    let last = "scale,strategic,801493.5";
    let less = through(compact, &[&rows[..4], &[last]].concat(), "scale");
    assert_eq!(less, [805_400.0, 801_400.0, 4000.0]);
}

// ── sankey: the order of the names ─────────────────────────────────────────────────────

/// How many pairs of flows between two neighbouring stages cross.
fn crossings(view: &ChartView) -> usize {
    let links = &view.flow.as_ref().unwrap().links;
    let mut out = 0;
    for (i, a) in links.iter().enumerate() {
        for b in &links[i + 1..] {
            let up = |x: usize, y: usize| (x as i64 - y as i64).signum();
            out += usize::from(up(a.0, b.0) * up(a.1, b.1) < 0);
        }
    }
    out
}

#[test]
fn names_are_moved_to_where_fewer_flows_cross() {
    // As they come, every one of these crosses every other.
    let shown = sankey(&[
        "a,x,1", "b,y,1", "c,z,1", "d,y,1", "d,x,1", "e,z,1", "e,y,1",
    ])
    .unwrap();
    assert_eq!(crossings(&shown), 0, "{:?}", stages_of(&shown));
}

#[test]
fn an_order_stands_whatever_crosses() {
    let chart = r#"{ kind = "sankey", x = ["from", "to"], y = "visits", order = ["b", "x", "y"] }"#;
    let shown = view(chart, "from,to,visits\na,x,1\nb,y,1\n").unwrap();
    assert_eq!(stages_of(&shown), [["b", "a"], ["x", "y"]]);
    assert_eq!(crossings(&shown), 1);
}

#[test]
fn a_name_in_the_order_that_is_nearly_a_name_in_the_rows_is_asked_about() {
    let chart = r#"{ kind = "sankey", x = ["from", "to"], y = "visits", order = ["serach"], series = { hmoe = "red" } }"#;
    let shown = view(chart, "from,to,visits\nsocial,home,1\nsearch,home,2\n").unwrap();
    assert_eq!(
        shown.note.as_deref(),
        Some(
            "No `from`, `to` named `hmoe` — did you mean `home`? No `from`, `to` named `serach` — \
             did you mean `search`?"
        )
    );
}

/// A reader who watches a live sankey keeps their place in it.
#[test]
fn new_numbers_leave_every_name_where_it_was() {
    let with = |scale: usize| {
        let rows: Vec<String> = (0..24)
            .map(|i| {
                format!(
                    "a{},b{},{}",
                    i % 6,
                    (i * 5 + i / 6) % 7,
                    1 + (i * scale) % 97
                )
            })
            .collect();
        let shown = sankey(&rows.iter().map(String::as_str).collect::<Vec<_>>());
        names(&shown.unwrap())
    };
    let first = with(1);
    for scale in 2..20 {
        assert_eq!(with(scale), first);
    }
}

#[test]
fn what_each_of_the_four_does_not_take_is_said_before_it_runs() {
    let told = |chart: &str| compiled(chart, "a,b,c,n\nx,y,z,1\n").expect_err(chart);
    let by = told(r#"{ kind = "funnel", x = "a", y = "n", by = "b" }"#);
    assert!(by.contains("`by` does nothing to a `funnel`"), "{by}");
    let top = told(r#"{ kind = "sankey", x = ["a", "b"], y = "n", top = 3 }"#);
    assert!(top.contains("`top` does nothing to a `sankey`"), "{top}");
    let one = told(r#"{ kind = "sankey", x = "a", y = "n" }"#);
    assert!(one.contains("`x`"), "{one}");
}
