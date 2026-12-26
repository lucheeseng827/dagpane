//! What a table pane can do beyond listing its rows: draw a column as a colour, a bar, a trend line
//! or a link, and let a viewer sort it, search it and turn its pages.
//!
//! The two halves live in different places on purpose. How a column **looks** is the app's, the same
//! for everybody: it rides the pane, which a page is sent once. What a viewer is **looking at** — the
//! order, the words, the page — is theirs: it is kept in their session, and answered over every row
//! the cell holds rather than over the ones the browser was sent. No cell runs for it. The rows are
//! the ones the cell already produced.

use std::borrow::Cow;
use std::collections::BTreeMap;

use dagpane_core::frame::Frame;
use dagpane_core::{transform, CellError, ColumnType, Value};
use serde::{Deserialize, Serialize};

use crate::chart::Paint;
use crate::view::{format_scalar, Head, View};

// ── how a column looks ─────────────────────────────────────────────────────────────────

/// How a table pane draws one column: `[pane.table.columns]`, one line each.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ColumnLook {
    /// Colours by value. The words of a text column, `{ late = "bad", done = "good" }`, or
    /// comparisons with a number, `{ "< 0" = "bad", ">= 1000" = "good" }`. Where two hold, the one
    /// with the nearer number does.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub color: BTreeMap<String, Paint>,
    /// A bar behind the number, as long as its share of the largest in the column, or of `max`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bar: Option<Bar>,
    /// The column holds numbers separated by commas, which is what the aggregate `list` makes:
    /// draw them as a line.
    #[serde(default, skip_serializing_if = "is_false")]
    pub trend: bool,
    /// Where the value leads: `true` when it is an address itself, or an address with the names of
    /// columns in it, `"https://crm.example/accounts/{account_id}"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<Link>,
    /// Leave the column off the page. It is still sent, for a link to read: this is tidiness, not
    /// secrecy.
    #[serde(default, skip_serializing_if = "is_false")]
    pub hide: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// `bar = true`, or `bar = { max = 100 }`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    untagged,
    deny_unknown_fields,
    expecting = "a `bar` is `true`, or `{ max = 100 }`"
)]
pub enum Bar {
    /// Against the largest in the column.
    On(bool),
    /// Against a number that is full.
    Of {
        /// The number.
        max: f64,
    },
}

/// `link = true`, or an address with column names in braces.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    untagged,
    expecting = "a `link` is `true`, or an address with column names in braces"
)]
pub enum Link {
    /// The value is the address.
    Itself(bool),
    /// The address, each `{column}` standing for that column's value in the row.
    To(String),
}

/// One end of the line, as a colour's comparison names it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Bound {
    at: f64,
    /// Whether the number itself is on this side.
    with: bool,
}

/// What the name of a colour for numbers says.
enum Test {
    Is,
    Below(Bound),
    Above(Bound),
}

/// `"< 0"`, `">= 1000"` or `"0"`. The page reads the same names by the same rule: `colourOf`, in
/// `table.js`.
fn test(name: &str) -> Option<Test> {
    let name = name.trim();
    let (op, number) = match name.find(|c| !matches!(c, '<' | '>' | '=')) {
        Some(n) => name.split_at(n),
        None => return None,
    };
    let number = number.trim();
    // As the page's `Number` reads it: no `inf`, no `NaN`.
    let plain = number
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E'));
    let at: f64 = number
        .parse()
        .ok()
        .filter(|n: &f64| plain && n.is_finite())?;
    Some(match op {
        "" | "=" => Test::Is,
        "<" => Test::Below(Bound { at, with: false }),
        "<=" => Test::Below(Bound { at, with: true }),
        ">" => Test::Above(Bound { at, with: false }),
        ">=" => Test::Above(Bound { at, with: true }),
        _ => return None,
    })
}

/// The column names in an address, or why it is not one this will make a link of.
fn names_in(address: &str) -> Result<Vec<&str>, String> {
    // Only what a browser opens as a page or a message. `javascript:` is an address too, and what it
    // opens is a script on this page with the viewer's session in it.
    let sound = ["https://", "http://", "mailto:", "/"]
        .iter()
        .any(|start| address.starts_with(start))
        && !address.starts_with("//");
    if !sound {
        return Err(format!(
            "`link = \"{address}\"` has to begin with `https://`, `http://`, `mailto:` or `/`; for a \
             column that holds whole addresses, write `link = true`"
        ));
    }
    let mut names = Vec::new();
    let mut rest = address;
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else {
            return Err(format!(
                "`link = \"{address}\"` has a `{{` and no `}}` after it"
            ));
        };
        names.push(&rest[open + 1..open + close]);
        rest = &rest[open + close + 1..];
    }
    Ok(names)
}

/// Whether these looks make sense over a table of these columns, as far as they are known.
pub(crate) fn check(
    looks: &BTreeMap<String, ColumnLook>,
    schema: Option<&[(String, ColumnType)]>,
) -> Result<(), String> {
    let type_of = |name: &str| -> Result<Option<ColumnType>, String> {
        let Some(schema) = schema else {
            return Ok(None);
        };
        if let Some((_, ty)) = schema.iter().find(|(c, _)| c == name) {
            return Ok(Some(*ty));
        }
        let names = schema.iter().map(|(c, _)| c.as_str());
        let near = dagpane_core::expr::nearest(name, names)
            .map(|n| format!(" — did you mean `{n}`?"))
            .unwrap_or_default();
        Err(format!("the table has no column `{name}`{near}"))
    };
    let numeric =
        |ty: Option<ColumnType>| ty.map(|ty| matches!(ty, ColumnType::Int | ColumnType::Float));
    for (name, look) in looks {
        let ty = type_of(name)?;
        let is = ty.map(|ty| ty.to_string()).unwrap_or_default();
        if look.hide
            && *look
                != (ColumnLook {
                    hide: true,
                    ..ColumnLook::default()
                })
        {
            return Err(format!(
                "`{name}` is hidden, so nothing else said of it is seen"
            ));
        }
        if let Some(bar) = look.bar {
            if numeric(ty) == Some(false) {
                return Err(format!(
                    "`{name}` is {is}, and a `bar` is as long as a number"
                ));
            }
            if let Bar::Of { max } = bar {
                if !(max.is_finite() && max > 0.0) {
                    return Err(format!("the `max` of `{name}`'s bar has to be above zero"));
                }
            }
        }
        if look.trend {
            if ty.is_some_and(|ty| ty != ColumnType::Text) {
                return Err(format!(
                    "`{name}` is {is}, one number a row, and a `trend` is a line through several: \
                     gather them with `agg = \"list\"` in a `group_by`"
                ));
            }
            if !look.color.is_empty() || look.bar.is_some() || look.link.is_some() {
                return Err(format!(
                    "`{name}` is drawn as a `trend`, which takes no `color`, `bar` or `link`"
                ));
            }
        }
        if let Some(Link::To(address)) = &look.link {
            for column in names_in(address)? {
                type_of(column).map_err(|e| format!("in the `link` of `{name}`, {e}"))?;
            }
        }
        if numeric(ty) == Some(true) {
            colours_of_numbers(name, look)?;
        }
        if let (Some(ColumnType::Bool), Some(said)) = (
            ty,
            look.color
                .keys()
                .find(|said| *said != "yes" && *said != "no"),
        ) {
            return Err(format!(
                "`{name}` is yes or no on the page, so `{said}` is never one of its values"
            ));
        }
    }
    Ok(())
}

/// Every name is a comparison, and no number has a colour from either side.
fn colours_of_numbers(name: &str, look: &ColumnLook) -> Result<(), String> {
    let mut below: Vec<(&str, Bound)> = Vec::new();
    let mut above: Vec<(&str, Bound)> = Vec::new();
    for said in look.color.keys() {
        match test(said) {
            Some(Test::Is) => {}
            Some(Test::Below(bound)) => below.push((said, bound)),
            Some(Test::Above(bound)) => above.push((said, bound)),
            None => {
                return Err(format!(
                "`{name}` holds numbers, and `{said}` is not a number or a comparison with one: \
                     `color = {{ \"< 0\" = \"bad\", \">= 1000\" = \"good\" }}`"
            ))
            }
        }
    }
    for (low, from) in &above {
        for (high, to) in &below {
            if from.at < to.at || (from.at == to.at && from.with && to.with) {
                return Err(format!(
                    "`{name}` is given a colour by both `{low}` and `{high}`, and some numbers are both"
                ));
            }
        }
    }
    Ok(())
}

// ── what a viewer is looking at ────────────────────────────────────────────────────────

/// How one viewer is looking through a table: its order, the words they searched for, and how far
/// down they are. The default is the table as its cell made it, from the top.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Browse {
    /// The column whose order the rows are in, or the cell's own order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
    /// Largest first. Empty values are last either way, as in a `sort` step.
    #[serde(default, skip_serializing_if = "is_false")]
    pub descending: bool,
    /// Only the rows that hold every one of these words, each anywhere in any column shown, in any
    /// case.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub search: String,
    /// How many rows are before the first one sent. Past the end is the last page.
    #[serde(
        default,
        skip_serializing_if = "is_zero",
        deserialize_with = "crate::view::rows"
    )]
    pub offset: usize,
}

pub(crate) fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// The longest search, in characters. What a person types; the rest is somebody trying it on.
pub const MOST_SEARCHED: usize = 200;

/// One table pane's rows, as this viewer is looking at them.
pub(crate) fn view(
    t: &dyn Frame,
    max_rows: usize,
    looks: &BTreeMap<String, ColumnLook>,
    how: &Browse,
) -> Result<View, CellError> {
    let schema = t.schema();
    let found = (!how.search.trim().is_empty()).then(|| {
        let shown: Vec<(usize, ColumnType)> = schema
            .iter()
            .enumerate()
            .filter(|(_, (name, _))| looks.get(name).is_none_or(|look| !look.hide && !look.trend))
            .map(|(c, (_, ty))| (c, *ty))
            .collect();
        search(t, &shown, &how.search)
    });
    let height = found.as_ref().map_or(t.rows(), Vec::len);
    // The page they were on may be past the end now: a filter took the rows, or the data did.
    let start = if how.offset < height {
        how.offset
    } else {
        height.saturating_sub(1) / max_rows.max(1) * max_rows.max(1)
    };
    // A column that new data no longer has leaves the rows as they come.
    let sort = how
        .sort
        .as_deref()
        .filter(|name| t.column_index(name).is_some());
    let rows: Vec<usize> = match (sort, found) {
        (None, None) => (start..height).take(max_rows).collect(),
        (None, Some(found)) => found.into_iter().skip(start).take(max_rows).collect(),
        (Some(column), found) => {
            let order = match &found {
                None => transform::ordering(t, column, how.descending)?,
                Some(found) => transform::ordering(&*t.take_rows(found), column, how.descending)?
                    .into_iter()
                    .map(|at| found[at])
                    .collect(),
            };
            order.into_iter().skip(start).take(max_rows).collect()
        }
    };
    let spans = looks
        .iter()
        .filter(|(_, look)| look.bar == Some(Bar::On(true)))
        .filter_map(|(name, _)| Some((name.clone(), span(t, t.column_index(name)?)?)))
        .collect();
    Ok(View::Table {
        head: schema
            .into_iter()
            .map(|(name, column_type)| Head { name, column_type })
            .collect(),
        rows: rows.into_iter().map(|r| t.row(r)).collect(),
        total_rows: t.rows(),
        offset: start,
        matched: (!how.search.trim().is_empty()).then_some(height),
        spans,
    })
}

/// The least and the most in a column of numbers, over every row and not the ones sent, so that a
/// bar is as long on the second page as it was on the first.
fn span(t: &dyn Frame, column: usize) -> Option<[f64; 2]> {
    (0..t.rows())
        .filter_map(|r| t.value_at(r, column).as_float())
        .filter(|n| n.is_finite())
        .fold(None, |span: Option<[f64; 2]>, n| {
            Some(span.map_or([n, n], |[lo, hi]| [lo.min(n), hi.max(n)]))
        })
}

/// `v` as the page's `toFixed(2)` writes it: a half goes away from zero, where Rust's goes to the
/// even digit. Only an odd number of eighths is a half exactly. From 1e21 up it has an exponent.
fn to_two_places(v: f64) -> String {
    if v.abs() >= 1e21 {
        return format!("{v:e}").replace('e', "e+");
    }
    let half = (v * 8.0).fract() == 0.0 && (v * 4.0).fract() != 0.0;
    format!("{:.2}", if half { v + 0.001_f64.copysign(v) } else { v })
}

fn search(t: &dyn Frame, columns: &[(usize, ColumnType)], words: &str) -> Vec<usize> {
    let words: Vec<String> = words.split_whitespace().map(str::to_lowercase).collect();
    // The page writes 15,418,974, and somebody copies that into the search. A comma alone is one.
    let digits: Vec<String> = words
        .iter()
        .map(|w| match w.replace(',', "") {
            number if number.is_empty() => w.clone(),
            number => number,
        })
        .collect();
    (0..t.rows())
        .filter(|&row| {
            let mut missing: Vec<usize> = (0..words.len()).collect();
            for &(column, ty) in columns {
                let text = match t.text_at(row, column) {
                    Some(text) => text,
                    None => match t.value_at(row, column) {
                        Value::Null => continue,
                        // As it is, and as the page writes it.
                        Value::Float { v } if v.is_finite() => Cow::Owned(format!(
                            "{} {}",
                            format_scalar(&Value::float(v)),
                            to_two_places(v)
                        )),
                        other => Cow::Owned(format_scalar(&other)),
                    },
                };
                let text = text.to_lowercase();
                let wanted = match ty {
                    ColumnType::Int | ColumnType::Float => &digits,
                    _ => &words,
                };
                missing.retain(|&w| !text.contains(&wanted[w]));
                if missing.is_empty() {
                    return true;
                }
            }
            false
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{search, to_two_places};
    use dagpane_core::{Column, ColumnType, Table};

    /// What JavaScript's `toFixed(2)` gives for each.
    #[test]
    fn a_number_is_written_to_two_places_as_the_page_writes_it() {
        for (v, says) in [
            (771.4, "771.40"),
            (816.0, "816.00"),
            (0.125, "0.13"),
            (0.375, "0.38"),
            (-0.125, "-0.13"),
            (2.625, "2.63"),
            // A little under and over a half, whatever they look like.
            (1.005, "1.00"),
            (1.115, "1.11"),
            (8.345, "8.35"),
            (0.25, "0.25"),
            (123_456_789_012_345_680_000.0, "123456789012345683968.00"),
            (1e21, "1e+21"),
            (-1.2345e21, "-1.2345e+21"),
            (f64::MAX, "1.7976931348623157e+308"),
        ] {
            assert_eq!(to_two_places(v), says, "{v}");
        }
        // So a number copied off the page finds its row.
        let amounts = Column::float("amount", vec![Some(0.5), Some(1e21), None]);
        let table = Table::new(vec![amounts]).unwrap();
        for (words, rows) in [("0.50", vec![0]), ("1e+21", vec![1]), ("1E+21", vec![1])] {
            assert_eq!(search(&table, &[(0, ColumnType::Float)], words), rows);
        }
    }
}
