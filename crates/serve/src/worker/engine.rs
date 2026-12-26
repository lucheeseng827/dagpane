//! What a worker knows, and what it does next: the whole of a worker but for the waiting.
//!
//! Nothing here blocks. [`Engine::start`] hands out what is due, as [`Job`]s for threads that may;
//! [`Engine::finished`] takes in what came of one; [`Engine::wait`] says how long nothing will be
//! due. So a worker can be run by a loop that sleeps, and by a test that runs its jobs in whatever
//! order, late or never, under a clock that jumps.
//!
//! It is asked under a lock, by the loop and by every probe, and holds that lock for no longer
//! than it takes to think.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use dagpane_app::declared;
use dagpane_app::snapshot::{
    utc, SnapshotFile, SourceKey, Status, StoreError, WorkerId, WorkerSet,
};
use dagpane_app::{FailureReason, SourceError};
use dagpane_core::ColumnType;

use super::counts::Counts;
use super::jobs::{
    named, unfinished, Beaten, Came, Common, Hold, Job, Keep, Loaded, Pull, Pulled, Settled,
    Surveyed,
};
use super::roster::{Manifests, Problem, Roster, Sourced};
use super::rules::{self, Due};
use crate::metrics::Check;

mod report;

/// How many requests to the store are under way at once, beside the ones pulls make. A worker that
/// takes over four hundred sources lists four hundred directories.
const STORE_JOBS: usize = 8;

/// How many times `--once` reads a source that somebody else keeps publishing meanwhile.
///
/// After the last of them it is content with the rows that are there, which are not older than the
/// run. The first to get in between may have read them before it began. One that publishes over
/// those has seen them there before it read its own, or [`Settled::Overtaken`] is what it gets.
const TRIES_ONCE: u32 = 3;

/// A line for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Line {
    /// What a worker did: standard output.
    Did(String),
    /// What somebody may have to do something about: standard error.
    Trouble(String),
}

/// Which job it was, for [`Engine::finished`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Ticket {
    Beat,
    Look,
    /// Of the source held under `serial`, when `pulls` had come back from it.
    Survey {
        key: SourceKey,
        serial: u64,
    },
    Keep {
        key: SourceKey,
        serial: u64,
        pulls: u64,
        hung: bool,
    },
    Pull {
        id: u64,
        key: SourceKey,
        serial: u64,
    },
}

/// A source that is this worker's now.
#[derive(Debug)]
struct Holding {
    sourced: Arc<Sourced>,
    /// Which taking of it this is. What comes of a job for an earlier one is nobody's.
    serial: u64,
    hold: Arc<Hold>,
    alone: Arc<Mutex<()>>,
    /// Whether its directory has been looked over since it was taken: until then nothing is known
    /// of it, and nothing said.
    known: bool,
    /// What its status says, as last read or written here.
    status: Option<Status>,
    /// The file the status names, when that is not there.
    missing: Option<SnapshotFile>,
    loaded: Option<Loaded>,
    /// When the status was last written by this worker.
    written: Option<u64>,
    /// When the last check that succeeded began.
    checked: Option<u64>,
    /// When it is read next. `None` for one that is read once, and has been.
    due: Option<Due>,
    survey: Due,
    keep: Due,
    /// Whether a survey or a keep is under way.
    busy: bool,
    /// The read under way.
    pulling: Option<u64>,
    /// How many have come back.
    pulls: u64,
    /// The read under way has gone on for so long that it is not going to end, and whether the
    /// status says so yet.
    hung: Option<bool>,
    /// Whether its read has been due for longer than a reader allows, and has not come back since.
    late: bool,
    /// Failures of the origin in a row, and reads in a row that the store kept from being
    /// published.
    failures: u32,
    unpublished: u32,
    columns: Option<Vec<(String, ColumnType)>>,
    undeclared: Vec<String>,
}

impl Holding {
    /// Whether whoever reads its snapshot would find one.
    fn has_rows(&self) -> bool {
        named(self.status.as_ref()).is_some_and(|file| Some(file) != self.missing)
    }

    fn read_unix_ms(&self) -> Option<u64> {
        Some(self.status.as_ref()?.snapshot.as_ref()?.read_unix_ms)
    }

    /// When it was last checked without failing, by this worker or the one before it.
    fn last_checked(&self) -> Option<u64> {
        let said = self.status.as_ref().and_then(Status::checked);
        said.max(self.checked)
    }

    fn is_failing(&self) -> bool {
        self.hung.is_some()
            || self.failures > 0
            || self.status.as_ref().is_some_and(|s| s.failing.is_some())
    }

    /// What its readers have while it fails, for the end of a line.
    fn meanwhile(&self) -> String {
        match self.read_unix_ms().filter(|_| self.has_rows()) {
            Some(at) => format!("its readers keep the rows of {}", utc(at)),
            None => "it has no rows in the store yet".to_string(),
        }
    }
}

/// A read under way, whether or not its source is still held.
#[derive(Debug)]
struct Running {
    began: u64,
    /// How long it may take before it is taken not to end, and no longer counted against how many
    /// may run at once.
    allowance: u64,
}

impl Running {
    fn hangs(&self, now: u64) -> bool {
        now.saturating_sub(self.began) > self.allowance
    }
}

/// The last heartbeat that got through.
#[derive(Clone, Copy, Debug)]
struct Heard {
    /// When it began, by this process's clock.
    began: u64,
    /// When the store dated it.
    own: u64,
}

pub(super) struct Engine {
    common: Common,
    counts: Arc<Counts>,
    manifests: Arc<Mutex<Manifests>>,
    /// How many origins are read at once.
    parallel: usize,
    roster: Roster,
    /// The set of the last heartbeat written, or tried.
    set: Option<WorkerSet>,
    heard: Option<Heard>,
    beat: Due,
    beating: bool,
    /// The workers of the set that are there, this one included. Empty while this one is not.
    live: Vec<WorkerId>,
    held: BTreeMap<SourceKey, Holding>,
    /// The sources held elsewhere that have a snapshot in the store.
    with_rows: BTreeSet<SourceKey>,
    look: bool,
    looking: bool,
    running: BTreeMap<u64, Running>,
    /// What the next pull and the next holding are numbered.
    next: u64,
    stopping: bool,
    /// The kind of failure of the store last spoken of, until everything goes well for a while.
    trouble: Option<std::mem::Discriminant<StoreError>>,
    /// Whether the store has failed at anything since the last heartbeat that got through.
    troubled: bool,
    /// What the last line about the worker as a whole said.
    said: Option<(usize, usize, usize)>,
    /// Under `--once`, what came of each source, and how many times it was read.
    came: BTreeMap<SourceKey, Result<(), ()>>,
    tries: BTreeMap<SourceKey, u32>,
    lines: Vec<Line>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("me", &self.common.me)
            .field("live", &self.live)
            .field("held", &self.held.keys())
            .finish_non_exhaustive()
    }
}

impl Engine {
    pub(super) fn new(
        common: Common,
        counts: Arc<Counts>,
        manifests: Manifests,
        parallel: usize,
    ) -> Engine {
        let now = common.now();
        let once = common.once;
        let roster = manifests.roster();
        let mut engine = Engine {
            common,
            counts,
            manifests: Arc::new(Mutex::new(manifests)),
            parallel: parallel.max(1),
            // Taken in below, as any that comes later is.
            roster: Roster {
                sources: BTreeMap::new(),
                problems: BTreeMap::new(),
                skipped: BTreeSet::new(),
                ..roster.clone()
            },
            set: None,
            heard: None,
            beat: Due::after(now, 0),
            beating: false,
            live: Vec::new(),
            held: BTreeMap::new(),
            with_rows: BTreeSet::new(),
            look: false,
            looking: false,
            running: BTreeMap::new(),
            next: 0,
            stopping: false,
            trouble: None,
            troubled: false,
            said: None,
            came: BTreeMap::new(),
            tries: BTreeMap::new(),
            lines: Vec::new(),
        };
        engine.take_in(roster, now);
        if once {
            engine.share_out(now);
        }
        engine
    }

    pub(super) fn common(&self) -> &Common {
        &self.common
    }

    #[cfg(test)]
    pub(super) fn rename(&mut self, id: WorkerId) {
        self.common.me = id;
    }

    /// Be told the time by `clock` from now on, as a machine that slept is.
    #[cfg(test)]
    pub(super) fn set_clock(&mut self, clock: dagpane_app::snapshot::Clock) {
        self.common.clock = clock;
    }

    pub(super) fn roster(&self) -> &Roster {
        &self.roster
    }

    /// The lines nobody has printed yet.
    pub(super) fn lines(&mut self) -> Vec<Line> {
        std::mem::take(&mut self.lines)
    }

    fn did(&mut self, line: String) {
        self.lines.push(Line::Did(line));
    }

    fn trouble(&mut self, line: String) {
        self.lines.push(Line::Trouble(line));
    }

    fn number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    // ── what is due ───────────────────────────────────────────────────────────────────────

    /// Everything to do now. Each is run on a thread of its own and handed to
    /// [`Engine::finished`] with its ticket.
    pub(super) fn start(&mut self, now: u64) -> Vec<(Ticket, Job)> {
        self.settle_clock(now);
        self.fence(now);
        let mut jobs = Vec::new();
        self.start_beat(now, &mut jobs);
        if !self.stopping {
            self.start_look(&mut jobs);
            self.start_surveys(now, &mut jobs);
        }
        self.start_keeps(now, &mut jobs);
        if !self.stopping {
            self.start_pulls(now, &mut jobs);
        }
        jobs
    }

    /// A clock that has been set back takes no wait with it.
    fn settle_clock(&mut self, now: u64) {
        self.beat.hold(now);
        for holding in self.held.values_mut() {
            holding.survey.hold(now);
            holding.keep.hold(now);
            if let Some(due) = &mut holding.due {
                due.hold(now);
            }
        }
        for running in self.running.values_mut() {
            running.began = running.began.min(now);
        }
        if let Some(heard) = &mut self.heard {
            if heard.began > now {
                heard.began = now;
                self.common.heard.store(now, Ordering::Release);
            }
        }
    }

    /// Give everything up if the others have: a worker that was paused, or cut off from the store,
    /// has had its sources taken over by now, and they are not its to write for.
    fn fence(&mut self, now: u64) {
        let Some(heard) = self.heard else { return };
        if rules::lost(heard.began, now) {
            self.give_up(&format!(
                "no heartbeat of this worker has reached the store for {} s",
                (now - heard.began) / 1000
            ));
        }
    }

    fn give_up(&mut self, why: &str) {
        let held = self.held.len();
        self.heard = None;
        self.live.clear();
        self.let_go_of_all();
        self.said = None;
        self.trouble(format!(
            "dagpane: {why}, so the others have taken it for gone; it lets go of its {held} \
             source(s) and starts again with the next heartbeat"
        ));
    }

    fn start_beat(&mut self, now: u64, jobs: &mut Vec<(Ticket, Job)>) {
        if self.common.once || self.beating || !self.beat.is_due(now) {
            return;
        }
        self.beating = true;
        self.beat = Due::after(now, rules::BEAT);
        let job = Job::Beat {
            manifests: Arc::clone(&self.manifests),
            set: self.set.clone(),
        };
        jobs.push((Ticket::Beat, job));
    }

    fn start_look(&mut self, jobs: &mut Vec<(Ticket, Job)>) {
        if !self.look || self.looking || self.heard.is_none() {
            return;
        }
        self.look = false;
        let keys: Vec<SourceKey> = self
            .roster
            .sources
            .keys()
            .filter(|key| !self.held.contains_key(*key) && !self.with_rows.contains(*key))
            .cloned()
            .collect();
        if !keys.is_empty() {
            self.looking = true;
            jobs.push((Ticket::Look, Job::Look(keys)));
        }
    }

    fn start_surveys(&mut self, now: u64, jobs: &mut Vec<(Ticket, Job)>) {
        let mut room = self.room();
        let beat = self.heard.map(|heard| heard.own);
        for (key, holding) in &mut self.held {
            if room == 0 {
                break;
            }
            // Not beside a read, whose file and status it could come between.
            if holding.busy || holding.pulling.is_some() || !holding.survey.is_due(now) {
                continue;
            }
            room -= 1;
            holding.busy = true;
            let ticket = Ticket::Survey {
                key: key.clone(),
                serial: holding.serial,
            };
            let job = Job::Survey {
                source: Arc::clone(&holding.sourced),
                hold: Arc::clone(&holding.hold),
                beat,
            };
            jobs.push((ticket, job));
        }
    }

    fn start_keeps(&mut self, now: u64, jobs: &mut Vec<(Ticket, Job)>) {
        self.find_hung(now);
        self.find_late(now);
        let mut room = self.room();
        for (key, holding) in &mut self.held {
            if room == 0 {
                break;
            }
            if !holding.known || holding.busy || !holding.keep.is_due(now) {
                continue;
            }
            // Under `--once` there is no promise to keep, and a read that hangs has nobody left to
            // say so but this.
            if holding.hung == Some(true) || (self.common.once && holding.hung.is_none()) {
                continue;
            }
            // This worker is there, and the source is not being read: what a reader was promised
            // is that it would be.
            if holding.late && holding.hung.is_none() {
                continue;
            }
            room -= 1;
            holding.busy = true;
            let began = holding.pulling.and_then(|id| self.running.get(&id));
            let hung_since = began.filter(|_| holding.hung.is_some()).map(|r| r.began);
            let ticket = Ticket::Keep {
                key: key.clone(),
                serial: holding.serial,
                pulls: holding.pulls,
                hung: hung_since.is_some(),
            };
            let job = Job::Keep(Keep {
                source: Arc::clone(&holding.sourced),
                hold: Arc::clone(&holding.hold),
                alone: Arc::clone(&holding.alone),
                began_with: named(holding.status.as_ref()),
                checked: holding.checked.unwrap_or(0),
                written: holding.written,
                hung_since,
            });
            jobs.push((ticket, job));
        }
    }

    /// Notice the reads that have gone on for so long that they are not going to end, once each.
    fn find_hung(&mut self, now: u64) {
        let mut lines = Vec::new();
        for holding in self.held.values_mut() {
            let running = holding.pulling.and_then(|id| self.running.get(&id));
            let Some(running) = running.filter(|r| r.hangs(now) && holding.hung.is_none()) else {
                continue;
            };
            holding.hung = Some(false);
            holding.keep = Due::after(now, 0);
            let error = unfinished(&holding.sourced, running.began);
            // One line per spell of failing, whichever way it began.
            if holding.failures == 0 {
                lines.push(Line::Trouble(failed(holding, &error)));
            }
            if self.common.once {
                self.came.insert(holding.sourced.key.clone(), Err(()));
            }
        }
        self.lines.append(&mut lines);
    }

    /// Notice the sources whose turn to be read does not come, because the ones before them take
    /// longer than there is time for. One line when that begins.
    fn find_late(&mut self, now: u64) {
        if self.common.once || self.stopping {
            return;
        }
        let was = self.held.values().any(|holding| holding.late);
        for holding in self.held.values_mut() {
            let due = holding.due.filter(|_| holding.pulling.is_none());
            let allowance = rules::allowance(holding.sourced.every());
            if due.is_some_and(|due| now.saturating_sub(due.at()) > allowance) {
                holding.late = true;
            }
        }
        let Some(first) = self.held.values().find(|holding| holding.late && !was) else {
            return;
        };
        let line = format!(
            "dagpane: {} — due since {} and not read yet: the sources this worker holds take \
             longer to read, {} at once, than they may; {}. Raise `--parallel`, add a worker, or \
             read them less often",
            first.sourced,
            utc(first.due.map_or(now, Due::at)),
            self.parallel,
            first.meanwhile()
        );
        self.trouble(line);
    }

    fn start_pulls(&mut self, now: u64, jobs: &mut Vec<(Ticket, Job)>) {
        let taken = self.running.values().filter(|r| !r.hangs(now)).count();
        let mut due: Vec<(Due, SourceKey)> = self
            .held
            .iter()
            .filter(|(_, h)| h.known && !h.busy && h.pulling.is_none())
            .filter_map(|(key, h)| Some((h.due?, key.clone())))
            .filter(|(due, _)| due.is_due(now))
            .collect();
        // The one that has waited longest first, so that a slow origin delays the others and
        // never starves one.
        due.sort_by_key(|(due, _)| due.at());
        for (_, key) in due.into_iter().take(self.parallel.saturating_sub(taken)) {
            let id = self.number();
            let Some(holding) = self.held.get_mut(&key) else {
                continue;
            };
            holding.pulling = Some(id);
            self.running.insert(
                id,
                Running {
                    began: now,
                    allowance: rules::allowance(holding.sourced.every()),
                },
            );
            let ticket = Ticket::Pull {
                id,
                key,
                serial: holding.serial,
            };
            let job = Job::Pull(Pull {
                source: Arc::clone(&holding.sourced),
                hold: Arc::clone(&holding.hold),
                alone: Arc::clone(&holding.alone),
                loaded: holding.loaded,
                missing: holding.missing,
                written: holding.written,
            });
            jobs.push((ticket, job));
        }
    }

    fn room(&self) -> usize {
        STORE_JOBS.saturating_sub(self.held.values().filter(|h| h.busy).count())
    }

    /// How long until something is due that is not under way, in milliseconds. Never longer than a
    /// heartbeat, so a clock that jumps is noticed.
    pub(super) fn wait(&self, now: u64) -> u64 {
        let mut wait = rules::BEAT;
        // What is due already and was not started waits for something that is running, and
        // whatever finishes wakes the loop.
        let mut by = |until: u64| {
            if until > 0 {
                wait = wait.min(until);
            }
        };
        if !self.common.once && !self.beating {
            by(self.beat.wait_from(now));
        }
        if let Some(heard) = self.heard {
            by((heard.began + rules::LIVE + 1).saturating_sub(now));
        }
        let taken = self.running.values().filter(|r| !r.hangs(now)).count();
        for holding in self.held.values() {
            if let Some(r) = holding.pulling.and_then(|id| self.running.get(&id)) {
                if holding.hung.is_none() {
                    by((r.began + r.allowance + 1).saturating_sub(now));
                }
            }
            if holding.busy {
                continue;
            }
            let once_quiet = self.common.once && holding.hung.is_none();
            if holding.known && holding.hung != Some(true) && !once_quiet {
                by(holding.keep.wait_from(now));
            }
            if holding.pulling.is_some() || self.stopping {
                continue;
            }
            by(holding.survey.wait_from(now));
            if let Some(due) = holding
                .due
                .filter(|_| holding.known && taken < self.parallel)
            {
                by(due.wait_from(now));
            }
        }
        wait
    }

    // ── what came of it ───────────────────────────────────────────────────────────────────

    /// Take in what came of a job.
    pub(super) fn finished(&mut self, ticket: Ticket, came: Came, now: u64) {
        match (ticket, came) {
            (Ticket::Beat, came) => {
                self.beating = false;
                match came {
                    Came::Beaten(beaten) => self.beaten(beaten, now),
                    _ => self.trouble(
                        "dagpane: a heartbeat of this worker failed inside it; it tries again"
                            .to_string(),
                    ),
                }
            }
            (Ticket::Look, came) => {
                self.looking = false;
                if let Came::Looked { with_rows, failed } = came {
                    self.with_rows.extend(with_rows);
                    if let Some(e) = failed {
                        self.store_failed(&e);
                    }
                }
            }
            (Ticket::Survey { key, serial }, came) => self.surveyed(&key, serial, came, now),
            (
                Ticket::Keep {
                    key,
                    serial,
                    pulls,
                    hung,
                },
                came,
            ) => self.kept(&key, serial, pulls, hung, came, now),
            (Ticket::Pull { id, key, serial }, came) => {
                self.running.remove(&id);
                match came {
                    Came::Pulled(pulled) => self.pulled(&key, serial, *pulled, now),
                    _ => self.broke(&key, serial, now),
                }
            }
        }
        self.sum_up();
    }

    fn beaten(&mut self, beaten: Beaten, now: u64) {
        if let Some(roster) = beaten.roster {
            self.set = Some(roster.set.clone());
            self.take_in(roster, now);
        }
        let seen = match beaten.seen {
            Ok(seen) => seen,
            Err(e) => {
                self.store_failed(&e);
                return;
            }
        };
        // So long on its way that it says nothing of now.
        if rules::lost(beaten.began, now) {
            return;
        }
        if let Some(last) = self.heard {
            if rules::was_given_up(last.own, seen.own) {
                let apart = (seen.own - last.own) / 1000;
                self.give_up(&format!(
                    "the last two heartbeats of this worker are {apart} s apart in the store"
                ));
            }
        }
        self.heard = Some(Heard {
            began: beaten.began,
            own: seen.own,
        });
        self.common.heard.store(beaten.began, Ordering::Release);
        self.live = seen.live;
        if !self.stopping {
            self.share_out(now);
            self.look = true;
        }
        if !self.troubled && self.trouble.take().is_some() {
            let store = self.common.store.describe();
            self.did(format!("dagpane: {store} answers again"));
        }
        self.troubled = false;
    }

    /// Take over what is this worker's, and let go of what is not.
    fn share_out(&mut self, now: u64) {
        let mine: Vec<SourceKey> = self
            .roster
            .sources
            .keys()
            .filter(|key| {
                self.common.once || rules::owner(key, &self.live) == Some(&self.common.me)
            })
            .cloned()
            .collect();
        let gone: Vec<SourceKey> = self
            .held
            .keys()
            .filter(|key| mine.binary_search(key).is_err())
            .cloned()
            .collect();
        for key in gone {
            self.let_go(&key);
        }
        for key in mine {
            if self.held.contains_key(&key) {
                continue;
            }
            let sourced = Arc::clone(&self.roster.sources[&key]);
            self.counts.published(&sourced.names, 0, 0);
            let holding = Holding {
                sourced,
                serial: self.number(),
                hold: Arc::default(),
                alone: Arc::default(),
                known: false,
                status: None,
                missing: None,
                loaded: None,
                written: None,
                checked: None,
                due: None,
                survey: Due::after(now, 0),
                keep: Due::after(now, 0),
                busy: false,
                pulling: None,
                pulls: 0,
                hung: None,
                late: false,
                failures: 0,
                unpublished: 0,
                columns: None,
                undeclared: Vec::new(),
            };
            self.held.insert(key, holding);
        }
    }

    fn let_go(&mut self, key: &SourceKey) {
        if let Some(holding) = self.held.remove(key) {
            holding.hold.let_go();
            if holding.has_rows() {
                self.with_rows.insert(key.clone());
            }
        }
    }

    pub(super) fn let_go_of_all(&mut self) {
        for key in self.held.keys().cloned().collect::<Vec<_>>() {
            self.let_go(&key);
        }
    }

    /// One line when the worker has more or fewer peers or sources than it last said, and none
    /// while its sources are still being found out about.
    fn sum_up(&mut self) {
        if self.common.once || self.heard.is_none() || self.stopping {
            return;
        }
        let now = (self.held.len(), self.roster.sources.len(), self.live.len());
        if self.said == Some(now) {
            return;
        }
        self.said = Some(now);
        let (held, all, live) = now;
        let others = match live.saturating_sub(1) {
            0 => "no other worker is here".to_string(),
            1 => "1 other worker has the rest".to_string(),
            n => format!("{n} other workers have the rest"),
        };
        self.did(format!(
            "dagpane: holding {held} of {all} source(s); {others}"
        ));
    }

    fn surveyed(&mut self, key: &SourceKey, serial: u64, came: Came, now: u64) {
        let once = self.common.once;
        let Some(holding) = self.held.get_mut(key).filter(|h| h.serial == serial) else {
            return;
        };
        holding.busy = false;
        let every = holding.sourced.every();
        let Surveyed { status, missing } = match came {
            Came::Surveyed(Ok(surveyed)) => surveyed,
            came => {
                holding.survey = Due::after(now, rules::store_wait(every));
                if once {
                    self.came.insert(key.clone(), Err(()));
                    holding.survey = Due::after(now, rules::SWEEP);
                }
                if let Came::Surveyed(Err(e)) = came {
                    self.store_failed(&e);
                }
                return;
            }
        };
        let first = !holding.known;
        let had_rows = holding.has_rows();
        let (sourced, from) = (Arc::clone(&holding.sourced), &holding.sourced.from);
        let line = status
            .as_ref()
            .filter(|status| first && status.from != *from)
            .map(|status| {
                format!(
                    "dagpane: {sourced} — published until now from {}, and by this worker from \
                     {from}",
                    status.from
                )
            });
        holding.known = true;
        holding.status = status;
        holding.missing = missing;
        holding.survey = Due::after(now, rules::SWEEP);
        if first {
            let checked = holding.status.as_ref().and_then(Status::checked);
            let wait = match once {
                true => 0,
                false => rules::first_wait(checked, holding.has_rows(), every, now),
            };
            holding.due = Some(Due::after(now, wait));
            let wait = match holding.status {
                Some(_) => rules::LOOK,
                None => rules::FIRST_WORD,
            };
            holding.keep = Due::after(now, wait);
        } else if had_rows && !holding.has_rows() {
            holding.due = Some(Due::after(now, 0));
        }
        if let Some(line) = line {
            self.trouble(line);
        }
    }

    fn kept(&mut self, key: &SourceKey, serial: u64, pulls: u64, hung: bool, came: Came, now: u64) {
        let once = self.common.once;
        let Some(holding) = self.held.get_mut(key).filter(|h| h.serial == serial) else {
            return;
        };
        holding.busy = false;
        let every = holding.sourced.every();
        holding.keep = Due::after(now, rules::LOOK);
        // A read has come back since, and what it found is newer than what this did; or is under
        // way, and will find out for itself.
        let stale = holding.pulls != pulls || holding.pulling.is_some();
        match came {
            Came::Kept(Settled::Stands { status, written }, missing) => {
                holding.written = written.or(holding.written);
                if hung && holding.pulls == pulls {
                    holding.hung = Some(true);
                }
                if !stale || (hung && holding.pulls == pulls) {
                    holding.status = Some(*status);
                }
                if !stale && missing.is_some() && missing != holding.missing {
                    holding.missing = missing;
                    holding.due = Some(Due::after(now, 0));
                }
            }
            // While a read is under way too, unless it has come back since: it finds out for itself
            // when it ends, and until then this worker would be keeping what is not there any more.
            Came::Kept(Settled::Overtaken(theirs), _) if holding.pulls == pulls => {
                // A run of `--once` promises nothing. Until this worker does again, no reader would
                // notice that it has died, so it does not leave that to its next look.
                if every.is_some() && theirs.expect_by_unix_ms.is_none() {
                    holding.keep = Due::after(now, 0);
                }
                holding.status = Some(*theirs);
            }
            Came::Kept(Settled::Emptied, _) if !stale => {
                holding.status = None;
                holding.due = Some(Due::after(now, 0));
            }
            Came::Kept(Settled::Failed(e), _) => {
                holding.keep = Due::after(now, rules::store_wait(every));
                if once && hung {
                    // The one thing left to do was to say so, and it cannot be said.
                    holding.hung = Some(true);
                }
                self.store_failed(&e);
            }
            _ => {}
        }
    }

    fn pulled(&mut self, key: &SourceKey, serial: u64, pulled: Pulled, now: u64) {
        let ours = self.held.get(key).filter(|h| h.serial == serial);
        // The origin was asked, whoever holds the source now.
        let sourced = ours.map(|h| Arc::clone(&h.sourced));
        if let Some((check, at)) = pulled.check {
            self.counts.pulled(pulled.took);
            if let Some(sourced) = sourced.or_else(|| self.roster.sources.get(key).cloned()) {
                for (app, source) in &sourced.names {
                    self.counts.sources().checked(app, source, check, at);
                }
            }
        }
        let once = self.common.once;
        let mut lines = Vec::new();
        let unpublished = pulled.is_unpublished();
        let Some(holding) = self.held.get_mut(key).filter(|h| h.serial == serial) else {
            return;
        };
        let every = holding.sourced.every();
        let was_failing = holding.failures > 0 || holding.hung.is_some();
        let first = holding.checked.is_none();
        holding.pulling = None;
        holding.pulls += 1;
        holding.hung = None;
        holding.late = false;
        if let Some(loaded) = pulled.loaded {
            holding.loaded = Some(loaded);
        }

        // What the origin had to say.
        let failed_with = match pulled.check {
            Some((Check::Failed(_), _)) => {
                holding.failures += 1;
                true
            }
            Some((_, at)) => {
                holding.failures = 0;
                holding.checked = Some(at);
                if was_failing {
                    lines.push(Line::Did(format!(
                        "dagpane: {} — can be read again",
                        holding.sourced
                    )));
                }
                false
            }
            None => false,
        };
        if let Some(learned) = pulled.learned {
            lines.extend(changed(holding, learned.columns, learned.undeclared));
        }

        // And what became of it in the store.
        let mut store_error = None;
        let mut settled_well = false;
        // `None` is for ever: a source read once, that has been.
        let wait = match pulled.settled {
            Settled::Stands { status, written } => {
                holding.unpublished = 0;
                if written.is_some() {
                    holding.written = written;
                    holding.keep = Due::after(now, rules::LOOK);
                }
                if named(Some(&status)) != holding.missing {
                    holding.missing = None;
                }
                holding.status = Some(*status);
                settled_well = !failed_with;
                every
            }
            Settled::Overtaken(theirs) => {
                let same = pulled.loaded.map(|l| l.file) == named(Some(&theirs));
                holding.unpublished = 0;
                holding.missing = None;
                holding.status = Some(*theirs);
                settled_well = !failed_with && same;
                match (same, every) {
                    // Theirs may have been read before these, and there is no next check to
                    // find that out.
                    (false, None) => Some(rules::store_wait(every)),
                    _ => every,
                }
            }
            Settled::Emptied => {
                holding.status = None;
                Some(0)
            }
            Settled::LetGo => Some(rules::store_wait(every)),
            Settled::Failed(e) => {
                store_error = Some(e);
                match pulled.check {
                    None => Some(rules::store_wait(every)),
                    // The rows were read for nothing. An origin is not asked for them over and
                    // over because the store will not have them.
                    Some(_) => {
                        holding.unpublished += 1;
                        Some(rules::retry_wait(every, holding.unpublished))
                    }
                }
            }
        };
        let wait = match failed_with {
            true => Some(rules::retry_wait(every, holding.failures)),
            false => wait,
        };
        holding.due = wait.map(|wait| Due::after(now, wait));

        if let Some(new) = &pulled.published {
            let names = &holding.sourced.names;
            self.counts.published(names, 1, new.bytes);
        }
        // A publish leaves a snapshot that nobody wants for long, and one that came to nothing may
        // have for want of the room that those take.
        if pulled.published.is_some() || unpublished {
            holding.survey = holding.survey.within(now, rules::SWEEP_AFTER_PUBLISH);
        }
        if let Some(error) = pulled.error.filter(|_| !was_failing) {
            lines.push(Line::Trouble(failed(holding, &error)));
        }
        let status = holding.status.as_ref();
        if (first || once) && settled_well {
            if let Some(snapshot) = status.and_then(|s| s.snapshot.as_ref()) {
                let what = match &pulled.published {
                    Some(_) => "published",
                    None => "published already",
                };
                lines.push(Line::Did(format!(
                    "dagpane: {} — read in {:.1} s: {} row(s), {what}",
                    holding.sourced,
                    pulled.took.as_secs_f64(),
                    snapshot.rows
                )));
            }
        }
        if once {
            let tries = self.tries.entry(key.clone()).or_default();
            *tries += 1;
            let again =
                !failed_with && !settled_well && store_error.is_none() && *tries < TRIES_ONCE;
            if again {
                holding.due = Some(Due::after(now, 0));
            } else {
                holding.due = None;
                let has_rows = holding.has_rows();
                let well = !failed_with && store_error.is_none() && has_rows;
                self.came
                    .insert(key.clone(), if well { Ok(()) } else { Err(()) });
            }
        }
        self.lines.append(&mut lines);
        if let Some(e) = store_error {
            self.store_failed(&e);
        }
    }

    /// A pull panicked, outside of the source's own read.
    fn broke(&mut self, key: &SourceKey, serial: u64, now: u64) {
        let Some(holding) = self.held.get_mut(key).filter(|h| h.serial == serial) else {
            return;
        };
        holding.pulling = None;
        holding.pulls += 1;
        holding.hung = None;
        holding.late = false;
        holding.failures += 1;
        let every = holding.sourced.every();
        holding.due = Some(Due::after(now, rules::retry_wait(every, holding.failures)));
        let line = format!(
            "dagpane: {} — a read of it failed inside the worker; {}",
            holding.sourced,
            holding.meanwhile()
        );
        for (app, source) in &holding.sourced.names {
            let check = Check::Failed(FailureReason::Internal);
            self.counts.sources().checked(app, source, check, now);
        }
        if self.common.once {
            holding.due = None;
            self.came.insert(key.clone(), Err(()));
        }
        self.trouble(line);
    }

    /// Speak of a failure of the store: once for each kind, until a whole heartbeat's time has
    /// gone by without one. A store that is down fails every request there is.
    fn store_failed(&mut self, error: &StoreError) {
        self.troubled = true;
        let kind = std::mem::discriminant(error);
        if self.trouble != Some(kind) {
            self.trouble = Some(kind);
            let then = match self.common.once {
                true => "",
                false => "; what is in it stays as it is, and the worker keeps trying",
            };
            self.trouble(format!("dagpane: the store failed — {error}{then}"));
        }
    }

    // ── manifests ─────────────────────────────────────────────────────────────────────────

    fn take_in(&mut self, roster: Roster, now: u64) {
        let before = std::mem::replace(&mut self.roster, roster);
        let after = &self.roster;
        let mut lines = Vec::new();
        for (path, problem) in &after.problems {
            if before.problems.get(path) != Some(problem) {
                lines.push(Line::Trouble(refused(path, problem)));
            }
        }
        for path in before.problems.keys() {
            if !after.problems.contains_key(path) {
                let path = path.display();
                lines.push(Line::Did(format!(
                    "dagpane: {path} — is good again, or gone"
                )));
            }
        }
        for path in after.skipped.difference(&before.skipped) {
            lines.push(Line::Trouble(format!(
                "dagpane: warning — skipping {}: an app name is a DNS label — lowercase \
                 letters, digits and hyphens — so no request could reach it and nobody would \
                 read its rows",
                path.display()
            )));
        }
        // Before the first there was none, and what this one has is said by whoever starts.
        if self.set.is_some() && before.sources.keys().ne(after.sources.keys()) {
            lines.push(Line::Did(format!(
                "dagpane: the manifests have changed: {} source(s) to pull in {} app(s)",
                after.sources.len(),
                after.apps
            )));
        }
        self.lines.append(&mut lines);
        self.with_rows
            .retain(|key| self.roster.sources.contains_key(key));
        for (key, holding) in &mut self.held {
            // One that is gone is let go of when the sources are shared out again; and if that
            // has to wait for a heartbeat, reading it meanwhile costs nobody anything.
            let Some(sourced) = self.roster.sources.get(key) else {
                continue;
            };
            let every = sourced.every();
            if every != holding.sourced.every() {
                match every {
                    Some(every) => {
                        let due = holding.due.unwrap_or(Due::after(now, every));
                        holding.due = holding.known.then(|| due.within(now, every));
                    }
                    None if holding.checked.is_some() && holding.failures == 0 => {
                        holding.due = None;
                    }
                    None => {}
                }
                holding.keep = holding.keep.within(now, rules::LOOK);
            }
            holding.sourced = Arc::clone(sourced);
        }
    }

    // ── stopping ──────────────────────────────────────────────────────────────────────────

    /// Start nothing new. What is running may finish; the heartbeat goes on, so that nobody takes
    /// over what this worker is still publishing.
    pub(super) fn stop(&mut self) {
        self.stopping = true;
    }

    /// Whether every read that could still come to something has.
    pub(super) fn is_drained(&self, now: u64) -> bool {
        !self.held.values().any(|holding| {
            holding
                .pulling
                .and_then(|id| self.running.get(&id))
                .is_some_and(|running| !running.hangs(now))
        })
    }

    /// The sources being read, by name.
    pub(super) fn being_read(&self) -> Vec<String> {
        self.held
            .values()
            .filter(|h| h.pulling.is_some())
            .map(|h| h.sourced.to_string())
            .collect()
    }

    pub(super) fn is_beating(&self) -> bool {
        self.beating
    }

    /// Something that was under way as this worker let go of everything has come back.
    pub(super) fn land(&mut self, ticket: Ticket, came: Came) {
        if ticket == Ticket::Beat {
            self.beating = false;
            // The one thing a heartbeat may have changed that is still of use.
            if let Came::Beaten(Beaten {
                roster: Some(roster),
                ..
            }) = came
            {
                self.set = Some(roster.set);
            }
        }
    }

    /// The set this worker's heartbeat may be in.
    pub(super) fn set(&self) -> Option<&WorkerSet> {
        self.set.as_ref()
    }

    /// Under `--once`: `None` until every source has come to something, and then the ones that
    /// failed.
    pub(super) fn outcome(&self) -> Option<Vec<String>> {
        let hanging = |key: &SourceKey| {
            self.held
                .get(key)
                .is_some_and(|holding| holding.hung == Some(false))
        };
        self.roster
            .sources
            .iter()
            .map(|(key, sourced)| match self.came.get(key) {
                // Its status has still to say so.
                None => None,
                Some(Err(())) if hanging(key) => None,
                Some(Err(())) => Some(Some(sourced.to_string())),
                Some(Ok(())) => Some(None),
            })
            .collect::<Option<Vec<_>>>()
            .map(|came| {
                let mut failed: Vec<String> = came.into_iter().flatten().collect();
                failed.sort();
                failed
            })
    }

    /// Under `--once`: the sources that have not come to anything good.
    pub(super) fn unsettled(&self) -> Vec<String> {
        self.roster
            .sources
            .iter()
            .filter(|(key, _)| self.came.get(*key) != Some(&Ok(())))
            .map(|(_, sourced)| sourced.to_string())
            .collect()
    }
}

/// The line for a source that cannot be read.
fn failed(holding: &Holding, error: &SourceError) -> String {
    let (sourced, meanwhile) = (&holding.sourced, holding.meanwhile());
    format!("dagpane: {sourced} — {error}; {meanwhile}")
}

/// The line for a manifest that is not good.
fn refused(path: &Path, problem: &Problem) -> String {
    let (path, reason) = (path.display(), &problem.reason);
    let meanwhile = match problem.kept {
        true => "going on with what it said before",
        false => "nothing is pulled for it",
    };
    format!("dagpane: {path} — {reason}; {meanwhile}")
}

/// The lines for a read that brought other columns than the one before it did, or columns its
/// manifest does not declare: a server that reads snapshots sees neither.
fn changed(
    holding: &mut Holding,
    columns: Vec<(String, ColumnType)>,
    undeclared: Vec<String>,
) -> Vec<Line> {
    let mut lines = Vec::new();
    let sourced = &holding.sourced;
    if let Some(before) = holding
        .columns
        .as_ref()
        .filter(|before| **before != columns)
    {
        lines.push(Line::Trouble(format!(
            "dagpane: warning — {sourced} has other columns than it had: {}, and before that {}",
            listing(&columns),
            listing(before)
        )));
    }
    if undeclared != holding.undeclared && !undeclared.is_empty() {
        lines.push(Line::Trouble(format!(
            "dagpane: warning — {sourced} has columns its manifest does not declare, which are \
             left out: {}",
            declared::listed(&undeclared)
        )));
    }
    holding.columns = Some(columns);
    holding.undeclared = undeclared;
    lines
}

fn listing(columns: &[(String, ColumnType)]) -> String {
    let named: Vec<String> = columns
        .iter()
        .map(|(name, kind)| format!("{name} {kind}"))
        .collect();
    declared::listed(&named)
}
