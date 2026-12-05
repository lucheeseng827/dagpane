//! Scheduled refresh: the clock `refresh_secs` has been waiting for.
//!
//! A manifest has always been able to say `refresh_secs = 300` on a source, and until this
//! module nothing acted on it — `dagpane-app` has no clock, and `dagpane-host` is not allowed
//! one. This crate owns the only clock in the process, so the schedule lives here.
//!
//! # The shape
//!
//! ```text
//!   tick ──> read the sources that are due, once ──> App::with_sources ──> a new generation
//!                (version check first: an                (None when every       │
//!                 untouched file costs a stat)            row is the same)      │
//!                                                                               ▼
//!        every connection viewing that app ◀─── watch channel ◀──── Host::reload (fleet only)
//!          AppSession::rebase: one pass over what read the new rows, and a `reloaded`
//!          frame carrying only the panes that moved — nothing at all if none did
//! ```
//!
//! **Read once, weigh once, held once.** The sources are read once per tick however many
//! viewers there are; the new rows are weighed once, when the new graph is built; and every
//! viewer moves onto that one graph, so the rows from before the refresh are freed as soon as
//! the last of them has moved. Staging the new table on each session instead would hash it once
//! per viewer and leave every page that sat through a refresh pinning a copy of the old data.
//!
//! **A schedule runs while somebody is looking.** Under `dagpane host` that is the difference
//! between polling every source of every resident app — most of a fleet, most of the time, is
//! idle — and polling the ones on a screen. It is also what keeps a page on a wall current
//! after its app has gone idle and been evicted: the schedule follows the viewers, not the
//! residency map. The first viewer after a quiet spell is shown what was last read and checks
//! at once, so a stale page is corrected within one read rather than within one interval.
//!
//! **A refresh changes rows, never their shape**, and a refusal keeps the rows the app had —
//! see `dagpane_app::refresh::read`. Every refusal and every failure is printed: a dashboard
//! that has quietly stopped refreshing is the failure this module most needs to make visible.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use dagpane_app::refresh::{read, RefreshOutcome, SourceRefresh};
use dagpane_app::{App, FailureReason, Label, SourceFreshness, SourceLabel, SourceState, Version};
use dagpane_auth::Viewer;
use dagpane_host::{AppKey, Footprint, Host, SharedBaseline};
use tokio::sync::watch;
use tokio::time::Instant;

/// How far off "never" is, for a deadline the clock cannot reach: thirty years.
const FOR_GOOD: Duration = Duration::from_secs(30 * 365 * 24 * 60 * 60);

/// One app's data as it stands now: what a connection opens on, and what it moves onto when the
/// data is refreshed.
///
/// A new generation is published when the rows move **or when a source's standing does** —
/// a read that starts failing, or recovers, changes no rows and still has something to tell
/// every viewer, and so do the same rows read back as another version of their table. A
/// generation of the latter kind holds the same `app`, so a connection moves no rows for it and
/// only relabels.
#[derive(Debug)]
pub(crate) struct Generation {
    /// The app over the newest rows read.
    pub(crate) app: Arc<App>,
    /// What a host lease needs to move with its session. `None` outside `dagpane host`.
    pub(crate) lease: Option<Basis>,
    /// Where each of the app's sources stands, in the manifest's order: what the opening frame
    /// carries, and what a connection compares against to decide which `source_status` frames
    /// to send.
    pub(crate) standing: Arc<Vec<SourceFreshness>>,
}

/// Milliseconds since the Unix epoch: the unit every time on the wire is in.
fn unix_ms(at: SystemTime) -> u64 {
    at.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Where each of `app`'s sources stands before this process has tried to read any of them
/// again: the version it holds, read `as_of` — or `None` when that was not recorded — and
/// nothing failing; or, for a source the app was compiled without rows for, no version, no
/// age, and failing for the reason its first read gave.
fn standing_of(app: &App, as_of: Option<SystemTime>) -> Arc<Vec<SourceFreshness>> {
    let now = unix_ms(SystemTime::now());
    Arc::new(
        app.sources
            .iter()
            .map(|b| match &b.unread {
                None => SourceFreshness {
                    source: b.cell.clone(),
                    version: Some(b.loaded_version.to_string()),
                    as_of_unix_ms: as_of.map(unix_ms),
                    every_secs: b.refresh_secs,
                    state: SourceState::Ok,
                    label: b.loaded_label.as_ref().map(SourceLabel::from),
                },
                Some(error) => SourceFreshness {
                    source: b.cell.clone(),
                    version: None,
                    as_of_unix_ms: None,
                    every_secs: b.refresh_secs,
                    state: SourceState::Failing {
                        since_unix_ms: now,
                        reason: FailureReason::of(error),
                    },
                    label: None,
                },
            })
            .collect(),
    )
}

/// `standing` after one source's read failed for `reason` at `at`. A source already failing
/// for the same reason is unchanged — that is what keeps a source failing for an hour to two
/// messages — and one failing for a new reason keeps the time its failures began.
fn failed(standing: &mut [SourceFreshness], cell: &str, reason: FailureReason, at: u64) {
    if let Some(f) = standing.iter_mut().find(|f| f.source == cell) {
        let since_unix_ms = match f.state {
            SourceState::Failing { since_unix_ms, .. } => since_unix_ms,
            SourceState::Ok => at,
        };
        f.state = SourceState::Failing {
            since_unix_ms,
            reason,
        };
    }
}

/// One source's read, as its standing records it: the version read, when, and what the rows
/// said about themselves.
struct Read<'a> {
    version: &'a Version,
    at: u64,
    label: Option<&'a Label>,
}

/// `standing` after one source was read: no longer failing, and — when its rows are now the
/// ones being served — on the version that was read, as of `read`, labelled as they were.
fn answered(standing: &mut [SourceFreshness], cell: &str, read: Option<Read<'_>>) {
    if let Some(f) = standing.iter_mut().find(|f| f.source == cell) {
        f.state = SourceState::Ok;
        if let Some(Read { version, at, label }) = read {
            f.version = Some(version.to_string());
            f.as_of_unix_ms = Some(at);
            f.label = label.map(SourceLabel::from);
        }
    }
}

/// Whether rows that were read, and found identical to the ones being served, say something
/// else about themselves: a new version of a table promoted with the same rows as the last.
/// The rows served are that version's as much as the last one's, and a page saying it reads the
/// last one would be wrong — so the standing moves, with no rows moved.
fn relabelled(standing: &[SourceFreshness], cell: &str, label: Option<&Label>) -> bool {
    standing
        .iter()
        .find(|f| f.source == cell)
        .is_some_and(|f| f.label != label.map(SourceLabel::from))
}

/// One connection's place on its app's schedule: the generations it is moved onto, and the
/// token that bounds how long it may be.
///
/// **A connection is admitted once**, when it opens, and a token is good until its `exp`.
/// Before schedules, that also bounded everything a connection could see: new data meant a
/// restart, and a restart meant connecting again with a token that was valid then. New rows
/// are new data, so a connection that has outlived its token is closed rather than moved onto
/// them — when it opens ([`Feed::opening`]) and before each new generation after that
/// ([`Feed::expired`]) — and its page asks the viewer to sign in again. What the connection
/// already holds it keeps until then.
#[derive(Debug)]
pub(crate) struct Feed {
    pub(crate) generations: watch::Receiver<Arc<Generation>>,
    /// Who the front door let in. `None` with no front door, where nothing expires.
    viewer: Option<Viewer>,
    /// Which app, for the line an operator reads when a connection is closed.
    pub(crate) scope: Scope,
}

impl Feed {
    /// The viewer whose token has run out by `at`, if this connection has one.
    pub(crate) fn expired(&self, at: SystemTime) -> Option<&Viewer> {
        self.viewer.as_ref().filter(|v| v.expired(at))
    }

    /// What a connection that was handed `admitted` at the door opens on, once its socket is up.
    ///
    /// A refresh can land between the two, and a viewer who opened on the rows it replaced
    /// would be shown them until the one after — so the newest rows win. Admission was only a
    /// moment ago, but a moment is enough for a token to run out, and new rows go only to a
    /// token that still holds: the same rule every later refresh follows.
    ///
    /// Also where the sources stand in that same generation, read in the same borrow, so the
    /// opening frame's labels and its rows can never come from two different moments.
    pub(crate) fn opening(
        &mut self,
        admitted: &Arc<App>,
        at: SystemTime,
    ) -> (Opening, Arc<Vec<SourceFreshness>>) {
        let newest = Arc::clone(&self.generations.borrow_and_update());
        let standing = Arc::clone(&newest.standing);
        if Arc::ptr_eq(&newest.app, admitted) {
            return (Opening::Admitted, standing);
        }
        let opening = match self.expired(at) {
            Some(viewer) => Opening::Expired(viewer.subject.clone()),
            None => Opening::Newer(newest),
        };
        (opening, standing)
    }
}

/// What a connection opens on — see [`Feed::opening`].
#[derive(Debug)]
pub(crate) enum Opening {
    /// The app the door handed it: nothing has been read since.
    Admitted,
    /// Rows a refresh read between the door and now, which it opens on instead.
    Newer(Arc<Generation>),
    /// Rows a refresh read between the door and now, and the token it was admitted on has run
    /// out since: it is closed instead. The subject, for the line an operator reads.
    Expired(String),
}

/// What every session of a fleet app shares, and what that weighs — for
/// `SessionLease::rebase`, so a viewer who moves onto new rows is not billed for them.
#[derive(Clone, Debug)]
pub(crate) struct Basis {
    pub(crate) baseline: Arc<SharedBaseline>,
    pub(crate) source_bytes: u64,
}

/// Which app a schedule keeps current.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Scope {
    /// The one app `dagpane run` and `dagpane serve` hold, by the name a token is checked
    /// against.
    Single(String),
    /// One admission of one app under `dagpane host`. By admission and not by key, for the
    /// reason `Host::sessions` gives: an app evicted and opened again is a second copy of its
    /// rows, and the viewers of each copy are kept current separately.
    Admission(AppKey, u64),
}

impl std::fmt::Display for Scope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Scope::Single(name) if name.is_empty() => f.write_str("the app"),
            Scope::Single(name) => f.write_str(name),
            Scope::Admission(key, _) => write!(f, "{key}"),
        }
    }
}

#[derive(Debug)]
struct Live {
    tx: Arc<watch::Sender<Arc<Generation>>>,
    /// Whether a schedule task is running for it. A schedule stops when its last viewer leaves
    /// and the next viewer starts it again.
    running: bool,
    /// Kept when nobody is watching. `run` and `serve` hold their one app here, so the entry is
    /// the app; under `host` the slot is, and an entry nobody watches is dropped — which is
    /// also what lets an evicted admission's rows go once its last viewer has.
    keep: bool,
    /// Whether the schedule has read what its pushed sources took while nobody was viewing.
    /// False from the moment one starts until that first read is published; every viewer that
    /// subscribes meanwhile waits on it, not only the one that started the schedule.
    ready: watch::Receiver<bool>,
}

/// A ready flag already raised: an entry whose schedule has nothing to read first, or none yet.
fn raised() -> watch::Receiver<bool> {
    watch::channel(true).1
}

/// Every app being kept current, and the schedule for each.
#[derive(Debug)]
pub(crate) struct Schedules {
    live: Mutex<HashMap<Scope, Live>>,
    /// The fleet, under `dagpane host`: a refreshed admission replaces its resident slot so that
    /// the next viewer opens on the new rows and the budget is spent against them.
    host: Option<Arc<Host>>,
    /// Where the sources of an app nobody is watching stood when its last viewer left — see
    /// [`Left`]. Locked after `live`, never before.
    left: Mutex<Left>,
    /// The sources already said to give no version — see [`first_unversioned`]. Locked after
    /// `live` when at all, never before; emptied of a schedule's sources when it stops.
    unversioned: Mutex<HashSet<(Scope, String)>>,
}

/// Where the sources of each app whose schedule stopped stood when it stopped, so the next
/// viewer to open it is told what the last one was told.
///
/// Under `dagpane host` a schedule whose last viewer leaves is dropped, and the next viewer
/// starts a new one. That viewer's opening frame is the only thing that can tell them a source
/// is failing — the change was announced to viewers who have gone — so a new schedule starts
/// from what the old one knew rather than from "ok, age unknown". Its first read, made at once,
/// corrects whatever has moved since.
///
/// **Bounded**, oldest forgotten first: an admission that is evicted and never opened again
/// would otherwise be remembered for the life of the process. One forgotten opens as "ok, age
/// unknown" until its first read says otherwise, which is where it would be without this.
#[derive(Debug, Default)]
struct Left {
    standing: HashMap<Scope, Arc<Vec<SourceFreshness>>>,
    order: VecDeque<Scope>,
}

/// How many stopped schedules [`Left`] remembers.
const LEFT_CAP: usize = 4096;

impl Left {
    fn remember(&mut self, scope: Scope, standing: Arc<Vec<SourceFreshness>>) {
        if self.standing.insert(scope.clone(), standing).is_none() {
            self.order.push_back(scope);
        }
        while self.order.len() > LEFT_CAP {
            if let Some(oldest) = self.order.pop_front() {
                self.standing.remove(&oldest);
            }
        }
    }

    fn recall(&mut self, scope: &Scope) -> Option<Arc<Vec<SourceFreshness>>> {
        let standing = self.standing.remove(scope)?;
        self.order.retain(|s| s != scope);
        Some(standing)
    }
}

impl Schedules {
    /// For `run` and `serve`: one app, held here for the life of the process.
    ///
    /// The app was read moments ago, by the command that started this process, so its rows are
    /// labelled as of now.
    pub(crate) fn single(app: Arc<App>, name: &str) -> Arc<Schedules> {
        let standing = standing_of(&app, Some(SystemTime::now()));
        let (tx, _) = watch::channel(Arc::new(Generation {
            app,
            lease: None,
            standing,
        }));
        let live = Live {
            tx: Arc::new(tx),
            running: false,
            keep: true,
            ready: raised(),
        };
        Arc::new(Schedules {
            live: Mutex::new(HashMap::from([(Scope::Single(name.to_string()), live)])),
            host: None,
            left: Mutex::default(),
            unversioned: Mutex::default(),
        })
    }

    /// For `host`: the fleet's apps, kept current while somebody is viewing them.
    pub(crate) fn hosted(host: Arc<Host>) -> Arc<Schedules> {
        Arc::new(Schedules {
            live: Mutex::new(HashMap::new()),
            host: Some(host),
            left: Mutex::default(),
            unversioned: Mutex::default(),
        })
    }

    /// The newest generation of `run`'s or `serve`'s one app.
    pub(crate) fn current(&self, scope: &Scope) -> Option<Arc<Generation>> {
        let live = self.live.lock().expect("schedules");
        live.get(scope).map(|l| Arc::clone(&l.tx.borrow()))
    }

    /// Subscribe a connection that has just opened `opened` under `scope`, starting the
    /// schedule if it is not running. `viewer` is whoever the front door admitted, whose token
    /// bounds how long the connection is moved onto new rows — see [`Feed`].
    ///
    /// `None` for an app none of whose sources has a `refresh_secs`: there is nothing to keep
    /// current, so there is no channel to wait on and no task to run.
    ///
    /// The receiver's current value is the newest generation, which may be **newer than
    /// `opened`**: a refresh can land between a connection opening its app and subscribing
    /// here. The connection opens on the channel's generation whenever the two differ — see
    /// `connection` — which is right because the channel is never the one behind: a schedule
    /// tells its viewers before it replaces the resident slot. So a viewer arriving mid-refresh
    /// never starts on the rows the refresh replaced.
    ///
    /// **The first viewer back opens on what landed while nobody was watching.** A schedule
    /// runs only while somebody is viewing, so batches pushed meanwhile wait in their window,
    /// unread — no viewers, no work. Starting a schedule, this reads the app's pushed sources
    /// first, before the connection builds its opening frame, so that frame holds them; reading
    /// them after would show the first viewer back the snapshot the window filled past, the very
    /// staleness the rule exists to avoid. Pulled sources are not waited for: a read of theirs
    /// can take as long as a server takes to answer, and the schedule's first tick, made at once,
    /// brings them.
    ///
    /// **That read is the schedule's, and every viewer waits for it.** The task is spawned
    /// before anything here awaits, and reads the pushed sources as its first act: a viewer who
    /// leaves while it runs cannot leave the app marked as having a schedule with no task behind
    /// it, which would stop its refreshes until the process restarted. And a second viewer
    /// arriving during that read waits for the same read as the first, rather than opening on
    /// the rows it is replacing.
    pub(crate) async fn subscribe(
        self: &Arc<Self>,
        scope: Scope,
        opened: &Arc<App>,
        viewer: Option<Viewer>,
    ) -> Option<Feed> {
        if !opened.sources.iter().any(|s| s.refresh_secs.is_some()) {
            return None;
        }
        let (generations, starting, mut ready) = self.entry(&scope, opened);
        if let Some((tx, raise)) = starting {
            tokio::spawn(start(Arc::clone(self), scope.clone(), tx, raise));
        }
        // An error is a task that ended without raising it — it panicked — and then there is no
        // read to wait for: the viewer opens on what the channel holds, as before.
        let _ = ready.wait_for(|read| *read).await;
        Some(Feed {
            generations,
            viewer,
            scope,
        })
    }

    /// `scope`'s channel, made if this is the first viewer, and a receiver on it — with the
    /// sender and a ready flag to raise when its schedule is not running, for the caller to
    /// start it — and a receiver on that flag, for every viewer to wait on.
    #[allow(clippy::type_complexity)]
    fn entry(
        &self,
        scope: &Scope,
        opened: &Arc<App>,
    ) -> (
        watch::Receiver<Arc<Generation>>,
        Option<(Arc<watch::Sender<Arc<Generation>>>, watch::Sender<bool>)>,
        watch::Receiver<bool>,
    ) {
        let mut live = self.live.lock().expect("schedules");
        let entry = live.entry(scope.clone()).or_insert_with(|| {
            // Under `host`, the generation a schedule starts from says what its sessions share
            // as well, like every generation after it. A connection that subscribes late can
            // find a newer generation than the app it opened, and it moves its lease onto
            // whichever it opens on — so every generation has to be able to say.
            let lease = self.host.as_ref().map(|_| Basis {
                baseline: Arc::new(SharedBaseline::of(opened)),
                source_bytes: Footprint::of(opened).source_bytes,
            });
            // Where the sources stood when this app's last schedule stopped, if one did and it is
            // remembered. Otherwise when the resident rows were read is not recorded — at
            // admission — so they carry no age until this schedule reads them.
            let standing = self
                .left
                .lock()
                .expect("left")
                .recall(scope)
                .unwrap_or_else(|| standing_of(opened, None));
            let (tx, _) = watch::channel(Arc::new(Generation {
                app: Arc::clone(opened),
                lease,
                standing,
            }));
            Live {
                tx: Arc::new(tx),
                running: false,
                keep: false,
                ready: raised(),
            }
        });
        let generations = entry.tx.subscribe();
        let starting = (!entry.running).then(|| {
            entry.running = true;
            // Lowered only when there is something to read first: an app with no pushed source
            // opens at once, as it always has.
            let pushes = opened.sources.iter().any(|b| b.push.is_some());
            let (raise, ready) = watch::channel(!pushes);
            entry.ready = ready;
            (Arc::clone(&entry.tx), raise)
        });
        (generations, starting, entry.ready.clone())
    }

    /// Read `scope`'s pushed sources now, if they moved, and publish what came of it — as its
    /// schedule's first act, so the first viewers back open on it. See [`Schedules::subscribe`].
    async fn read_pushed(&self, scope: &Scope, tx: &watch::Sender<Arc<Generation>>) {
        let (pushed, mut seen) = {
            let app = &tx.borrow().app;
            let pushed: BTreeSet<String> = app
                .sources
                .iter()
                .filter(|b| b.push.is_some())
                .map(|b| b.cell.clone())
                .collect();
            let seen: BTreeMap<String, Version> = app
                .sources
                .iter()
                .map(|b| (b.cell.clone(), b.loaded_version))
                .collect();
            (pushed, seen)
        };
        if !pushed.is_empty() {
            refresh(self, scope, tx, &mut seen, pushed).await;
        }
    }

    /// Called by a schedule whose last viewer has gone. Stops it unless a viewer arrived in
    /// the meantime, and drops the entry unless it is the one app `run` holds.
    ///
    /// Under the same lock [`Schedules::subscribe`] takes, which is what makes the two agree:
    /// a viewer who subscribes after this has decided either finds the schedule still running
    /// or starts a new one.
    fn unwatched(&self, scope: &Scope) -> bool {
        let mut live = self.live.lock().expect("schedules");
        let Some(entry) = live.get_mut(scope) else {
            return true;
        };
        if entry.tx.receiver_count() > 0 {
            return false;
        }
        if entry.keep {
            entry.running = false;
        } else if let Some(entry) = live.remove(scope) {
            let standing = Arc::clone(&entry.tx.borrow().standing);
            self.left
                .lock()
                .expect("left")
                .remember(scope.clone(), standing);
            // A schedule that stops forgets which of its sources it has spoken of, so the set
            // holds only live schedules' and the next one to start says its line again. Only a
            // schedule that is not kept stops this way: `run`'s and `serve`'s never do.
            self.unversioned
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(said, _)| said != scope);
        }
        true
    }
}

/// A schedule's first act, then the schedule: read what the pushed sources took while nobody was
/// viewing, raise the flag the viewers who started it are waiting on, and keep the app current.
async fn start(
    schedules: Arc<Schedules>,
    scope: Scope,
    tx: Arc<watch::Sender<Arc<Generation>>>,
    ready: watch::Sender<bool>,
) {
    schedules.read_pushed(&scope, &tx).await;
    ready.send_replace(true);
    drop(ready);
    schedule(schedules, scope, tx).await;
}

/// One app's schedule, until nobody is watching it.
async fn schedule(
    schedules: Arc<Schedules>,
    scope: Scope,
    tx: Arc<watch::Sender<Arc<Generation>>>,
) {
    let start = Arc::clone(&tx.borrow().app);
    // What each source was last read as. Starts from the generation being shown, so the first
    // check compares against the rows on screen rather than against the compile's.
    let mut seen: BTreeMap<String, Version> = start
        .sources
        .iter()
        .map(|b| (b.cell.clone(), b.loaded_version))
        .collect();
    // Each source on its own interval, and every one due at once: whoever started this
    // schedule is looking at rows that may be as old as the last time anybody was.
    let now = Instant::now();
    let mut due: BTreeMap<String, (Duration, Instant)> = start
        .sources
        .iter()
        .filter_map(|b| {
            // A zero interval would be a busy loop against a database. One second is the
            // finest a manifest can mean, and the floor.
            b.refresh_secs
                .map(|s| (b.cell.clone(), (Duration::from_secs(s.max(1)), now)))
        })
        .collect();
    drop(start);

    loop {
        let Some(wake) = due.values().map(|(_, at)| *at).min() else {
            return;
        };
        tokio::select! {
            _ = tokio::time::sleep_until(wake) => {}
            _ = tx.closed() => {
                if schedules.unwatched(&scope) {
                    return;
                }
                continue;
            }
        }

        let now = Instant::now();
        let ready: BTreeSet<String> = due
            .iter()
            .filter(|(_, (_, at))| *at <= now)
            .map(|(cell, _)| cell.clone())
            .collect();
        for cell in &ready {
            if let Some((every, at)) = due.get_mut(cell) {
                // An interval the clock cannot add is one this schedule waits out for good,
                // rather than a panic that would end every source's schedule with it.
                *at = now.checked_add(*every).unwrap_or(now + FOR_GOOD);
            }
        }

        refresh(&schedules, &scope, &tx, &mut seen, ready).await;
    }
}

/// The most sources [`first_unversioned`] remembers having spoken of. Past it, it says no more:
/// a line every tick is the noise this exists to avoid.
const UNVERSIONED_CAP: usize = 4096;

/// The line for each source just read that gave **no version** to compare — an HTTP server that
/// sends neither an `ETag` nor a `Last-Modified` is the one that does today — and has not been
/// spoken of before.
///
/// Such a source is read whole on every tick of its schedule, since nothing it says can show it
/// is unchanged: never stale, and possibly expensive, which an operator should hear about once
/// rather than infer from a bill. Said once per source per schedule — for the life of the process
/// under `run` and `serve`, and again each time an app is opened under `host` — to stderr beside
/// every other refresh line.
fn first_unversioned(
    said: &Mutex<HashSet<(Scope, String)>>,
    scope: &Scope,
    app: &App,
    reading: &dagpane_app::refresh::Reading,
) -> Vec<String> {
    let mut said = said.lock().unwrap_or_else(|e| e.into_inner());
    let mut lines = Vec::new();
    for (cell, outcome) in &reading.sources {
        let SourceRefresh::Reloaded { now, .. } = outcome else {
            continue;
        };
        let key = (scope.clone(), cell.clone());
        if now.is_known() || said.contains(&key) || said.len() >= UNVERSIONED_CAP {
            continue;
        }
        said.insert(key);
        let bound = app.sources.iter().find(|b| &b.cell == cell);
        let what = bound.map_or_else(|| cell.clone(), |b| b.source.describe());
        let every = bound
            .and_then(|b| b.refresh_secs)
            .map_or_else(String::new, |s| format!(" every {} s", s.max(1)));
        lines.push(format!(
            "dagpane: {scope}: {cell} — {what} gives no version to tell one read from the next \
             (an HTTP server sends no ETag or Last-Modified, say), so it is read whole{every} \
             while anyone is viewing; a source that gives one is read only when it moved. Said once."
        ));
    }
    lines
}

/// Read the sources in `ready` that moved since `seen`, and tell `scope`'s viewers what came of
/// it: new rows as a new generation, a failure or a recovery as a relabel, nothing at all when
/// nothing moved. What a schedule does every tick, and what the first viewer back has done for
/// the pushed sources before they see anything — see [`Schedules::subscribe`].
async fn refresh(
    schedules: &Schedules,
    scope: &Scope,
    tx: &watch::Sender<Arc<Generation>>,
    seen: &mut BTreeMap<String, Version>,
    ready: BTreeSet<String>,
) {
    let (app, standing) = {
        let current = tx.borrow();
        (Arc::clone(&current.app), Arc::clone(&current.standing))
    };
    // The ceiling a refreshed fleet app has to fit under on its own, as an admission does.
    let budget = schedules.host.as_ref().map(|h| h.budget().max_bytes);
    let previous = seen.clone();
    let reading_these = ready.clone();
    // Off the async workers: a read is a file, an HTTP request or a query, and building the
    // new graph hashes every row that came back. A connection's pass must not wait behind
    // either.
    let outcome = tokio::task::spawn_blocking(move || {
        let reading = read(
            &app,
            &previous,
            RefreshOutcome::IfChanged,
            |b| reading_these.contains(&b.cell),
            dagpane_app::source_builder,
        );
        let next = match app.with_sources(&reading) {
            Ok(Some(next)) => Arc::new(next),
            Ok(None) => return (reading, Ok(None)),
            // `read` has already refused rows of another shape, so the graph refusing them
            // too is this process disagreeing with itself.
            Err(e) => return (reading, Err((FailureReason::Internal, e.to_string()))),
        };
        // Under `host`, what a lease moving with its session needs, weighed here, off the
        // workers. Refused before anybody is told, if it could not fit the budget even alone.
        let lease = match budget {
            Some(max_bytes) => {
                let source_bytes = Footprint::of(&next).source_bytes;
                if source_bytes > max_bytes {
                    return (
                        reading,
                        Err((
                            FailureReason::OverBudget,
                            format!(
                                "its sources would hold {source_bytes} bytes and the budget \
                                 is {max_bytes}"
                            ),
                        )),
                    );
                }
                Some(Basis {
                    baseline: Arc::new(SharedBaseline::of(&next)),
                    source_bytes,
                })
            }
            None => None,
        };
        (reading, Ok(Some((next, lease))))
    })
    .await;
    let at = unix_ms(SystemTime::now());
    let mut now_standing = standing.as_ref().clone();
    let Ok((reading, next)) = outcome else {
        // The read panicked. Nothing was applied, and the next tick tries again — and every
        // source it was reading is failing until then, for a reason that is this process's.
        eprintln!("dagpane: refresh of {scope} failed unexpectedly; keeping the rows it had");
        for cell in &ready {
            failed(&mut now_standing, cell, FailureReason::Internal, at);
        }
        relabel(tx, standing, now_standing);
        return;
    };

    // What was read counts as seen only if it was taken: applied, or identical to what is
    // already held. A generation refused — over the budget — keeps the versions it had, so
    // the next tick reads it, refuses it and says so again, exactly as a refusal inside
    // `read` does. Recording it would make one refusal the last anybody heard of it.
    if next.is_ok() {
        seen.extend(reading.versions.clone());
    }
    for (cell, error) in reading.failed() {
        let unread = tx
            .borrow()
            .app
            .sources
            .iter()
            .any(|b| b.cell == cell && b.unread.is_some());
        let keeping = if unread {
            "it has no rows yet"
        } else {
            "keeping the rows it had"
        };
        eprintln!("dagpane: refresh of {scope}: {cell} — {error}; {keeping}");
    }
    // The app taken out of the channel first, so its borrow is not held across the lock.
    let current = Arc::clone(&tx.borrow().app);
    let said = first_unversioned(&schedules.unversioned, scope, &current, &reading);
    for line in said {
        eprintln!("{line}");
    }
    // Where each source read this tick stands now. Its own failure is its own; a refusal of
    // the whole generation is every source whose new rows it refused; and a source read
    // without trouble is no longer failing, on new rows only when they are now served — or on
    // the same rows under a new label, which is a new version of the table they are.
    let applied = matches!(next, Ok(Some(_)));
    for (cell, outcome) in &reading.sources {
        match (outcome, &next) {
            (SourceRefresh::Failed { error }, _) => {
                failed(&mut now_standing, cell, FailureReason::of(error), at);
            }
            (SourceRefresh::Reloaded { .. }, Err((reason, _))) => {
                failed(&mut now_standing, cell, *reason, at);
            }
            (SourceRefresh::Reloaded { now, label, .. }, _)
                if applied || relabelled(&now_standing, cell, label.as_ref()) =>
            {
                let read = Read {
                    version: now,
                    at,
                    label: label.as_ref(),
                };
                answered(&mut now_standing, cell, Some(read));
            }
            _ => answered(&mut now_standing, cell, None),
        }
    }
    let now_standing = Arc::new(now_standing);
    match next {
        Ok(Some((app, lease))) => {
            let read: Vec<String> = reading
                .sources
                .iter()
                .filter(|(_, o)| o.reloaded())
                .map(|(cell, o)| format!("{cell} {o}"))
                .collect();
            println!(
                "dagpane: refreshed {scope} — {}; {} viewer(s) moved onto it",
                read.join(", "),
                tx.receiver_count()
            );
            let generation = Arc::new(Generation {
                app,
                lease,
                standing: now_standing,
            });
            // The viewers first and the resident slot second, and the order is the point. A
            // viewer who opens the app between the two finds the slot behind the channel,
            // and a connection moves forward onto the channel's generation; the other order
            // would leave a window in which the slot was ahead, and a viewer opening in it
            // would be moved back onto the rows the refresh replaced.
            tx.send_replace(Arc::clone(&generation));
            if let (Some(host), Scope::Admission(key, admission)) = (&schedules.host, &scope) {
                if let Err(e) = host.reload(key, *admission, Arc::clone(&generation.app)) {
                    eprintln!(
                        "dagpane: refresh of {scope} reached its viewers and not the resident \
                         copy: {e}"
                    );
                }
            }
        }
        // Read, and every row the same: nothing to tell anyone — unless a source that was
        // failing answered, or the same rows came back as another version of their table,
        // which is worth a relabel and nothing more.
        Ok(None) => relabel(tx, standing, now_standing),
        Err((_, reason)) => {
            eprintln!("dagpane: refresh of {scope} refused: {reason}; keeping the rows it had");
            relabel(tx, standing, now_standing);
        }
    }
}

/// Tell the viewers that the sources' standing moved from `was` to `now`, if it did: a new
/// generation over the same rows, which a connection answers with `source_status` frames and
/// no pass. Nothing is published when nothing moved, so a source that goes on failing for the
/// same reason, or goes on answering with the same rows under the same label, costs nobody a
/// frame.
fn relabel(
    tx: &watch::Sender<Arc<Generation>>,
    was: Arc<Vec<SourceFreshness>>,
    now: impl Into<Arc<Vec<SourceFreshness>>>,
) {
    let now = now.into();
    if *now == *was {
        return;
    }
    tx.send_modify(|current| {
        *current = Arc::new(Generation {
            app: Arc::clone(&current.app),
            lease: current.lease.clone(),
            standing: now,
        });
    });
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use dagpane_app::{BytesSource, FileFormat, Loaded, Source, SourceError, Sources};
    use dagpane_core::frame::{Frame, FrameBuilder};
    use dagpane_core::ColumnType;
    use dagpane_host::{AppId, Budget, MemAppSource};

    use super::*;

    const MANIFEST: &str = r#"
[app]
title = "growing"

[[source]]
name = "sales"
csv = "sales.csv"
refresh_secs = 1

[[cell]]
name = "rows"
from = "sales"
[[cell.step]]
count = true

[[pane]]
cell = "rows"
metric = { label = "Rows" }
"#;

    fn csv(rows: usize) -> String {
        let mut text = String::from("region,amount\n");
        for i in 0..rows {
            text.push_str(&format!("r{},{}.0\n", i % 4, i * 10));
        }
        text
    }

    /// A few rows until it grows, then more than the host's budget holds — and every read
    /// counted, which is the only way to see a schedule decide not to read.
    #[derive(Debug)]
    struct Growing {
        small: BytesSource,
        big: BytesSource,
        grown: AtomicBool,
        loads: AtomicUsize,
    }

    impl Growing {
        fn now(&self) -> &BytesSource {
            if self.grown.load(Ordering::SeqCst) {
                &self.big
            } else {
                &self.small
            }
        }
    }

    impl Source for Growing {
        fn describe(&self) -> String {
            "growing rows".to_string()
        }
        fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
            self.now().schema()
        }
        fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
            self.loads.fetch_add(1, Ordering::SeqCst);
            self.now().load(into)
        }
        fn version(&self) -> Result<Version, SourceError> {
            self.now().version()
        }
    }

    #[tokio::test]
    async fn a_refresh_refused_for_the_budget_is_read_and_refused_again_every_interval() {
        let growing = Arc::new(Growing {
            small: BytesSource::new("sales.csv", FileFormat::Csv, csv(10)),
            big: BytesSource::new("sales.csv", FileFormat::Csv, csv(20_000)),
            grown: AtomicBool::new(false),
            loads: AtomicUsize::new(0),
        });
        let sources: BTreeMap<String, Arc<dyn Source>> =
            BTreeMap::from([("sales".to_string(), Arc::clone(&growing) as Arc<dyn Source>)]);
        let manifest = dagpane_app::manifest::parse(MANIFEST).unwrap();
        let app = Arc::new(
            dagpane_app::compile_with(
                &manifest,
                Sources::Bound {
                    sources: &sources,
                    renderers: &BTreeMap::new(),
                },
            )
            .unwrap(),
        );
        // Room for the ten rows the app compiled with, and nowhere near twenty thousand.
        let small = Footprint::of(&app).source_bytes;
        let host = Arc::new(Host::new(
            Arc::new(MemAppSource::new()),
            Budget::new(small * 4, Duration::from_secs(3600)),
        ));
        let schedules = Schedules::hosted(host);

        growing.grown.store(true, Ordering::SeqCst);
        let before = growing.loads.load(Ordering::SeqCst);
        let key = AppKey::new(
            AppId::parse("sales").unwrap(),
            dagpane_host::manifest_digest(MANIFEST),
        );
        let viewer = schedules
            .subscribe(Scope::Admission(key, 0), &app, None)
            .await
            .expect("a scheduled source");
        // Ticks at about 0, 1 and 2 seconds: the first checks at once, as a first viewer's
        // schedule does, and each is refused.
        tokio::time::sleep(Duration::from_millis(2_800)).await;

        let reads = growing.loads.load(Ordering::SeqCst) - before;
        assert!(
            reads >= 3,
            "{reads} read(s) in three intervals: a refused refresh was recorded as seen, so \
             the schedule stopped reading it — and stopped saying it had refused it"
        );
        assert!(
            Arc::ptr_eq(&viewer.generations.borrow().app, &app),
            "a viewer was moved onto rows the budget refused"
        );
    }

    /// A mart's `@latest`: the same ten rows whichever version is promoted, labelled with the
    /// version that is — and a version that never repeats, so every tick reads it.
    #[derive(Debug)]
    struct Promoting {
        rows: BytesSource,
        promoted: Mutex<&'static str>,
    }

    impl Source for Promoting {
        fn describe(&self) -> String {
            "a mart's latest".to_string()
        }
        fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
            self.rows.schema()
        }
        fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
            self.rows.load(into)
        }
        fn load_labelled(&self, into: Box<dyn FrameBuilder>) -> Result<Loaded, SourceError> {
            Ok(Loaded {
                frame: self.rows.load(into)?,
                label: Some(Label {
                    table: Some("marts/sales".to_string()),
                    version: Some(self.promoted.lock().unwrap().to_string()),
                    ..Label::default()
                }),
            })
        }
        fn version(&self) -> Result<Version, SourceError> {
            Ok(Version::unknowable())
        }
    }

    /// A version promoted with exactly the rows of the one before moves no rows — the engine
    /// sees the same table and repaints nothing — and the page must still stop saying it reads
    /// the one before. The standing moves onto the new label, over the same rows; and a read
    /// that finds the same rows under the same label publishes nothing at all.
    #[tokio::test]
    async fn the_same_rows_promoted_as_a_new_version_move_the_label_and_no_rows() {
        let promoting = Arc::new(Promoting {
            rows: BytesSource::new("sales.csv", FileFormat::Csv, csv(10)),
            promoted: Mutex::new("v20261129T120000Z"),
        });
        let sources: BTreeMap<String, Arc<dyn Source>> = BTreeMap::from([(
            "sales".to_string(),
            Arc::clone(&promoting) as Arc<dyn Source>,
        )]);
        let manifest = dagpane_app::manifest::parse(MANIFEST).unwrap();
        let app = Arc::new(
            dagpane_app::compile_with(
                &manifest,
                Sources::Bound {
                    sources: &sources,
                    renderers: &BTreeMap::new(),
                },
            )
            .unwrap(),
        );
        let label_of = |standing: &[SourceFreshness]| {
            standing[0]
                .label
                .as_ref()
                .and_then(|label| label.version.clone())
        };
        let schedules = Schedules::single(Arc::clone(&app), "door");
        let mut feed = schedules
            .subscribe(Scope::Single("door".to_string()), &app, None)
            .await
            .expect("a scheduled source");
        let (_, opened) = feed.opening(&app, SystemTime::now());
        assert_eq!(
            opened[0].label.as_ref().and_then(|l| l.table.as_deref()),
            Some("marts/sales"),
            "the compile's read labelled the rows it brought"
        );
        assert_eq!(label_of(&opened).as_deref(), Some("v20261129T120000Z"));

        // Two ticks reading the same rows under the same label: nothing to tell anybody.
        tokio::time::sleep(Duration::from_millis(2_200)).await;
        assert!(
            !feed.generations.has_changed().unwrap(),
            "the same rows under the same label were published: {:?}",
            feed.generations.borrow().standing
        );

        // Promoted, with the same rows.
        *promoting.promoted.lock().unwrap() = "v20261130T040000Z";
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let generation = Arc::clone(&feed.generations.borrow_and_update());
            if label_of(&generation.standing).as_deref() == Some("v20261130T040000Z") {
                assert!(
                    Arc::ptr_eq(&generation.app, &app),
                    "the same rows built a new generation"
                );
                assert_eq!(generation.standing[0].state, SourceState::Ok);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the page still says it reads {:?}: the same rows under a new version left \
                 the label where it was",
                label_of(&generation.standing)
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The app over ten rows, compiled again for each call: two calls are two generations.
    fn compiled() -> Arc<App> {
        let sources: BTreeMap<String, Arc<dyn Source>> = BTreeMap::from([(
            "sales".to_string(),
            Arc::new(BytesSource::new("sales.csv", FileFormat::Csv, csv(10))) as Arc<dyn Source>,
        )]);
        let manifest = dagpane_app::manifest::parse(MANIFEST).unwrap();
        Arc::new(
            dagpane_app::compile_with(
                &manifest,
                Sources::Bound {
                    sources: &sources,
                    renderers: &BTreeMap::new(),
                },
            )
            .unwrap(),
        )
    }

    /// Somebody the door let in on a token good for five minutes.
    fn alice() -> Viewer {
        use base64::Engine;
        use dagpane_auth::{Access, Algorithm, Jwks, Policy};
        use ring::rand::SystemRandom;
        use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};

        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let point = pair.public_key().as_ref();
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let jwks = Jwks::parse(&format!(
            r#"{{"keys":[{{"kty":"EC","crv":"P-256","use":"sig","kid":"k1","x":"{}","y":"{}"}}]}}"#,
            b64.encode(&point[1..33]),
            b64.encode(&point[33..65]),
        ))
        .unwrap();
        let exp = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 300;
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::ES256);
        header.kid = Some("k1".into());
        let token = jsonwebtoken::encode(
            &header,
            &serde_json::json!({
                "sub": "alice", "iss": "https://idp.test", "aud": "dagpane", "exp": exp,
            }),
            &jsonwebtoken::EncodingKey::from_ec_der(pkcs8.as_ref()),
        )
        .unwrap();
        Policy {
            issuer: "https://idp.test".into(),
            audience: "dagpane".into(),
            algorithms: BTreeSet::from([Algorithm::ES256]),
            leeway_seconds: 0,
            access: Access::AnyApp,
        }
        .admit(&jwks, &token, "door")
        .unwrap()
    }

    #[tokio::test]
    async fn rows_read_between_the_door_and_the_socket_go_only_to_a_token_that_still_holds() {
        // The window is the upgrade — milliseconds — so no socket test can aim at it; this is
        // the decision itself. Nothing below awaits, so the schedule `subscribe` starts never
        // runs, and every generation here is one the test published.
        let app = compiled();
        let schedules = Schedules::single(Arc::clone(&app), "door");
        let scope = Scope::Single("door".to_string());
        let mut feed = schedules
            .subscribe(scope.clone(), &app, Some(alice()))
            .await
            .expect("a scheduled source");
        let later = SystemTime::now() + Duration::from_secs(3_600);

        // Nothing read since the door: the connection opens on what it was handed, and a token
        // that has run out since changes nothing — what it was admitted to, it may see.
        assert!(matches!(
            feed.opening(&app, SystemTime::now()).0,
            Opening::Admitted
        ));
        assert!(matches!(feed.opening(&app, later).0, Opening::Admitted));

        // A refresh lands between the door and the socket being up.
        let newer = compiled();
        schedules.live.lock().unwrap()[&scope]
            .tx
            .send_replace(Arc::new(Generation {
                standing: standing_of(&newer, None),
                app: Arc::clone(&newer),
                lease: None,
            }));
        match feed.opening(&app, SystemTime::now()).0 {
            Opening::Newer(generation) => assert!(Arc::ptr_eq(&generation.app, &newer)),
            other => panic!("a token that holds opens on the newest rows, not {other:?}"),
        }
        match feed.opening(&app, later).0 {
            Opening::Expired(subject) => assert_eq!(subject, "alice"),
            other => panic!("a token that has run out was opened on new rows: {other:?}"),
        }

        // With no front door there is nothing to run out.
        let mut open = schedules.subscribe(scope, &app, None).await.unwrap();
        assert!(matches!(open.opening(&app, later).0, Opening::Newer(_)));
    }

    /// Under `host` a schedule whose last viewer leaves is dropped. The next viewer's opening
    /// frame is all that can tell them a source is failing — the change was announced to
    /// viewers who have gone — so it says what the last viewer was told, not "ok".
    #[tokio::test]
    async fn a_viewer_opening_an_app_nobody_was_watching_is_told_what_the_last_one_was() {
        // Nothing below awaits, so no schedule `subscribe` starts ever runs: every standing
        // here is one the test published.
        let app = compiled();
        let host = Arc::new(Host::new(
            Arc::new(MemAppSource::new()),
            Budget::new(u64::MAX / 2, Duration::from_secs(3600)),
        ));
        let schedules = Schedules::hosted(host);
        let key = AppKey::new(
            AppId::parse("sales").unwrap(),
            dagpane_host::manifest_digest(MANIFEST),
        );
        let scope = Scope::Admission(key, 0);
        let first = schedules
            .subscribe(scope.clone(), &app, None)
            .await
            .unwrap();

        // The source starts failing while the first viewer watches.
        let mut failing = standing_of(&app, None).as_ref().clone();
        failing[0].state = SourceState::Failing {
            since_unix_ms: 7,
            reason: FailureReason::Unreachable,
        };
        let failing = Arc::new(failing);
        schedules.live.lock().unwrap()[&scope]
            .tx
            .send_replace(Arc::new(Generation {
                app: Arc::clone(&app),
                lease: None,
                standing: Arc::clone(&failing),
            }));

        // They leave, and the schedule with them.
        drop(first);
        assert!(schedules.unwatched(&scope));
        assert!(!schedules.live.lock().unwrap().contains_key(&scope));

        // The next viewer opens on what the last one was told.
        let mut next = schedules.subscribe(scope, &app, None).await.unwrap();
        let (_, standing) = next.opening(&app, SystemTime::now());
        assert_eq!(standing, failing);
    }

    /// A first viewer who leaves while its schedule's first read runs leaves a schedule behind
    /// it, not an app marked as having one with no task: the next viewer opens on what that
    /// read brought, and the app keeps being read.
    #[tokio::test]
    async fn a_viewer_who_leaves_while_the_first_read_runs_strands_no_schedule() {
        let app = Arc::new(
            dagpane_app::compile(
                &dagpane_app::manifest::parse(
                    r#"
[app]
title = "Live"

[[source]]
name = "orders"
push = { window = "1h", max_rows = 10, coalesce = "1s" }

[[source.column]]
name = "n"
type = "int"

[[cell]]
name = "count"
from = "orders"
[[cell.step]]
count = true

[[pane]]
cell = "count"
metric = { label = "Orders" }
"#,
                )
                .unwrap(),
                std::path::Path::new("."),
            )
            .unwrap(),
        );
        let held = |app: &App| {
            let id = app.graph.id("orders").unwrap();
            app.graph
                .initial(id)
                .and_then(|outcome| outcome.value())
                .and_then(dagpane_core::Value::as_frame)
                .map(|frame| frame.rows())
        };
        let rows: Arc<dyn Frame> = Arc::new(
            dagpane_core::Table::new(vec![dagpane_core::Column::int("n", vec![Some(1), Some(2)])])
                .unwrap(),
        );
        app.push("orders")
            .unwrap()
            .append("b1", rows, SystemTime::now())
            .unwrap();
        let schedules = Schedules::single(Arc::clone(&app), "door");
        let scope = Scope::Single("door".to_string());

        // The first viewer goes before its subscribe can finish: polled once, as a connection
        // is before it waits on anything, and dropped, as it is when its socket closes.
        {
            let first = std::pin::pin!(schedules.subscribe(scope.clone(), &app, None));
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            let _ = std::future::Future::poll(first, &mut cx);
        }

        let feed = schedules
            .subscribe(scope, &app, None)
            .await
            .expect("a feed");
        let shown = Arc::clone(&feed.generations.borrow().app);
        assert_eq!(
            held(&shown),
            Some(2),
            "opened on the rows the read replaced"
        );
    }

    #[test]
    fn what_stopped_schedules_left_is_bounded_and_forgets_the_oldest_first() {
        let mut left = Left::default();
        let scope = |n: usize| Scope::Single(format!("app{n}"));
        let standing = Arc::new(Vec::new());
        for n in 0..=LEFT_CAP {
            left.remember(scope(n), Arc::clone(&standing));
        }
        assert_eq!(left.standing.len(), LEFT_CAP);
        assert!(left.recall(&scope(0)).is_none(), "the oldest was kept");
        assert!(left.recall(&scope(LEFT_CAP)).is_some());
        // Recalled once, it is gone: the schedule it starts holds it now.
        assert!(left.recall(&scope(LEFT_CAP)).is_none());
        assert_eq!(left.order.len(), left.standing.len());
    }
    /// A source read with no version to compare is said once — per source, per scope — and a
    /// source that sends one is never said at all.
    #[test]
    fn a_source_with_no_version_is_said_once() {
        let app = dagpane_app::compile(
            &dagpane_app::manifest::parse(
                r#"
[app]
title = "Live"

[[source]]
name = "orders"
push = { window = "1h", max_rows = 10, coalesce = "1s" }

[[source.column]]
name = "n"
type = "int"

[[cell]]
name = "count"
from = "orders"
[[cell.step]]
count = true

[[pane]]
cell = "count"
metric = { label = "Orders" }
"#,
            )
            .unwrap(),
            std::path::Path::new("."),
        )
        .unwrap();
        let reading = |now: Version| dagpane_app::refresh::Reading {
            sources: vec![(
                "orders".to_string(),
                SourceRefresh::Reloaded {
                    was: Version::unknowable(),
                    now,
                    rows: 0,
                    undeclared: Vec::new(),
                    label: None,
                },
            )],
            values: Vec::new(),
            versions: BTreeMap::new(),
        };
        let said = Mutex::default();
        let (sales, other) = (Scope::Single("sales".into()), Scope::Single("other".into()));
        let first = first_unversioned(&said, &sales, &app, &reading(Version::unknowable()));
        assert_eq!(first.len(), 1, "{first:?}");
        assert!(
            first[0].contains("orders") && first[0].contains("no version"),
            "{first:?}"
        );
        assert!(first_unversioned(&said, &sales, &app, &reading(Version::unknowable())).is_empty());
        // Another admission's copy of it is its own source, said once too.
        assert_eq!(
            first_unversioned(&said, &other, &app, &reading(Version::unknowable())).len(),
            1
        );
        // What the window reported when the app compiled: a version made from what it holds.
        let known = app.sources[0].loaded_version;
        assert!(known.is_known());
        assert!(first_unversioned(&Mutex::default(), &sales, &app, &reading(known)).is_empty());
    }
}
