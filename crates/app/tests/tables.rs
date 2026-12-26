//! Table panes past listing their rows: how a column is drawn, and a viewer sorting, searching and
//! paging over every row the cell holds.

use std::collections::BTreeMap;
use std::sync::Arc;

use dagpane_app::table::MOST_SEARCHED;
use dagpane_app::{compile, manifest, App, AppSession, Browse, ClientMessage, PaneUpdate, View};
use dagpane_core::{Column, Table, Value};

/// `id` 1 to 20 000, a name each of a thousand share, an amount that falls as the id rises, and a
/// note only some have.
const ROWS: usize = 20_000;

fn orders() -> String {
    let mut out = String::from("id,name,amount,paid,note\n");
    for id in 1..=ROWS {
        let note = if id % 1000 == 0 { "Überweisung" } else { "" };
        out.push_str(&format!(
            "{id},customer {},{},{},{note}\n",
            id % 20,
            (ROWS - id) as f64 / 2.0,
            id % 2 == 0
        ));
    }
    out
}

fn compiled(table: &str) -> Result<App, String> {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("orders.csv"), orders()).unwrap();
    let text = format!(
        "[app]\ntitle = \"T\"\n[[source]]\nname = \"orders\"\ncsv = \"orders.csv\"\n\
         [[input]]\nname = \"floor\"\nslider = {{ min = 0, max = 100000, default = 0 }}\n\
         [[input]]\nname = \"other\"\nslider = {{ min = 0, max = 9, default = 0 }}\n\
         [[cell]]\nname = \"apart\"\nfrom = \"orders\"\n[[cell.step]]\n\
         filter = {{ column = \"id\", op = \"lt\", param = \"other\" }}\n\
         [[cell]]\nname = \"some\"\nfrom = \"orders\"\n[[cell.step]]\n\
         filter = {{ column = \"id\", op = \"gt\", param = \"floor\" }}\n\
         [[pane]]\nid = \"plain\"\ncell = \"some\"\ntable = {{}}\n\
         [[pane]]\nid = \"t\"\ncell = \"some\"\n{table}\n"
    );
    let parsed = manifest::parse(&text).map_err(|e| e.to_string())?;
    compile(&parsed, dir.path()).map_err(|e| e.to_string())
}

fn opened(table: &str) -> AppSession {
    let mut session = AppSession::open(Arc::new(compiled(table).expect("compiles"))).0;
    session.full_views();
    session
}

/// The ids on the page, how many rows are before them, how many were found and how many there are.
fn seen(updates: &[PaneUpdate]) -> (Vec<i64>, usize, Option<usize>, usize) {
    let [PaneUpdate {
        id,
        view:
            View::Table {
                rows,
                offset,
                matched,
                total_rows,
                ..
            },
    }] = updates
    else {
        panic!("one table: {updates:?}")
    };
    assert_eq!(id, "t");
    let ids = rows.iter().map(|r| r[0].as_int().unwrap()).collect();
    (ids, *offset, *matched, *total_rows)
}

fn by(sort: &str, descending: bool) -> Browse {
    Browse {
        sort: Some(sort.into()),
        descending,
        ..Browse::default()
    }
}

const BROWSED: &str = "table = { max_rows = 3, browse = true }";

#[test]
fn a_viewer_sorts_searches_and_pages_over_every_row_and_no_cell_runs() {
    let mut session = opened(BROWSED);
    let epoch = session.session().epoch();
    // The least amounts are the last rows, none of which were on the page.
    let sorted = session.browse("t", by("amount", false)).unwrap();
    assert_eq!(seen(&sorted), (vec![20_000, 19_999, 19_998], 0, None, ROWS));
    let next = Browse {
        offset: 3,
        ..by("amount", false)
    };
    assert_eq!(
        seen(&session.browse("t", next.clone()).unwrap()),
        (vec![19_997, 19_996, 19_995], 3, None, ROWS)
    );
    assert!(
        session.browse("t", next).unwrap().is_empty(),
        "what is on the page already is not sent again"
    );

    // Words in any order, any case, any column; and a number as the page writes it.
    for (search, sort, ids, matched) in [
        ("überweisung", None, vec![1000, 2000, 3000], 20),
        ("CUSTOMER 9,999", None, vec![1, 2, 9999], 4),
        ("  uberweisung ", None, vec![], 0),
        ("überweisung", Some("id"), vec![20_000, 19_000, 18_000], 20),
        ("customer ,", None, vec![], 0),
        // `9999.5` in the data, and 9,999.50 on the page.
        ("9,999.50", None, vec![1], 1),
        ("9,998.5", None, vec![3], 1),
    ] {
        let how = Browse {
            search: search.into(),
            sort: sort.map(String::from),
            descending: true,
            offset: 0,
        };
        let got = seen(&session.browse("t", how).unwrap());
        assert_eq!(got, (ids, 0, Some(matched), ROWS), "{search}");
    }
    assert_eq!(session.session().epoch(), epoch, "nothing recomputed");
}

#[test]
fn a_page_past_the_end_is_the_last_one_and_a_filter_starts_from_the_first() {
    let mut session = opened(BROWSED);
    let far = Browse {
        offset: 1_000_000,
        ..Browse::default()
    };
    assert_eq!(
        seen(&session.browse("t", far).unwrap()),
        (vec![19_999, 20_000], 19_998, None, ROWS)
    );
    session
        .browse(
            "t",
            Browse {
                offset: 9,
                ..by("id", true)
            },
        )
        .unwrap();
    // A control this table does not follow leaves it on its page, when new data comes after it too.
    session
        .set(&BTreeMap::from([("other".to_string(), Value::float(5.0))]))
        .unwrap();
    assert!(session.commit().1.iter().all(|u| u.id != "t"));
    let n = 50;
    let fewer = Table::new(vec![
        Column::int("id", (1..=n).map(Some).collect()),
        Column::text("name", vec![None; n as usize]),
        Column::float("amount", vec![None; n as usize]),
        Column::bool("paid", vec![None; n as usize]),
        Column::text("note", vec![None; n as usize]),
    ]);
    session
        .set_source("orders", Value::frame(Arc::new(fewer.unwrap())))
        .unwrap();
    let mine: Vec<_> = session.commit().1;
    let mine: Vec<_> = mine.into_iter().filter(|u| u.id == "t").collect();
    assert_eq!(seen(&mine), (vec![41, 40, 39], 9, None, 50));

    session
        .set(&BTreeMap::from([("floor".to_string(), Value::float(10.0))]))
        .unwrap();
    let (_, updates) = session.commit();
    let mine: Vec<_> = updates.into_iter().filter(|u| u.id == "t").collect();
    assert_eq!(
        seen(&mine),
        (vec![50, 49, 48], 0, None, 40),
        "the order is the viewer's and stays; the page was of other rows"
    );
}

#[test]
fn what_cannot_be_browsed_is_refused_and_changes_nothing() {
    let mut session =
        opened("table = { max_rows = 3, browse = true, columns = { note = { hide = true } } }");
    let long = Browse {
        search: "x".repeat(MOST_SEARCHED + 1),
        ..Browse::default()
    };
    for (pane, how, says) in [
        ("plain", by("id", true), "not a table that can be browsed"),
        ("nope", by("id", true), "not a table that can be browsed"),
        ("t", by("idd", true), "no column `idd`"),
        ("t", by("note", true), "no column `note`"),
        ("t", long, "at most 200"),
    ] {
        let why = session.browse(pane, how).unwrap_err();
        assert!(why.contains(says), "{why}");
    }
    let hidden = Browse {
        search: "überweisung".into(),
        ..Browse::default()
    };
    assert_eq!(
        seen(&session.browse("t", hidden).unwrap()).2,
        Some(0),
        "a match nobody can see is no match"
    );
}

#[test]
fn a_browse_reads_as_the_page_writes_it() {
    let sent = r#"{"type":"browse","seq":4,"pane":"t","sort":"amount","descending":true,"search":"eu","offset":50}"#;
    let ClientMessage::Browse { seq, pane, how } = serde_json::from_str(sent).unwrap() else {
        panic!("a browse")
    };
    assert_eq!((seq, pane.as_str()), (4, "t"));
    assert_eq!(
        how,
        Browse {
            sort: Some("amount".into()),
            descending: true,
            search: "eu".into(),
            offset: 50
        }
    );
    let least = serde_json::from_str(r#"{"type":"browse","seq":1,"pane":"t"}"#).unwrap();
    assert!(matches!(least, ClientMessage::Browse { how, .. } if how == Browse::default()));
}

#[test]
fn a_bar_is_measured_against_the_whole_column_and_a_plain_table_is_sent_as_it_was() {
    let mut session =
        opened("table = { max_rows = 2, columns = { amount = { bar = true }, id = { bar = { max = 5 } } } }");
    let views = session.full_views();
    let json = |at: usize| serde_json::to_value(&views[at].view).unwrap();
    assert_eq!(
        json(1)["spans"],
        serde_json::json!({ "amount": [0.0, 9999.5] }),
        "over all rows, and not for a bar that says what full is"
    );
    let plain = json(0);
    let keys: Vec<_> = plain.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["head", "rows", "total_rows", "view"]);
    let pane = |at: usize| serde_json::to_value(&session.app().panes[at]).unwrap();
    assert!(pane(0).get("columns").is_none() && pane(0).get("browse").is_none());
    assert_eq!(pane(1)["columns"]["id"]["bar"]["max"], 5.0);
}

#[test]
fn a_column_drawn_in_a_way_it_cannot_be_is_refused_before_the_app_runs() {
    for (columns, says) in [
        (r#"amont = { bar = true }"#, "did you mean `amount`?"),
        (r#"name = { bar = true }"#, "`name` is text"),
        (r#"amount = { bar = { max = 0 } }"#, "above zero"),
        (r#"amount = { bar = "yes" }"#, "a `bar` is `true`"),
        (r#"amount = { trend = true }"#, "`agg = \"list\"`"),
        (r#"note = { trend = true, link = true }"#, "takes no"),
        (r#"note = { hide = true, link = true }"#, "is hidden"),
        (
            r#"amount = { color = { late = "bad" } }"#,
            "`late` is not a number",
        ),
        (
            r#"amount = { color = { "< inf" = "bad" } }"#,
            "`< inf` is not a number",
        ),
        (
            r#"amount = { color = { "< 10" = "bad", "> 5" = "good" } }"#,
            "both `> 5` and `< 10`",
        ),
        (r#"paid = { color = { true = "good" } }"#, "yes or no"),
        (r#"note = { color = { late = "awful" } }"#, "not a colour"),
        (
            r#"name = { link = "javascript:alert(1)" }"#,
            "has to begin with",
        ),
        (
            r#"name = { link = "//evil.example/{id}" }"#,
            "has to begin with",
        ),
        (
            r#"name = { link = "https://x.example/{idd}" }"#,
            "did you mean `id`?",
        ),
        (r#"name = { link = "https://x.example/{id" }"#, "no `}`"),
        (r#"name = { colour = "red" }"#, "unknown field `colour`"),
    ] {
        let why = compiled(&format!("[pane.table.columns]\n{columns}"))
            .err()
            .unwrap_or_else(|| panic!("{columns} compiled"));
        assert!(why.contains(says), "{columns}\n  {why}");
    }
    for fine in [
        r#"amount = { color = { "< 5" = "bad", "< 50" = "orange", ">= 50" = "good", 7 = "grey" }, bar = true, link = "/orders/{id}?n={name}" }"#,
        r#"paid = { color = { yes = "good", no = "bad" } }"#,
        r#"note = { trend = true }"#,
        r#"note = { link = true }"#,
        r#"id = { hide = true }"#,
    ] {
        if let Err(why) = compiled(&format!("[pane.table.columns]\n{fine}")) {
            panic!("{fine}\n  {why}");
        }
    }
    let none = compiled("table = { max_rows = 0, browse = true }").unwrap_err();
    assert!(none.contains("a page of none"), "{none}");
}

/// `list` is the numbers of a group in the order of its rows, for a trend line to be drawn from.
#[test]
fn list_gathers_a_groups_numbers_in_row_order() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("t.csv"),
        "day,region,amount\n3,eu,2.5\n1,eu,1\n2,eu,\n1,us,-4\n",
    )
    .unwrap();
    let table = |cell: &str, rows: &str| {
        let text = format!(
            "[app]\ntitle = \"T\"\n[[source]]\nname = \"t\"\ncsv = \"t.csv\"\n{cell}\n\
             [[pane]]\ncell = \"c\"\n{rows}\n"
        );
        let parsed = manifest::parse(&text).unwrap();
        let app = compile(&parsed, dir.path()).map_err(|e| e.to_string())?;
        Ok::<_, String>(
            AppSession::open(Arc::new(app))
                .0
                .full_views()
                .remove(0)
                .view,
        )
    };
    let steps = "[[cell]]\nname = \"c\"\nfrom = \"t\"\n[[cell.step]]\nsort = { column = \"day\" }\n\
                 [[cell.step]]\ngroup_by = { by = [\"region\"], agg = [{ column = \"amount\", agg = \"list\", as = \"trend\" }] }";
    let sql = "[[cell]]\nname = \"days\"\nsql = \"select day, region, amount from t order by day\"\n\
               [[cell]]\nname = \"c\"\nsql = \"select region, list(amount) as trend from days group by region\"";
    for cell in [steps, sql] {
        let drawn = table(cell, "[pane.table.columns]\ntrend = { trend = true }").unwrap();
        let View::Table { rows, .. } = drawn else {
            panic!("a table: {drawn:?}")
        };
        let trends: Vec<_> = rows.iter().map(|r| r[1].as_text().unwrap()).collect();
        assert_eq!(trends, ["1,,2.5", "-4"], "{cell}");
    }
    let text = steps.replace("\"amount\"", "\"region\"");
    assert!(table(&text, "table = {}")
        .unwrap_err()
        .contains("cannot compute `list`"));

    let many: String = (0..1001).map(|n| format!("{n},eu,1\n")).collect();
    std::fs::write(
        dir.path().join("t.csv"),
        format!("day,region,amount\n{many}"),
    )
    .unwrap();
    let View::Error { message, .. } = table(steps, "table = {}").unwrap() else {
        panic!("an error")
    };
    assert!(message.contains("at most 1000 values"), "{message}");
}
