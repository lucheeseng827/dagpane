//! Who viewed which app, a minute at a time: the count a hosted plane bills viewer-hours from.
//!
//! A hosting process that is given a [`Usage`] watches every connection it upgrades for as long
//! as the connection lives, and [`report`] hands its sink one [`Report`] for each minute that
//! has ended: each app that somebody viewed in that minute, and **how many distinct viewers**
//! did. Summed over a period that is viewer-minutes; sixty of them are a viewer-hour. Nothing
//! here is a price, and nothing counts what the engine did for a viewer — a recompute is never
//! metered.
//!
//! **Who one viewer is.** A signed-in viewer is their token's subject, and so is an embedded
//! viewer whose token carries a `sub`; the two are never the same viewer, even with the same
//! subject, because two issuers name people in two spaces. A viewer with no subject — an embed
//! token without a `sub`, or a process with no front door — is the connection itself: each one
//! counts on its own. So two tabs of one signed-in person are one viewer, and two tabs on an
//! anonymous embed are two.
//!
//! **Which minute a count is in is the wall clock's, not the reporter's.** Every connection that
//! opens or closes first closes the minutes the clock has passed since the last one did, so each
//! minute's count is fixed by what happened in it, however late [`report`] wakes to hand it on —
//! a late wake hands on each minute it missed, under its own number, never two minutes as one.
//!
//! **What it holds.** For each app being viewed, who is connected now and who has been during
//! the current minute, and the reports of minutes ended and not yet handed on — never a row per
//! session, and nothing about what anybody did. An app nobody is viewing is forgotten when its
//! minute closes. At most [`KEPT`] minutes wait to be handed on; past that the oldest is let go.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

/// How many ended minutes' reports a [`Usage`] keeps for [`Usage::take`]: a day's. A process
/// whose reports nobody takes for longer lets the oldest go — viewing nobody is billed for, never
/// memory without bound.
pub const KEPT: usize = 1440;

/// What viewers are being counted for: see the module docs.
#[derive(Debug)]
pub struct Usage {
    state: Mutex<State>,
    /// The next connection number, for viewers counted one connection at a time.
    connections: AtomicU64,
    /// What time it is. The wall clock, except in this module's tests.
    clock: fn() -> SystemTime,
}

impl Default for Usage {
    fn default() -> Usage {
        Usage::new()
    }
}

#[derive(Debug, Default)]
struct State {
    /// The minute being counted, once anything has been.
    minute: Option<u64>,
    apps: HashMap<String, Watched>,
    /// The reports of minutes ended, oldest first, not yet taken.
    ended: VecDeque<Report>,
}

/// One app's viewers: who is connected, and who has been during the current minute.
#[derive(Debug, Default)]
struct Watched {
    /// Each viewer connected now, and how many connections they have open.
    open: HashMap<Viewer, u32>,
    /// Each viewer connected at any moment of the current minute.
    minute: HashSet<Viewer>,
}

/// One viewer, as [`Usage`] counts them.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Viewer {
    /// A signed-in viewer's subject.
    Signed(String),
    /// An embed token's `sub`.
    Embedded(String),
    /// A connection with no subject, by its number.
    Connection(u64),
}

/// Who a connection is viewing as, before it is counted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Who {
    /// Signed in, as this subject.
    Signed(String),
    /// Through an embed token with this `sub`.
    Embedded(String),
    /// Nobody in particular: the connection is the viewer.
    Anonymous,
}

impl Who {
    /// A subject, or nobody when it is empty: an empty subject names no one.
    pub(crate) fn signed(subject: &str) -> Who {
        if subject.is_empty() {
            Who::Anonymous
        } else {
            Who::Signed(subject.to_string())
        }
    }

    /// An embed token's `sub`, or nobody when it gave none.
    pub(crate) fn embedded(sub: &str) -> Who {
        if sub.is_empty() {
            Who::Anonymous
        } else {
            Who::Embedded(sub.to_string())
        }
    }
}

/// One app's count for one minute.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Viewed {
    /// The name the app was opened at: the `Host` the viewers asked for.
    pub app: String,
    /// How many distinct viewers had it open at some moment in the minute.
    pub viewers: u64,
}

/// What one minute's viewing came to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Which minute: whole minutes since the Unix epoch, so the minute that began at
    /// `minute * 60` seconds.
    pub minute: u64,
    /// Each app somebody viewed in it, by name.
    pub apps: Vec<Viewed>,
}

/// Where [`report`] hands each minute's [`Report`].
///
/// Called on the serving runtime, so it must not block: a sink that sends a report anywhere
/// queues it and sends it from somewhere else. A report it loses is viewing nobody is billed for;
/// a report it delivers twice is for the receiver to recognise — the minute and the sender name
/// it.
pub trait UsageSink: Send + Sync {
    /// Take one minute's report.
    fn deliver(&self, report: Report);
}

/// A connection being counted: it stops being counted when this is dropped.
#[derive(Debug)]
pub(crate) struct Watch {
    usage: Arc<Usage>,
    app: String,
    viewer: Viewer,
}

impl Drop for Watch {
    fn drop(&mut self) {
        let at = minute_of((self.usage.clock)());
        let mut state = self.usage.lock();
        // Closed first: the minutes this viewer was connected through are counted with them in.
        state.roll(at);
        if let Some(watched) = state.apps.get_mut(&self.app) {
            if let Some(open) = watched.open.get_mut(&self.viewer) {
                *open = open.saturating_sub(1);
                if *open == 0 {
                    watched.open.remove(&self.viewer);
                }
            }
        }
    }
}

/// Each app's count, by name, of the viewers `of` picks out of it: those connected at some
/// moment of a minute, or those connected now.
fn counts(apps: &HashMap<String, Watched>, of: impl Fn(&Watched) -> usize) -> Vec<Viewed> {
    let mut viewed: Vec<Viewed> = apps
        .iter()
        .map(|(app, watched)| Viewed {
            app: app.clone(),
            viewers: of(watched) as u64,
        })
        .filter(|viewed| viewed.viewers > 0)
        .collect();
    viewed.sort_by(|a, b| a.app.cmp(&b.app));
    viewed
}

impl State {
    /// Close every minute before `now`: the one being counted with whoever was connected at some
    /// moment of it, and each one wholly after it with whoever is connected still — nobody came
    /// or went in those, or that would have closed them. Then count `now` from whoever is
    /// connected. A clock that went back closes nothing: its minute is counted as the current.
    fn roll(&mut self, now: u64) {
        let Some(minute) = self.minute else {
            self.minute = Some(now);
            return;
        };
        if now <= minute {
            return;
        }
        let ended = counts(&self.apps, |watched| watched.minute.len());
        if !ended.is_empty() {
            self.ended.push_back(Report {
                minute,
                apps: ended,
            });
        }
        let still = counts(&self.apps, |watched| watched.open.len());
        if !still.is_empty() {
            // Only the last of them that can be kept are made at all.
            let first = (minute + 1).max(now.saturating_sub(KEPT as u64));
            for quiet in first..now {
                self.ended.push_back(Report {
                    minute: quiet,
                    apps: still.clone(),
                });
            }
        }
        while self.ended.len() > KEPT {
            self.ended.pop_front();
        }
        self.apps.retain(|_, watched| !watched.open.is_empty());
        for watched in self.apps.values_mut() {
            watched.minute = watched.open.keys().cloned().collect();
        }
        self.minute = Some(now);
    }
}

impl Usage {
    /// Nothing counted yet, by the wall clock.
    pub fn new() -> Usage {
        Usage::with_clock(SystemTime::now)
    }

    fn with_clock(clock: fn() -> SystemTime) -> Usage {
        Usage {
            state: Mutex::new(State::default()),
            connections: AtomicU64::new(0),
            clock,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Count `who` as viewing `app` from now until the returned watch is dropped.
    pub(crate) fn watch(self: &Arc<Self>, app: &str, who: Who) -> Watch {
        let viewer = match who {
            Who::Signed(subject) => Viewer::Signed(subject),
            Who::Embedded(sub) => Viewer::Embedded(sub),
            Who::Anonymous => Viewer::Connection(self.connections.fetch_add(1, Ordering::Relaxed)),
        };
        let at = minute_of((self.clock)());
        let mut state = self.lock();
        state.roll(at);
        let watched = state.apps.entry(app.to_string()).or_default();
        *watched.open.entry(viewer.clone()).or_insert(0) += 1;
        watched.minute.insert(viewer.clone());
        Watch {
            usage: Arc::clone(self),
            app: app.to_string(),
            viewer,
        }
    }

    /// The report of every minute that has ended by now and was not taken before, oldest first,
    /// each under its own minute. A minute in which nobody viewed anything has none.
    pub fn take(&self) -> Vec<Report> {
        self.take_at((self.clock)())
    }

    /// [`Usage::take`], as if it were `at`: every minute before `at`'s is ended. For a caller
    /// that must not wait for the wall clock to pass a minute — a test, most often. Counting goes
    /// on in `at`'s minute until the clock reaches a later one.
    pub fn take_at(&self, at: SystemTime) -> Vec<Report> {
        let mut state = self.lock();
        state.roll(minute_of(at));
        state.ended.drain(..).collect()
    }
}

/// The minute `at` falls in, as whole minutes since the epoch.
fn minute_of(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() / 60)
}

/// How long from `at` until the next minute begins.
fn until_next_minute(at: SystemTime) -> Duration {
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    let into = Duration::from_millis(u64::try_from(since.as_millis() % 60_000).unwrap_or(0));
    Duration::from_secs(60).saturating_sub(into)
}

/// Hand `sink` the [`Report`] of each minute as it ends, for as long as this runs: woken at each
/// minute's start, it hands on every ended minute it has not, each under its own number, so one
/// that wakes late hands on two separate minutes rather than one merged. A minute in which nobody
/// viewed anything is not reported.
///
/// Run it on the runtime the connections are served on, and stop it by dropping the task; the
/// minute under way when it stops is not reported.
pub async fn report(usage: Arc<Usage>, sink: Arc<dyn UsageSink>) {
    loop {
        tokio::time::sleep(until_next_minute((usage.clock)())).await;
        for report in usage.take() {
            sink.deliver(report);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        /// The time the tests' clock reads, in seconds since the epoch: per test thread, so
        /// tests running at once never move each other's clock.
        static NOW: Cell<u64> = const { Cell::new(0) };
    }

    fn clock() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(NOW.with(Cell::get))
    }

    /// A usage on the test clock, at the start of minute `minute`.
    fn at_minute(minute: u64) -> Arc<Usage> {
        set(minute, 0);
        Arc::new(Usage::with_clock(clock))
    }

    fn set(minute: u64, second: u64) {
        NOW.with(|now| now.set(minute * 60 + second));
    }

    fn counts(reports: Vec<Report>) -> Vec<(u64, Vec<(String, u64)>)> {
        reports
            .into_iter()
            .map(|r| {
                (
                    r.minute,
                    r.apps.into_iter().map(|v| (v.app, v.viewers)).collect(),
                )
            })
            .collect()
    }

    fn one(app: &str, viewers: u64) -> Vec<(String, u64)> {
        vec![(app.to_string(), viewers)]
    }

    #[test]
    fn one_subject_is_one_viewer_however_many_connections_it_holds() {
        let usage = at_minute(100);
        let _a = usage.watch("sales.example", Who::signed("alice"));
        let _b = usage.watch("sales.example", Who::signed("alice"));
        let _c = usage.watch("sales.example", Who::signed("bob"));
        set(101, 0);
        assert_eq!(counts(usage.take()), [(100, one("sales.example", 2))]);
    }

    #[test]
    fn a_viewer_with_no_subject_is_each_connection() {
        let usage = at_minute(100);
        let _a = usage.watch("sales.example", Who::embedded(""));
        let _b = usage.watch("sales.example", Who::embedded(""));
        let _c = usage.watch("sales.example", Who::signed(""));
        set(101, 0);
        assert_eq!(counts(usage.take()), [(100, one("sales.example", 3))]);
    }

    #[test]
    fn a_signed_in_subject_and_an_embed_sub_of_the_same_name_are_two_viewers() {
        let usage = at_minute(100);
        let _a = usage.watch("sales.example", Who::signed("alice"));
        let _b = usage.watch("sales.example", Who::embedded("alice"));
        set(101, 0);
        assert_eq!(counts(usage.take()), [(100, one("sales.example", 2))]);
    }

    #[test]
    fn a_minute_not_ended_is_not_reported() {
        let usage = at_minute(100);
        let _a = usage.watch("sales.example", Who::signed("alice"));
        set(100, 59);
        assert!(usage.take().is_empty());
        set(101, 0);
        assert_eq!(counts(usage.take()), [(100, one("sales.example", 1))]);
        // Taken once: not again.
        assert!(usage.take().is_empty());
    }

    #[test]
    fn a_viewer_who_left_in_the_minute_is_counted_in_it_and_not_after() {
        let usage = at_minute(100);
        let stays = usage.watch("sales.example", Who::signed("alice"));
        drop(usage.watch("sales.example", Who::signed("bob")));
        drop(usage.watch("ops.example", Who::signed("carol")));
        set(101, 0);
        assert_eq!(
            counts(usage.take()),
            [(
                100,
                vec![
                    ("ops.example".to_string(), 1),
                    ("sales.example".to_string(), 2)
                ]
            )]
        );
        set(101, 30);
        drop(stays);
        set(102, 0);
        // Still counted in the minute it left in, and the app nobody views is gone after it.
        assert_eq!(counts(usage.take()), [(101, one("sales.example", 1))]);
        set(103, 0);
        assert!(usage.take().is_empty());
        assert!(usage.lock().apps.is_empty(), "nothing is kept");
    }

    #[test]
    fn a_late_take_hands_on_each_minute_it_missed_under_its_own_number() {
        let usage = at_minute(100);
        let _alice = usage.watch("sales.example", Who::signed("alice"));
        set(101, 10);
        let bob = usage.watch("sales.example", Who::signed("bob"));
        set(101, 50);
        drop(bob);
        // Nobody took minute 100 or 101; four minutes later, each is its own, and the quiet
        // minutes between count whoever stayed connected through them.
        set(104, 5);
        assert_eq!(
            counts(usage.take()),
            [
                (100, one("sales.example", 1)),
                (101, one("sales.example", 2)),
                (102, one("sales.example", 1)),
                (103, one("sales.example", 1)),
            ]
        );
    }

    #[test]
    fn viewing_across_a_month_is_reported_in_the_minutes_it_happened() {
        // 2026-10-31T23:59Z and the minute after, 2026-11-01T00:00Z.
        let october_last = 1_793_491_200 / 60 - 1;
        let usage = at_minute(october_last);
        let _alice = usage.watch("sales.example", Who::signed("alice"));
        set(october_last + 2, 30);
        let minutes: Vec<u64> = usage.take().iter().map(|r| r.minute).collect();
        assert_eq!(minutes, [october_last, october_last + 1]);
    }

    #[test]
    fn at_most_a_day_of_minutes_waits_to_be_taken() {
        let usage = at_minute(100);
        let _alice = usage.watch("sales.example", Who::signed("alice"));
        set(100 + 3 * KEPT as u64, 0);
        let reports = usage.take();
        assert_eq!(reports.len(), KEPT);
        assert_eq!(
            reports.last().unwrap().minute,
            100 + 3 * KEPT as u64 - 1,
            "the newest are the ones kept"
        );
    }

    #[test]
    fn a_report_names_the_minute_that_just_ended() {
        let at = UNIX_EPOCH + Duration::from_millis(29_000_000 * 60_000 + 1_500);
        assert_eq!(minute_of(at), 29_000_000);
        assert_eq!(until_next_minute(at), Duration::from_millis(58_500));
        assert_eq!(
            until_next_minute(UNIX_EPOCH + Duration::from_secs(120)),
            Duration::from_secs(60)
        );
    }
}
