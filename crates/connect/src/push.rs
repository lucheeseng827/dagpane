//! A pushed source: rows an application sends in batches, held in a bounded window.
//!
//! The other sources are *read*: a file, a URL, a query, a bucket. This one is *written to* —
//! by whoever ingests, which in the hosted plane is the ingest API — and read like any other:
//! [`Source::version`] moves when a batch lands, and [`Source::load`] is the window's rows as one
//! frame. So a schedule that keeps an app current keeps a pushed source current the same way,
//! every `coalesce` interval while anybody is viewing, and costs nothing while nobody is.
//!
//! # The two rules a window is made of
//!
//! **It is bounded.** `max_rows` is mandatory: a batch that would take the window past it is
//! refused, naming the source and the cap, and nothing in it is kept. A live source with no
//! bound is a page that gets slower every hour until somebody files a ticket. Batches older
//! than the window's span — by when they arrived — leave it as later ones arrive. The window's
//! clock never runs back: a batch stamped before the newest one it holds is taken as arriving
//! with it, so the batches are always in arrival order and leave in it. An empty batch brings
//! nothing to hold and is not held, so batches cannot pile up beneath the cap either: every
//! one held holds a row.
//!
//! **A batch is applied once, and a key means one body.** Every batch carries an id the sender
//! chose. Sent again with the same rows — a retry by an application that cannot know whether
//! its last call landed, which is every application eventually — it is acknowledged and
//! dropped. Sent again with *different* rows it is refused, naming the id: a loop variable that
//! did not advance would otherwise lose every row of the second batch behind an
//! acknowledgement. Dropping data is allowed only when it is provably the same data, so the
//! window keeps the digest of each batch's rows beside its id.
//!
//! The window remembers the ids of the batches it holds. A batch that has left it can be sent
//! again and is held again; a ledger that outlives the window — the ingest API's, keyed by org
//! and project — is what refuses that.
//!
//! This crate has no clock: whoever appends says when.

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use dagpane_core::digest::Hasher;
use dagpane_core::frame::{digest_frame, ColumnHint, Frame, FrameBuilder};
use dagpane_core::{ColumnType, Digest, Value};

use crate::version::VersionPart;
use crate::{Source, SourceError, Version};

/// A window of pushed rows.
pub struct PushWindow {
    name: String,
    columns: Vec<(String, ColumnType)>,
    max_rows: usize,
    span: Duration,
    /// Which window this is, in the process: part of its version, so a window made anew —
    /// from a manifest compiled again — never reports the version of one it replaced.
    instance: u64,
    state: Mutex<State>,
}

/// The next window's [`PushWindow::instance`].
static INSTANCES: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct State {
    batches: VecDeque<Batch>,
    rows: usize,
    /// Moves on every change to what the window holds, so its version does too.
    changes: u64,
    /// When the latest batch it was given arrived: the window's clock, which never runs back.
    clock: Option<SystemTime>,
}

struct Batch {
    id: String,
    digest: Digest,
    rows: Arc<dyn Frame>,
    at: SystemTime,
}

/// What became of a batch the window took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Appended {
    /// Its rows are held now.
    Added {
        /// The rows it brought.
        rows: usize,
        /// The rows the window holds with them.
        held: usize,
    },
    /// The same id with the same rows was already held: acknowledged, and nothing changed.
    Replayed,
}

/// Why a window refused a batch. Nothing of a refused batch is kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushRefused {
    /// The id is already held, with different rows.
    Conflict {
        /// The source.
        source: String,
        /// The id sent twice.
        batch_id: String,
    },
    /// Taking the batch would hold more rows than the window may.
    OverCap {
        /// The source.
        source: String,
        /// Its `max_rows`.
        cap: usize,
        /// The rows it holds now.
        held: usize,
        /// The rows the batch brought.
        batch: usize,
    },
    /// The batch's columns are not the source's.
    Shape {
        /// The source.
        source: String,
        /// What it declares, as `name: type`.
        declared: String,
        /// What the batch had.
        got: String,
    },
}

impl fmt::Display for PushRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PushRefused::Conflict { source, batch_id } => write!(
                f,
                "`{source}` already holds batch `{batch_id}` with different rows; a batch id \
                 names one body, so this one was not taken"
            ),
            PushRefused::OverCap {
                source,
                cap,
                held,
                batch,
            } => write!(
                f,
                "`{source}` holds {held} of its {cap} rows, and a batch of {batch} would go over; \
                 shorten its window, or aggregate before pushing"
            ),
            PushRefused::Shape {
                source,
                declared,
                got,
            } => write!(f, "`{source}` declares {declared}, and the batch has {got}"),
        }
    }
}

impl std::error::Error for PushRefused {}

fn listed(columns: &[(String, ColumnType)]) -> String {
    columns
        .iter()
        .map(|(name, ty)| format!("{name}: {ty}"))
        .collect::<Vec<_>>()
        .join(", ")
}

impl PushWindow {
    /// A window named `name` over `columns`, holding at most `max_rows` rows and batches that
    /// arrived within `span` of the newest. Empty until a batch lands.
    pub fn new(
        name: impl Into<String>,
        columns: Vec<(String, ColumnType)>,
        max_rows: usize,
        span: Duration,
    ) -> PushWindow {
        PushWindow {
            name: name.into(),
            columns,
            max_rows,
            span,
            instance: INSTANCES.fetch_add(1, Ordering::Relaxed),
            state: Mutex::new(State::default()),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        // Every write to the state is whole, so a panic elsewhere leaves nothing half-done.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Take batch `batch_id`'s `rows`, arriving `at`.
    ///
    /// The window's clock moves to `at` first, unless it is already later: a batch stamped
    /// before one the window was given is taken as arriving with it, so the batches held are in
    /// arrival order. `at` is the caller's clock, and the window trusts it: a batch stamped far
    /// in the future moves the window's clock there, ages out everything held, and holds every
    /// later batch from that time until real time catches up. Stamp batches with the clock of
    /// whatever receives them, never with one a sender supplies. Then batches that arrived more than the span before it leave, so an id
    /// that has aged out is no longer held, and the cap is weighed against what stays.
    ///
    /// An empty batch brings nothing to hold, so it is acknowledged as adding no rows and is
    /// not held: holding it would let batches pile up beneath the cap, which counts rows. Its
    /// id is not remembered, and sent again it is acknowledged again — with no rows, nothing
    /// can be lost behind the acknowledgement.
    ///
    /// # Errors
    ///
    /// [`PushRefused`]: the id is held with other rows, the batch would go over `max_rows`, or
    /// its columns are not the source's. Nothing of a refused batch is kept, and nothing the
    /// window held is lost to it.
    pub fn append(
        &self,
        batch_id: &str,
        rows: Arc<dyn Frame>,
        at: SystemTime,
    ) -> Result<Appended, PushRefused> {
        if rows.schema() != self.columns {
            return Err(PushRefused::Shape {
                source: self.name.clone(),
                declared: listed(&self.columns),
                got: listed(&rows.schema()),
            });
        }
        let batch = rows.rows();
        // Before the lock: digesting is the costly part, and touches nothing shared.
        let digest = (batch > 0).then(|| {
            let mut h = Hasher::new();
            digest_frame(&*rows, &mut h);
            h.finish()
        });
        let mut state = self.state();
        let at = state.clock.map_or(at, |clock| clock.max(at));
        state.clock = Some(at);
        // What has aged out goes first, and stays gone even if this batch is refused: it was out
        // of the window either way.
        let oldest = at.checked_sub(self.span);
        let mut expired = false;
        while let Some(first) = state.batches.front() {
            if oldest.is_some_and(|oldest| first.at < oldest) {
                let gone = state.batches.pop_front().expect("a front");
                state.rows -= gone.rows.rows();
                expired = true;
            } else {
                break;
            }
        }
        if expired {
            state.changes += 1;
        }
        let Some(digest) = digest else {
            return Ok(Appended::Added {
                rows: 0,
                held: state.rows,
            });
        };
        if let Some(held) = state.batches.iter().find(|b| b.id == batch_id) {
            return if held.digest == digest {
                Ok(Appended::Replayed)
            } else {
                Err(PushRefused::Conflict {
                    source: self.name.clone(),
                    batch_id: batch_id.to_string(),
                })
            };
        }
        if state.rows.saturating_add(batch) > self.max_rows {
            return Err(PushRefused::OverCap {
                source: self.name.clone(),
                cap: self.max_rows,
                held: state.rows,
                batch,
            });
        }
        state.rows += batch;
        state.changes += 1;
        state.batches.push_back(Batch {
            id: batch_id.to_string(),
            digest,
            rows,
            at,
        });
        Ok(Appended::Added {
            rows: batch,
            held: state.rows,
        })
    }

    /// The rows the window holds now.
    pub fn held(&self) -> usize {
        self.state().rows
    }

    /// The window's clock: the latest time a batch of its columns was given at, whether the
    /// window took it or refused it — an append moves the clock before it decides. A batch
    /// appended now is held from this time or later. `None` before the first.
    pub fn clock(&self) -> Option<SystemTime> {
        self.state().clock
    }

    /// The most rows it may hold.
    pub fn max_rows(&self) -> usize {
        self.max_rows
    }

    /// How long a batch stays, by when it arrived.
    pub fn span(&self) -> Duration {
        self.span
    }
}

impl fmt::Debug for PushWindow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state();
        f.debug_struct("PushWindow")
            .field("name", &self.name)
            .field("batches", &state.batches.len())
            .field("rows", &state.rows)
            .field("max_rows", &self.max_rows)
            .finish()
    }
}

impl Source for PushWindow {
    fn describe(&self) -> String {
        format!("pushed `{}`", self.name)
    }

    fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
        Ok(self.columns.clone())
    }

    /// Every batch the window holds, oldest first, as one frame. The batches are taken under
    /// the lock and copied out after it, so appends are not held up by a copy, and nothing the
    /// builder does can wait on the window it is reading.
    fn load(&self, mut into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
        let (rows, batches): (usize, Vec<Arc<dyn Frame>>) = {
            let state = self.state();
            let batches = state.batches.iter().map(|b| Arc::clone(&b.rows)).collect();
            (state.rows, batches)
        };
        let hint = ColumnHint {
            rows: Some(rows),
            ..ColumnHint::default()
        };
        let columns: Vec<usize> = self
            .columns
            .iter()
            .map(|(name, ty)| into.begin_column(name, *ty, hint))
            .collect();
        for batch in &batches {
            for row in 0..batch.rows() {
                for (i, (&col, (_, ty))) in columns.iter().zip(&self.columns).enumerate() {
                    match (ty, batch.value_at(row, i)) {
                        (ColumnType::Int, Value::Int { v }) => into.push_int(col, Some(v)),
                        (ColumnType::Int, _) => into.push_int(col, None),
                        (ColumnType::Float, Value::Float { v }) => into.push_float(col, Some(v)),
                        (ColumnType::Float, _) => into.push_float(col, None),
                        (ColumnType::Bool, Value::Bool { v }) => into.push_bool(col, Some(v)),
                        (ColumnType::Bool, _) => into.push_bool(col, None),
                        (ColumnType::Text, Value::Text { v }) => into.push_text(col, Some(&v)),
                        (ColumnType::Text, _) => into.push_text(col, None),
                    }
                }
            }
        }
        Ok(into.finish())
    }

    /// Moves on every batch taken and every batch that ages out; nothing else moves it. Never
    /// the same as another window's, so one made anew is never taken for the one it replaced.
    fn version(&self) -> Result<Version, SourceError> {
        let changes = self.state().changes;
        Ok(Version::of(
            b'p',
            &[VersionPart::Num(self.instance), VersionPart::Num(changes)],
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dagpane_core::frame::TableBuilder;
    use dagpane_core::{Column, Table};

    fn columns() -> Vec<(String, ColumnType)> {
        vec![
            ("region".to_string(), ColumnType::Text),
            ("amount".to_string(), ColumnType::Float),
        ]
    }

    fn rows(pairs: &[(&str, f64)]) -> Arc<dyn Frame> {
        Arc::new(
            Table::new(vec![
                Column::text(
                    "region",
                    pairs.iter().map(|(r, _)| Some(r.to_string())).collect(),
                ),
                Column::float("amount", pairs.iter().map(|(_, a)| Some(*a)).collect()),
            ])
            .unwrap(),
        )
    }

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000 + secs)
    }

    fn window() -> PushWindow {
        PushWindow::new("orders", columns(), 5, Duration::from_secs(60))
    }

    fn loaded(w: &PushWindow) -> Arc<dyn Frame> {
        w.load(Box::new(TableBuilder::new())).unwrap()
    }

    #[test]
    fn batches_are_held_in_order_and_each_moves_the_version() {
        let w = window();
        let empty = w.version().unwrap();
        assert_eq!(loaded(&w).rows(), 0);
        assert_eq!(
            loaded(&w).schema(),
            columns(),
            "empty, and still its declared shape"
        );
        assert_eq!(
            w.append("b1", rows(&[("north", 10.0)]), at(0)),
            Ok(Appended::Added { rows: 1, held: 1 })
        );
        let one = w.version().unwrap();
        assert_ne!(one, empty);
        w.append("b2", rows(&[("south", 20.0), ("east", 5.0)]), at(1))
            .unwrap();
        assert_ne!(w.version().unwrap(), one);
        let frame = loaded(&w);
        assert_eq!(frame.rows(), 3);
        assert_eq!(frame.value_at(0, 0), Value::text("north"));
        assert_eq!(frame.value_at(2, 1), Value::float(5.0));
    }

    /// A retry is acknowledged and changes nothing; the same id over other rows is refused by
    /// name, and keeps nothing of them.
    #[test]
    fn a_replayed_batch_is_dropped_and_a_reused_id_is_refused() {
        let w = window();
        w.append("b1", rows(&[("north", 10.0)]), at(0)).unwrap();
        let version = w.version().unwrap();
        assert_eq!(
            w.append("b1", rows(&[("north", 10.0)]), at(5)),
            Ok(Appended::Replayed)
        );
        assert_eq!(w.version().unwrap(), version, "a replay moved the version");
        let refused = w.append("b1", rows(&[("north", 99.0)]), at(6)).unwrap_err();
        assert_eq!(
            refused,
            PushRefused::Conflict {
                source: "orders".to_string(),
                batch_id: "b1".to_string(),
            }
        );
        assert!(refused.to_string().contains("batch `b1`"), "{refused}");
        assert_eq!(w.held(), 1);
        assert_eq!(loaded(&w).value_at(0, 1), Value::float(10.0));
    }

    /// Over `max_rows`, the batch is refused by name, and the window keeps what it had.
    #[test]
    fn a_batch_over_the_cap_is_refused_by_name_and_nothing_is_lost() {
        let w = window();
        w.append("b1", rows(&[("a", 1.0), ("b", 2.0), ("c", 3.0)]), at(0))
            .unwrap();
        let refused = w
            .append("b2", rows(&[("d", 4.0), ("e", 5.0), ("f", 6.0)]), at(1))
            .unwrap_err();
        assert_eq!(
            refused,
            PushRefused::OverCap {
                source: "orders".to_string(),
                cap: 5,
                held: 3,
                batch: 3,
            }
        );
        assert_eq!(
            refused.to_string(),
            "`orders` holds 3 of its 5 rows, and a batch of 3 would go over; shorten its \
             window, or aggregate before pushing"
        );
        assert_eq!(w.held(), 3);
        // Exactly at the cap is within it.
        w.append("b3", rows(&[("d", 4.0), ("e", 5.0)]), at(2))
            .unwrap();
        assert_eq!(w.held(), 5);
    }

    /// Batches leave by age as later ones arrive, which makes room under the cap — and an id
    /// that has left can be sent again.
    #[test]
    fn batches_older_than_the_span_leave_as_later_ones_arrive() {
        let w = window();
        w.append("old", rows(&[("a", 1.0), ("b", 2.0), ("c", 3.0)]), at(0))
            .unwrap();
        w.append("new", rows(&[("d", 4.0), ("e", 5.0)]), at(30))
            .unwrap();
        // Sixty-one seconds after the first: it is out, and the cap weighs what stays.
        assert_eq!(
            w.append("later", rows(&[("f", 6.0), ("g", 7.0)]), at(61)),
            Ok(Appended::Added { rows: 2, held: 4 })
        );
        let frame = loaded(&w);
        assert_eq!(frame.value_at(0, 0), Value::text("d"));
        assert_eq!(
            w.append("old", rows(&[("a", 1.0)]), at(62)),
            Ok(Appended::Added { rows: 1, held: 5 })
        );
    }

    /// An id whose batch has aged out is not held any more, whatever else has been sent since:
    /// the same id lands again, with the same rows or new ones.
    #[test]
    fn an_id_that_has_aged_out_lands_again_with_no_append_between() {
        let w = window();
        w.append("b1", rows(&[("a", 1.0)]), at(0)).unwrap();
        assert_eq!(
            w.append("b1", rows(&[("a", 1.0)]), at(61)),
            Ok(Appended::Added { rows: 1, held: 1 }),
            "aged out, yet still taken as a replay"
        );
        assert_eq!(
            w.append("b1", rows(&[("z", 9.0)]), at(200)),
            Ok(Appended::Added { rows: 1, held: 1 }),
            "aged out, yet still refused as a conflict"
        );
        assert_eq!(loaded(&w).value_at(0, 0), Value::text("z"));
    }

    /// A refused batch moves the clock all the same: the clock is the latest time given, and
    /// what a later batch is held from, whether or not the window took the batch that set it.
    #[test]
    fn a_refused_batch_moves_the_clock_all_the_same() {
        let w = PushWindow::new("orders", columns(), 1, Duration::from_secs(60));
        assert_eq!(w.clock(), None);
        w.append("b1", rows(&[("a", 1.0)]), at(110)).unwrap();
        assert_eq!(w.clock(), Some(at(110)));
        assert!(matches!(
            w.append("b2", rows(&[("b", 2.0)]), at(120)),
            Err(PushRefused::OverCap { .. })
        ));
        assert_eq!(w.clock(), Some(at(120)));
        assert_eq!(w.held(), 1);
    }

    /// The window's clock never runs back. A batch stamped before one already given is taken as
    /// arriving with it — so it is held as long as that one, never longer — and leaves with it.
    #[test]
    fn a_batch_stamped_late_arrives_with_the_newest_and_leaves_with_it() {
        let w = PushWindow::new("orders", columns(), 100, Duration::from_secs(60));
        w.append("b50", rows(&[("a", 1.0)]), at(50)).unwrap();
        w.append("b0", rows(&[("b", 2.0)]), at(0)).unwrap();
        // Seventy is within sixty of fifty, when both arrived.
        w.append("b70", rows(&[("c", 3.0)]), at(70)).unwrap();
        assert_eq!(w.held(), 3);
        // A hundred and eleven is not: both leave together, the late one with the one before it.
        assert_eq!(
            w.append("b111", rows(&[("d", 4.0)]), at(111)),
            Ok(Appended::Added { rows: 1, held: 2 })
        );
        let frame = loaded(&w);
        assert_eq!(
            (frame.value_at(0, 0), frame.value_at(1, 0)),
            (Value::text("c"), Value::text("d"))
        );
        // And a batch stamped before everything the window holds is held from the newest on.
        w.append("early", rows(&[("e", 5.0)]), at(1)).unwrap();
        assert_eq!(
            w.append("x", rows(&[("f", 6.0)]), at(170))
                .map(|_| w.held()),
            Ok(3)
        );
        assert_eq!(
            w.append("y", rows(&[("g", 7.0)]), at(172))
                .map(|_| w.held()),
            Ok(2)
        );
    }

    /// An empty batch holds nothing, so it is not held: sent any number of times, under any
    /// number of ids, the window stays as it was and — with nothing aging out as it arrives —
    /// its version does not move.
    #[test]
    fn empty_batches_are_acknowledged_and_never_held() {
        let w = window();
        w.append("b1", rows(&[("a", 1.0)]), at(0)).unwrap();
        let before = w.version().unwrap();
        for i in 0..1_000 {
            assert_eq!(
                w.append(&format!("empty-{i}"), rows(&[]), at(1)),
                Ok(Appended::Added { rows: 0, held: 1 })
            );
        }
        assert_eq!(w.version().unwrap(), before);
        assert_eq!(w.state().batches.len(), 1);
        // Its id is not remembered: rows under it later are new rows, and are taken.
        assert_eq!(
            w.append("empty-0", rows(&[("b", 2.0)]), at(2)),
            Ok(Appended::Added { rows: 1, held: 2 })
        );
    }

    /// Two windows never report the same version, so a window made anew — a manifest compiled
    /// again — is never taken for the one it replaced, even before either holds a row.
    #[test]
    fn no_two_windows_share_a_version() {
        assert_ne!(window().version().unwrap(), window().version().unwrap());
    }

    #[test]
    fn a_batch_of_another_shape_is_refused_naming_both() {
        let w = window();
        let other: Arc<dyn Frame> =
            Arc::new(Table::new(vec![Column::int("amount", vec![Some(1)])]).unwrap());
        let refused = w.append("b1", other, at(0)).unwrap_err();
        assert_eq!(
            refused.to_string(),
            "`orders` declares region: text, amount: float, and the batch has amount: int"
        );
        assert_eq!(w.held(), 0);
    }
}
