//! Embed locks: which panes a locked input actually keeps to its holder's rows.
//!
//! An embed token may fix the value of an input — `region = "north"` for every viewer it was
//! minted for — and a pane is then safe to put in front of that holder only if **every** way a
//! source's rows reach it passes through a filter on that input. *Is the pane downstream of the
//! lock?* is the weaker question, and it passes a pane with a second, unfiltered way in: give
//! `revenue` both `region → filtered_sales → revenue` and `sales → revenue`, and it is
//! downstream of `region` while still summing every region for every token holder. The property
//! that has to hold is **dominance**: on the way from any source to the pane, the lock is never
//! stepped around.
//!
//! # What counts as passing through the lock
//!
//! A cell reads other cells in two ways: **rows** — its `from`, and the right-hand side of a
//! `join` — and **values** — a filter's `param`, a derived column's `$name`. A row read is
//! *gated* by a lock when the same cell has a `filter` with `op = "eq"` on `param = <lock>` at a
//! step after the read enters the pipeline: every row that came in through it is kept only if it
//! matches the holder's value. So does an `in`, for a holder who may see several. Nothing else
//! gates: a `ne`, a range or a `contains` on the lock keeps other holders' rows, and a value read is never gated — a threshold computed from every
//! holder's rows has already seen them, whatever is filtered after it.
//!
//! A pane is **protected** when no source reaches its cell along ungated reads alone. That is
//! the whole check, and it is a fact about the manifest, settled before anything runs: the edges
//! are declared, so none can appear at run time to go around it.
//!
//! # What it cannot see
//!
//! It trusts that the filter is on the right column — a lock compared against `channel` is
//! counted as a lock.
//!
//! # A value the filter steps aside at
//!
//! A filter with `skip_when` does not run when its parameter holds that value — how an "all"
//! option on a dropdown is written — so a lock to `"all"` switches that filter off, and may show
//! its holder rows it exists to keep out. That is
//! a fact about a **value**, and the structure [`check`] reads cannot say which values tokens
//! will carry: an app may offer "all" to its own, unlocked viewers and never lock anybody to it.
//! So the check passes and says which values they are ([`LockCheck::skipped`]), and [`admits`]
//! refuses them where the value exists — for whatever mints a token to call, and whatever opens
//! a locked session to call again, which holds whoever minted the token. Nothing in this
//! repository does either yet, so nothing calls it yet. "See every row" is then what an
//! unlocked session is, never a value a lock can take: the way row-level security grants it to
//! a role rather than to a magic value of the tenant key.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use dagpane_core::transform::Comparison;
use dagpane_core::Value;

use crate::manifest::{Rhs, Step};
use crate::App;

/// What each cell of a compiled app reads, and which of those reads an equality filter on a
/// parameter restricts — recorded by the compiler for [`check`].
#[derive(Clone, Debug, Default)]
pub struct Flow {
    /// Whether a compiler recorded this. An app built by hand has no flow, and checking one
    /// would pass every pane for want of edges.
    recorded: bool,
    cells: BTreeMap<String, Reads>,
}

#[derive(Clone, Debug, Default)]
struct Reads {
    reads: Vec<Read>,
    filters: Vec<EqFilter>,
}

/// One cell read by another.
#[derive(Clone, Debug)]
struct Read {
    cell: String,
    /// Where in the pipeline it enters: 0 for `from`, `i + 1` for step `i`.
    at: usize,
    /// Rows (`from`, `join`) rather than a value (a parameter).
    rows: bool,
}

/// A `filter` with `op = "eq"`, or `"in"`, against a parameter.
#[derive(Clone, Debug)]
struct EqFilter {
    /// Step `i` applies at `i + 1`. It restricts what entered strictly before: a join at a later
    /// step brings rows the filter never saw.
    at: usize,
    param: String,
    skip_when: Option<Value>,
}

impl Flow {
    /// The flow of an app being compiled from a manifest: recorded, though it may have no cells
    /// — panes straight over a source or a control are panes all the same.
    pub(crate) fn compiled() -> Flow {
        Flow {
            recorded: true,
            cells: BTreeMap::new(),
        }
    }

    /// Record one cell: the cell its pipeline reads and its steps, as the compiler planned them
    /// — the same for a `from` with steps and a `sql` statement, which lowers to steps.
    ///
    /// **Every step is named below, and none falls through a wildcard.** A read this missed
    /// would be an edge the check cannot see, and a missing edge only ever makes a pane look
    /// *less* exposed — so a step added later that reads a cell has to fail to compile here
    /// until somebody says what it reads.
    pub(crate) fn record(&mut self, cell: &str, from: &str, steps: &[Step]) {
        let mut reads = vec![Read {
            cell: from.to_string(),
            at: 0,
            rows: true,
        }];
        let mut filters = Vec::new();
        for (i, step) in steps.iter().enumerate() {
            let at = i + 1;
            match step {
                Step::Filter {
                    op,
                    operand: Rhs::Param(param),
                    skip_when,
                    ..
                } => {
                    reads.push(Read {
                        cell: param.clone(),
                        at,
                        rows: false,
                    });
                    if matches!(op, Comparison::Eq | Comparison::In) {
                        filters.push(EqFilter {
                            at,
                            param: param.clone(),
                            skip_when: skip_when.clone(),
                        });
                    }
                }
                Step::Join { with, .. } => reads.push(Read {
                    cell: with.clone(),
                    at,
                    rows: true,
                }),
                // A condition may be true of a row for more reasons than the one a lock needs, so
                // one that reads a lock is a read of it and never the filter that holds it.
                Step::Derive { expr, .. } | Step::Where(expr) => {
                    for param in expr.params() {
                        reads.push(Read {
                            cell: param,
                            at,
                            rows: false,
                        });
                    }
                }
                // Read nothing but the table already in the pipeline.
                Step::Filter {
                    operand: Rhs::Literal(_),
                    ..
                }
                | Step::Select(_)
                | Step::Sort { .. }
                | Step::Limit(_)
                | Step::Group(_)
                | Step::Scalar { .. }
                | Step::Count => {}
            }
        }
        self.cells
            .insert(cell.to_string(), Reads { reads, filters });
    }

    /// Whether `read`, made by `cell`, is restricted to the holder of `lock`.
    fn gated(&self, cell: &str, read: &Read, lock: &str) -> bool {
        read.rows
            && self
                .cells
                .get(cell)
                .is_some_and(|c| c.filters.iter().any(|f| f.param == lock && f.at > read.at))
    }

    /// A shortest path back from `start` to a cell in `targets`, along the reads `follow`
    /// allows, `start` first. `None` when there is none.
    fn back(
        &self,
        start: &str,
        targets: &BTreeSet<&str>,
        follow: impl Fn(&str, &Read) -> bool,
    ) -> Option<Vec<String>> {
        let mut came: BTreeMap<&str, &str> = BTreeMap::new();
        let mut queue = VecDeque::from([start]);
        let mut seen = BTreeSet::from([start]);
        while let Some(cell) = queue.pop_front() {
            if targets.contains(cell) {
                let mut path = vec![cell.to_string()];
                let mut at = cell;
                while let Some(next) = came.get(at) {
                    path.push((*next).to_string());
                    at = next;
                }
                path.reverse();
                return Some(path);
            }
            let Some(reads) = self.cells.get(cell) else {
                continue;
            };
            for read in &reads.reads {
                if follow(cell, read) && seen.insert(read.cell.as_str()) {
                    came.insert(read.cell.as_str(), cell);
                    queue.push_back(read.cell.as_str());
                }
            }
        }
        None
    }
}

/// A pane a lock does not protect. Paths are cell names, the pane's cell first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finding {
    /// Nothing the lock feeds reaches the pane at all: every holder sees it the same.
    NotDownstream {
        /// The pane's id.
        pane: String,
        /// One way a source's rows reach it.
        path: Vec<String>,
    },
    /// The lock reaches the pane, and so does a source by a way that never passes through it —
    /// the case a reachability check passes.
    Bypassed {
        /// The pane's id.
        pane: String,
        /// One way the lock reaches it.
        through: Vec<String>,
        /// One way a source's rows reach it around the lock.
        bypass: Vec<String>,
    },
}

/// What checking one lock found.
#[derive(Clone, Debug, PartialEq)]
pub struct LockCheck {
    /// The locked input.
    pub lock: String,
    /// Panes it does not protect, in display order.
    pub findings: Vec<Finding>,
    /// How many panes show a source's rows, all of which it protects but `findings`.
    pub exposed: usize,
    /// Cells whose filter on the lock steps aside at a value — with that value. A token locked
    /// to it switches those filters off, and could see rows they exist to keep out.
    pub skipped: Vec<(String, Value)>,
}

impl LockCheck {
    /// Whether every pane that shows a source's rows is protected.
    pub fn passed(&self) -> bool {
        self.findings.is_empty()
    }
}

/// Check that locking `lock` keeps every pane of `app` to its holder's rows — see the module
/// docs for what that means and what it cannot see.
///
/// # Errors
///
/// `lock` is not one of the app's inputs, or `app` was not compiled from a manifest.
pub fn check(app: &App, lock: &str) -> Result<LockCheck, String> {
    if !app.flow.recorded {
        return Err(
            "this app was not compiled from a manifest, so its edges were not recorded \
                    and no lock can be checked against them"
                .to_string(),
        );
    }
    if !app.widgets.iter().any(|w| w.cell == lock) {
        return Err(format!(
            "`{lock}` is not an input of this app; a lock fixes the value of an input"
        ));
    }
    let sources: BTreeSet<&str> = app.sources.iter().map(|b| b.cell.as_str()).collect();
    let locks = BTreeSet::from([lock]);
    let flow = &app.flow;
    let mut findings = Vec::new();
    let mut exposed = 0;
    for pane in &app.panes {
        let any = |_: &str, _: &Read| true;
        if flow.back(&pane.cell, &sources, any).is_none() {
            continue; // no source's rows reach it: nothing to keep from anybody
        }
        exposed += 1;
        let Some(bypass) = flow.back(&pane.cell, &sources, |cell, read| {
            !flow.gated(cell, read, lock)
        }) else {
            continue;
        };
        findings.push(match flow.back(&pane.cell, &locks, any) {
            None => Finding::NotDownstream {
                pane: pane.id.clone(),
                path: bypass,
            },
            Some(through) => Finding::Bypassed {
                pane: pane.id.clone(),
                through,
                bypass,
            },
        });
    }
    let skipped = flow
        .cells
        .iter()
        .flat_map(|(cell, reads)| {
            reads
                .filters
                .iter()
                .filter(|f| f.param == lock)
                .filter_map(|f| f.skip_when.clone().map(|v| (cell.clone(), v)))
        })
        .collect();
    Ok(LockCheck {
        lock: lock.to_string(),
        findings,
        exposed,
        skipped,
    })
}

/// Why a lock may not fix an input to a value — see [`admits`].
#[derive(Clone, Debug, PartialEq)]
pub enum LockRefused {
    /// The app was not compiled from a manifest, so nothing says what its filters skip.
    Unrecorded,
    /// The name is not one of the app's inputs: there is nothing to lock.
    NotAnInput {
        /// The name the lock gave.
        lock: String,
    },
    /// A filter that keeps rows to the lock steps aside at this value, so its holder would see
    /// every row it exists to keep from them.
    Skipped {
        /// The locked input.
        lock: String,
        /// The value refused.
        value: Value,
        /// The cells whose filter on the lock steps aside at it.
        cells: Vec<String>,
    },
}

impl std::fmt::Display for LockRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LockRefused::Unrecorded => f.write_str(
                "this app was not compiled from a manifest, so no lock on it can be admitted",
            ),
            LockRefused::NotAnInput { lock } => {
                write!(
                    f,
                    "`{lock}` is not an input of this app, so it cannot be locked"
                )
            }
            LockRefused::Skipped { lock, value, cells } => write!(
                f,
                "`{lock}` may not be locked to {}: {} skip{} {} filter on it at that value, so a \
                 holder could see rows it exists to keep out",
                written(value),
                cells
                    .iter()
                    .map(|c| format!("`{c}`"))
                    .collect::<Vec<_>>()
                    .join(", "),
                if cells.len() == 1 { "s" } else { "" },
                if cells.len() == 1 { "its" } else { "their" },
            ),
        }
    }
}

impl std::error::Error for LockRefused {}

/// Whether a lock may fix `lock` to `value` in `app`.
///
/// Refused when a filter that keeps rows to the lock — an `eq` or an `in` on it — steps aside at `value`,
/// compared exactly as the filter compares it when it runs: by `Value`'s own equality, with no
/// conversion, so `Int 1` and `Float 1.0` are different values to both. **The check a token
/// issuer must make when it mints a token, and a runtime again when a locked session opens**,
/// so the second holds whoever minted the token: [`crate::AppSession::resume_locked`] makes it
/// for every lock a session opens with. Fails closed: a name that is not an input, and an app
/// whose edges were not recorded, are refused rather than admitted.
///
/// # Errors
///
/// [`LockRefused`], saying which.
pub fn admits(app: &App, lock: &str, value: &Value) -> Result<(), LockRefused> {
    if !app.flow.recorded {
        return Err(LockRefused::Unrecorded);
    }
    if !app.widgets.iter().any(|w| w.cell == lock) {
        return Err(LockRefused::NotAnInput {
            lock: lock.to_string(),
        });
    }
    let cells: Vec<String> = app
        .flow
        .cells
        .iter()
        .filter(|(_, reads)| {
            reads
                .filters
                .iter()
                .any(|f| f.param == lock && f.skip_when.as_ref() == Some(value))
        })
        .map(|(cell, _)| cell.clone())
        .collect();
    if cells.is_empty() {
        Ok(())
    } else {
        Err(LockRefused::Skipped {
            lock: lock.to_string(),
            value: value.clone(),
            cells,
        })
    }
}

/// A control's value as a manifest writes it: text quoted, numbers bare. A `skip_when` is a
/// scalar, or the empty list an `in` skips at, and a lock may be any list; every kind is named, so
/// a new one has to be given words before it can reach a message.
pub fn written(value: &Value) -> String {
    match value {
        Value::Text { v } => format!("{v:?}"),
        Value::Int { v } => v.to_string(),
        Value::Float { v } => v.to_string(),
        Value::Bool { v } => v.to_string(),
        Value::Null => "null".to_string(),
        Value::List { v } => {
            let items: Vec<String> = v.iter().map(written).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Frame { .. } => "a table".to_string(),
    }
}
