//! What a cell looks like on a page, and how a value becomes one.
//!
//! A [`Pane`] is static: it comes from the app definition and never changes. A [`View`] is
//! what a pane currently shows, and it is derived from one cell's value. Keeping the two
//! apart is what makes a patch small — the client is told the panes once and the changed
//! views many times.

use std::fmt::Write as _;

use dagpane_core::frame::Frame;
use dagpane_core::{CellError, ColumnType, Outcome, Value};
use serde::{Deserialize, Serialize};

use crate::chart::{Chart, ChartView};
use crate::table::{Browse, ColumnLook};

/// How a pane presents its cell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "pane", rename_all = "snake_case")]
pub enum PaneKind {
    /// The value, formatted.
    Text,
    /// A headline number with a label under it.
    Metric {
        /// The caption under the number.
        label: String,
        /// Decimal places for a float. `None` prints the number as it is.
        #[serde(default)]
        decimals: Option<usize>,
        /// Written before the number — a currency symbol, typically.
        #[serde(default)]
        prefix: String,
        /// Written after it — a unit or a `%`.
        #[serde(default)]
        suffix: String,
        /// How the digits are written. Omitted from the encoding at its default, `grouped`.
        #[serde(default, skip_serializing_if = "NumberFormat::is_grouped")]
        format: NumberFormat,
        /// Whether the page shows how the number moved since the viewer last looked. On by
        /// default, and omitted from the encoding then; see [`View::Metric::number`].
        #[serde(default = "yes", skip_serializing_if = "is_true")]
        change: bool,
        /// Which way is good news, so the page can colour a change. `None` — the default,
        /// and the right one for most numbers — draws it in a neutral colour: a cost going up
        /// is not good news, and the page cannot know which kind of number this is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        better: Option<Better>,
        /// A number to measure the metric against — a quarter's revenue goal, an error budget.
        /// `None`, the default, is omitted from the encoding.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<f64>,
    },
    /// A table, truncated to `max_rows` with the true row count kept beside it — a user is
    /// always told what they are not being shown.
    Table {
        /// How many rows to send. The cap is on the *wire*, not on the cell: the table is
        /// computed in full and the view carries the true height beside the rows it sends.
        #[serde(default = "default_max_rows", deserialize_with = "rows")]
        max_rows: usize,
        /// Whether a viewer may sort the table, search it and turn its pages: every row the cell
        /// holds then, and not the first `max_rows` alone. Omitted from the encoding when not.
        #[serde(default, skip_serializing_if = "is_false")]
        browse: bool,
        /// How the page draws a column that is more than its text.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        columns: std::collections::BTreeMap<String, ColumnLook>,
    },
    /// One bar per row.
    Bar {
        /// The column holding each bar's label.
        label_column: String,
        /// The column holding each bar's height. Must be numeric.
        value_column: String,
    },
    /// One point per row, in row order.
    Line {
        /// The column holding each point's x: numeric, or text holding ISO-8601 dates or
        /// timestamps, which are spaced by time. Names along the axis are for a
        /// [`PaneKind::Bar`] or a [`PaneKind::Chart`].
        x_column: String,
        /// The column holding each point's y. Must be numeric.
        y_column: String,
    },
    /// A pane this crate does not know how to draw, handed to a renderer the **client**
    /// supplies.
    ///
    /// The kinds above, and the charts of [`PaneKind::Chart`], are closed: a new one means editing
    /// this enum or [`crate::chart`], the view it is sent as and the page's own script, in two
    /// crates, and a rebuilt server binary. That is the right cost for a vocabulary the runtime has
    /// to understand, and the wrong cost for a drawing one app wants.
    ///
    /// This variant is the seam. The engine does what it is actually good at — decide which
    /// rows exist, decide whether anything moved, and put the answer on the wire — and hands
    /// the drawing to a named function the page registered. A new visualisation costs **one
    /// JavaScript function and one manifest stanza**, and no Rust at all.
    ///
    /// What this crate still guarantees: the renderer's data is typed and schema-carrying,
    /// truncation is reported rather than hidden, and a pane whose *view* did not change is
    /// still absent from the patch. A custom renderer cannot make the product claim untrue,
    /// because it never touches the path that decides what goes on the wire.
    Custom {
        /// The renderer's name, as the client registered it. Not resolved here: this crate
        /// has no opinion about what draws a `"seats"`, and a server that refused to start
        /// because a browser had not loaded a script yet would be checking the wrong thing in
        /// the wrong process.
        renderer: String,
        /// Which columns to send, in this order. `None` sends every column.
        ///
        /// A **wire** economy, not a compute one. The cell still computes every column it
        /// was written to compute; this decides how much of the answer crosses the socket. To
        /// narrow the *computation*, put a `select` in the cell — that is what sub-node
        /// invalidation reads.
        #[serde(default)]
        columns: Option<Vec<String>>,
        /// How many rows to send, with the true height carried beside them exactly as a
        /// [`PaneKind::Table`] carries it.
        ///
        /// The default is higher than a table's because the shapes differ in what they are
        /// for: fifty rows is a page of a table and a fiftieth of a sparkline.
        #[serde(default = "default_custom_max_rows", deserialize_with = "rows")]
        max_rows: usize,
        /// Whatever the renderer wants, passed through from the manifest untouched.
        ///
        /// **Opaque JSON, deliberately.** Not [`Value`]: that is the engine's type, it is
        /// internally tagged for the wire, and a renderer's colour scale is not a cell's
        /// value. Typing this would mean every new option a drawing wants is a change to
        /// this enum — which is the cost this variant exists to remove.
        ///
        /// Carried on the **pane**, which the client is sent once, and never on the
        /// [`View`], which it is sent on every change. A renderer's configuration is static;
        /// putting it in the view would grow every patch by a constant for no reason, and
        /// this crate's whole argument is about what a patch weighs.
        #[serde(default)]
        options: std::collections::BTreeMap<String, serde_json::Value>,
    },
    /// One of the charts the page draws itself: see [`crate::chart`].
    ///
    /// Everything about how it looks is here, on the pane, which the page is sent once. The
    /// [`View`] holds only the numbers. Nested rather than flattened as the other kinds are, because
    /// a chart's `x` and `name` must not sit beside the pane's `id` and `title`.
    Chart {
        /// Which chart, over which columns, and how it looks.
        chart: Box<Chart>,
    },
}

fn yes() -> bool {
    true
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_true(b: &bool) -> bool {
    *b
}

/// How a metric writes its digits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NumberFormat {
    /// Thousands separated once a number has five digits before the point: `15,418,974`,
    /// but `2026` — a year, or a four-digit count, reads better without one.
    #[default]
    Grouped,
    /// The digits as they are: `15418974`.
    Plain,
    /// Three significant digits and a unit from `K` upward: `15.4M`, `2.05K`, `950`.
    Compact,
}

impl NumberFormat {
    fn is_grouped(&self) -> bool {
        *self == NumberFormat::Grouped
    }
}

/// A metric against its target, as shown — and only as shown: the percent is whole and the bar's
/// fill is to the hundredth, so a page (an embed included) is sent no finer a reading of the
/// number than it draws. A metric written `131K` is not also sent as a ratio its target would
/// turn back into `131,255.70`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TargetView {
    /// The target, written the way the metric is: `$150,000`.
    pub text: String,
    /// The value as a share of the target, in whole percents: `87%`, `112%`, `<1%`. Absent when
    /// the target is zero, or the cell holds no number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<String>,
    /// How full the bar is, 0 to 1 in hundredths. Absent with `percent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<f64>,
    /// Whether the target is met — at or above it if a rise is good news, at or below it if a
    /// fall is. Absent for a metric that has not said which way is better: the page cannot
    /// know whether 112% of a cost budget is good.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub met: Option<bool>,
}

/// `value` against `target`, for a metric written with `decimals`, `format`, `prefix` and
/// `suffix`, where `better` says which way is good news.
pub fn target_view(
    value: &Value,
    target: f64,
    better: Option<Better>,
    decimals: Option<usize>,
    format: NumberFormat,
    prefix: &str,
    suffix: &str,
) -> TargetView {
    let text = metric_text(&Value::float(target), decimals, format, prefix, suffix);
    let Some(n) = value.as_float().filter(|n| n.is_finite()) else {
        return TargetView {
            text,
            percent: None,
            fill: None,
            met: None,
        };
    };
    // Compared exactly: an int above 2^53 widened to f64 can round across the target, and a
    // verdict is the one thing on the line that must not be approximate.
    let order = match value {
        Value::Int { v } => cmp_int_float(*v, target),
        _ => n.partial_cmp(&target).unwrap_or(std::cmp::Ordering::Equal),
    };
    let met = better.map(|b| match b {
        Better::Up => order.is_ge(),
        Better::Down => order.is_le(),
    });
    if target == 0.0 {
        return TargetView {
            text,
            percent: None,
            fill: None,
            met,
        };
    }
    let ratio = n / target;
    let whole = (ratio * 100.0).round();
    // A tiny target against a large value overflows, or prints a percent hundreds of digits
    // long; past a million percent, "more than" is all a reader can use.
    const MOST: f64 = 999_999.0;
    let percent = if whole > MOST {
        ">999,999%".to_string()
    } else if whole < -MOST {
        "<-999,999%".to_string()
    } else if ratio > 0.0 && whole == 0.0 {
        "<1%".to_string()
    } else {
        format!("{}%", group_digits(&format!("{whole:.0}")))
    };
    TargetView {
        text,
        percent: Some(percent),
        fill: Some((ratio.clamp(0.0, 1.0) * 100.0).round() / 100.0),
        met,
    }
}

/// How `int` compares with the finite `float`, exactly — with no rounding of `int` to `f64`.
fn cmp_int_float(int: i64, float: f64) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    // 2^63 is exact in f64; every i64 is below it and at or above its negation.
    const TWO_63: f64 = 9_223_372_036_854_775_808.0;
    if float >= TWO_63 {
        return Ordering::Less;
    }
    if float < -TWO_63 {
        return Ordering::Greater;
    }
    let whole = float.floor();
    // `whole` is an integer in [-2^63, 2^63): exactly an i64.
    match int.cmp(&(whole as i64)) {
        Ordering::Equal if float > whole => Ordering::Less,
        other => other,
    }
}

/// Which direction of change is good news for a metric.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Better {
    /// A rise is good: revenue, sign-ups.
    Up,
    /// A fall is good: cost, latency, errors.
    Down,
}

/// Reads a number of rows, or the place of one, and holds one too large for this machine as the
/// largest it has, which no table reaches either.
///
/// A manifest is compiled twice when its app is split: by a server, where a `usize` is 64 bits, and
/// by the page, where it is 32. `max_rows = 5000000000`, somebody's way of saying "all of them",
/// would otherwise compile on the one and be refused by the other.
pub(crate) fn rows<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<usize, D::Error> {
    u64::deserialize(deserializer).map(held)
}

/// [`rows`], for a setting that may be left out.
pub(crate) fn some_rows<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<usize>, D::Error> {
    Ok(Option::<u64>::deserialize(deserializer)?.map(held))
}

fn held(rows: u64) -> usize {
    usize::try_from(rows).unwrap_or(usize::MAX)
}

fn default_max_rows() -> usize {
    50
}

fn default_custom_max_rows() -> usize {
    500
}

/// A pane of the app: a cell, and how to show it. Static for the life of the process.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pane {
    /// Stable identity on the wire. Defaults to the cell name; distinct only when one cell
    /// is shown twice.
    pub id: String,
    /// The cell this pane shows. Resolved by name at render time, so two panes naming one
    /// cell each get their own view of it.
    pub cell: String,
    /// A heading above the pane, or none.
    #[serde(default)]
    pub title: Option<String>,
    /// The `[[source]]`s whose rows reach this pane's cell, through any number of cells, in
    /// the manifest's order — what a page labels the pane's freshness with. A pane reading two
    /// sources is as old as the older; a pane reading none (a control's own value) has no age
    /// and no label.
    ///
    /// Derived by the compiler from the graph, never written in a manifest, and omitted from
    /// the encoding when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    /// Where the pane sits and how wide it is, from its `layout` in the manifest. `None`
    /// keeps the page's own choice and is omitted from the encoding, so an app that lays out
    /// nothing sends the opening frame it always sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<crate::look::PaneLayout>,
    /// The control a click on a bar, a slice or a point sets, by input name: to what that mark
    /// stands for, and back to its default when it is clicked again. The page does what moving
    /// the control by hand does and nothing else, so the server checks it as it checks that.
    ///
    /// Checked by the compiler, and omitted from the encoding when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_click: Option<String>,
    /// How to present the cell's value.
    #[serde(flatten)]
    pub kind: PaneKind,
}

/// A column header, so a client can right-align numbers without inspecting every row.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Head {
    /// The column's name, as the table carries it.
    pub name: String,
    /// Its element type. Sent so the client can align and format a whole column without
    /// looking at the rows — which it could not do anyway for a column that is all nulls.
    #[serde(rename = "type")]
    pub column_type: ColumnType,
}

/// What a pane currently shows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "view", rename_all = "snake_case")]
pub enum View {
    /// The value, already formatted for display.
    Text {
        /// The rendered text. Formatting happens here rather than in the client so that
        /// `dagpane explain` and a browser show a number the same way.
        text: String,
    },
    /// A headline number.
    Metric {
        /// The caption, copied from the pane.
        label: String,
        /// The number, already formatted with the pane's decimals, prefix and suffix.
        value: String,
        /// The number itself, for a page to compare with what this viewer saw before.
        ///
        /// Sent only for a pane that shows a change and a cell that holds a number, so a
        /// metric with `change = false` is exactly what it was before this existed. The page
        /// keeps what it saw in the viewer's own browser and never sends it back: the server
        /// has no idea what anybody looked at yesterday, and does not need to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        number: Option<f64>,
        /// How far it is toward its pane's target, as the page shows it. Absent for a pane with
        /// no target, so such a metric is sent exactly what it was before targets existed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<TargetView>,
    },
    /// A table, possibly truncated.
    Table {
        /// One header per column, in column order.
        head: Vec<Head>,
        /// The rows sent, each in column order. At most the pane's `max_rows`.
        rows: Vec<Vec<Value>>,
        /// The table's real height. `rows.len()` is what was sent.
        total_rows: usize,
        /// How many rows come before the first one sent, for a viewer on a later page. Omitted
        /// from the encoding at zero, and so are the two below when there is nothing to say.
        #[serde(default, skip_serializing_if = "crate::table::is_zero")]
        offset: usize,
        /// How many rows hold what the viewer searched for.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        matched: Option<usize>,
        /// The least and the most in each column drawn as bars, over all of the table's rows.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        spans: std::collections::BTreeMap<String, [f64; 2]>,
    },
    /// A bar chart, one bar per row.
    Bar {
        /// Each bar's label, in row order.
        labels: Vec<String>,
        /// Each bar's height, in the same order and the same length as `labels`.
        values: Vec<f64>,
        /// The value column's name, for the axis.
        value_label: String,
    },
    /// A line chart, one point per row.
    Line {
        /// The x coordinates, in row order.
        x: Vec<f64>,
        /// The y coordinates, same order and same length as `x`.
        y: Vec<f64>,
        /// The x column's name, for the axis.
        x_label: String,
        /// The y column's name, for the axis.
        y_label: String,
    },
    /// Data for a renderer this crate does not know about. See [`PaneKind::Custom`].
    ///
    /// The renderer name travels with the data rather than being looked up from the pane id,
    /// so a client can dispatch on the message alone — and so a pane that changed renderer
    /// between two deploys cannot be drawn by the old one.
    Custom {
        /// Which registered renderer draws this.
        renderer: String,
        /// The cell's value, in whichever shape it has.
        #[serde(flatten)]
        data: CustomData,
    },
    /// The numbers of a [`PaneKind::Chart`], as one small table whatever the kind.
    Chart(ChartView),
    /// The cell is in error. A pane in error is still a pane: it keeps its place on the
    /// page and says what went wrong, rather than disappearing and taking the layout with it.
    Error {
        /// What went wrong, as the failing cell put it.
        message: String,
        /// The cell the failure originated in — not necessarily this pane's cell, which is
        /// the point: a user is pointed at the cause rather than at the messenger.
        cause: String,
    },
}

/// What a custom renderer is handed, in the shape the cell's value actually has.
///
/// Two shapes rather than one, because a renderer for a gauge and a renderer for a treemap
/// want different things and neither should have to unwrap the other's. A scalar wrapped in a
/// one-by-one table would be a lie told for the sake of uniformity.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "data", rename_all = "snake_case")]
pub enum CustomData {
    /// The cell holds a frame: a schema, the rows sent, and the true height.
    Table {
        /// One header per column sent, in the order they were sent.
        head: Vec<Head>,
        /// The rows sent, each in the same column order. At most the pane's `max_rows`.
        rows: Vec<Vec<Value>>,
        /// The frame's real height, whatever was sent.
        total_rows: usize,
    },
    /// The cell holds a scalar — a number, a string, a null.
    Scalar {
        /// The value, unformatted. A custom renderer is assumed to want the number rather
        /// than this crate's rendering of it; [`format_scalar`] is available to a client that
        /// wants the same text a [`View::Text`] would have carried.
        value: Value,
    },
}

/// Render one cell's current outcome through one pane.
pub fn render(pane: &Pane, outcome: &Outcome) -> View {
    render_for(pane, outcome, &Browse::default())
}

/// [`render`], for a viewer who is looking at a table pane in their own way.
pub fn render_for(pane: &Pane, outcome: &Outcome, how: &Browse) -> View {
    let value = match outcome {
        Outcome::Error { error } => {
            return View::Error {
                message: error.message().to_string(),
                cause: error.cause(&pane.cell).to_string(),
            }
        }
        Outcome::Value { value } => value,
    };

    match &pane.kind {
        PaneKind::Text => View::Text {
            text: format_scalar(value),
        },
        PaneKind::Metric {
            label,
            decimals,
            prefix,
            suffix,
            format,
            change,
            better,
            target,
        } => View::Metric {
            label: label.clone(),
            value: metric_text(value, *decimals, *format, prefix, suffix),
            number: value.as_float().filter(|n| *change && n.is_finite()),
            target: target
                .map(|t| target_view(value, t, *better, *decimals, *format, prefix, suffix)),
        },
        PaneKind::Table {
            max_rows, columns, ..
        } => match value.as_frame() {
            Some(t) => crate::table::view(t, *max_rows, columns, how)
                .unwrap_or_else(|e| error_view(pane, e)),
            None => wrong_shape(pane, "a table", value),
        },
        PaneKind::Bar {
            label_column,
            value_column,
        } => match value.as_frame() {
            Some(t) => match bar_view(t, label_column, value_column) {
                Ok(v) => v,
                Err(e) => error_view(pane, e),
            },
            None => wrong_shape(pane, "a table", value),
        },
        PaneKind::Line { x_column, y_column } => match value.as_frame() {
            Some(t) => match line_view(t, x_column, y_column) {
                Ok(v) => v,
                Err(e) => error_view(pane, e),
            },
            None => wrong_shape(pane, "a table", value),
        },
        PaneKind::Custom {
            renderer,
            columns,
            max_rows,
            options: _,
        } => match custom_view(renderer, value, columns.as_deref(), *max_rows) {
            Ok(v) => v,
            Err(e) => error_view(pane, e),
        },
        PaneKind::Chart { chart } => match chart.view(&pane.cell, value) {
            Ok(v) => View::Chart(v),
            Err(message) => View::Error {
                message,
                cause: pane.cell.clone(),
            },
        },
    }
}

/// A custom pane's data: a projection of a frame, or the scalar as it stands.
///
/// A named column that the frame does not have is an **error**, not an omission. A chart that
/// silently drew three of its four series because somebody renamed a column is the failure
/// this whole project is arranged to make impossible, and a renderer has no way to notice.
fn custom_view(
    renderer: &str,
    value: &Value,
    columns: Option<&[String]>,
    max_rows: usize,
) -> Result<View, CellError> {
    let Some(t) = value.as_frame() else {
        return Ok(View::Custom {
            renderer: renderer.to_string(),
            data: CustomData::Scalar {
                value: value.clone(),
            },
        });
    };

    let picked: Vec<usize> = match columns {
        Some(names) => names
            .iter()
            .map(|n| {
                t.column_index(n)
                    .ok_or_else(|| CellError::failed(format!("no column `{n}` to send")))
            })
            .collect::<Result<_, _>>()?,
        None => (0..t.width()).collect(),
    };

    let schema = t.schema();
    let shown = t.head(max_rows);
    Ok(View::Custom {
        renderer: renderer.to_string(),
        data: CustomData::Table {
            head: picked
                .iter()
                .map(|c| {
                    let (name, column_type) = schema[*c].clone();
                    Head { name, column_type }
                })
                .collect(),
            rows: (0..shown.rows())
                .map(|r| picked.iter().map(|c| shown.value_at(r, *c)).collect())
                .collect(),
            total_rows: t.rows(),
        },
    })
}

fn error_view(pane: &Pane, e: CellError) -> View {
    View::Error {
        message: e.message().to_string(),
        cause: e.cause(&pane.cell).to_string(),
    }
}

fn wrong_shape(pane: &Pane, expected: &str, got: &Value) -> View {
    View::Error {
        message: format!(
            "pane `{}` needs {expected}; cell `{}` produced {}",
            pane.id,
            pane.cell,
            got.type_name()
        ),
        cause: pane.cell.clone(),
    }
}

/// A metric's text: the number in its `format`, with `decimals`, between `prefix` and
/// `suffix`. A negative number's sign goes before the prefix — `-$1,250`, not `$-1,250` — and
/// a value that is not a number is written as any other value is.
pub fn metric_text(
    value: &Value,
    decimals: Option<usize>,
    format: NumberFormat,
    prefix: &str,
    suffix: &str,
) -> String {
    let Some(n) = value.as_float().filter(|n| n.is_finite()) else {
        return format!("{prefix}{}{suffix}", format_scalar(value));
    };
    // The digits of |n|, written as the pane asks. An int is written from the int, so a
    // large one keeps every digit an f64 would round away.
    let plain = |d: Option<usize>| match (value, d) {
        (Value::Int { v }, None) => v.unsigned_abs().to_string(),
        (_, Some(d)) => format!("{:.*}", d, n.abs()),
        _ => format_scalar(&Value::float(n.abs())),
    };
    let body = match format {
        NumberFormat::Plain => plain(decimals),
        NumberFormat::Grouped => group_digits(&plain(decimals)),
        NumberFormat::Compact => compact(n.abs()).unwrap_or_else(|| group_digits(&plain(decimals))),
    };
    // `-0.00` is zero, not a loss.
    let negative = n < 0.0 && body.chars().any(|c| c.is_ascii_digit() && c != '0');
    format!("{}{prefix}{body}{suffix}", if negative { "-" } else { "" })
}

/// `digits` with a comma every three places before the point, once there are five or more
/// of them. Anything that is not plain digits — `inf`, a word — comes back as it was.
pub fn group_digits(digits: &str) -> String {
    let (int, rest) = digits.split_at(digits.find('.').unwrap_or(digits.len()));
    if int.len() < 5 || !int.bytes().all(|b| b.is_ascii_digit()) {
        return digits.to_string();
    }
    let mut out = String::with_capacity(digits.len() + int.len() / 3);
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out.push_str(rest);
    out
}

/// `n` (not negative) in three significant digits and a unit — `None` under 10,000, which is
/// written in full: `9,500` is no longer than `9.5K` and says more.
fn compact(n: f64) -> Option<String> {
    if n < 10_000.0 {
        return None;
    }
    let units = [(1e3, "K"), (1e6, "M"), (1e9, "B"), (1e12, "T")];
    let mut at = units.iter().rposition(|(scale, _)| n >= *scale)?;
    loop {
        let x = n / units[at].0;
        let places = if x < 10.0 {
            2
        } else if x < 100.0 {
            1
        } else {
            0
        };
        let text = format!("{x:.places$}");
        // 999,950 rounds to "1000K": that is 1.00M.
        if text.starts_with("1000") && at + 1 < units.len() {
            at += 1;
            continue;
        }
        let text = if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            text
        };
        return Some(format!("{text}{}", units[at].1));
    }
}

/// Scalars are formatted here rather than in the browser so that the same number reads the
/// same way in `dagpane explain`, in a JSON dump and on the page.
pub fn format_scalar(v: &Value) -> String {
    match v {
        Value::Null => "—".to_string(),
        Value::Bool { v } => (if *v { "yes" } else { "no" }).to_string(),
        Value::Int { v } => v.to_string(),
        Value::Float { v } => {
            if v.fract() == 0.0 && v.abs() < 1e15 {
                format!("{v:.0}")
            } else {
                format!("{v}")
            }
        }
        Value::Text { v } => v.clone(),
        Value::List { v } => {
            let mut s = String::new();
            for (i, item) in v.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                let _ = write!(s, "{}", format_scalar(item));
            }
            s
        }
        Value::Frame { v } => {
            let f = v.as_frame();
            format!("{} rows × {} columns", f.rows(), f.width())
        }
    }
}

fn numeric_column(t: &dyn Frame, name: &str) -> Result<Vec<f64>, CellError> {
    let c = t
        .column_index(name)
        .ok_or_else(|| CellError::failed(format!("no column `{name}` to plot")))?;
    let column_type = t.column_type(c).expect("an index from column_index");

    // A wrong type is wrong for the whole column; a null is wrong for one row. Reporting a
    // null as "column `x` is float and cannot be plotted" sent readers to look at a column
    // whose type was fine — and an empty CSV field becomes a null in a numeric column, so
    // this is the common case rather than the exotic one.
    if !matches!(column_type, ColumnType::Int | ColumnType::Float) {
        return Err(CellError::failed(format!(
            "column `{name}` is {column_type} and cannot be plotted"
        )));
    }

    (0..t.rows())
        .map(|r| {
            t.value_at(r, c).as_float().ok_or_else(|| {
                CellError::failed(format!(
                    "column `{name}` has no value in row {r} and cannot be plotted"
                ))
            })
        })
        .collect()
}

fn bar_view(t: &dyn Frame, label_column: &str, value_column: &str) -> Result<View, CellError> {
    let labels_col = t
        .column_index(label_column)
        .ok_or_else(|| CellError::failed(format!("no column `{label_column}` to label bars")))?;
    Ok(View::Bar {
        labels: (0..t.rows())
            .map(|r| format_scalar(&t.value_at(r, labels_col)))
            .collect(),
        values: numeric_column(t, value_column)?,
        value_label: value_column.to_string(),
    })
}

fn line_view(t: &dyn Frame, x_column: &str, y_column: &str) -> Result<View, CellError> {
    Ok(View::Line {
        x: x_axis(t, x_column)?,
        y: numeric_column(t, y_column)?,
        x_label: x_column.to_string(),
        y_label: y_column.to_string(),
    })
}

/// A line's x: a number, or a date.
///
/// A date arrives as text — CSV has no date type, and neither does this engine — so a text
/// column is accepted when **every** value is an ISO-8601 date or timestamp, and becomes seconds
/// since 1970-01-01 UTC. Points are then spaced by time, so a missing month is a gap in the line
/// rather than two months drawn as neighbours. One value that is not a date fails the pane and
/// names the row: a line through a date column with one stray label in it would be drawn wrong
/// silently, and plotting it is a promise this pane can't keep.
fn x_axis(t: &dyn Frame, name: &str) -> Result<Vec<f64>, CellError> {
    let c = t
        .column_index(name)
        .ok_or_else(|| CellError::failed(format!("no column `{name}` to plot")))?;
    if t.column_type(c) != Some(ColumnType::Text) {
        return numeric_column(t, name);
    }
    (0..t.rows())
        .map(|r| {
            let value = t.value_at(r, c);
            value.as_text().and_then(iso_seconds).ok_or_else(|| {
                CellError::failed(format!(
                    "column `{name}` is text, and a line's x is a number or an ISO-8601 date \
                     (2026-11-09, 2026-11 or 2026-11-09T12:00:00Z); row {r} is not one"
                ))
            })
        })
        .collect()
}

/// Seconds since 1970-01-01T00:00:00Z for an ISO-8601 date or timestamp, or `None`.
///
/// Accepted: `YYYY-MM`, `YYYY-MM-DD`, and `YYYY-MM-DD` followed by `T` or a space and
/// `HH:MM[:SS[.fraction]]`, then an optional `Z` or an offset: `±HH:MM`, `±HHMM`, or `±HH` as
/// PostgreSQL prints one. No offset means UTC: the shape of the line is what is drawn, and a whole
/// column without offsets keeps its spacing whatever zone it was written in.
pub(crate) fn iso_seconds(s: &str) -> Option<f64> {
    let s = s.trim();
    let num = |part: &str, len: usize| -> Option<i64> {
        (part.len() == len && part.bytes().all(|b| b.is_ascii_digit()))
            .then(|| part.parse().ok())
            .flatten()
    };
    let (date, time) = match s.find(['T', 't', ' ']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let mut parts = date.split('-');
    let year = num(parts.next()?, 4)?;
    let month = num(parts.next()?, 2)?;
    let day = match parts.next() {
        Some(d) => num(d, 2)?,
        None if time.is_none() => 1,
        None => return None,
    };
    if parts.next().is_some() || !(1..=12).contains(&month) || day < 1 || day > days_in(year, month)
    {
        return None;
    }
    let mut seconds = days_from_civil(year, month, day) as f64 * 86_400.0;

    if let Some(time) = time {
        let (clock, offset) = match time.find(['Z', 'z', '+', '-']) {
            Some(i) => (&time[..i], &time[i..]),
            None => (time, ""),
        };
        let (hms, fraction) = match clock.split_once('.') {
            Some((hms, f)) if !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()) => {
                (hms, format!("0.{f}").parse::<f64>().ok()?)
            }
            Some(_) => return None,
            None => (clock, 0.0),
        };
        let mut hms = hms.split(':');
        let h = num(hms.next()?, 2)?;
        let m = num(hms.next()?, 2)?;
        let sec = match hms.next() {
            Some(x) => num(x, 2)?,
            None => 0,
        };
        if hms.next().is_some() || h > 23 || m > 59 || sec > 60 {
            return None;
        }
        seconds += (h * 3600 + m * 60 + sec) as f64 + fraction;
        match offset {
            "" | "Z" | "z" => {}
            _ => {
                let (sign, digits) = match offset.strip_prefix('-') {
                    Some(digits) => (1.0, digits),
                    None => (-1.0, offset.strip_prefix('+')?),
                };
                let (oh, om) = match digits.split_once(':') {
                    Some(parts) => parts,
                    None if digits.len() == 4 => (digits.get(..2)?, digits.get(2..)?),
                    None => (digits, "00"),
                };
                let (oh, om) = (num(oh, 2)?, num(om, 2)?);
                if oh > 23 || om > 59 {
                    return None;
                }
                seconds += sign * (oh * 3600 + om * 60) as f64;
            }
        }
    }
    Some(seconds)
}

fn days_in(year: i64, month: i64) -> i64 {
    match month {
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days from 1970-01-01 to a proleptic-Gregorian date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;
    // `Table` is only a test fixture now — the module itself reads frames through the trait.
    use dagpane_core::{Column, Table};

    fn pane(kind: PaneKind) -> Pane {
        Pane {
            layout: None,
            on_click: None,
            id: "p".into(),
            cell: "c".into(),
            title: None,
            sources: Vec::new(),
            kind,
        }
    }

    fn t() -> Table {
        Table::new(vec![
            Column::text("k", vec![Some("a".into()), Some("b".into())]),
            Column::float("v", vec![Some(1.5), Some(2.0)]),
        ])
        .unwrap()
    }

    #[test]
    fn a_table_pane_reports_the_rows_it_did_not_send() {
        let big = Table::new(vec![Column::int("n", (0..100).map(Some).collect())]).unwrap();
        let View::Table {
            rows, total_rows, ..
        } = render(
            &pane(PaneKind::Table {
                max_rows: 10,
                browse: false,
                columns: Default::default(),
            }),
            &Outcome::ok(Value::table(big)),
        )
        else {
            panic!("expected a table view")
        };
        assert_eq!(rows.len(), 10);
        assert_eq!(total_rows, 100, "the user is told what they are not seeing");
    }

    #[test]
    fn a_cell_in_error_renders_as_a_pane_not_as_a_hole() {
        let v = render(
            &pane(PaneKind::Text),
            &Outcome::err(CellError::failed("boom")),
        );
        assert_eq!(
            v,
            View::Error {
                message: "boom".into(),
                cause: "c".into()
            }
        );
    }

    #[test]
    fn a_metric_formats_and_decorates() {
        let v = render(
            &pane(PaneKind::Metric {
                label: "Revenue".into(),
                decimals: Some(2),
                prefix: "$".into(),
                suffix: String::new(),
                format: NumberFormat::Grouped,
                change: true,
                better: None,
                target: None,
            }),
            &Outcome::ok(Value::float(1234.5)),
        );
        assert_eq!(
            v,
            View::Metric {
                label: "Revenue".into(),
                value: "$1234.50".into(),
                number: Some(1234.5),
                target: None,
            }
        );
    }

    fn metric(v: Value, decimals: Option<usize>, format: NumberFormat) -> String {
        metric_text(&v, decimals, format, "$", "")
    }

    #[test]
    fn large_numbers_are_grouped_and_years_are_not() {
        let g = NumberFormat::Grouped;
        assert_eq!(metric(Value::int(15_418_974), None, g), "$15,418,974");
        assert_eq!(metric(Value::int(2026), None, g), "$2026");
        assert_eq!(metric(Value::int(12_345), None, g), "$12,345");
        assert_eq!(
            metric(Value::float(1_234_567.891), Some(2), g),
            "$1,234,567.89"
        );
        assert_eq!(metric(Value::float(15_418_974.0), None, g), "$15,418,974");
        // Every digit of an int an f64 cannot hold.
        assert_eq!(
            metric(Value::int(9_007_199_254_740_993), None, g),
            "$9,007,199,254,740,993"
        );
        assert_eq!(
            metric(Value::int(15_418_974), None, NumberFormat::Plain),
            "$15418974"
        );
    }

    #[test]
    fn a_negative_number_puts_its_sign_before_the_prefix() {
        let g = NumberFormat::Grouped;
        assert_eq!(metric(Value::int(-1_250_000), None, g), "-$1,250,000");
        assert_eq!(metric(Value::float(-12.5), Some(2), g), "-$12.50");
        assert_eq!(
            metric(Value::float(-0.001), Some(2), g),
            "$0.00",
            "zero is not a loss"
        );
    }

    #[test]
    fn compact_is_three_significant_digits_and_a_unit() {
        let c = NumberFormat::Compact;
        assert_eq!(metric(Value::int(15_418_974), None, c), "$15.4M");
        assert_eq!(metric(Value::int(950), None, c), "$950");
        assert_eq!(metric(Value::int(9_500), None, c), "$9500");
        assert_eq!(metric(Value::int(20_500), None, c), "$20.5K");
        assert_eq!(metric(Value::int(250_000), None, c), "$250K");
        assert_eq!(metric(Value::int(1_500_000), None, c), "$1.5M");
        assert_eq!(metric(Value::int(999_950), None, c), "$1M", "not 1000K");
        assert_eq!(metric(Value::float(-2.05e9), None, c), "-$2.05B");
    }

    #[test]
    fn what_is_not_a_number_is_written_as_itself() {
        let g = NumberFormat::Grouped;
        assert_eq!(metric_text(&Value::Null, None, g, "$", ""), "$—");
        assert_eq!(metric(Value::float(f64::NAN), Some(2), g), "$NaN");
        assert_eq!(group_digits("inf"), "inf");
        assert_eq!(group_digits("12345.678"), "12,345.678");
    }

    #[test]
    fn a_metric_without_change_sends_no_number() {
        let v = render(
            &pane(PaneKind::Metric {
                label: "n".into(),
                decimals: None,
                prefix: String::new(),
                suffix: String::new(),
                format: NumberFormat::Grouped,
                change: false,
                better: None,
                target: None,
            }),
            &Outcome::ok(Value::int(5)),
        );
        let json = serde_json::to_string(&v).unwrap();
        assert_eq!(json, r#"{"view":"metric","label":"n","value":"5"}"#);
    }

    #[test]
    fn a_pane_given_the_wrong_shape_says_so_and_names_both_ends() {
        let v = render(
            &pane(PaneKind::Table {
                max_rows: 10,
                browse: false,
                columns: Default::default(),
            }),
            &Outcome::ok(Value::int(3)),
        );
        let View::Error { message, .. } = v else {
            panic!("expected an error view")
        };
        assert!(
            message.contains("`p`") && message.contains("`c`"),
            "{message}"
        );
    }

    #[test]
    fn plotting_a_text_column_is_an_error_with_the_column_named() {
        let v = render(
            &pane(PaneKind::Bar {
                label_column: "k".into(),
                value_column: "k".into(),
            }),
            &Outcome::ok(Value::table(t())),
        );
        let View::Error { message, .. } = v else {
            panic!("expected an error view")
        };
        assert!(message.contains("`k`"), "{message}");
    }

    #[test]
    fn iso_dates_and_timestamps_become_seconds_since_the_epoch() {
        assert_eq!(iso_seconds("1970-01-01"), Some(0.0));
        assert_eq!(iso_seconds("1970-01"), Some(0.0));
        assert_eq!(iso_seconds("2026-11-09"), Some(1_794_182_400.0));
        assert_eq!(
            iso_seconds("2026-11"),
            Some(1_793_491_200.0),
            "the first of the month"
        );
        assert_eq!(iso_seconds("2026-11-09T12:00:00Z"), Some(1_794_225_600.0));
        assert_eq!(iso_seconds("2026-11-09 12:00:00"), Some(1_794_225_600.0));
        assert_eq!(iso_seconds("2026-11-09T12:00"), Some(1_794_225_600.0));
        assert_eq!(
            iso_seconds("2026-11-09T14:00:00+02:00"),
            Some(1_794_225_600.0)
        );
        assert_eq!(
            iso_seconds("2026-11-09T07:30:00-04:30"),
            Some(1_794_225_600.0)
        );
        // As PostgreSQL prints one, and with no colon.
        for noon in ["12:00:00+00", "07:00:00-05", "14:00:00+0200", "07:30-0430"] {
            let said = format!("2026-11-09 {noon}");
            assert_eq!(iso_seconds(&said), Some(1_794_225_600.0), "{said}");
        }
        assert_eq!(
            iso_seconds("2026-11-09T12:00:00.250Z"),
            Some(1_794_225_600.25)
        );
        assert_eq!(
            iso_seconds("2024-02-29"),
            Some(1_709_164_800.0),
            "a leap day"
        );
        assert_eq!(iso_seconds("1969-12-31"), Some(-86_400.0));
        for bad in [
            "",
            "north",
            "2026",
            "2026-13",
            "2026-02-30",
            "2025-02-29",
            "2026-11-9",
            "26-11-09",
            "2026/11/09",
            "2026-11-09T",
            "2026-11-09T25:00",
            "2026-11-09T12:00:00+2",
            "2026-11-09T12:00:00+020",
            "2026-11-09T12:00:00+2460",
            "2026-11-09T12:00:00+a€",
            "2026-11-09T12:00:00Z02",
            "2026-11-09T12:00:00Z0200",
            "2026-11-09T12:00:00z02:00",
            "2026-11T12:00",
            "2026-11-09-01",
            "2026-11-09T12:00:00.",
        ] {
            assert_eq!(iso_seconds(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_line_over_a_date_column_is_spaced_by_time() {
        let t = Table::new(vec![
            Column::text(
                "month",
                vec![
                    Some("2026-01".into()),
                    Some("2026-02".into()),
                    Some("2026-04".into()),
                ],
            ),
            Column::float("revenue", vec![Some(1.0), Some(2.0), Some(3.0)]),
        ])
        .unwrap();
        let line = PaneKind::Line {
            x_column: "month".into(),
            y_column: "revenue".into(),
        };
        let View::Line { x, y, x_label, .. } =
            render(&pane(line.clone()), &Outcome::ok(Value::table(t)))
        else {
            panic!("a date column is a line's x")
        };
        assert_eq!(x_label, "month");
        assert_eq!(y, vec![1.0, 2.0, 3.0]);
        // March is missing, and the gap to April is twice the gap to February, near enough.
        let (feb, apr) = (x[1] - x[0], x[2] - x[1]);
        assert!(apr > 1.9 * feb && apr < 2.1 * feb, "{x:?}");

        // One value that is not a date fails the pane and names its row, rather than being
        // drawn somewhere.
        let mixed = Table::new(vec![
            Column::text("month", vec![Some("2026-01".into()), Some("total".into())]),
            Column::float("revenue", vec![Some(1.0), Some(2.0)]),
        ])
        .unwrap();
        let View::Error { message, .. } = render(&pane(line), &Outcome::ok(Value::table(mixed)))
        else {
            panic!("a text x that is not a date must not be plotted")
        };
        assert!(
            message.contains("row 1") && message.contains("ISO-8601"),
            "{message}"
        );
    }

    #[test]
    fn a_null_in_a_plotted_column_names_the_row_not_the_column_type() {
        let t = Table::new(vec![
            Column::text("k", vec![Some("a".into()), Some("b".into())]),
            Column::float("v", vec![Some(1.0), None]),
        ])
        .unwrap();
        for kind in [
            PaneKind::Bar {
                label_column: "k".into(),
                value_column: "v".into(),
            },
            PaneKind::Line {
                x_column: "v".into(),
                y_column: "v".into(),
            },
        ] {
            let View::Error { message, .. } =
                render(&pane(kind), &Outcome::ok(Value::table(t.clone())))
            else {
                panic!("a null must not be plotted")
            };
            assert!(message.contains("row 1"), "{message}");
            assert!(!message.contains("is float"), "{message}");
        }
    }

    #[test]
    fn a_bar_chart_takes_its_labels_from_any_column_type() {
        let v = render(
            &pane(PaneKind::Bar {
                label_column: "k".into(),
                value_column: "v".into(),
            }),
            &Outcome::ok(Value::table(t())),
        );
        assert_eq!(
            v,
            View::Bar {
                labels: vec!["a".into(), "b".into()],
                values: vec![1.5, 2.0],
                value_label: "v".into()
            }
        );
    }

    fn custom(columns: Option<Vec<String>>, max_rows: usize) -> Pane {
        pane(PaneKind::Custom {
            renderer: "sankey".into(),
            columns,
            max_rows,
            options: Default::default(),
        })
    }

    #[test]
    fn a_custom_pane_sends_a_schema_and_the_true_height() {
        let big = Table::new(vec![Column::int("n", (0..100).map(Some).collect())]).unwrap();
        let View::Custom {
            renderer,
            data:
                CustomData::Table {
                    head,
                    rows,
                    total_rows,
                },
        } = render(&custom(None, 10), &Outcome::ok(Value::table(big)))
        else {
            panic!("expected a custom table view")
        };
        assert_eq!(renderer, "sankey");
        assert_eq!(head.len(), 1);
        assert_eq!(rows.len(), 10);
        assert_eq!(
            total_rows, 100,
            "a custom pane tells the truth about truncation too"
        );
    }

    #[test]
    fn a_custom_pane_sends_the_columns_it_named_in_the_order_it_named_them() {
        let View::Custom {
            data: CustomData::Table { head, rows, .. },
            ..
        } = render(
            &custom(Some(vec!["v".into(), "k".into()]), 50),
            &Outcome::ok(Value::table(t())),
        )
        else {
            panic!("expected a custom table view")
        };
        assert_eq!(
            head.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(),
            vec!["v", "k"],
            "the projection is ordered by the manifest, not by the frame"
        );
        assert_eq!(rows[0], vec![Value::float(1.5), Value::text("a")]);
    }

    #[test]
    fn a_custom_pane_naming_a_column_that_is_gone_is_an_error_not_an_omission() {
        // The failure this rules out is silent: a renderer handed three of its four series
        // draws a chart that looks fine and is wrong, and has no way to notice.
        let v = render(
            &custom(Some(vec!["k".into(), "renamed".into()]), 50),
            &Outcome::ok(Value::table(t())),
        );
        let View::Error { message, .. } = v else {
            panic!("expected an error view, got {v:?}")
        };
        assert!(message.contains("`renamed`"), "{message}");
    }

    #[test]
    fn a_custom_pane_over_a_scalar_hands_the_value_over_unformatted() {
        let v = render(&custom(None, 50), &Outcome::ok(Value::float(0.82)));
        assert_eq!(
            v,
            View::Custom {
                renderer: "sankey".into(),
                data: CustomData::Scalar {
                    value: Value::float(0.82)
                }
            },
            "a gauge wants the number, not this crate's rendering of it"
        );
    }

    #[test]
    fn a_custom_view_round_trips_through_the_wire_encoding() {
        // `CustomData` is flattened into `View`, and a flattened internally-tagged enum is
        // exactly the serde shape that silently stops round-tripping. Nothing else would
        // catch it: the server would send bytes the client could not read back.
        for v in [
            render(&custom(None, 50), &Outcome::ok(Value::table(t()))),
            render(&custom(None, 50), &Outcome::ok(Value::int(3))),
        ] {
            let json = serde_json::to_string(&v).unwrap();
            assert!(json.contains("\"view\":\"custom\""), "{json}");
            assert!(json.contains("\"renderer\":\"sankey\""), "{json}");
            assert_eq!(
                serde_json::from_str::<View>(&json).unwrap(),
                v,
                "custom views must survive the trip they exist to make: {json}"
            );
        }
    }

    #[test]
    fn a_custom_panes_options_never_reach_the_view() {
        // Options are static and the view is sent on every change. Putting them in the view
        // would add a constant to every patch, which is the one thing this crate argues about.
        let mut options = std::collections::BTreeMap::new();
        options.insert("unit".to_string(), serde_json::json!("USD"));
        let p = pane(PaneKind::Custom {
            renderer: "sankey".into(),
            columns: None,
            max_rows: 50,
            options,
        });
        let json = serde_json::to_string(&render(&p, &Outcome::ok(Value::table(t())))).unwrap();
        assert!(!json.contains("USD"), "{json}");
        // …and they do reach the pane, which is sent once.
        assert!(serde_json::to_string(&p).unwrap().contains("USD"));
    }

    #[test]
    fn a_whole_float_prints_without_a_trailing_point() {
        assert_eq!(format_scalar(&Value::float(3.0)), "3");
        assert_eq!(format_scalar(&Value::float(3.25)), "3.25");
    }

    fn toward(v: Value, target: f64, better: Option<Better>) -> TargetView {
        target_view(&v, target, better, None, NumberFormat::Grouped, "$", "")
    }

    #[test]
    fn a_target_is_written_like_its_metric_and_shown_in_whole_percents() {
        let t = toward(Value::float(131_255.7), 150_000.0, Some(Better::Up));
        assert_eq!(t.text, "$150,000");
        assert_eq!(t.percent.as_deref(), Some("88%"));
        assert_eq!(t.fill, Some(0.88));
        assert_eq!(t.met, Some(false));
        let over = toward(Value::int(180_000), 150_000.0, Some(Better::Up));
        assert_eq!(
            (over.percent.as_deref(), over.fill, over.met),
            (Some("120%"), Some(1.0), Some(true))
        );
        let tiny = toward(Value::int(3), 150_000.0, None);
        assert_eq!(
            (tiny.percent.as_deref(), tiny.met),
            (Some("<1%"), None),
            "no direction, no verdict"
        );
    }

    #[test]
    fn a_budget_is_met_by_staying_under_it() {
        let under = toward(Value::float(80.0), 100.0, Some(Better::Down));
        assert_eq!(under.met, Some(true));
        let over = toward(Value::float(120.0), 100.0, Some(Better::Down));
        assert_eq!(over.met, Some(false));
        // A target of zero — no errors at all — has no percent, but is met or not.
        let zero = toward(Value::int(0), 0.0, Some(Better::Down));
        assert_eq!(
            (zero.percent, zero.fill, zero.met),
            (None, None, Some(true))
        );
    }

    #[test]
    fn a_cell_without_a_number_still_shows_its_target_and_nothing_else() {
        let t = toward(Value::Null, 150_000.0, Some(Better::Up));
        assert_eq!(t.text, "$150,000");
        assert_eq!((t.percent, t.fill, t.met), (None, None, None));
    }

    #[test]
    fn a_metric_without_a_target_is_sent_as_before() {
        let v = render(
            &pane(PaneKind::Metric {
                label: "n".into(),
                decimals: None,
                prefix: String::new(),
                suffix: String::new(),
                format: NumberFormat::Grouped,
                change: false,
                better: Some(Better::Up),
                target: None,
            }),
            &Outcome::ok(Value::int(5)),
        );
        assert_eq!(
            serde_json::to_string(&v).unwrap(),
            r#"{"view":"metric","label":"n","value":"5"}"#
        );
    }

    #[test]
    fn a_verdict_on_a_large_integer_is_exact() {
        // Both of these round to the other side of the target as f64.
        let over = toward(
            Value::int(9_007_199_254_740_993),
            9_007_199_254_740_992.0,
            Some(Better::Down),
        );
        assert_eq!(over.met, Some(false), "one over the budget is over it");
        let under = toward(
            Value::int(9_007_199_254_740_995),
            9_007_199_254_740_996.0,
            Some(Better::Up),
        );
        assert_eq!(
            under.met,
            Some(false),
            "one short of the target is short of it"
        );
        assert_eq!(cmp_int_float(5, 5.5), std::cmp::Ordering::Less);
        assert_eq!(cmp_int_float(-5, -5.5), std::cmp::Ordering::Greater);
        assert_eq!(cmp_int_float(i64::MAX, 9.3e18), std::cmp::Ordering::Less);
        assert_eq!(
            cmp_int_float(i64::MIN, -9.3e18),
            std::cmp::Ordering::Greater
        );
        assert_eq!(cmp_int_float(7, 7.0), std::cmp::Ordering::Equal);
    }

    #[test]
    fn a_percent_too_large_to_read_says_so() {
        let huge = toward(Value::float(1e300), 1e-300, Some(Better::Up));
        assert_eq!(
            huge.percent.as_deref(),
            Some(">999,999%"),
            "not inf%, nor 600 digits"
        );
        assert_eq!((huge.fill, huge.met), (Some(1.0), Some(true)));
        let below = toward(Value::float(-1e300), 1e-300, None);
        assert_eq!(
            (below.percent.as_deref(), below.fill),
            (Some("<-999,999%"), Some(0.0))
        );
        assert_eq!(
            toward(Value::int(1_000), 0.5, None).percent.as_deref(),
            Some("200,000%")
        );
    }
}
