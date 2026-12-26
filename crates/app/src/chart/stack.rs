//! A stack: the series of a row on top of each other, as amounts or as shares of their sum.
//!
//! What anybody checks about a stack is whether its parts add up. Each part is rounded before it is
//! sent, and rounded parts seldom add up to the rounded total: a third three times over is 0.99.
//! So the total is rounded from all of the digits, and a part that lost the most to its rounding is
//! moved by one in its last digit until the sum of what is sent is written as that total.

use super::{an, count, rounded, Chart, Column, Num, Stack};

impl Chart {
    /// Whether this series is in the pile. The line of a `combo` is drawn over it.
    pub(super) fn in_pile(&self, name: &str) -> bool {
        let line = self.line.iter().flat_map(|names| &names.0);
        self.piled() && !line.into_iter().any(|l| l == name)
    }

    fn in_shares(&self) -> bool {
        self.stack == Some(Stack::Percent)
    }

    /// The parts of each row, each with the place of its column.
    fn piles(&self, columns: &[Column]) -> Vec<Vec<(usize, f64)>> {
        let rows = columns.first().map_or(0, |column| column.y.len());
        let piled = || {
            let all = columns.iter().enumerate();
            all.filter(|(_, column)| self.in_pile(&column.name))
        };
        (0..rows)
            .map(|r| {
                piled()
                    .filter_map(|(c, column)| Some((c, column.y[r]?)))
                    .collect()
            })
            .collect()
    }

    /// Where the pile of each row ends, below zero and above it.
    pub(super) fn pile_ends(&self, columns: &[Column]) -> Vec<f64> {
        if self.in_shares() {
            return vec![100.0];
        }
        let mut out = Vec::new();
        for parts in self.piles(columns) {
            let (mut below, mut above) = (0.0, 0.0);
            for (_, v) in parts {
                *(if v < 0.0 { &mut below } else { &mut above }) += v;
            }
            out.extend([below, above]);
        }
        out
    }

    /// What a thinned stack must keep the peaks of: its series and what they come to, or their
    /// shares, which are all there is to see of them.
    pub(super) fn outline(&self, columns: &[Column]) -> Vec<Column> {
        let mut out = columns.to_vec();
        let mut total = Column {
            name: String::new(),
            y: Vec::new(),
            absent: Vec::new(),
        };
        for (r, parts) in self.piles(columns).into_iter().enumerate() {
            let sum: f64 = parts.iter().map(|(_, v)| v).sum();
            if self.in_shares() {
                for (c, v) in &parts {
                    out[*c].y[r] = (sum > 0.0).then_some(v / sum);
                }
            }
            total.y.push((!parts.is_empty()).then_some(sum));
            total.absent.push(columns.iter().all(|c| c.absent[r]));
        }
        if !self.in_shares() {
            out.push(total);
        }
        out
    }

    /// The numbers that are sent for a chart this high: `sent` but for the parts of each row, which
    /// are rounded together.
    pub(super) fn settle(&self, columns: &[Column], height: f64, sent: &mut [Vec<Num>]) {
        for (r, parts) in self.piles(columns).into_iter().enumerate() {
            let total: f64 = parts.iter().map(|(_, v)| v).sum();
            // A stack of shares is as high as its own total, whatever the others come to.
            let height = if self.in_shares() { total } else { height };
            let values: Vec<f64> = parts.iter().map(|(_, v)| *v).collect();
            let settled = self.add_up(&values, total, height);
            for ((c, _), v) in parts.iter().zip(settled) {
                sent[*c][r] = Num(Some(v));
            }
        }
    }

    /// The parts as they are sent, adding up to a number that is written as `total` is.
    fn add_up(&self, parts: &[f64], total: f64, height: f64) -> Vec<f64> {
        let nearest: Vec<f64> = parts
            .iter()
            .map(|v| rounded(*v, self.digits(*v), height))
            .collect();
        if !total.is_finite() {
            return nearest;
        }
        let text = |v: f64| rounded(v, self.digits(v), 0.0);
        let places = |i: usize| self.digits(parts[i]).max(finest(height));
        let want = text(total);
        let mut sent = nearest.clone();
        // Each step takes away one unit of what rounding left over, which is under half a unit for
        // each part; the others are for a sum that lands halfway between two texts.
        for _ in 0..parts.len() + 3 {
            let sum: f64 = sent.iter().sum();
            // And on the same side of halfway in whichever order the page adds it up.
            let slack = sum.abs() * 1e-15;
            let sides = [text(sum - slack) == want, text(sum + slack) == want];
            if sides == [true, true] {
                return sent;
            }
            // Exactly halfway, the finest step there is leaves it on the right side. A large one
            // could land halfway on the other.
            let halfway = sides != [false, false];
            let way = if total > sum { 1.0 } else { -1.0 };
            let rank = |i: &usize| {
                let finer = if halfway { places(*i) } else { 0 };
                (finer, way * (parts[*i] - sent[*i]))
            };
            // The earlier of two alike, so the same rows are always the same bytes. A zero stays.
            let most = (0..parts.len())
                .rev()
                .filter(|i| parts[*i] != 0.0)
                .max_by(|a, b| {
                    let (a, b) = (rank(a), rank(b));
                    a.0.cmp(&b.0).then(a.1.total_cmp(&b.1))
                });
            let Some(most) = most else { break };
            sent[most] = rounded(sent[most] + way * unit(places(most)), places(most), 0.0);
        }
        // More digits than a number has: each part is as near as it can be.
        nearest
    }

    /// Said of rows whose sum is not what it seems: one of nothing, which nothing can be a share of,
    /// and one with a number missing, which would have made it another.
    pub(super) fn of_the_sums(&self, columns: &[Column], labels: &[String]) -> Vec<String> {
        if !self.piled() {
            return Vec::new();
        }
        let piles = self.piles(columns);
        let rows = || (0..piles.len()).filter(|r| !piles[*r].is_empty());
        let missing: Vec<usize> = rows()
            .filter(|r| {
                let mut piled = columns.iter().filter(|c| self.in_pile(&c.name));
                piled.any(|c| c.y[*r].is_none() && !c.absent[*r])
            })
            .collect();
        let said = |of: &[usize], one: &str, many: &str| match of {
            [] => None,
            [r] => Some(format!("`{}` {one}.", labels[*r])),
            _ => Some(format!(
                "{} of {} rows {many}.",
                count(of.len()),
                count(piles.len())
            )),
        };
        if !self.in_shares() {
            let sum = said(
                &missing,
                "has a number missing, so its total is of the others",
                "have a number missing, so their totals are of the others",
            );
            return sum.into_iter().collect();
        }
        let nothing: Vec<usize> = rows()
            .filter(|r| piles[*r].iter().all(|(_, v)| *v == 0.0))
            .collect();
        let nothing = said(
            &nothing,
            "adds up to 0, so it has no shares",
            "add up to 0, so they have no shares",
        );
        let share = said(
            &missing,
            "has a number missing, so its shares are of the others",
            "have a number missing, so their shares are of the others",
        );
        nothing.into_iter().chain(share).collect()
    }

    /// Refuses, in a `combo`, a look that is for the other half of it.
    pub(super) fn check_combo_look(&self, name: &str) -> Result<(), String> {
        let (Some(line), Some(look)) =
            (&self.line, self.series.iter().find_map(|all| all.get(name)))
        else {
            return Ok(());
        };
        let (key, drawn) = match line.0.iter().any(|l| l == name) {
            true if look.fill.is_some() => ("fill", "a line, which has nothing to fill"),
            false if look.dashed.is_some() => ("dashed", "columns, which have no line to dash"),
            _ => return Ok(()),
        };
        Err(format!(
            "`series.{name}.{key}` does nothing: {} draws `{name}` as {drawn}",
            an(self.kind)
        ))
    }
}

/// The places after the point that a thousandth of `height` needs, as [`rounded`] has it.
fn finest(height: f64) -> i32 {
    match super::power(height) {
        Some(p) if height > 0.0 => 3 - p,
        _ => i32::MIN,
    }
}

/// One in the last of so many places. From its decimal text, because a power is each machine's own.
fn unit(places: i32) -> f64 {
    format!("1e{}", -places).parse().unwrap_or(0.0)
}
