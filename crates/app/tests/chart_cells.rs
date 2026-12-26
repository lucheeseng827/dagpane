//! A heatmap and a calendar: what each is sent, what each leaves out, and what each refuses.

mod charts;

use charts::{compiled, sent, view};

const HEATMAP: &str = r#"{ kind = "heatmap", x = "hour", by = "weekday", y = "orders" }"#;
const CALENDAR: &str = r#"{ kind = "calendar", x = "day", y = "errors" }"#;

/// A CSV of one number for each of `days` days up to the last of 2026, one day in `every`.
fn daily(days: i64, every: i64) -> String {
    let rows: Vec<String> = (0..days)
        .filter(|back| back % every == 0)
        .map(|back| format!("{},{back}", day(20_818 - back)))
        .collect();
    format!("day,errors\n{}\n", rows.join("\n"))
}

/// A date from its days since 1970 (Howard Hinnant's `civil_from_days`).
fn day(since: i64) -> String {
    let z = since + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{:02}", doy - (153 * mp + 2) / 5 + 1)
}

/// The days a calendar is sent.
fn days(csv: &str) -> Vec<i64> {
    let text = serde_json::to_value(view(CALENDAR, csv).unwrap().x).unwrap();
    serde_json::from_value(text["days"].clone()).unwrap()
}

// ── heatmap ────────────────────────────────────────────────────────────────────────────

#[test]
fn a_heatmap_is_a_series_for_each_row_of_cells_and_a_pair_nobody_measured_is_empty() {
    // Out of order, and 10 before 9 as text would have it.
    let csv = "hour,weekday,orders\n10,Mon,7\n9,Mon,3.5\n9,Tue,0\n";
    assert_eq!(
        sent(HEATMAP, csv),
        r#"{"view":"chart","x":{"names":["9","10"]},"series":[{"name":"Mon","y":[3.5,7]},{"name":"Tue","y":[0,null]}]}"#
    );
}

#[test]
fn the_rows_and_the_columns_of_a_heatmap_follow_order_and_a_scale_runs_upward_all_the_same() {
    let named = r#"{ kind = "heatmap", x = "weekday", by = "hour", y = "orders", order = ["Mon", "Tue", "9"] }"#;
    let csv = "hour,weekday,orders\n10,Tue,1\n9,Wed,2\n9,Mon,3\n";
    let drawn = view(named, csv).unwrap();
    assert_eq!(
        serde_json::to_string(&drawn.x).unwrap(),
        r#"{"names":["Mon","Tue","Wed"]}"#
    );
    let rows: Vec<&str> = drawn.series.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(rows, ["9", "10"]);
    // Hours are numbers and dates are dates: 11 is not moved in front of 9 by being listed.
    let hours = r#"{ kind = "heatmap", x = "hour", by = "weekday", y = "orders", order = ["11"] }"#;
    let drawn = view(hours, "hour,weekday,orders\n11,Mon,1\n9,Mon,2\n").unwrap();
    assert_eq!(
        serde_json::to_string(&drawn.x).unwrap(),
        r#"{"names":["9","11"]}"#
    );
}

#[test]
fn a_heatmap_draws_the_newest_columns_and_the_first_rows_and_says_so() {
    let wide = |x: fn(i64) -> String| {
        let rows: Vec<String> = (0..400).map(|i| format!("{},Mon,{i}", x(i))).collect();
        view(
            HEATMAP,
            &format!("hour,weekday,orders\n{}\n", rows.join("\n")),
        )
        .unwrap()
    };
    let numbers = wide(|i| i.to_string());
    assert_eq!(numbers.series[0].y.len(), 366);
    assert_eq!(numbers.series[0].y[365].0, Some(399.0));
    assert_eq!(numbers.note.as_deref(), Some("The last 366 of 400."));
    let dates = wide(|i| day(20_000 + i));
    assert_eq!(dates.series[0].y[365].0, Some(399.0));
    assert_eq!(dates.note.as_deref(), Some("The newest 366 of 400."));
    let names = wide(|i| format!("n{i}"));
    assert_eq!(names.series[0].y[365].0, Some(365.0));
    assert_eq!(names.note.as_deref(), Some("The first 366 of 400."));

    let rows: Vec<String> = (0..75).map(|i| format!("9,host-{i},{i}")).collect();
    let tall = view(
        HEATMAP,
        &format!("hour,weekday,orders\n{}\n", rows.join("\n")),
    )
    .unwrap();
    assert_eq!(tall.series.len(), 60);
    assert_eq!(tall.note.as_deref(), Some("60 of 75 series."));
}

#[test]
fn a_heatmap_of_losses_and_gains_sends_both() {
    let drawn = view(HEATMAP, "hour,weekday,orders\n9,Mon,-4\n10,Mon,4\n").unwrap();
    let sent: Vec<_> = drawn.series[0].y.iter().map(|n| n.0).collect();
    assert_eq!(sent, [Some(-4.0), Some(4.0)]);
}

#[test]
fn two_rows_for_one_cell_are_refused_and_the_way_out_named() {
    assert_eq!(
        view(HEATMAP, "hour,weekday,orders\n9,Mon,1\n9,Mon,2\n").unwrap_err(),
        "two rows for `9` and `Mon`: a chart draws one number for each. Group the cell first: \
         `group_by = { by = [\"hour\", \"weekday\"], … }`"
    );
}

// ── calendar ───────────────────────────────────────────────────────────────────────────

#[test]
fn a_calendar_is_sent_its_days_in_order_and_a_day_with_no_row_is_not_made_up() {
    let csv = "day,errors\n2026-08-05,\n2026-08-03,12\n2026-08-09,0\n,4\n";
    assert_eq!(
        sent(CALENDAR, csv),
        r#"{"view":"chart","x":{"days":[20668,20670,20674]},"series":[{"name":"errors","y":[12,null,0]}],"note":"1 row with no `day` left out."}"#
    );
}

/// A database writes a day as its midnight, and a row of one is that day's.
#[test]
fn a_moment_is_on_the_day_it_falls_on() {
    let csv =
        "day,errors\n2026-08-03T00:00:00Z,1\n2026-08-04T23:59:59Z,2\n2026-08-05T23:30:00-05:00,3\n";
    assert_eq!(days(csv), [20_668, 20_669, 20_671]);
    assert_eq!(
        view(
            CALENDAR,
            "day,errors\n2026-08-03T09:00:00Z,1\n2026-08-03T17:30:00Z,2\n"
        )
        .unwrap_err(),
        "`2026-08-03T09:00:00Z` and `2026-08-03T17:30:00Z` are the same day, and a `calendar` \
         draws one number for each: give it a column that holds the day alone, and group the cell \
         by it"
    );
    assert_eq!(
        view(CALENDAR, "day,errors\n2026-08-03,1\n2026-08-03,2\n").unwrap_err(),
        "two rows for `2026-08-03`: a chart draws one number for each. Group the cell first: \
         `group_by = { by = [\"day\"], … }`"
    );
}

/// August's errors did not all happen on the first of August.
#[test]
fn months_have_no_place_on_a_calendar() {
    assert_eq!(
        view(CALENDAR, "day,errors\n2026-08,1\n2026-09,2\n").unwrap_err(),
        "column `day` holds months, and a `calendar` has a square for each day: a `column` draws \
         months"
    );
}

#[test]
fn a_calendar_goes_back_two_years_however_few_of_the_days_have_a_row() {
    let last = 20_818;
    assert_eq!(days("day,errors\n2026-12-31,1\n"), [last]);

    let two_years = daily(731, 1);
    let whole = view(CALENDAR, &two_years).unwrap();
    assert_eq!((whole.series[0].y.len(), whole.note), (731, None));

    let longer = daily(1000, 1);
    assert_eq!(days(&longer)[0], last - 730);
    let note = view(CALENDAR, &longer).unwrap().note;
    assert_eq!(note.as_deref(), Some("The newest 731 of 1000."));

    // One day a week for ten years is fewer rows than that, and still ten years.
    let weekly = daily(3650, 7);
    let drawn = days(&weekly);
    assert_eq!((drawn[0], drawn.len()), (last - 728, 105));
    let note = view(CALENDAR, &weekly).unwrap().note;
    assert_eq!(note.as_deref(), Some("The newest 105 of 522."));
}

#[test]
fn a_calendar_with_no_rows_yet_is_drawn_empty_and_not_refused() {
    let csv = "day,errors\n2026-08-03,1\n";
    let filtered = view(CALENDAR, "day,errors\n,1\n").unwrap();
    assert!(filtered.series[0].y.is_empty());
    assert!(compiled(CALENDAR, csv).is_ok());
}
