//! `dagpane explain` — one interaction, and exactly what it cost.
//!
//! Everything this command prints is read out of a [`Trace`] and a patch. There is no
//! instrumentation here and no second code path: the numbers below are the ones the server
//! sends to a browser and the ones `crates/core/tests/oracle.rs` checks against a full
//! recompute. That is the point — a claim about counts belongs somewhere a person can read
//! it without opening a network tab.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use dagpane_app::refresh::{self, SourceRefresh};
use dagpane_app::view::format_scalar;
use dagpane_app::{App, AppSession, PaneUpdate, WidgetKind};
use dagpane_core::frame::{column_digest, Frame};
use dagpane_core::value::{Column, ColumnType, Table};
use dagpane_core::{StepOutcome, Trace, Value};
use serde_json::json;

/// One `--set name=value`.
///
/// The value's type is inferred, in this order: integer, float, boolean, then text. That
/// matters for a select whose options are `"1"` and `"2"` — quoting is how an author says
/// text, and `--set region="1"` reaches this function with the quotes already eaten by the
/// shell, so `--set` on such an app is ambiguous and documented as such.
///
/// A control that holds a list says so, and is written as one: `--set regions=north,south`, and
/// `--set days=2026-01-01..2026-01-31` with either end left out. An empty one is nothing picked.
/// A name with a comma in it, or an empty one, is said in a JSON array:
/// `--set 'cities=["Washington, DC", ""]'`.
fn parse_set(app: &App, arg: &str) -> Result<(String, Value), String> {
    let (name, raw) = arg
        .split_once('=')
        .ok_or_else(|| format!("`{arg}` is not `name=value`"))?;
    let list = |items: Vec<&str>| Value::List {
        v: items.into_iter().map(Value::text).collect(),
    };
    let value = match app.widget(name).map(|w| &w.kind) {
        Some(WidgetKind::MultiSelect { .. }) if raw.is_empty() => list(Vec::new()),
        Some(WidgetKind::MultiSelect { .. }) => match serde_json::from_str::<Vec<String>>(raw) {
            Ok(names) => list(names.iter().map(String::as_str).collect()),
            Err(_) => list(raw.split(',').collect()),
        },
        Some(WidgetKind::DateRange) => {
            let (from, to) = raw
                .split_once("..")
                .ok_or_else(|| format!("`{name}` is a range of days: `--set {name}=FROM..TO`"))?;
            list(vec![from, to])
        }
        _ => plain(raw),
    };
    Ok((name.to_string(), value))
}

fn plain(raw: &str) -> Value {
    if let Ok(i) = raw.parse::<i64>() {
        Value::int(i)
    } else if let Ok(f) = raw.parse::<f64>() {
        Value::float(f)
    } else if raw.eq_ignore_ascii_case("true") || raw.eq_ignore_ascii_case("false") {
        Value::bool(raw.eq_ignore_ascii_case("true"))
    } else {
        Value::text(raw)
    }
}

/// What the command found out.
#[derive(Debug)]
pub struct Report {
    title: String,
    total_panes: usize,
    first: Trace,
    interaction: Option<Interaction>,
}

#[derive(Debug)]
struct Interaction {
    cause: Cause,
    trace: Trace,
    patch: Vec<PaneUpdate>,
    untouched: Vec<String>,
}

/// What this interaction was.
///
/// The two are kept apart, and the command refuses to do both at once, because the whole
/// value of the output is that it attributes a cost to one cause. "I moved a slider and
/// rewrote a column and eleven cells ran" answers nothing.
#[derive(Debug)]
enum Cause {
    /// Controls were set — what a viewer does.
    Set(BTreeMap<String, Value>),
    /// One column of one source frame was rewritten — what a refresh of a wide table
    /// usually is.
    Column {
        cell: String,
        column: String,
        /// How wide the frame is. The denominator of the sub-node claim.
        width: usize,
        /// Controls set beforehand, in their own pass, to put the app in the state the
        /// measurement is about. Empty when the app was measured at its defaults.
        settled: BTreeMap<String, Value>,
    },
    /// One source's file swapped for another, read the way a scheduled refresh reads it — what
    /// an upstream team rewriting the file costs.
    Replace {
        cell: String,
        file: String,
        /// Controls set beforehand, in their own pass, as for [`Cause::Column`].
        settled: BTreeMap<String, Value>,
        outcome: Replaced,
    },
}

/// What reading the replacement came to.
#[derive(Debug)]
enum Replaced {
    /// New rows, applied: the pass below is what they cost.
    Applied { rows: usize, ignored: Vec<String> },
    /// Read, and the same data the app holds: nothing is built and nothing recomputes.
    Same { rows: usize, ignored: Vec<String> },
    /// Not applied — refused (its shape is not the one the app was checked against) or not
    /// readable — and the page keeps the rows it had. No pass runs.
    NotApplied { reason: String },
}

/// What [`replace_source`] read, and the pass it ran if the rows were new.
struct Replacement {
    cell: String,
    file: String,
    outcome: Replaced,
    pass: Option<(Trace, Vec<PaneUpdate>)>,
}

/// Read `CELL=FILE` the way a refresh would and, if its rows are new, rebase onto them.
fn replace_source(
    app: &Arc<App>,
    session: &mut AppSession,
    spec: &str,
) -> Result<Replacement, String> {
    let (cell, file) = spec
        .split_once('=')
        .ok_or_else(|| format!("`{spec}` is not `CELL=FILE`"))?;
    // A FILE that is not there is a mistake in the command, not an answer about the data: it
    // fails, so a gate expecting "not applied" cannot pass on a typo.
    if !Path::new(file).is_file() {
        return Err(format!("--replace-source: `{file}` is not a file"));
    }
    let bound = app.sources.iter().find(|b| b.cell == cell).ok_or_else(|| {
        let names: Vec<&str> = app.sources.iter().map(|b| b.cell.as_str()).collect();
        format!(
            "no source `{cell}`; this app's sources are: {}",
            names.join(", ")
        )
    })?;
    let swapped = bound.source.at_path(Path::new(file)).ok_or_else(|| {
        format!(
            "`{cell}` is {} — --replace-source swaps the file of a csv or file source",
            bound.source.describe()
        )
    })?;
    let reading = refresh::read_replaced(app, cell, swapped, dagpane_app::source_builder);
    let done = |outcome, pass| Replacement {
        cell: cell.to_string(),
        file: file.to_string(),
        outcome,
        pass,
    };
    if let Some((_, error)) = reading.failed().next() {
        let reason = error.to_string();
        return Ok(done(Replaced::NotApplied { reason }, None));
    }
    // How many rows it read, and the columns it had that the app does not hold and dropped —
    // added upstream, or undeclared.
    let (rows, ignored) = reading
        .sources
        .iter()
        .find_map(|(_, r)| match r {
            SourceRefresh::Reloaded {
                rows, undeclared, ..
            } => Some((*rows, undeclared.clone())),
            _ => None,
        })
        .unwrap_or_default();
    let next = app.with_sources(&reading).map_err(|e| e.to_string())?;
    let Some(next) = next else {
        return Ok(done(Replaced::Same { rows, ignored }, None));
    };
    let pass = session.rebase(Arc::new(next))?;
    Ok(done(Replaced::Applied { rows, ignored }, Some(pass)))
}

/// The line saying which columns a read had that the app does not hold, and dropped; nothing
/// when there were none.
fn ignoring(ignored: &[String]) -> String {
    if ignored.is_empty() {
        return String::new();
    }
    format!(
        "  ignored {} column(s) the app does not hold: {}\n",
        ignored.len(),
        dagpane_app::declared::listed(ignored)
    )
}

/// One column of a frame, rewritten; every other column keeps its bytes.
///
/// The edit is synthetic and deliberately small — each value nudged, nulls left null — so
/// that what is being measured is *a column moved*, with the frame's shape, its row count
/// and every other column held fixed. Anything larger would measure something else.
fn with_column_changed(frame: &dyn Frame, col: usize) -> Value {
    let schema = frame.schema();
    let columns: Vec<Column> = schema
        .iter()
        .enumerate()
        .map(|(c, (name, ty))| {
            let nudge = c == col;
            match ty {
                ColumnType::Int => Column::int(
                    name.clone(),
                    (0..frame.rows())
                        .map(|r| {
                            frame.value_at(r, c).as_int().map(|v| {
                                if nudge {
                                    v.wrapping_add(1)
                                } else {
                                    v
                                }
                            })
                        })
                        .collect(),
                ),
                ColumnType::Float => Column::float(
                    name.clone(),
                    (0..frame.rows())
                        .map(|r| {
                            frame
                                .value_at(r, c)
                                .as_float()
                                .map(|v| if nudge { v + 1.0 } else { v })
                        })
                        .collect(),
                ),
                ColumnType::Bool => Column::bool(
                    name.clone(),
                    (0..frame.rows())
                        .map(|r| {
                            frame
                                .value_at(r, c)
                                .as_bool()
                                .map(|v| if nudge { !v } else { v })
                        })
                        .collect(),
                ),
                ColumnType::Text => Column::text(
                    name.clone(),
                    (0..frame.rows())
                        .map(|r| match frame.value_at(r, c) {
                            Value::Text { v } => Some(if nudge { format!("{v}*") } else { v }),
                            _ => None,
                        })
                        .collect(),
                ),
            }
        })
        .collect();
    Value::table(Table::new(columns).expect("one row count throughout"))
}

/// Apply `CELL.COLUMN`, returning what was changed.
fn change_one_column(
    app: &Arc<App>,
    session: &mut AppSession,
    spec: &str,
) -> Result<Cause, String> {
    let (cell, column) = spec
        .rsplit_once('.')
        .ok_or_else(|| format!("`{spec}` is not `CELL.COLUMN`"))?;
    let id = app
        .graph
        .id(cell)
        .ok_or_else(|| format!("no cell `{cell}`; `dagpane graph` lists them"))?;
    let outcome = session.session().get_id(id).clone();
    let value = outcome
        .value()
        .ok_or_else(|| format!("`{cell}` is in error, so there is no column to change"))?;
    let frame = value
        .as_frame()
        .ok_or_else(|| format!("`{cell}` does not hold a table"))?;
    let at = frame.column_index(column).ok_or_else(|| {
        format!(
            "`{cell}` has no column `{column}`. It has: {}",
            frame.column_names().join(", ")
        )
    })?;

    let before = column_digest(frame, at);
    let next = with_column_changed(frame, at);
    let after = {
        let f = next.as_frame().expect("just built a frame");
        column_digest(f, at)
    };
    if before == after {
        return Err(format!(
            "nudging `{column}` of `{cell}` did not change it — every value in it is null, \
             so there is nothing here to measure"
        ));
    }
    let width = frame.width();
    session.set_source(cell, next)?;
    Ok(Cause::Column {
        cell: cell.to_string(),
        column: column.to_string(),
        width,
        settled: BTreeMap::new(),
    })
}

pub fn run(
    app: Arc<App>,
    set: &[String],
    change_column: Option<&str>,
    replace: Option<&str>,
) -> Result<Report, String> {
    let (mut session, first) = AppSession::open(Arc::clone(&app));
    session.full_views();

    let mut report = Report {
        title: app.title.clone(),
        total_panes: app.panes.len(),
        first,
        interaction: None,
    };

    if change_column.is_some() && replace.is_some() {
        return Err(
            "--change-column and --replace-source each measure one change; give one".to_string(),
        );
    }
    if set.is_empty() && change_column.is_none() && replace.is_none() {
        return Ok(report);
    }

    let mut values = BTreeMap::new();
    for arg in set {
        let (name, value) = parse_set(&app, arg)?;
        values.insert(name, value);
    }

    // A source replaced: the controls settle first, as for a column change, and then the file is
    // read the way a scheduled refresh reads it. Its own pass is the rebase onto the new rows,
    // so it returns here rather than committing below.
    if let Some(spec) = replace {
        if !values.is_empty() {
            session.set(&values)?;
            session.commit();
        }
        let Replacement {
            cell,
            file,
            outcome,
            pass,
        } = replace_source(&app, &mut session, spec)?;
        let (trace, patch) = pass.unwrap_or_else(|| {
            (
                Trace {
                    total_cells: report.first.total_cells,
                    ..Trace::default()
                },
                Vec::new(),
            )
        });
        let untouched = untouched_by(&app, &trace);
        report.interaction = Some(Interaction {
            cause: Cause::Replace {
                cell,
                file,
                settled: values,
                outcome,
            },
            trace,
            patch,
            untouched,
        });
        return Ok(report);
    }

    let cause = match change_column {
        // Both given: the controls **settle** the app in its own pass, and the column change
        // is the one measured afterwards. That is not two causes in one interaction — it is a
        // starting state and then the thing being measured, which is the only way to ask what
        // a data change costs at a threshold other than the manifest's default.
        Some(spec) => {
            if !values.is_empty() {
                session.set(&values)?;
                session.commit();
            }
            let settled = values;
            let Cause::Column {
                cell,
                column,
                width,
                ..
            } = change_one_column(&app, &mut session, spec)?
            else {
                unreachable!("change_one_column returns a Column cause")
            };
            Cause::Column {
                cell,
                column,
                width,
                settled,
            }
        }
        None => {
            session.set(&values)?;
            Cause::Set(values)
        }
    };
    let (trace, patch) = session.commit();

    // Named, not counted. "three cells were never looked at" is a statistic; "`sales`,
    // `all_time_revenue` and `region` were never looked at" is a thing a reader can check
    // against the manifest they just wrote.
    let untouched = untouched_by(&app, &trace);

    report.interaction = Some(Interaction {
        cause,
        trace,
        patch,
        untouched,
    });
    Ok(report)
}

/// The cells a pass never looked at, by name.
fn untouched_by(app: &App, trace: &Trace) -> Vec<String> {
    let touched: Vec<&str> = trace.steps.iter().map(|s| s.cell.as_str()).collect();
    app.graph
        .order()
        .iter()
        .map(|&id| app.graph.name(id).to_string())
        .filter(|n| !touched.contains(&n.as_str()))
        .collect()
}

impl Report {
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "dagpane: {} — {} cells, {} panes\n",
            self.title, self.first.total_cells, self.total_panes
        ));
        out.push_str(&format!(
            "first render: {} of {} cells evaluated\n",
            self.first.evaluated(),
            self.first.total_cells
        ));

        let Some(i) = &self.interaction else {
            out.push_str(
                "\nnothing was set, so nothing recomputed. Pass --set NAME=VALUE to see an\n\
                 interaction; `dagpane graph` lists the names.\n",
            );
            return out;
        };

        match &i.cause {
            Cause::Set(values) => {
                let assignments: Vec<String> = values
                    .iter()
                    .map(|(k, v)| format!("{k} = {}", format_scalar(v)))
                    .collect();
                out.push_str(&format!("\nset {}\n", assignments.join(", ")));
            }
            Cause::Column {
                cell,
                column,
                width,
                settled,
            } => {
                if !settled.is_empty() {
                    let assignments: Vec<String> = settled
                        .iter()
                        .map(|(k, v)| format!("{k} = {}", format_scalar(v)))
                        .collect();
                    out.push_str(&format!(
                        "\nsettled first, in its own pass: {}\n",
                        assignments.join(", ")
                    ));
                }
                out.push_str(&format!(
                    "\nchanged column `{column}` of `{cell}` — 1 of {width} columns \
                     (a synthetic edit: every value in it nudged, the frame's shape held)\n"
                ));
            }
            Cause::Replace {
                cell,
                file,
                settled,
                outcome,
            } => {
                if !settled.is_empty() {
                    let assignments: Vec<String> = settled
                        .iter()
                        .map(|(k, v)| format!("{k} = {}", format_scalar(v)))
                        .collect();
                    out.push_str(&format!(
                        "\nsettled first, in its own pass: {}\n",
                        assignments.join(", ")
                    ));
                }
                out.push_str(&format!(
                    "\nreplaced `{cell}` with {file}, read the way a scheduled refresh reads it\n"
                ));
                match outcome {
                    Replaced::NotApplied { reason } => {
                        out.push_str(&format!(
                            "  not applied: {reason}\n  the page keeps the rows it had; no cell \
                             ran, and 0 of {} panes were sent\n",
                            self.total_panes
                        ));
                        return out;
                    }
                    Replaced::Same { rows, ignored } => {
                        out.push_str(&ignoring(ignored));
                        out.push_str(&format!(
                            "  read {rows} rows — the same data the app holds, so nothing was \
                             built and no cell ran; 0 of {} panes were sent\n",
                            self.total_panes
                        ));
                        return out;
                    }
                    Replaced::Applied { rows, ignored } => {
                        out.push_str(&ignoring(ignored));
                        out.push_str(&format!("  read {rows} rows\n"));
                    }
                }
            }
        }

        if i.trace.roots.is_empty() {
            out.push_str(
                "  nothing changed — every value set was the one already held, so no cell ran.\n",
            );
            return out;
        }

        out.push_str(&format!(
            "  epoch {} — looked at {} of {} cells\n",
            i.trace.epoch,
            i.trace.visited(),
            i.trace.total_cells
        ));
        for step in &i.trace.steps {
            let (verb, note) = match &step.outcome {
                StepOutcome::Set => ("set", String::new()),
                StepOutcome::Evaluated { changed: true } => ("ran", "changed".to_string()),
                StepOutcome::Evaluated { changed: false } => {
                    ("ran", "same value — nothing below it ran".to_string())
                }
                StepOutcome::Reused => ("reused", "its inputs had not moved".to_string()),
                StepOutcome::Failed { message } => ("failed", message.clone()),
            };
            out.push_str(format!("    {verb:<8} {:<20} {note}", step.cell).trim_end());
            out.push('\n');
        }

        if !i.untouched.is_empty() {
            out.push_str(&format!(
                "  {} cell(s) never looked at: {}\n",
                i.untouched.len(),
                i.untouched.join(", ")
            ));
        }

        // The sub-node claim, in the one form that is checkable: a column, a width, and a
        // count of cells that had to run because of it.
        if let Cause::Column { width, .. } = &i.cause {
            out.push_str(&format!(
                "  changed 1 column of a {width}-column frame; recomputed {} of {} cells\n",
                i.trace.evaluated(),
                i.trace.total_cells
            ));
        }

        let panes: Vec<&str> = i.patch.iter().map(|p| p.id.as_str()).collect();
        if panes.is_empty() {
            out.push_str(&format!(
                "  patch: 0 of {} panes — nothing to send\n",
                self.total_panes
            ));
        } else {
            out.push_str(&format!(
                "  patch: {} of {} panes — {}\n",
                panes.len(),
                self.total_panes,
                panes.join(", ")
            ));
        }
        out
    }
}

impl serde::Serialize for Report {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let interaction = self.interaction.as_ref().map(|i| {
            let (set, changed_column) = match &i.cause {
                Cause::Set(v) => (Some(v.clone()), None),
                Cause::Column {
                    cell,
                    column,
                    width,
                    settled,
                } => (
                    (!settled.is_empty()).then(|| settled.clone()),
                    Some(json!({ "cell": cell, "column": column, "of_columns": width })),
                ),
                Cause::Replace { settled, .. } => ((!settled.is_empty()).then(|| settled.clone()), None),
            };
            let replaced_source = match &i.cause {
                Cause::Replace {
                    cell,
                    file,
                    outcome,
                    ..
                } => Some(match outcome {
                    Replaced::Applied { rows, ignored } => {
                        json!({ "cell": cell, "file": file, "outcome": "applied", "rows": rows, "ignored": ignored })
                    }
                    Replaced::Same { rows, ignored } => {
                        json!({ "cell": cell, "file": file, "outcome": "same", "rows": rows, "ignored": ignored })
                    }
                    Replaced::NotApplied { reason } => {
                        json!({ "cell": cell, "file": file, "outcome": "not_applied", "reason": reason })
                    }
                }),
                _ => None,
            };
            json!({
                "set": set,
                "changed_column": changed_column,
                "replaced_source": replaced_source,
                "trace": i.trace,
                "untouched": i.untouched,
                "panes_sent": i.patch.iter().map(|p| p.id.clone()).collect::<Vec<_>>(),
                "panes_total": self.total_panes,
            })
        });
        json!({
            "title": self.title,
            "first_render": self.first,
            "interaction": interaction,
        })
        .serialize(s)
    }
}
