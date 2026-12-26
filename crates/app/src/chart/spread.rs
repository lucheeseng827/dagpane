//! A histogram, a waterfall and a scatter: what they draw is worked out from the rows rather than
//! read off them.

use std::collections::HashMap;

use dagpane_core::frame::Frame;
use dagpane_core::{ColumnType, Value};

use super::{
    axis, column, count, fifteen_digits, no_value, note, plain, power, rounded, rules, said,
    written, Axis, Chart, ChartKind, ChartView, Column, Gathered, Laid, Num, Points, Series,
    MOST_SERIES,
};

fn one(name: &str, y: Vec<Num>) -> Vec<Series> {
    vec![Series {
        name: name.to_string(),
        y,
        absent: Vec::new(),
    }]
}

// ── histogram ──────────────────────────────────────────────────────────────────────────

/// How many rows fall in each range of `x`, over every row there is. A range takes in its first
/// number and not its last, which is the first of the next.
pub(super) fn histogram(chart: &Chart, frame: &dyn Frame) -> Result<ChartView, String> {
    let name = chart.xs().first().map(String::as_str).unwrap_or_default();
    let c = column(frame, name)?;
    let numbers: Vec<f64> = (0..frame.rows())
        .filter_map(|r| frame.value_at(r, c).as_float())
        .filter(|v| v.is_finite())
        .collect();
    let edges = if numbers.is_empty() {
        Vec::new()
    } else {
        let whole = frame.column_type(c) == Some(ColumnType::Int);
        edges(&numbers, chart.bins, whole).ok_or_else(|| {
            format!("the numbers in `{name}` are too far apart to be counted in ranges")
        })?
    };
    let mut rows = vec![0_u32; edges.len().saturating_sub(1)];
    for v in &numbers {
        // By the edges themselves, so a number is counted where the chart says it is: 0.3 / 0.1 is
        // a little under 3, and 0.3 is not in the range below it.
        let range = edges.partition_point(|edge| edge <= v).saturating_sub(1);
        if let Some(n) = rows.get_mut(range) {
            *n += 1;
        }
    }

    let table = Gathered::loose(Vec::new(), frame.rows() - numbers.len());
    let labels = vec![String::new(); edges.len()];
    Ok(ChartView {
        note: note(chart.left_out(&table, Laid::Numbers, &labels, &edges)),
        ..plain(
            Axis::Edges(edges.into_iter().map(|v| Num(Some(v))).collect()),
            one(
                "rows",
                rows.into_iter().map(|n| Num(Some(n.into()))).collect(),
            ),
        )
    })
}

/// Edges somebody would choose for these numbers: 1, 2 or 5 times a power of ten apart and at a
/// multiple of that, so close to `want` ranges as such edges come. `whole` numbers get whole edges.
/// `None` when there are none an `f64` can hold.
fn edges(numbers: &[f64], want: Option<i64>, whole: bool) -> Option<Vec<f64>> {
    let want = match want {
        Some(asked) => usize::try_from(asked).unwrap_or(1).max(1),
        // The root of how many there are, held to what can be read.
        None => (5..20).find(|n| n * n >= numbers.len()).unwrap_or(20),
    };
    let (lo, hi) = numbers
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
            (lo.min(*v), hi.max(*v))
        });
    // Divided first: from one end of what an `f64` holds to the other is further than it holds.
    let (reach, apart) = (lo.abs().max(hi.abs()), hi / want as f64 - lo / want as f64);
    let (floor, most) = (
        if whole { 0 } else { i32::MIN },
        rules(ChartKind::Histogram).rows,
    );
    if apart <= reach * 1e-12 {
        // One number, however many times. A range of its own size, with an empty one to each side,
        // or a lone bar would fill the card.
        let (first, edge) = ruler(lo, hi, 1, (power(reach)? - 1).max(floor))?;
        let from = if first == 0 { 0 } else { first - 1 };
        return finite((from..=from + 3).map(edge));
    }
    // Whole numbers near each other can ask for ranges far less than one apart, and have none.
    let rough = power(apart)?.max(floor);
    let mut best: Option<(f64, Vec<f64>)> = None;
    for e in (rough - 1..=rough + 1).filter(|e| *e >= floor) {
        for m in [1, 2, 5] {
            let Some((first, edge)) = ruler(lo, hi, m, e) else {
                continue;
            };
            let mut at: Vec<f64> = Vec::new();
            at.push(edge(first));
            // Up to and past `hi`, and no further than a chart has room for.
            while at.last().is_some_and(|last| *last <= hi) && at.len() <= most + 1 {
                at.push(edge(first + at.len() as i64));
            }
            let ranges = at.len() - 1;
            let Some(at) = finite(at.into_iter()).filter(|_| ranges <= most) else {
                continue;
            };
            let off = ranges.max(want) as f64 / ranges.min(want) as f64;
            if best.as_ref().is_none_or(|(least, _)| off < *least) {
                best = Some((off, at));
            }
        }
    }
    best.map(|(_, at)| at)
}

/// Which edge `lo` is at or after, of those `m`e`e` apart, and where each of them is. An edge is
/// read as the decimal it is written as, so the third of those 0.1 apart is 0.3 and not
/// 0.30000000000000004.
fn ruler(lo: f64, hi: f64, m: i64, e: i32) -> Option<(i64, impl Fn(i64) -> f64)> {
    let edge = move |i: i64| {
        let text = format!("{}e{e}", i * m);
        text.parse::<f64>().unwrap_or(f64::NAN) + 0.0
    };
    let wide = edge(1);
    let (from, to) = (lo / wide, hi / wide);
    // Further along than this, two edges can be one `f64`.
    if ![from, to].iter().all(|v| v.abs() < 1e14) {
        return None;
    }
    // A division can come out on the wrong side of a whole number.
    let mut first = from.floor() as i64;
    if edge(first) > lo {
        first -= 1;
    } else if edge(first + 1) <= lo {
        first += 1;
    }
    Some((first, edge))
}

fn finite(edges: impl Iterator<Item = f64>) -> Option<Vec<f64>> {
    let edges: Vec<f64> = edges.collect();
    edges.iter().all(|v| v.is_finite()).then_some(edges)
}

// ── scatter ────────────────────────────────────────────────────────────────────────────

/// One row of the cell that has a place on both axes.
struct Dot {
    row: usize,
    x: f64,
    y: f64,
    size: Option<f64>,
    group: usize,
}

/// One point for each row, from left to right. Rows are not gathered by their place: two things may
/// well have cost the same.
pub(super) fn scatter(chart: &Chart, frame: &dyn Frame) -> Result<ChartView, String> {
    let along = chart.place(frame)?;
    let named = |key: &Option<String>| key.as_deref().map(|n| column(frame, n)).transpose();
    let (by, size, name) = (named(&chart.by)?, named(&chart.size)?, named(&chart.name)?);
    let y_name = chart.ys().first().copied().unwrap_or_default();
    let y = column(frame, y_name)?;
    let number = |r: usize, c: usize| frame.value_at(r, c).as_float().filter(|v| v.is_finite());

    let mut dots: Vec<Dot> = Vec::new();
    let mut table = Gathered::loose(Vec::new(), 0);
    let mut no_y = 0;
    // Looked up and never walked.
    let mut group_of: HashMap<String, usize> = HashMap::new();
    for (row, x) in along.at.iter().enumerate() {
        let Some(x) = *x else {
            table.blank += 1;
            continue;
        };
        let Some(y) = number(row, y) else {
            no_y += 1;
            continue;
        };
        let size = size.and_then(|c| number(row, c));
        if let Some(v) = size.filter(|v| *v < 0.0) {
            return Err(format!(
                "`{}` is {v} in row {row}: the area of a point has no way to show a number below \
                 zero",
                chart.size.as_deref().unwrap_or_default()
            ));
        }
        let group = by.map_or(0, |c| {
            let name = said(&frame.value_at(row, c));
            *group_of.entry(name.clone()).or_insert_with(|| {
                table.names.push(name);
                table.names.len() - 1
            })
        });
        dots.push(Dot {
            row,
            x,
            y,
            size,
            group,
        });
    }

    let mut notes: Vec<String> = Vec::new();
    // Which groups are drawn does not wait for which points are, or a rare one would come and go.
    let (_, mut groups) = chart.arrange(&table, along.laid);
    if groups.len() > MOST_SERIES {
        let all = groups.len();
        groups.truncate(MOST_SERIES);
        dots.retain(|dot| groups.contains(&dot.group));
        notes.push(format!("{MOST_SERIES} of {} series.", count(all)));
    }
    let (all, most) = (dots.len(), rules(chart.kind).rows);
    if all > most {
        // One in every so many, in the order of the cell, and so many is always a power of two: as
        // rows are added at its end the points stay where they were, but for every other one of them
        // going when there are too many again. A row that was passed over is not drawn later.
        let every = all.div_ceil(most).next_power_of_two();
        dots = dots.into_iter().step_by(every).collect();
        let kept = count(dots.len());
        notes.insert(
            0,
            format!("{kept} of {} points, one in every {every}.", count(all)),
        );
        groups.retain(|group| dots.iter().any(|dot| dot.group == *group));
    }
    if no_y > 0 {
        notes.push(no_value(no_y, &[y_name]));
    }
    dots.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));

    let at: Vec<f64> = dots.iter().map(|dot| dot.x).collect();
    let labels = vec![String::new(); dots.len()];
    notes.extend(chart.left_out(&table, along.laid, &labels, &at));
    let wide = match (at.first(), at.last()) {
        (Some(first), Some(last)) => last - first,
        _ => 0.0,
    };
    let tall = chart.height(&[Column {
        name: String::new(),
        y: dots.iter().map(|dot| Some(dot.y)).collect(),
        absent: Vec::new(),
    }]);
    let points = Points {
        names: name.map_or_else(Vec::new, |c| {
            let names = dots.iter().map(|dot| said(&frame.value_at(dot.row, c)));
            names.collect()
        }),
        size: size.map_or_else(Vec::new, |_| {
            // As many digits as are written of it: no axis shows it any finer.
            dots.iter().map(|dot| chart.shown(dot.size, 0.0)).collect()
        }),
        group: by.map_or_else(Vec::new, |_| {
            let place = |dot: &Dot| groups.iter().position(|group| *group == dot.group);
            dots.iter().filter_map(place).collect()
        }),
        groups: groups.iter().map(|g| table.names[*g].clone()).collect(),
    };
    Ok(ChartView {
        points: (by.or(size).or(name).is_some()).then_some(points),
        note: note(notes),
        ..plain(
            match along.laid {
                // An amount here and not the name of a place, so held to what can be seen of it.
                Laid::Numbers => {
                    let x = at.iter().map(|v| rounded(*v, written(*v), wide));
                    Axis::Numbers(x.map(|v| Num(Some(v))).collect())
                }
                laid => axis(laid, Vec::new(), &at),
            },
            one(
                y_name,
                dots.iter()
                    .map(|dot| chart.shown(Some(dot.y), tall))
                    .collect(),
            ),
        )
    })
}

// ── waterfall ──────────────────────────────────────────────────────────────────────────

/// What a waterfall ends in when none of its rows is a total.
const TOTAL: &str = "Total";

/// The change at each step, and the total after it. A row that states a total has no change, and has
/// to be what the changes before it come to. May add a step, for the total at the end.
pub(super) fn waterfall(
    chart: &Chart,
    steps: &mut Vec<String>,
    mut changes: Vec<Column>,
) -> Result<Vec<Column>, String> {
    let Some(given) = changes.pop() else {
        return Ok(changes);
    };
    let totals = chart.totals.as_deref().unwrap_or_default();
    if let Some(name) = totals.iter().find(|name| !steps.contains(name)) {
        if !steps.is_empty() {
            return Err(format!(
                "`totals` names `{name}`, and no row is called that{}",
                super::hint(name, steps.iter().map(String::as_str))
            ));
        }
    }
    let (mut change, mut total) = (Vec::new(), Vec::new());
    if given.y.iter().all(Option::is_none) {
        // Nothing to add up yet, and nothing that is wrong.
        (change, total) = (given.y.clone(), given.y);
    } else {
        let mut sum = 0.0;
        for (i, (step, v)) in steps.iter().zip(&given.y).enumerate() {
            let stated = totals.contains(step);
            match *v {
                None if i == 0 || !stated => {
                    return Err(format!(
                        "`{step}` has no number, and in a `waterfall` every total after it would \
                         be wrong"
                    ))
                }
                None => {}
                Some(v) if stated => {
                    // The first row may say where the chart starts from.
                    if i > 0 && !adds_up(chart, v, sum) {
                        let [v, sum] = [v, sum].map(|v| said(&Value::float(fifteen_digits(v))));
                        return Err(format!(
                            "`{step}` is {v}, and the changes before it come to {sum}: this \
                             waterfall does not add up"
                        ));
                    }
                    sum = v;
                }
                Some(v) => sum += v,
            }
            change.push(v.filter(|_| !stated));
            total.push(Some(sum));
        }
        if totals.is_empty() {
            if steps.iter().any(|step| step == TOTAL) {
                return Err(format!(
                    "a row is called `{TOTAL}`, and is added to the others as a change: write \
                     `totals = [\"{TOTAL}\"]`, or give it another name if it is one"
                ));
            }
            steps.push(TOTAL.to_string());
            change.push(None);
            total.push(Some(sum));
        }
    }
    let of = |name: &str, y| Column {
        name: name.to_string(),
        y,
        absent: Vec::new(),
    };
    Ok(vec![of(&given.name, change), of(TOTAL, total)])
}

/// Whether a stated total is the sum it stands for, to within half of the last digit it is written
/// with: what was rounded before it was added up is not a mistake.
fn adds_up(chart: &Chart, stated: f64, sum: f64) -> bool {
    let half: f64 = format!("5e{}", -chart.digits(stated) - 1)
        .parse()
        .unwrap_or(0.0);
    // And to the digits an `f64` has right, once there are many of them before the point.
    (stated - sum).abs() <= half.max(stated.abs().max(sum.abs()) * 1e-12)
}
