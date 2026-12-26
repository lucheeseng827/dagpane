//! A sankey: how much goes from each name to the next. And what a radar needs to have a shape.
//!
//! Each column of `x` is a stage and each row goes through them in order, so the same name in two
//! columns is two things. The exception is two columns that are a list of steps, `from` and `to`:
//! where a name is reached in one row and left in another it is one thing with something on both
//! sides of it, and the stages are found by following it. A row that goes from a name to itself
//! says that the columns are a before and an after instead: `free` to `free` is who stayed.
//!
//! What goes into a name need not be what comes out, and nothing here evens it out: the page has
//! every flow and what is between the two, and shows it.

use std::collections::{HashMap, HashSet};

use dagpane_core::frame::Frame;
use dagpane_core::Value;

use super::{
    an, column, no_value, note, plain, rules, said, too_many, Axis, Chart, ChartView, Flow,
    Gathered, Laid, Num, Spot,
};

/// The most names one stage has: past it they are thinner than their words.
const MOST_NAMES: usize = 30;

/// The fewest spokes that enclose anything.
const LEAST_SPOKES: usize = 3;

/// A radar of one or two places has no shape to read. One of none is a chart with no rows.
pub(super) fn spokes(chart: &Chart, places: usize) -> Result<(), String> {
    if places == 0 || places >= LEAST_SPOKES {
        return Ok(());
    }
    Err(format!(
        "{places} row{}, and {} needs at least {LEAST_SPOKES}: each is a spoke, and fewer have no \
         shape between them. A `bar` compares them",
        if places == 1 { "" } else { "s" },
        an(chart.kind)
    ))
}

/// Every name of every stage, and the flows between them.
pub(super) fn sankey(chart: &Chart, frame: &dyn Frame) -> Result<ChartView, String> {
    let mut flows = Flows::read(chart, frame)?;
    let rule = rules(chart.kind);
    if flows.links.len() > rule.rows {
        return Err(too_many(flows.links.len(), "flows", chart.kind, rule.rows));
    }
    if flows.chained {
        flows.find_stages(chart.xs())?;
    }
    let stages = flows.in_order(chart);
    if let Some(names) = stages
        .iter()
        .map(Vec::len)
        .max()
        .filter(|n| *n > MOST_NAMES)
    {
        return Err(too_many(
            names,
            "names in one stage",
            chart.kind,
            MOST_NAMES,
        ));
    }

    let order: Vec<usize> = stages.concat();
    let mut place = vec![0; order.len()];
    for (at, node) in order.iter().enumerate() {
        place[*node] = at;
    }
    let mut links: Vec<(usize, usize, f64)> = flows
        .links
        .iter()
        .map(|(from, to, much)| (place[*from], place[*to], *much))
        .collect();
    links.sort_by_key(|(from, to, _)| (*from, *to));
    let through = flows.through();
    let height = height(&stages, &through);
    let labels: Vec<String> = order.iter().map(|n| flows.nodes[*n].name.clone()).collect();
    let notes = flows.left_out(chart, &labels);
    Ok(ChartView {
        flow: Some(Flow {
            stages: stages.iter().map(Vec::len).collect(),
            links: links
                .into_iter()
                .map(|(from, to, much)| (from, to, chart.shown(Some(much), height)))
                .collect(),
            through: order
                .iter()
                .map(|n| passing(chart, through[*n], height))
                .collect(),
        }),
        note: note(notes),
        ..plain(Axis::Names(labels), Vec::new())
    })
}

/// What goes into a name, what goes out of it and what is between the two, as they are shown.
///
/// Worked out here because the page has every flow rounded, and those add up to another number: of
/// 805,493 that goes in and on it would say 806K in and 805K out.
fn passing(chart: &Chart, (into, out): (f64, f64), height: f64) -> (Num, Num, Num) {
    let shown = |v: f64| chart.shown(Some(v), height);
    let (more, less) = (into.max(out), into.min(out));
    // A name with one side is a beginning or an end, and has lost nothing. Adding up is out by a
    // little in the last digits.
    let same = less == 0.0 || more - less <= 1e-9 * more;
    let lost = if same { 0.0 } else { into - out };
    (shown(into), shown(out), shown(lost))
}

/// How much the fullest stage holds, which is what the drawing is high.
fn height(stages: &[Vec<usize>], through: &[(f64, f64)]) -> f64 {
    let tall = |nodes: &Vec<usize>| -> f64 {
        let sizes = nodes.iter().map(|n| through[*n].0.max(through[*n].1));
        sizes.sum()
    };
    stages.iter().map(tall).fold(0.0, f64::max)
}

/// A name in one stage.
struct Node {
    name: String,
    stage: usize,
}

/// The rows as names and what goes between them, both in the order they are first seen.
struct Flows {
    nodes: Vec<Node>,
    links: Vec<(usize, usize, f64)>,
    /// Whether the two columns are the ends of steps, and not two stages.
    chained: bool,
    /// How many rows go from nowhere to nowhere.
    blank: usize,
    /// How many have no number.
    unsaid: usize,
    /// How many are a flow of nothing.
    zero: usize,
}

impl Flows {
    fn read(chart: &Chart, frame: &dyn Frame) -> Result<Flows, String> {
        let columns = chart
            .xs()
            .iter()
            .map(|name| column(frame, name))
            .collect::<Result<Vec<usize>, String>>()?;
        let amounts = column(frame, chart.ys().first().copied().unwrap_or_default())?;
        let named = |r: usize, c: usize| {
            let value = frame.value_at(r, c);
            (value != Value::Null).then(|| said(&value))
        };
        let stays = |r| match columns[..] {
            [from, to] => named(r, from).is_some_and(|name| named(r, to) == Some(name)),
            _ => true,
        };
        let mut out = Flows {
            nodes: Vec::new(),
            links: Vec::new(),
            chained: !(0..frame.rows()).any(stays),
            blank: 0,
            unsaid: 0,
            zero: 0,
        };
        // Looked up and never walked.
        let mut node_of: HashMap<(usize, String), usize> = HashMap::new();
        let mut link_of: HashMap<(usize, usize), usize> = HashMap::new();
        let mut taken: HashSet<Vec<Option<String>>> = HashSet::new();

        for r in 0..frame.rows() {
            let path: Vec<Option<String>> = columns.iter().map(|c| named(r, *c)).collect();
            // A row that ends early went no further, and is a flow as far as it goes.
            let steps: Vec<(usize, &String, &String)> = path
                .windows(2)
                .enumerate()
                .filter_map(|(at, ends)| Some((at, ends[0].as_ref()?, ends[1].as_ref()?)))
                .collect();
            if steps.is_empty() {
                out.blank += 1;
                continue;
            }
            let number = frame.value_at(r, amounts).as_float();
            let Some(much) = number.filter(|v| v.is_finite()) else {
                out.unsaid += 1;
                continue;
            };
            let whole: Vec<&str> = path.iter().flatten().map(String::as_str).collect();
            if much < 0.0 {
                chart.below_zero(&whole.join(" → "), much, "")?;
            }
            if taken.contains(&path) {
                let whole = whole.join("`, `");
                return Err(chart.twice(&whole, &whole, None));
            }
            if much == 0.0 {
                out.zero += 1;
            } else {
                for (at, from, to) in steps {
                    let mut node = |stage: usize, name: &String| {
                        let stage = if out.chained { 0 } else { stage };
                        *node_of.entry((stage, name.clone())).or_insert_with(|| {
                            out.nodes.push(Node {
                                name: name.clone(),
                                stage,
                            });
                            out.nodes.len() - 1
                        })
                    };
                    let ends = (node(at, from), node(at + 1, to));
                    let link = *link_of.entry(ends).or_insert_with(|| {
                        out.links.push((ends.0, ends.1, 0.0));
                        out.links.len() - 1
                    });
                    out.links[link].2 += much;
                }
            }
            taken.insert(path);
        }
        Ok(out)
    }

    /// Puts each name of a chain one stage after the last of those that lead to it.
    fn find_stages(&mut self, columns: &[String]) -> Result<(), String> {
        let mut waiting = vec![0; self.nodes.len()];
        for (_, to, _) in &self.links {
            waiting[*to] += 1;
        }
        let mut ready: Vec<usize> = (0..waiting.len()).filter(|n| waiting[*n] == 0).collect();
        let sources = ready.len();
        let mut next = 0;
        while let Some(from) = ready.get(next).copied() {
            next += 1;
            let stage = self.nodes[from].stage + 1;
            for (_, to, _) in self.links.iter().filter(|link| link.0 == from) {
                let node = &mut self.nodes[*to];
                node.stage = node.stage.max(stage);
                waiting[*to] -= 1;
                if waiting[*to] == 0 {
                    ready.push(*to);
                }
            }
        }
        if ready.len() < self.nodes.len() {
            return Err(self.circle(&waiting, columns));
        }
        // What nothing leads to stands just before where it goes, and not a page away from it.
        for from in &ready[..sources] {
            let links = self.links.iter().filter(|link| link.0 == *from);
            let first = links.map(|link| self.nodes[link.1].stage).min();
            self.nodes[*from].stage = first.unwrap_or(1) - 1;
        }
        Ok(())
    }

    /// The sentence for flows that come back to where they were. `waiting` is not zero for the names
    /// of a circle and for those after one.
    fn circle(&self, waiting: &[usize], columns: &[String]) -> String {
        // Back from any of them, always to one that is waiting too, until a name is met again.
        let before = |node: usize| {
            let mut links = self.links.iter();
            links.find(|(from, to, _)| *to == node && waiting[*from] > 0)
        };
        let mut path: Vec<usize> = waiting.iter().position(|n| *n > 0).into_iter().collect();
        let mut met = None;
        while let (None, Some(last)) = (met, path.last().copied()) {
            let Some((from, _, _)) = before(last) else {
                break;
            };
            met = path.iter().position(|node| node == from);
            path.push(*from);
        }
        let mut circle: Vec<usize> = path.split_off(met.unwrap_or(0));
        circle.reverse();
        // From the name that is seen first, round to it again.
        circle.pop();
        let first = (0..circle.len()).min_by_key(|i| circle[*i]).unwrap_or(0);
        circle.rotate_left(first);
        let mut names: Vec<String> = circle
            .iter()
            .chain(circle.first())
            .map(|node| format!("`{}`", self.nodes[*node].name))
            .collect();
        if names.len() > 7 {
            names.splice(3..names.len() - 3, ["…".to_string()]);
        }
        let after = columns.last().map(String::as_str).unwrap_or_default();
        format!(
            "{} goes in a circle, and a `sankey` runs one way. If {} are a before and an after, \
             give the second names of its own: `derive = {{ name = \"later\", expr = \
             \"concat({after}, ' after')\" }}`",
            names.join(" → "),
            columns
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<String>>()
                .join(" and "),
        )
    }

    /// The names of each stage, from the top: those in `order`, then the rest as they are first
    /// seen, moved only where that takes out crossings. It goes by which flows there are and never
    /// by how large they are, so new numbers leave every name where it was.
    fn in_order(&self, chart: &Chart) -> Vec<Vec<usize>> {
        let listed = chart.order.as_deref().unwrap_or_default();
        let rank = |node: &usize| {
            listed
                .iter()
                .position(|name| *name == self.nodes[*node].name)
        };
        let last = self.nodes.iter().map(|node| node.stage).max();
        let mut stages: Vec<Vec<usize>> = (0..last.map_or(0, |last| last + 1))
            .map(|stage| {
                let mut nodes: Vec<usize> = (0..self.nodes.len())
                    .filter(|n| self.nodes[*n].stage == stage)
                    .collect();
                nodes.sort_by_key(|node| rank(node).unwrap_or(usize::MAX));
                nodes
            })
            .collect();
        // A stage nobody got to is no stage.
        stages.retain(|nodes| !nodes.is_empty());
        let mut lines = Lines::new(self, &stages);
        // Each move takes out a crossing, so this ends by itself; a few rounds are most of it.
        for _ in 0..12 {
            let mut moved = false;
            for nodes in &mut stages {
                let free = nodes.iter().take_while(|node| rank(node).is_some()).count();
                for i in free + 1..nodes.len() {
                    if lines.better_swapped(nodes[i - 1], nodes[i]) {
                        nodes.swap(i - 1, i);
                        moved = true;
                    }
                }
            }
            if !moved {
                break;
            }
        }
        stages
    }

    /// What goes into every name, and what goes out of it.
    fn through(&self) -> Vec<(f64, f64)> {
        let mut out = vec![(0.0, 0.0); self.nodes.len()];
        for (from, to, much) in &self.links {
            out[*from].1 += much;
            out[*to].0 += much;
        }
        out
    }

    /// The rows that are no flow, and the names an author wrote that are in none, in sentences.
    fn left_out(&self, chart: &Chart, labels: &[String]) -> Vec<String> {
        let spots = labels.iter().map(|label| Spot {
            label: label.clone(),
            at: 0.0,
            whole: 0,
        });
        let table = Gathered {
            spots: spots.collect(),
            ..Gathered::loose(Vec::new(), self.blank)
        };
        let mut out = chart.left_out(&table, Laid::Names, labels, &[]);
        if self.unsaid > 0 {
            out.push(no_value(self.unsaid, &chart.ys()));
        }
        if self.links.is_empty() && self.zero > 0 {
            out.push("Every flow is zero.".to_string());
        }
        out
    }
}

/// Where the flows run between the stages, to count how often they cross.
struct Lines {
    /// The ends of each: a node and its stage.
    ends: Vec<[(usize, usize); 2]>,
    /// How far down its stage each node is, from 0 to 1.
    down: Vec<f64>,
}

impl Lines {
    fn new(flows: &Flows, stages: &[Vec<usize>]) -> Lines {
        let (mut stage, mut down) = (vec![0; flows.nodes.len()], vec![0.0; flows.nodes.len()]);
        for (s, nodes) in stages.iter().enumerate() {
            for (i, node) in nodes.iter().enumerate() {
                stage[*node] = s;
                down[*node] = (i as f64 + 0.5) / nodes.len() as f64;
            }
        }
        let links = flows.links.iter();
        Lines {
            ends: links
                .map(|(from, to, _)| [(*from, stage[*from]), (*to, stage[*to])])
                .collect(),
            down,
        }
    }

    /// Changes the places of two neighbours if fewer flows cross then.
    fn better_swapped(&mut self, a: usize, b: usize) -> bool {
        let before = self.crossings(a, b);
        if before == 0 {
            return false;
        }
        self.down.swap(a, b);
        if self.crossings(a, b) < before {
            return true;
        }
        self.down.swap(a, b);
        false
    }

    /// How many pairs of flows cross of which one is a flow of `a` or `b`: the others cross or not
    /// whatever those two do.
    fn crossings(&self, a: usize, b: usize) -> usize {
        let theirs = |link: &[(usize, usize); 2]| link.iter().any(|(n, _)| *n == a || *n == b);
        let mut out = 0;
        for (i, one) in self.ends.iter().enumerate().filter(|(_, l)| theirs(l)) {
            for (j, other) in self.ends.iter().enumerate() {
                if (i < j || !theirs(other)) && self.cross(one, other) {
                    out += 1;
                }
            }
        }
        out
    }

    /// Whether one flow is above the other where they first run side by side, and below it where they
    /// last do.
    fn cross(&self, one: &[(usize, usize); 2], other: &[(usize, usize); 2]) -> bool {
        let from = one[0].1.max(other[0].1);
        let to = one[1].1.min(other[1].1);
        let apart = |stage| self.at(one, stage) - self.at(other, stage);
        from < to && apart(from) * apart(to) < -1e-12
    }

    /// How far down a flow is when it passes a stage.
    fn at(&self, link: &[(usize, usize); 2], stage: usize) -> f64 {
        let [(from, first), (to, last)] = link;
        let (top, end) = (self.down[*from], self.down[*to]);
        if stage == *last {
            return end;
        }
        top + (end - top) * (stage - first) as f64 / (last - first) as f64
    }
}
