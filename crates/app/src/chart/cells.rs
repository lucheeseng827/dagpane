//! A calendar. It has a square for each day, so it is laid out along days: a moment is the day it
//! falls on, a month is no place on it, and its limit is how many days it goes back and not how
//! many rows it has.

use super::{Along, Laid, Spot};

const DAY: f64 = 86_400.0;

/// The day of each row, in UTC, which is the clock every date in a chart is written by.
pub(super) fn days(name: &str, along: Along) -> Result<Along, String> {
    if along.laid == Laid::Months && along.at.iter().any(Option::is_some) {
        return Err(format!(
            "column `{name}` holds months, and a `calendar` has a square for each day: a `column` \
             draws months"
        ));
    }
    let midnight = |s: f64| (s / DAY).floor() * DAY;
    Ok(Along {
        laid: Laid::Days,
        at: along.at.into_iter().map(|at| at.map(midnight)).collect(),
    })
}

/// Two rows of one day whose times differ, so that grouping by the column would not help.
pub(super) fn one_day(first: &str, second: &str) -> String {
    format!(
        "`{first}` and `{second}` are the same day, and a `calendar` draws one number for each: \
         give it a column that holds the day alone, and group the cell by it"
    )
}

/// Leaves the rows of the last `most` days. They are in order.
pub(super) fn recent(rows: &mut Vec<usize>, spots: &[Spot], most: usize) {
    if let Some(last) = rows.last().map(|r| spots[*r].at) {
        rows.retain(|r| spots[*r].at > last - most as f64 * DAY);
    }
}
