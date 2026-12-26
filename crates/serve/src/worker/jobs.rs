//! What a worker does that can take time: every request to the store and every read of an origin.
//!
//! Each is one [`Job`], handed out by the [engine](super::engine), run on a thread that may block,
//! and handed back as what came of it. A job decides nothing that outlives it. What it needs to
//! know it is given, and what it learned it returns — so a job that never returns holds up its own
//! source and nothing else, and one that returns too late is thrown away.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use dagpane_app::snapshot::path::{heartbeat, heartbeat_named};
use dagpane_app::snapshot::{
    read_status, utc, write_snapshot, write_status, Clock, Expect, Failing, Put, Snapshot,
    SnapshotFile, SourceKey, Status, Store, StoreDir, StoreError, WorkerId, WorkerSet,
};
use dagpane_app::{FailureReason, Held as Rows, SourceError, Version};
use dagpane_core::frame::frame_digest;
use dagpane_core::ColumnType;

use super::roster::{Manifests, Roster, Sourced};
use super::rules;
use crate::metrics::Check;

/// How many times a status that somebody else keeps writing is read and written again.
const ATTEMPTS: u32 = 5;

/// What every job of one worker shares.
#[derive(Clone)]
pub(super) struct Common {
    pub(super) store: Arc<dyn Store>,
    pub(super) clock: Clock,
    pub(super) me: WorkerId,
    /// The program's version, as statuses and heartbeats carry it.
    pub(super) dagpane: Arc<str>,
    /// Whether this is one read of everything, by a worker that has no heartbeat and no peers.
    pub(super) once: bool,
    /// When the last heartbeat that got through began, by this process's clock.
    pub(super) heard: Arc<AtomicU64>,
}

impl Common {
    pub(super) fn now(&self) -> u64 {
        (self.clock)()
    }

    /// Whether this worker may still write for the source it has `hold` of. Asked again right
    /// before each write, by the thread about to make it: a process that was stopped comes back on
    /// every thread at once, and the one that would notice first is not this one.
    fn may_write(&self, hold: &Hold) -> bool {
        !hold.0.load(Ordering::Acquire)
            && (self.once || !rules::lost(self.heard.load(Ordering::Acquire), self.now()))
    }
}

/// A worker's hold on one source: what every job for it carries, and what is let go of when the
/// source is somebody else's.
#[derive(Debug, Default)]
pub(super) struct Hold(AtomicBool);

impl Hold {
    /// Whatever is still running for the source writes nothing from here on.
    pub(super) fn let_go(&self) {
        self.0.store(true, Ordering::Release);
    }
}

/// The version a source was at when its rows were loaded here, and the file that holds those rows.
/// It says that nothing has changed only for as long as the status names that very file: whatever
/// else is there, this process has not compared with its origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Loaded {
    pub(super) version: Version,
    pub(super) file: SnapshotFile,
}

/// The file a status names.
pub(super) fn named(status: Option<&Status>) -> Option<SnapshotFile> {
    Some(status?.snapshot.as_ref()?.file)
}

/// Something to do on a thread that may block.
pub(super) enum Job {
    /// Say that this worker is there, and see who else is.
    Beat {
        manifests: Arc<Mutex<Manifests>>,
        /// The set the last heartbeat was in, and this one's if no manifest has changed.
        set: Option<WorkerSet>,
    },
    /// Find which of these sources, none of them this worker's, have rows in the store.
    Look(Vec<SourceKey>),
    /// Look a source's directory over: as it is taken over, and from time to time.
    Survey {
        source: Arc<Sourced>,
        hold: Arc<Hold>,
        /// When the store dated this worker's last heartbeat.
        beat: Option<u64>,
    },
    /// Say of a source that somebody is still reading it.
    Keep(Keep),
    /// Read a source, and publish what has changed.
    Pull(Pull),
}

/// What came of a [`Job`].
#[derive(Debug)]
pub(super) enum Came {
    Beaten(Beaten),
    Looked {
        with_rows: Vec<SourceKey>,
        failed: Option<StoreError>,
    },
    Surveyed(Result<Surveyed, StoreError>),
    /// And the file that the status names, when it is not there or not whole.
    Kept(Settled, Option<SnapshotFile>),
    Pulled(Box<Pulled>),
    /// The job panicked, which has printed itself: a fault here, or in a store.
    Broke,
}

impl Job {
    /// Do it. Never panics: a worker that lost a job with its thread would wait for it for ever.
    pub(super) fn run(self, common: &Common) -> Came {
        catch_unwind(AssertUnwindSafe(|| self.run_through(common))).unwrap_or(Came::Broke)
    }

    fn run_through(self, common: &Common) -> Came {
        match self {
            Job::Beat { manifests, set } => Came::Beaten(beat(common, &manifests, set)),
            Job::Look(keys) => look(common, keys),
            Job::Survey { source, hold, beat } => {
                Came::Surveyed(survey(common, &source.key, &hold, beat))
            }
            Job::Keep(keep) => {
                let settled = keep.run(common);
                let missing = match &settled {
                    // One whose read hangs is not read again, whatever has gone.
                    Settled::Stands { status, .. } if keep.hung_since.is_none() => {
                        missing(common, &keep.source.key, Some(status))
                    }
                    _ => None,
                };
                Came::Kept(settled, missing)
            }
            Job::Pull(pull) => Came::Pulled(Box::new(pull.run(common))),
        }
    }
}

// ── being there ───────────────────────────────────────────────────────────────────────────

#[derive(Debug)]
pub(super) struct Beaten {
    /// When it began, by this process's clock: the store dates the heartbeat no earlier, so
    /// whoever counts from here gives itself up no later than the others do.
    pub(super) began: u64,
    /// The sources, if any manifest has changed.
    pub(super) roster: Option<Roster>,
    pub(super) seen: Result<Seen, StoreError>,
}

#[derive(Debug)]
pub(super) struct Seen {
    /// When the store dated the heartbeat.
    pub(super) own: u64,
    /// The workers of the set, this one included.
    pub(super) live: Vec<WorkerId>,
}

fn beat(common: &Common, manifests: &Mutex<Manifests>, last: Option<WorkerSet>) -> Beaten {
    let began = common.now();
    let mut manifests = manifests.lock().unwrap_or_else(PoisonError::into_inner);
    let roster = (manifests.reread() || last.is_none()).then(|| manifests.roster());
    drop(manifests);
    let set = roster.as_ref().map(|r| r.set.clone()).or(last.clone());
    let seen = match &set {
        Some(set) => be_seen(common, set, last.as_ref()),
        None => unreachable!("a worker with no set reads its manifests"),
    };
    Beaten {
        began,
        roster,
        seen,
    }
}

fn be_seen(common: &Common, set: &WorkerSet, last: Option<&WorkerSet>) -> Result<Seen, StoreError> {
    let Common { store, me, .. } = common;
    // With nothing in it: all that is read of one is its name and its date, and a file of no bytes
    // is one that a full disk still takes. A worker that is not there holds no source, and deletes
    // none of the replaced snapshots that filled it.
    store.put(&heartbeat(set, me), &[], Expect::Any)?;
    // Another set now, a manifest having changed: the workers still in the old one should take
    // over what it alone has.
    if let Some(last) = last.filter(|last| *last != set) {
        store.delete(&heartbeat(last, me))?;
    }
    let workers = StoreDir::workers();
    let beats: Vec<rules::Beat> = store
        .list(&workers)?
        .into_iter()
        .filter_map(|listed| {
            let (set, id) = heartbeat_named(&listed.name)?;
            Some(rules::Beat {
                set,
                id,
                modified: listed.modified_unix_ms,
            })
        })
        .collect();
    let own = rules::own_beat(&beats, set, me).ok_or_else(|| StoreError::Unreachable {
        store: store.describe(),
        reason: "it took this worker's heartbeat, and does not list it".to_string(),
    })?;
    for old in rules::litter(&beats, own) {
        // Whoever comes by next finds what is left here.
        let _ = store.delete(&heartbeat(&old.set, &old.id));
    }
    Ok(Seen {
        own,
        live: rules::live(&beats, set, own),
    })
}

/// Say that this worker is there no more, so that the others need not wait to find out.
pub(super) fn leave(common: &Common, set: &WorkerSet) -> Result<(), StoreError> {
    common.store.delete(&heartbeat(set, &common.me))
}

fn look(common: &Common, keys: Vec<SourceKey>) -> Came {
    let mut with_rows = Vec::new();
    let mut failed = None;
    for key in keys {
        match read_status(&*common.store, &key) {
            Ok(read) => with_rows.extend(named(read.status.as_ref()).map(|_| key)),
            // The others are in the same store: asked about at the next beat.
            Err(e) => {
                failed = Some(e);
                break;
            }
        }
    }
    Came::Looked { with_rows, failed }
}

// ── a source's directory ──────────────────────────────────────────────────────────────────

#[derive(Debug)]
pub(super) struct Surveyed {
    pub(super) status: Option<Status>,
    /// The file the status names, when it is not there or not whole.
    pub(super) missing: Option<SnapshotFile>,
}

fn survey(
    common: &Common,
    key: &SourceKey,
    hold: &Hold,
    beat: Option<u64>,
) -> Result<Surveyed, StoreError> {
    let store = &*common.store;
    // The listing before the status, so that every file somebody has published since is either
    // not in the one or named by the other.
    let listing = store.list(&key.dir())?;
    let status = read_status(store, key)?.status;
    let Some(snapshot) = status.as_ref().and_then(|status| status.snapshot.as_ref()) else {
        return Ok(Surveyed {
            status,
            missing: None,
        });
    };
    let file = snapshot.file;
    // Published between the two, perhaps: a second look costs less than a second read.
    if !rules::is_there(&listing, &file, snapshot.bytes)
        && !rules::is_there(&store.list(&key.dir())?, &file, snapshot.bytes)
    {
        return Ok(Surveyed {
            status,
            missing: Some(file),
        });
    }
    if common.may_write(hold) {
        for old in rules::superseded(&listing, &file, beat) {
            // One that stays is deleted the next time. Nothing waits for it.
            if store.delete(&key.snapshot(&old)).is_err() {
                break;
            }
        }
    }
    Ok(Surveyed {
        status,
        missing: None,
    })
}

/// The file `status` names, when it is not in the store or not whole. One that the store does not
/// answer for is taken to be there: that is no reason to read an origin.
fn missing(common: &Common, key: &SourceKey, status: Option<&Status>) -> Option<SnapshotFile> {
    let snapshot = status?.snapshot.as_ref()?;
    let (store, file) = (&common.store, snapshot.file);
    if store.size(&key.snapshot(&file)).ok()? == Some(snapshot.bytes) {
        return None;
    }
    // Nor is one that it still lists. What follows is a read of the origin, and a status that names
    // no rows if that fails, so one wrong answer is not enough for it.
    let listing = store.list(&key.dir()).ok()?;
    (!rules::is_there(&listing, &file, snapshot.bytes)).then_some(file)
}

// ── a source's status ─────────────────────────────────────────────────────────────────────

/// What came of an attempt to write a status.
#[derive(Debug)]
pub(super) enum Settled {
    /// What it says now, or — when `written` is `None` — what it would have said, had there been
    /// anything in it that was worth a write.
    Stands {
        status: Box<Status>,
        written: Option<u64>,
    },
    /// Another worker has published rows since: this is what it says, and what this one had to
    /// say is dropped.
    Overtaken(Box<Status>),
    /// There were rows, and there are none any more: somebody has emptied the store.
    Emptied,
    /// The source is not this worker's any more. Nothing was written.
    LetGo,
    /// The store did not answer, or would not.
    Failed(StoreError),
}

/// Read the status, and write over it what `next` makes of it: read, compared and written, so
/// that what is written is right on a store that promises nothing about two writes at once, and
/// held to the ETag that was read on one that does.
///
/// `began_with` is the file the status named when whatever is being said was begun. A status that
/// names another has been written by somebody who published since, and stands.
///
/// `alone` keeps two jobs of this process from each reading before the other writes.
fn settle(
    common: &Common,
    key: &SourceKey,
    hold: &Hold,
    alone: &Mutex<()>,
    began_with: Option<SnapshotFile>,
    next: impl Fn(Option<&Status>, u64) -> (Status, bool),
) -> Settled {
    let store = &*common.store;
    let _alone = alone.lock().unwrap_or_else(PoisonError::into_inner);
    for _ in 0..ATTEMPTS {
        let read = match read_status(store, key) {
            Ok(read) => read,
            Err(e) => return Settled::Failed(e),
        };
        if !common.may_write(hold) {
            return Settled::LetGo;
        }
        let there = read.status.as_ref();
        if named(there) != began_with {
            return match read.status {
                Some(theirs) if theirs.snapshot.is_some() => Settled::Overtaken(Box::new(theirs)),
                _ => Settled::Emptied,
            };
        }
        let now = common.now();
        let (status, must) = next(there, now);
        if !must {
            return Settled::Stands {
                status: Box::new(status),
                written: None,
            };
        }
        match write_status(store, key, &status, read.expect()) {
            Ok(Put::Stored { .. }) => {
                return Settled::Stands {
                    status: Box::new(status),
                    written: Some(now),
                }
            }
            // By a worker of another set that has this source as well, or whoever emptied the
            // store. What is there now says which.
            Ok(Put::Lost) => {}
            Err(e) => return Settled::Failed(e),
        }
    }
    Settled::Failed(StoreError::Unreachable {
        store: store.describe(),
        reason: format!("each of {ATTEMPTS} writes of a status lost to another"),
    })
}

/// A look at whether a status is there, and the rows it names, and a write of it for want of a
/// check that would have written it.
pub(super) struct Keep {
    pub(super) source: Arc<Sourced>,
    pub(super) hold: Arc<Hold>,
    pub(super) alone: Arc<Mutex<()>>,
    /// The file the status is to name, as far as this worker knows.
    pub(super) began_with: Option<SnapshotFile>,
    /// When the last check that succeeded began, written down yet or not.
    pub(super) checked: u64,
    /// When this worker last wrote the status.
    pub(super) written: Option<u64>,
    /// When the read began that is not going to end, if there is one.
    pub(super) hung_since: Option<u64>,
}

impl Keep {
    fn run(&self, common: &Common) -> Settled {
        let source = &self.source;
        let every = source.every();
        settle(
            common,
            &source.key,
            &self.hold,
            &self.alone,
            self.began_with,
            |there, now| {
                // That a read hangs is news of when it began, and it may have ended before this
                // got here, or another worker have made one: what was found out since stands.
                if let (Some(began), Some(there)) = (self.hung_since, there) {
                    if rules::is_newer(there, began) {
                        return (there.clone(), false);
                    }
                }
                let promised = there.and_then(|there| there.expect_by_unix_ms);
                // Nobody has said anything yet, or whoever did promised nothing, or a promise is
                // about to run out. A source read once makes none. Otherwise there is nothing to
                // write: that the status is still there is all there was to know, and has been
                // found out by getting here.
                let due = |at| now.abs_diff(at) >= rules::keep_wait(every);
                let renew = there.is_none()
                    || rules::must_promise(promised, every, now)
                    || every.is_some() && self.written.is_none_or(due);
                let status = Status {
                    checked_unix_ms: there
                        .map_or(0, |there| there.checked_unix_ms)
                        .max(self.checked),
                    expect_by_unix_ms: match self.hung_since {
                        None if renew => rules::expect_by(every, now),
                        // Whoever is waiting for a source whose read hangs has been told how long
                        // to, and is told no more.
                        _ => promised,
                    },
                    snapshot: there.and_then(|there| there.snapshot.clone()),
                    failing: match self.hung_since {
                        None => there.and_then(|there| there.failing.clone()),
                        Some(began) => Some(failing(there, &unfinished(source, began), began)),
                    },
                    ..blank(common, source)
                };
                (status, renew || self.hung_since.is_some())
            },
        )
    }
}

/// A status that says whose it is, and nothing yet of the source.
fn blank(common: &Common, source: &Sourced) -> Status {
    Status {
        source: source.names[0].1.clone(),
        from: source.from.clone(),
        worker: common.me.to_string(),
        dagpane: common.dagpane.to_string(),
        every_secs: source.every_secs,
        checked_unix_ms: 0,
        expect_by_unix_ms: None,
        snapshot: None,
        failing: None,
    }
}

/// `error`, since the first of the failures in a row, whichever worker met that one.
fn failing(there: Option<&Status>, error: &SourceError, at: u64) -> Failing {
    let since = there
        .and_then(|there| there.failing.as_ref())
        .map_or(at, |failing| failing.since_unix_ms);
    Failing::new(error, since)
}

/// What is said of a read that has been going on for too long.
pub(super) fn unfinished(source: &Sourced, began: u64) -> SourceError {
    SourceError::Unreachable {
        source: source.from.clone(),
        reason: format!("a read started at {} has not finished", utc(began)),
    }
}

// ── a read ────────────────────────────────────────────────────────────────────────────────

/// What is said of rows that were read, and are not what the readers are given because the store
/// would not take them. A failure of the source like any other to whoever reads it: what they show
/// is not what the origin has.
fn unpublished(source: &Sourced, error: &StoreError) -> SourceError {
    SourceError::Unreadable {
        source: source.from.clone(),
        reason: format!("its rows could not be published: {error}"),
    }
}

/// One read of a source from its origin.
pub(super) struct Pull {
    pub(super) source: Arc<Sourced>,
    pub(super) hold: Arc<Hold>,
    pub(super) alone: Arc<Mutex<()>>,
    /// The version its rows were at when this process loaded them last. `None` for a source it
    /// has not: a version from another process is one this one cannot vouch for.
    pub(super) loaded: Option<Loaded>,
    /// A file the status names that is known not to be there.
    pub(super) missing: Option<SnapshotFile>,
    /// When this worker last wrote the status.
    pub(super) written: Option<u64>,
}

#[derive(Debug)]
pub(super) struct Pulled {
    /// What asking the origin came to, and when it was asked: a failure too when it had other rows
    /// and the store did not take them. `None` when the store failed first, and it never was.
    pub(super) check: Option<(Check, u64)>,
    /// Why, when it was a failure.
    pub(super) error: Option<SourceError>,
    pub(super) took: Duration,
    /// What is worth saying of the rows, if they were read.
    pub(super) learned: Option<Learned>,
    /// Which version of the source a file in the store holds, if this read found that out.
    pub(super) loaded: Option<Loaded>,
    /// What was put in the store and is now what its readers are given.
    pub(super) published: Option<Snapshot>,
    pub(super) settled: Settled,
}

impl Pulled {
    /// Whether rows were read that the store did not take.
    pub(super) fn is_unpublished(&self) -> bool {
        self.learned.is_some() && matches!(self.check, Some((Check::Failed(_), _)))
    }
}

#[derive(Debug)]
pub(super) struct Learned {
    pub(super) columns: Vec<(String, ColumnType)>,
    pub(super) undeclared: Vec<String>,
}

/// What asking the origin came to.
enum Asked {
    Unmoved(Loaded),
    Read(Rows),
    Failed(SourceError, FailureReason),
}

impl Pull {
    fn run(self, common: &Common) -> Pulled {
        let started = Instant::now();
        let source = &self.source;
        let store = &*common.store;
        let stopped = |settled, check| Pulled {
            check,
            error: None,
            took: started.elapsed(),
            learned: None,
            loaded: None,
            published: None,
            settled,
        };

        // 1. Which rows are there, before anything is asked of the origin.
        let there = match read_status(store, &source.key) {
            Ok(read) => read.status,
            Err(e) => return stopped(Settled::Failed(e), None),
        };
        let began_with = named(there.as_ref());
        // And whether they are, as often as a status is written for want of anything new: the one
        // that this check may write says that they are, and no check of a version would find out.
        let gone = self.missing.or_else(|| {
            let due = |at: &u64| rules::is_due(source.every(), *at, common.now());
            self.written.filter(due)?;
            missing(common, &source.key, there.as_ref())
        });

        // 2. What the origin has. Dated before it is asked, so that rows are never said to be
        // newer than they are.
        let at = common.now();
        let known = self
            .loaded
            .filter(|loaded| Some(loaded.file) == began_with && Some(loaded.file) != gone);
        let asked = ask(source, known);
        let mut check = match &asked {
            Asked::Unmoved(_) => Check::Unchanged,
            Asked::Read(_) => Check::Reloaded,
            Asked::Failed(_, reason) => Check::Failed(*reason),
        };

        // The rows that are to be there: the ones that are, unless other ones were read. A file
        // that is gone is none, and is not named again: whoever asks is better told that there
        // are no rows than sent for some that are not there.
        let mut snapshot = there
            .and_then(|there| there.snapshot)
            .filter(|snapshot| Some(snapshot.file) != gone);
        let mut published = None;
        let mut learned = None;
        let (mut error, mut read) = (None, None);
        let mut loaded = match asked {
            Asked::Unmoved(same) => Some(same),
            Asked::Failed(e, _) => {
                error = Some(e);
                None
            }
            Asked::Read(rows) => {
                let digest = frame_digest(&*rows.frame);
                let label = rows.label.as_ref();
                let mut same = snapshot.as_ref().is_some_and(|s| s.holds(digest, label));
                if !same {
                    if !common.may_write(&self.hold) {
                        return stopped(Settled::LetGo, Some((check, at)));
                    }
                    let frame = &*rows.frame;
                    match write_snapshot(store, &source.key, frame, digest, label, at) {
                        Ok(new) => {
                            published = Some(new.clone());
                            snapshot = Some(new);
                            same = true;
                        }
                        // The store may take a status and not the rows: a disk with little left, a
                        // limit on what may be sent. Then that is what there is to say of the
                        // source, or its readers are told that it was checked and is well, over
                        // rows it no longer has.
                        Err(e) => error = Some(unpublished(source, &e)),
                    }
                }
                learned = Some(Learned {
                    columns: rows.frame.schema(),
                    undeclared: rows.undeclared,
                });
                read = Some((rows.version, digest, rows.label));
                snapshot.as_ref().filter(|_| same).map(|held| Loaded {
                    version: rows.version,
                    file: held.file,
                })
            }
        };

        // 3. Say so, unless somebody has said something else meanwhile.
        let every = source.every();
        let settled = settle(
            common,
            &source.key,
            &self.hold,
            &self.alone,
            began_with,
            |there, now| {
                // That it failed is news of when it began, and stands behind what a worker of
                // another set has read since. This one tries again soon, and says so then.
                let since = |there: &&Status| {
                    error.is_some()
                        && there.worker != common.me.as_str()
                        && there.checked_unix_ms > at
                };
                if let Some(there) = there.filter(since) {
                    return (there.clone(), false);
                }
                let status = Status {
                    checked_unix_ms: match error {
                        None => at,
                        Some(_) => there.map_or(0, |there| there.checked_unix_ms),
                    },
                    expect_by_unix_ms: match common.once {
                        // Nobody has promised to come again.
                        true => None,
                        // Whoever has it read once promises nothing, and takes back nothing that
                        // another has promised to readers who wait for more.
                        false => rules::expect_by(every, now)
                            .or_else(|| there.and_then(|there| there.expect_by_unix_ms)),
                    },
                    snapshot: snapshot.clone(),
                    failing: error.as_ref().map(|error| failing(there, error, at)),
                    ..blank(common, source)
                };
                let must =
                    common.once || rules::must_write(there, &status, every, self.written, now);
                (status, must)
            },
        );
        match &settled {
            Settled::Stands { .. } => {}
            Settled::Overtaken(theirs) => {
                // Dropped; but if they are the same rows, this process knows their version.
                published = None;
                loaded = read.and_then(|(version, digest, label)| {
                    let theirs = theirs.snapshot.as_ref()?;
                    theirs.holds(digest, label.as_ref()).then_some(Loaded {
                        version,
                        file: theirs.file,
                    })
                });
                // Whatever this worker could not publish, somebody has.
                if loaded.is_some() {
                    error = None;
                }
            }
            // Rows that no status names are ones that nobody is given.
            Settled::Failed(e) if published.take().is_some() => {
                error = Some(unpublished(source, e));
            }
            // What a file holds is so whether or not a status names it: `loaded` stands.
            Settled::Emptied | Settled::LetGo | Settled::Failed(_) => published = None,
        }
        if let (Some(error), Check::Unchanged | Check::Reloaded) = (&error, check) {
            check = Check::Failed(FailureReason::of(error));
        }
        Pulled {
            check: Some((check, at)),
            error,
            took: started.elapsed(),
            learned,
            loaded,
            published,
            settled,
        }
    }
}

/// Ask the origin, as an app that reads it would.
fn ask(source: &Sourced, known: Option<Loaded>) -> Asked {
    let read = catch_unwind(AssertUnwindSafe(|| match known {
        Some(loaded) => source.reader.read_if_moved(loaded.version),
        None => source.reader.read().map(Some),
    }));
    match (read, known) {
        (Ok(Ok(Some(rows))), _) => Asked::Read(rows),
        (Ok(Ok(None)), Some(loaded)) => Asked::Unmoved(loaded),
        (Ok(Err(e)), _) => {
            let error = SourceError::from(e);
            let reason = FailureReason::of(&error);
            Asked::Failed(error, reason)
        }
        // A panic has printed itself. The other is a read that was not asked whether the source had
        // moved and says that it had not.
        (Err(_), _) | (Ok(Ok(None)), None) => Asked::Failed(
            SourceError::Unreadable {
                source: source.from.clone(),
                reason: "reading it failed inside the worker, whose log says how".to_string(),
            },
            FailureReason::Internal,
        ),
    }
}
