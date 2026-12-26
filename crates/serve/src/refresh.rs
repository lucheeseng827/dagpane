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
//! **A source read from a store of snapshots is read here like any other, and says more.** What
//! this process reads is a copy that a worker keeps, so how old its rows are and whether anything
//! is wrong with them are the origin's to say and the worker's to pass on
//! ([`Source::upstream`](dagpane_app::Source::upstream)). A page and `/metrics` show those, and not
//! when this process last asked the store. Asking costs one small request, so it is made at least
//! every thirty seconds, and before the first viewer back sees anything.
//!
//! **A refresh changes rows, never their shape**, and a refusal keeps the rows the app had —
//! see `dagpane_app::refresh::read`. Every refusal and every failure is printed: a dashboard
//! that has quietly stopped refreshing is the failure this module most needs to make visible.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use dagpane_app::refresh::{read, RefreshOutcome, SourceRefresh};
use dagpane_app::{
    App, BoundSource, FailureReason, Label, SourceError, SourceFreshness, SourceLabel, SourceState,
    Upstream, UpstreamFailure, Version,
};
use dagpane_auth::Viewer;
use dagpane_host::{AppKey, AppSlot, Footprint, Host, SharedBaseline};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::metrics::{Check, SourceCounters, Standing, Standings};

/// How far off "never" is, for a deadline the clock cannot reach: thirty years.
const FOR_GOOD: Duration = Duration::from_secs(30 * 365 * 24 * 60 * 60);

/// The longest a source read from a store of snapshots goes unchecked while somebody is viewing,
/// however long its manifest's interval is. The interval is how often the *origin* is read, and a
/// replica that waited as long again would show an hourly source up to an hour later than the
/// worker published it — for want of one small request.
const COPY_CHECKED_EVERY: Duration = Duration::from_secs(30);

/// How long the first viewer back waits for the sources read from a store of snapshots. Long
/// enough for a small request to a store that is well and for the rows of most dashboards, and
/// short enough that a store that is not leaves them looking at the rows of last time rather than
/// at nothing.
const FIRST_LOOK: Duration = Duration::from_secs(2);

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
///
/// A copy that somebody else keeps up to date was read when they read it, and is failing while
/// they cannot, whatever this process has to say about its own read.
fn standing_of(app: &App, as_of: Option<SystemTime>) -> Arc<Vec<SourceFreshness>> {
    let now = unix_ms(SystemTime::now());
    Arc::new(
        app.sources
            .iter()
            .map(|b| {
                let upstream = b.source.upstream();
                match &b.unread {
                    None => SourceFreshness {
                        source: b.cell.clone(),
                        version: Some(b.loaded_version.to_string()),
                        as_of_unix_ms: match &upstream {
                            Some(upstream) => upstream.read_unix_ms,
                            None => as_of.map(unix_ms),
                        },
                        every_secs: b.refresh_secs,
                        state: upstream
                            .and_then(|u| u.failing)
                            .map_or(SourceState::Ok, |failing| state_of(&failing)),
                        label: b.loaded_label.as_ref().map(SourceLabel::from),
                    },
                    Some(error) => SourceFreshness {
                        source: b.cell.clone(),
                        version: None,
                        as_of_unix_ms: None,
                        every_secs: b.refresh_secs,
                        state: never_read(upstream).map_or_else(
                            || SourceState::Failing {
                                since_unix_ms: now,
                                reason: FailureReason::of(error),
                            },
                            |failing| state_of(&failing),
                        ),
                        label: None,
                    },
                }
            })
            .collect(),
    )
}

/// What a page is told of an origin that cannot be read.
fn state_of(failing: &UpstreamFailure) -> SourceState {
    SourceState::Failing {
        since_unix_ms: failing.since_unix_ms,
        reason: FailureReason::of(&failing.error),
    }
}

/// Why nobody has ever read an origin, where that is why this process has no rows of it: that it
/// has found no copy is only what follows.
fn never_read(upstream: Option<Upstream>) -> Option<UpstreamFailure> {
    upstream
        .filter(|u| u.read_unix_ms.is_none())
        .and_then(|u| u.failing)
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

/// `standing` after a source was found in the state its origin is in: see [`state_of`].
fn stands(standing: &mut [SourceFreshness], cell: &str, state: SourceState) {
    if let Some(f) = standing.iter_mut().find(|f| f.source == cell) {
        f.state = state;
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

impl Scope {
    /// The app's name as a metric labels it: the id `dagpane host` routes on, or the name
    /// `dagpane serve` took from the manifest's file. `app` for a caller that gave none, which is
    /// what the command line falls back to as well.
    fn app(&self) -> &str {
        match self {
            Scope::Single(name) if name.is_empty() => "app",
            Scope::Single(name) => name,
            Scope::Admission(key, _) => key.app_id.as_str(),
        }
    }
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
    /// When the rows this copy of the app was compiled with were read. The age of a source whose
    /// standing gives none, because nothing has read other rows since.
    loaded_at: std::time::Instant,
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
    /// What each check of a source came to, for `/metrics`. Its lock is its own and is taken
    /// with none of these held.
    checks: Arc<SourceCounters>,
    /// One moment by both clocks, for saying when a copy of an app was loaded: see
    /// [`Schedules::unix_ms_at`].
    epoch: (std::time::Instant, SystemTime),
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

    /// What it remembers of `scope`, left where it is.
    fn peek(&self, scope: &Scope) -> Option<&Arc<Vec<SourceFreshness>>> {
        self.standing.get(scope)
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
    pub(crate) fn single(app: Arc<App>, name: &str, checks: Arc<SourceCounters>) -> Arc<Schedules> {
        let scope = Scope::Single(name.to_string());
        let (loaded_at, now) = (std::time::Instant::now(), SystemTime::now());
        first_reads(&checks, &scope, &app, unix_ms(now));
        let standing = standing_of(&app, Some(now));
        for line in copies_failing(&scope, &app) {
            warn!("{line}");
        }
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
            loaded_at,
        };
        Arc::new(Schedules {
            live: Mutex::new(HashMap::from([(scope, live)])),
            host: None,
            left: Mutex::default(),
            unversioned: Mutex::default(),
            checks,
            epoch: (loaded_at, now),
        })
    }

    /// For `host`: the fleet's apps, kept current while somebody is viewing them.
    pub(crate) fn hosted(host: Arc<Host>, checks: Arc<SourceCounters>) -> Arc<Schedules> {
        Arc::new(Schedules {
            live: Mutex::new(HashMap::new()),
            host: Some(host),
            left: Mutex::default(),
            unversioned: Mutex::default(),
            checks,
            epoch: (std::time::Instant::now(), SystemTime::now()),
        })
    }

    /// Count what `slot`'s sources were read as when it was compiled. Called once per admission,
    /// by the open that compiled it.
    pub(crate) fn compiled(&self, slot: &AppSlot) {
        let scope = Scope::Admission(slot.key.clone(), slot.admission);
        let at = self.unix_ms_at(slot.loaded_at);
        first_reads(&self.checks, &scope, &slot.app, at);
        if !slot.app.sources.iter().any(|b| b.source.is_copy()) {
            return;
        }
        for line in copies_failing(&scope, &slot.app) {
            warn!("{line}");
        }
        // Worked out now and kept, not when somebody asks. A copy's worker says by when it will
        // have written again, and an app whose page was opened and nobody stayed to view is not
        // looked at again: asked later, it would seem that the worker had stopped, when it is this
        // process that has not been listening.
        let standing = standing_of(&slot.app, None);
        self.left.lock().expect("left").remember(scope, standing);
    }

    /// What the wall clock said at `at`, in milliseconds since the Unix epoch.
    ///
    /// The host keeps the moment it loaded an app as an [`std::time::Instant`], which no clock
    /// change can move and nobody outside the process can read. Worked out from one pair of
    /// readings kept for the life of the process, so that asked twice about one moment it says
    /// one thing: a timestamp that wandered by a millisecond from scrape to scrape would look
    /// like data that keeps arriving.
    fn unix_ms_at(&self, at: std::time::Instant) -> u64 {
        let (instant, wall) = self.epoch;
        unix_ms(wall + at.saturating_duration_since(instant))
    }

    /// The newest generation of `run`'s or `serve`'s one app.
    pub(crate) fn current(&self, scope: &Scope) -> Option<Arc<Generation>> {
        let live = self.live.lock().expect("schedules");
        live.get(scope).map(|l| Arc::clone(&l.tx.borrow()))
    }

    /// Subscribe a connection that has just opened `opened` under `scope`, starting the
    /// schedule if it is not running. `loaded_at` is when that copy of the app was compiled.
    /// `viewer` is whoever the front door admitted, whose token bounds how long the connection is
    /// moved onto new rows — see [`Feed`].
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
    /// brings them. Sources read from a store of snapshots are waited for, but for [`FIRST_LOOK`]
    /// and no longer: somebody has read them already, and a page that opened on yesterday's rows
    /// with today's one small request away would be wrong for no reason.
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
        loaded_at: std::time::Instant,
        viewer: Option<Viewer>,
    ) -> Option<Feed> {
        if !opened.sources.iter().any(|s| s.refresh_secs.is_some()) {
            return None;
        }
        let (generations, starting, mut ready) = self.entry(&scope, opened, loaded_at);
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
        loaded_at: std::time::Instant,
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
            // remembered. Otherwise a page is told no age for the rows the app was compiled with,
            // until this schedule reads others; `/metrics` has when they were loaded.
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
                loaded_at,
            }
        });
        let generations = entry.tx.subscribe();
        let starting = (!entry.running).then(|| {
            entry.running = true;
            // Lowered only when there is something to read first: an app with no pushed source, and
            // none in a store of snapshots, opens at once, as it always has.
            let first =
                opened.sources.iter().any(|b| b.push.is_some()) || !copies(opened).is_empty();
            let (raise, ready) = watch::channel(!first);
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

/// One copy of an app, as [`Schedules::standings`] finds it.
struct Copy {
    app: Arc<App>,
    standing: Arc<Vec<SourceFreshness>>,
    loaded_at: std::time::Instant,
    running: bool,
}

/// Where every source of every app held here stands: what `/metrics` shows of them.
///
/// Read from the generation each schedule last published — the same rows and the same standing
/// its viewers have — and, for an app of a host's that nobody is viewing, from its resident copy
/// and what its last schedule left. So there is no second record of any of it to fall behind.
impl Standings for Schedules {
    fn standings(&self) -> Vec<Standing> {
        // Before the locks below, and let go of: every open waits on the host's.
        let resident = self.host.as_ref().map(|h| h.resident()).unwrap_or_default();
        let resident: HashMap<Scope, Arc<AppSlot>> = resident
            .into_iter()
            .map(|slot| (Scope::Admission(slot.key.clone(), slot.admission), slot))
            .collect();

        // One copy per app. A host can hold two: the one it would open now, and one it has let go
        // of that somebody is still looking at. A metric names the app and not the copy, so one of
        // them has to speak for it: the one being kept current, because that is the one somebody
        // sees; the resident one, if both are or neither is; and then the newer.
        type Rank = (bool, bool, u64);
        let mut copies: BTreeMap<String, (Rank, Copy)> = BTreeMap::new();
        let mut offer = |scope: &Scope, copy: Copy| {
            let admission = match scope {
                Scope::Single(_) => 0,
                Scope::Admission(_, admission) => *admission,
            };
            let rank = (copy.running, resident.contains_key(scope), admission);
            match copies.get(scope.app()) {
                Some((held, _)) if *held >= rank => {}
                _ => {
                    copies.insert(scope.app().to_string(), (rank, copy));
                }
            }
        };
        {
            let live = self.live.lock().expect("schedules");
            for (scope, entry) in live.iter() {
                let generation = entry.tx.borrow();
                let copy = Copy {
                    app: Arc::clone(&generation.app),
                    standing: Arc::clone(&generation.standing),
                    loaded_at: entry.loaded_at,
                    running: entry.running,
                };
                offer(scope, copy);
            }
            let left = self.left.lock().expect("left");
            for (scope, slot) in resident.iter().filter(|(s, _)| !live.contains_key(s)) {
                let standing = left
                    .peek(scope)
                    .map_or_else(|| standing_of(&slot.app, None), Arc::clone);
                let copy = Copy {
                    app: Arc::clone(&slot.app),
                    standing,
                    loaded_at: slot.loaded_at,
                    running: false,
                };
                offer(scope, copy);
            }
        }

        let mut out = Vec::new();
        for (name, (_, copy)) in copies {
            for source in copy.standing.iter() {
                // No rows are null in the graph and not an empty table, so a source that has never
                // been read has no count here rather than a count of none.
                let rows = copy
                    .app
                    .graph
                    .id(&source.source)
                    .and_then(|id| copy.app.graph.initial(id))
                    .and_then(|outcome| outcome.value())
                    .and_then(dagpane_core::Value::as_frame)
                    .map(|frame| frame.rows() as u64);
                out.push(Standing {
                    app: name.clone(),
                    source: source.source.clone(),
                    rows,
                    read_unix_ms: rows.and(
                        source
                            .as_of_unix_ms
                            .or_else(|| Some(self.unix_ms_at(copy.loaded_at))),
                    ),
                    failing: matches!(source.state, SourceState::Failing { .. }),
                    // A schedule keeps the sources that have an interval, and an app can have
                    // others beside them.
                    scheduled: copy.running && source.every_secs.is_some(),
                    // As it is kept, which is no oftener than once a second.
                    every_secs: source.every_secs.map(|every| every.max(1)),
                });
            }
        }
        out
    }
}

/// Count the read each of `app`'s sources was compiled with: rows, or why there are none.
fn first_reads(checks: &SourceCounters, scope: &Scope, app: &App, at: u64) {
    for bound in &app.sources {
        let check = match &bound.unread {
            None => Check::Reloaded,
            Some(error) => Check::Failed(FailureReason::of(error)),
        };
        checks.checked(scope.app(), &bound.cell, check, checked_at(bound, at));
    }
}

/// When `bound` was last checked, for a check this process made `at`.
///
/// Of a copy, when whoever keeps it last checked the origin: what an alert on the figure asks is
/// how far behind the rows may be, and a replica that reads one unchanged status every thirty
/// seconds knows nothing newer than what is written in it. `0` for one nobody has checked, which
/// [`SourceCounters::checked`] counts without a time.
fn checked_at(bound: &BoundSource, at: u64) -> u64 {
    if !bound.source.is_copy() {
        return at;
    }
    let upstream = bound.source.upstream();
    upstream.and_then(|u| u.checked_unix_ms).unwrap_or(0)
}

/// The sources of `app` that its schedule reads from a store of snapshots.
fn copies(app: &App) -> BTreeSet<String> {
    app.sources
        .iter()
        .filter(|b| b.source.is_copy() && b.refresh_secs.is_some())
        .map(|b| b.cell.clone())
        .collect()
}

/// The line for each copy `app` was compiled with that is failing already. Its schedule says only
/// what changes, so what it starts from is said here or nowhere.
fn copies_failing(scope: &Scope, app: &App) -> Vec<String> {
    let mut lines = Vec::new();
    for bound in app.sources.iter().filter(|b| b.source.is_copy()) {
        let cell = &bound.cell;
        if let Some(error) = &bound.unread {
            lines.push(format!(
                "dagpane: {scope}: {cell} — {error}; it has no rows yet"
            ));
        } else if let Some(failing) = bound.source.upstream().and_then(|u| u.failing) {
            lines.push(format!(
                "dagpane: {scope}: {cell} — {}; showing the rows published last",
                failing.error
            ));
        }
    }
    lines
}

/// A schedule's first act, then the schedule: read what the pushed sources took while nobody was
/// viewing and what was published meanwhile, raise the flag the viewers who started it are waiting
/// on, and keep the app current.
async fn start(
    schedules: Arc<Schedules>,
    scope: Scope,
    tx: Arc<watch::Sender<Arc<Generation>>>,
    ready: watch::Sender<bool>,
) {
    schedules.read_pushed(&scope, &tx).await;
    // What each source was last read as. Starts from the generation being shown, so the first
    // check compares against the rows on screen rather than against the compile's.
    let (mut seen, looked) = {
        let app = &tx.borrow().app;
        let seen: BTreeMap<String, Version> = app
            .sources
            .iter()
            .map(|b| (b.cell.clone(), b.loaded_version))
            .collect();
        (seen, copies(app))
    };
    if !looked.is_empty() {
        let look = refresh(&schedules, &scope, &tx, &mut seen, looked.clone());
        tokio::pin!(look);
        // Past its time it goes on, and what it finds reaches the viewers as any refresh does.
        if tokio::time::timeout(FIRST_LOOK, &mut look).await.is_err() {
            ready.send_replace(true);
            look.await;
        }
    }
    ready.send_replace(true);
    drop(ready);
    schedule(schedules, scope, tx, seen, looked).await;
}

/// One app's schedule, until nobody is watching it. `seen` is what each source was last read as,
/// and `looked` the ones that have just been read.
async fn schedule(
    schedules: Arc<Schedules>,
    scope: Scope,
    tx: Arc<watch::Sender<Arc<Generation>>>,
    mut seen: BTreeMap<String, Version>,
    looked: BTreeSet<String>,
) {
    let start = Arc::clone(&tx.borrow().app);
    // Each source on its own interval, and every one due at once: whoever started this
    // schedule is looking at rows that may be as old as the last time anybody was.
    let now = Instant::now();
    let mut due: BTreeMap<String, (Duration, Instant)> = start
        .sources
        .iter()
        .filter_map(|b| {
            // A zero interval would be a busy loop against a database. One second is the
            // finest a manifest can mean, and the floor.
            let mut every = Duration::from_secs(b.refresh_secs?.max(1));
            if b.source.is_copy() {
                every = every.min(COPY_CHECKED_EVERY);
            }
            let first = if looked.contains(&b.cell) {
                now + every // At most half a minute: only copies are looked at first.
            } else {
                now
            };
            Some((b.cell.clone(), (every, first)))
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
        warn!("dagpane: refresh of {scope} failed unexpectedly; keeping the rows it had");
        for cell in &ready {
            failed(&mut now_standing, cell, FailureReason::Internal, at);
            let check = Check::Failed(FailureReason::Internal);
            schedules.checks.checked(scope.app(), cell, check, at);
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
    // The app taken out of the channel first, so its borrow is not held across a lock.
    let current = Arc::clone(&tx.borrow().app);
    let bound = |cell: &str| current.sources.iter().find(|b| b.cell == cell);
    let keeping = |cell: &str| {
        if bound(cell).is_some_and(|b| b.unread.is_some()) {
            "it has no rows yet"
        } else {
            "keeping the rows it had"
        }
    };
    for (cell, error) in reading.failed() {
        // A copy's line is said below, once and not on every check of it.
        if !bound(cell).is_some_and(|b| b.source.is_copy()) {
            let keeping = keeping(cell);
            warn!("dagpane: refresh of {scope}: {cell} — {error}; {keeping}");
        }
    }
    let said = first_unversioned(&schedules.unversioned, scope, &current, &reading);
    for line in said {
        warn!("{line}");
    }
    // Where each source read this tick stands now. Its own failure is its own; a refusal of
    // the whole generation is every source whose new rows it refused; and a source read
    // without trouble is no longer failing, on new rows only when they are now served — or on
    // the same rows under a new label, which is a new version of the table they are. A copy read
    // without trouble stands as its origin does, on rows as old as the read that brought them.
    let applied = matches!(next, Ok(Some(_)));
    for (cell, outcome) in &reading.sources {
        let upstream = bound(cell).and_then(|b| b.source.upstream());
        let check = match (outcome, &next) {
            (SourceRefresh::Failed { error }, _) => Check::Failed(FailureReason::of(error)),
            (SourceRefresh::Reloaded { .. }, Err((reason, _))) => Check::Failed(*reason),
            (SourceRefresh::Reloaded { .. }, Ok(_)) => Check::Reloaded,
            (SourceRefresh::Unchanged { .. }, _) => Check::Unchanged,
        };
        let checked = bound(cell).map_or(at, |b| checked_at(b, at));
        schedules.checks.checked(scope.app(), cell, check, checked);
        // What is wrong at the origin, where nothing was wrong with reading the copy.
        let origin = match check {
            Check::Failed(_) => None,
            _ => upstream.as_ref().and_then(|u| u.failing.clone()),
        };
        match (outcome, &next) {
            (SourceRefresh::Failed { error }, _) => match never_read(upstream) {
                Some(failing) => stands(&mut now_standing, cell, state_of(&failing)),
                None => failed(&mut now_standing, cell, FailureReason::of(error), at),
            },
            (SourceRefresh::Reloaded { .. }, Err((reason, _))) => {
                failed(&mut now_standing, cell, *reason, at);
            }
            (SourceRefresh::Reloaded { now, label, .. }, _)
                if applied || relabelled(&now_standing, cell, label.as_ref()) =>
            {
                let read = Read {
                    version: now,
                    at: upstream.and_then(|u| u.read_unix_ms).unwrap_or(at),
                    label: label.as_ref(),
                };
                answered(&mut now_standing, cell, Some(read));
            }
            _ => answered(&mut now_standing, cell, None),
        }
        if let Some(failing) = &origin {
            stands(&mut now_standing, cell, state_of(failing));
        }
        if bound(cell).is_some_and(|b| b.source.is_copy()) {
            let error = match outcome {
                SourceRefresh::Failed { error } => Some(error),
                _ => origin.as_ref().map(|failing| &failing.error),
            };
            let line = turned(&standing, &now_standing, cell, error, keeping(cell));
            if let Some(line) = line {
                warn!("dagpane: refresh of {scope}: {line}");
            }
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
            say!(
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
                    warn!(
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
            warn!("dagpane: refresh of {scope} refused: {reason}; keeping the rows it had");
            relabel(tx, standing, now_standing);
        }
    }
}

/// What to print of a copy whose state changed from `was` to `now`, and nothing of one that is as
/// it was: it is checked twice a minute whatever its interval, and an origin that is down for a
/// night is one thing to say and not a thousand. `error` is what the check found.
fn turned(
    was: &[SourceFreshness],
    now: &[SourceFreshness],
    cell: &str,
    error: Option<&SourceError>,
    keeping: &str,
) -> Option<String> {
    let state = |standing: &[SourceFreshness]| {
        let found = standing.iter().find(|f| f.source == cell);
        found.map(|f| f.state.clone())
    };
    let (was, now) = (state(was)?, state(now)?);
    if was == now {
        return None;
    }
    match (now, error) {
        (SourceState::Ok, _) => Some(format!("{cell} — it can be read again")),
        (SourceState::Failing { .. }, Some(error)) => Some(format!("{cell} — {error}; {keeping}")),
        // Refused with the rest of its generation, which has a line of its own.
        (SourceState::Failing { .. }, None) => None,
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
    use crate::metrics::exposition::Exposition;
    use crate::metrics::{Metrics, Role};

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

    /// When the app a test subscribes to was loaded, for the tests that are not about when.
    fn now() -> std::time::Instant {
        std::time::Instant::now()
    }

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
        let metrics = Metrics::new(Role::Host, "0.0.0");
        let schedules = Schedules::hosted(host, metrics.sources().clone());

        growing.grown.store(true, Ordering::SeqCst);
        let before = growing.loads.load(Ordering::SeqCst);
        let key = AppKey::new(
            AppId::parse("sales").unwrap(),
            dagpane_host::manifest_digest(MANIFEST),
        );
        let viewer = schedules
            .subscribe(Scope::Admission(key, 0), &app, now(), None)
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
        // Each is a check that failed, and none of them one that read its source.
        let page = Exposition::parse(&metrics.render(true));
        let why = [
            ("app", "sales"),
            ("source", "sales"),
            ("reason", "over_budget"),
        ];
        let refused = page.value("dagpane_source_failures_total", &why);
        assert!(refused >= 2.0, "{page:#?}");
        assert_eq!(page.sum("dagpane_source_checks_total"), refused);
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
        let schedules = Schedules::single(Arc::clone(&app), "door", Arc::default());
        let mut feed = schedules
            .subscribe(Scope::Single("door".to_string()), &app, now(), None)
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

    /// Rows that can be read until a reader meets something it was never written for.
    #[derive(Debug)]
    struct Panicking {
        rows: BytesSource,
        broken: AtomicBool,
    }

    impl Source for Panicking {
        fn describe(&self) -> String {
            "rows that panic".to_string()
        }
        fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
            self.rows.schema()
        }
        fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
            self.rows.load(into)
        }
        fn version(&self) -> Result<Version, SourceError> {
            assert!(
                !self.broken.load(Ordering::SeqCst),
                "a reader panicked, as this test means it to"
            );
            self.rows.version()
        }
    }

    #[tokio::test]
    async fn a_read_that_panics_is_a_check_that_failed_and_the_schedule_goes_on() {
        let panicking = Arc::new(Panicking {
            rows: BytesSource::new("sales.csv", FileFormat::Csv, csv(10)),
            broken: AtomicBool::new(false),
        });
        let app = over(Arc::clone(&panicking) as Arc<dyn Source>);
        let metrics = Metrics::new(Role::Serve, "0.0.0");
        let schedules = Schedules::single(Arc::clone(&app), "door", metrics.sources().clone());
        metrics.report_sources(schedules.clone());
        let labels = [("app", "door"), ("source", "sales")];
        let internal = |page: &Exposition| {
            let labels = [labels[0], labels[1], ("reason", "internal")];
            page.value("dagpane_source_failures_total", &labels)
        };
        let until = async |what: &str, holds: &dyn Fn(&Exposition) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let page = Exposition::parse(&metrics.render(true));
                if holds(&page) {
                    return page;
                }
                assert!(Instant::now() < deadline, "{what}, never: {page:#?}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };

        panicking.broken.store(true, Ordering::SeqCst);
        let _feed = schedules
            .subscribe(Scope::Single("door".to_string()), &app, now(), None)
            .await
            .expect("a scheduled source");
        // Twice: the first did not take the schedule with it.
        let page = until("two panics", &|page| internal(page) >= 2.0).await;
        assert_eq!(page.sum("dagpane_source_failures_total"), internal(&page));
        assert_eq!(page.value("dagpane_source_failing", &labels), 1.0);
        assert_eq!(page.value("dagpane_source_scheduled", &labels), 1.0);
        assert_eq!(page.value("dagpane_source_rows", &labels), 10.0);

        panicking.broken.store(false, Ordering::SeqCst);
        until("a recovery", &|page| {
            page.value("dagpane_source_failing", &labels) == 0.0
        })
        .await;
    }

    /// The app over ten rows, compiled again for each call: two calls are two generations.
    fn compiled() -> Arc<App> {
        over(Arc::new(BytesSource::new(
            "sales.csv",
            FileFormat::Csv,
            csv(10),
        )))
    }

    /// The app over whatever `source` reads.
    fn over(source: Arc<dyn Source>) -> Arc<App> {
        let sources = BTreeMap::from([("sales".to_string(), source)]);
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

    /// A copy of an origin's rows, as a store of snapshots hands one over: what the test last said
    /// was published, and what the worker last said of the origin.
    #[derive(Debug)]
    struct Copied {
        rows: Mutex<BytesSource>,
        upstream: Mutex<Option<Upstream>>,
        /// Whether the store answers.
        down: AtomicBool,
        looks: AtomicUsize,
        /// Held by a test for as long as the store is to take.
        answers: Mutex<()>,
    }

    const PUBLISHED: u64 = 1_794_636_720_000;

    impl Copied {
        fn of(rows: usize) -> Arc<Copied> {
            Arc::new(Copied {
                rows: Mutex::new(BytesSource::new("sales.csv", FileFormat::Csv, csv(rows))),
                upstream: Mutex::new(Some(Upstream {
                    read_unix_ms: Some(PUBLISHED),
                    checked_unix_ms: Some(PUBLISHED + 5),
                    failing: None,
                })),
                down: AtomicBool::new(false),
                looks: AtomicUsize::new(0),
                answers: Mutex::new(()),
            })
        }

        /// The app over it, whose manifest reads it every `every` seconds.
        fn app(self: &Arc<Self>, every: &str) -> Arc<App> {
            let manifest = MANIFEST.replace("refresh_secs = 1", &format!("refresh_secs = {every}"));
            let manifest = dagpane_app::manifest::parse(&manifest).unwrap();
            let sources: BTreeMap<String, Arc<dyn Source>> =
                BTreeMap::from([("sales".to_string(), Arc::clone(self) as Arc<dyn Source>)]);
            let sources = Sources::Bound {
                sources: &sources,
                renderers: &BTreeMap::new(),
            };
            Arc::new(dagpane_app::compile_with(&manifest, sources).unwrap())
        }

        fn publish(&self, rows: usize, at: u64) {
            *self.rows.lock().unwrap() = BytesSource::new("sales.csv", FileFormat::Csv, csv(rows));
            self.says(Some(at), at, None);
        }

        fn says(&self, read: Option<u64>, checked: u64, failing: Option<(u64, SourceError)>) {
            *self.upstream.lock().unwrap() = Some(Upstream {
                read_unix_ms: read,
                checked_unix_ms: Some(checked),
                failing: failing.map(|(since_unix_ms, error)| UpstreamFailure {
                    since_unix_ms,
                    error,
                }),
            });
        }

        fn looks(&self) -> usize {
            self.looks.load(Ordering::SeqCst)
        }
    }

    fn origin_down() -> SourceError {
        SourceError::Unreachable {
            source: "url https://api.example/sales".to_string(),
            reason: "HTTP 503".to_string(),
        }
    }

    impl Source for Copied {
        fn describe(&self) -> String {
            "snapshots in a test".to_string()
        }
        fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
            self.rows.lock().unwrap().schema()
        }
        fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
            self.rows.lock().unwrap().load(into)
        }
        fn version(&self) -> Result<Version, SourceError> {
            self.looks.fetch_add(1, Ordering::SeqCst);
            drop(self.answers.lock());
            if self.down.load(Ordering::SeqCst) {
                return Err(SourceError::Unreachable {
                    source: self.describe(),
                    reason: "the store is down".to_string(),
                });
            }
            self.rows.lock().unwrap().version()
        }
        fn upstream(&self) -> Option<Upstream> {
            self.upstream.lock().unwrap().clone()
        }
        fn is_copy(&self) -> bool {
            true
        }
    }

    fn rows_of(app: &App) -> usize {
        let id = app.graph.id("sales").unwrap();
        let outcome = app.graph.initial(id).unwrap();
        outcome.value().unwrap().as_frame().unwrap().rows()
    }

    /// Wait, on the test's own clock, until `holds`.
    async fn until(what: &str, holds: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !holds() {
            assert!(std::time::Instant::now() < deadline, "{what}, never");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn single(app: &Arc<App>) -> (Arc<Schedules>, Metrics) {
        let metrics = Metrics::new(Role::Serve, "0.0.0");
        let schedules = Schedules::single(Arc::clone(app), "door", metrics.sources().clone());
        metrics.report_sources(schedules.clone());
        (schedules, metrics)
    }

    fn door() -> Scope {
        Scope::Single("door".to_string())
    }

    const LABELS: [(&str, &str); 2] = [("app", "door"), ("source", "sales")];

    /// What `/metrics` says of the one source, in milliseconds where it is a time.
    fn figure(metrics: &Metrics, name: &str) -> f64 {
        let page = Exposition::parse(&metrics.render(true));
        let value = page.value(name, &LABELS);
        if name.ends_with("_timestamp_seconds") {
            (value * 1000.0).round()
        } else {
            value
        }
    }

    const LAST_CHECK: &str = "dagpane_source_last_check_timestamp_seconds";
    const DATA: &str = "dagpane_source_data_timestamp_seconds";
    const FAILING: &str = "dagpane_source_failing";

    /// A replica compiled an hour after the worker's read says the hour, and not that the rows are
    /// as new as the process.
    #[tokio::test]
    async fn a_copy_is_as_old_as_its_origins_read_and_was_checked_when_its_worker_checked() {
        let copied = Copied::of(10);
        let app = copied.app("3600");
        let (schedules, metrics) = single(&app);

        let standing = Arc::clone(&schedules.current(&door()).unwrap().standing);
        assert_eq!(standing[0].as_of_unix_ms, Some(PUBLISHED));
        assert_eq!(standing[0].state, SourceState::Ok);
        assert_eq!(standing[0].every_secs, Some(3600));
        assert_eq!(figure(&metrics, DATA), PUBLISHED as f64);
        assert_eq!(figure(&metrics, LAST_CHECK), (PUBLISHED + 5) as f64);

        // The worker checks again and finds nothing new: the rows are no newer, and the check is.
        copied.says(Some(PUBLISHED), PUBLISHED + 60_000, None);
        let feed = schedules
            .subscribe(door(), &app, now(), None)
            .await
            .unwrap();
        let standing = Arc::clone(&feed.generations.borrow().standing);
        assert_eq!(standing[0].as_of_unix_ms, Some(PUBLISHED));
        assert_eq!(figure(&metrics, DATA), PUBLISHED as f64);
        assert_eq!(figure(&metrics, LAST_CHECK), (PUBLISHED + 60_000) as f64);

        // Rows that a page is moved onto are as old as the read that brought them.
        drop(feed);
        until("the schedule stopping", || {
            !schedules.live.lock().unwrap()[&door()].running
        })
        .await;
        copied.publish(20, PUBLISHED + 90_000);
        let feed = schedules
            .subscribe(door(), &app, now(), None)
            .await
            .unwrap();
        let newest = Arc::clone(&feed.generations.borrow());
        assert_eq!(rows_of(&newest.app), 20);
        assert_eq!(newest.standing[0].as_of_unix_ms, Some(PUBLISHED + 90_000));
        assert_eq!(figure(&metrics, DATA), (PUBLISHED + 90_000) as f64);
    }

    /// The clock here is the test's own and only moves while nothing is running, so thirty seconds
    /// are thirty seconds and take none.
    #[tokio::test(start_paused = true)]
    async fn a_copy_is_checked_every_half_minute_or_sooner_and_says_its_manifests_interval() {
        let copied = Copied::of(10);
        let app = copied.app("3600");
        let (schedules, metrics) = single(&app);
        let at_start = copied.looks();
        let feed = schedules
            .subscribe(door(), &app, now(), None)
            .await
            .unwrap();
        assert_eq!(copied.looks() - at_start, 1, "looked at before it opened");
        tokio::time::sleep(Duration::from_secs(29)).await;
        assert_eq!(copied.looks() - at_start, 1, "and not again at once");
        tokio::time::sleep(Duration::from_secs(62)).await;
        assert_eq!(copied.looks() - at_start, 4, "every thirty seconds");
        assert_eq!(feed.generations.borrow().standing[0].every_secs, Some(3600));
        assert_eq!(
            figure(&metrics, "dagpane_source_refresh_interval_seconds"),
            3600.0
        );
        assert_eq!(figure(&metrics, "dagpane_source_scheduled"), 1.0);

        // One that is read more often than that is looked at as often as it is read.
        let copied = Copied::of(10);
        let app = copied.app("7");
        let (schedules, _) = single(&app);
        let at_start = copied.looks();
        let _feed = schedules
            .subscribe(door(), &app, now(), None)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(22)).await;
        assert_eq!(copied.looks() - at_start, 4, "now, and at 7, 14 and 21 s");
    }

    #[tokio::test(start_paused = true)]
    async fn a_source_read_from_its_origin_keeps_its_own_interval() {
        let growing = Arc::new(Growing {
            small: BytesSource::new("sales.csv", FileFormat::Csv, csv(10)),
            big: BytesSource::new("sales.csv", FileFormat::Csv, csv(20)),
            grown: AtomicBool::new(false),
            loads: AtomicUsize::new(0),
        });
        let manifest = MANIFEST.replace("refresh_secs = 1", "refresh_secs = 3600");
        let sources: BTreeMap<String, Arc<dyn Source>> =
            BTreeMap::from([("sales".to_string(), Arc::clone(&growing) as Arc<dyn Source>)]);
        let sources = Sources::Bound {
            sources: &sources,
            renderers: &BTreeMap::new(),
        };
        let manifest = dagpane_app::manifest::parse(&manifest).unwrap();
        let app = Arc::new(dagpane_app::compile_with(&manifest, sources).unwrap());
        let (schedules, _) = single(&app);
        let _feed = schedules
            .subscribe(door(), &app, now(), None)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        growing.grown.store(true, Ordering::SeqCst);
        let before = growing.loads.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_secs(3500)).await;
        assert_eq!(growing.loads.load(Ordering::SeqCst), before);
        tokio::time::sleep(Duration::from_secs(200)).await;
        assert_eq!(growing.loads.load(Ordering::SeqCst), before + 1);
    }

    #[tokio::test]
    async fn the_first_viewer_back_opens_on_what_was_published_overnight() {
        let copied = Copied::of(10);
        let app = copied.app("3600");
        let (schedules, _) = single(&app);
        copied.publish(25, PUBLISHED + 1);
        let mut feed = schedules
            .subscribe(door(), &app, now(), None)
            .await
            .unwrap();
        match feed.opening(&app, SystemTime::now()) {
            (Opening::Newer(newest), standing) => {
                assert_eq!(rows_of(&newest.app), 25);
                assert_eq!(standing[0].as_of_unix_ms, Some(PUBLISHED + 1));
            }
            other => panic!("opened on last night's rows: {other:?}"),
        }
    }

    /// Two seconds and no more, for the viewer who started the schedule and for one who came
    /// while it was looking; and what it finds in the end reaches them both.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_store_that_takes_long_keeps_the_first_viewer_back_two_seconds_and_no_longer() {
        let copied = Copied::of(10);
        let app = copied.app("3600");
        let (schedules, _) = single(&app);
        copied.publish(25, PUBLISHED + 1);
        let store = Arc::clone(&copied);
        let (hold, held) = std::sync::mpsc::channel::<()>();
        let (holding, is_held) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let _slow = store.answers.lock().unwrap();
            holding.send(()).unwrap();
            let _ = held.recv();
        });
        is_held.recv().unwrap();

        let asked = std::time::Instant::now();
        let open = || schedules.subscribe(door(), &app, now(), None);
        let (first, second) = tokio::join!(open(), open());
        let waited = asked.elapsed();
        assert!(waited >= FIRST_LOOK, "{waited:?}: it did not wait at all");
        assert!(
            waited < FIRST_LOOK * 4,
            "{waited:?}: it waited for the store"
        );
        let mut viewers = [first.unwrap(), second.unwrap()];
        for viewer in &mut viewers {
            let (opening, _) = viewer.opening(&app, SystemTime::now());
            assert!(matches!(opening, Opening::Admitted), "{opening:?}");
        }
        assert_eq!(copied.looks() - 1, 1, "one look for both of them");

        drop(hold);
        for viewer in &mut viewers {
            let found = tokio::time::timeout(
                Duration::from_secs(20),
                viewer.generations.wait_for(|g| rows_of(&g.app) == 25),
            );
            found.await.expect("the look went on").unwrap();
        }
    }

    /// What is wrong at the origin is what a page says, from when the worker says; and a store
    /// that does not answer is said as that, from when this process noticed. Neither takes the
    /// rows away, and neither is a frame a tick.
    #[tokio::test]
    async fn an_origin_that_fails_is_said_as_its_worker_says_it_and_so_is_its_recovery() {
        let copied = Copied::of(10);
        let app = copied.app("1");
        let (schedules, metrics) = single(&app);
        let mut feed = schedules
            .subscribe(door(), &app, now(), None)
            .await
            .unwrap();
        feed.generations.mark_unchanged();
        let failures = || {
            let page = Exposition::parse(&metrics.render(true));
            page.sum("dagpane_source_failures_total")
        };

        copied.says(Some(PUBLISHED), PUBLISHED + 5, Some((41, origin_down())));
        feed.generations.changed().await.unwrap();
        let told = Arc::clone(&feed.generations.borrow_and_update());
        assert!(Arc::ptr_eq(&told.app, &app), "no row moved");
        let failing = |since_unix_ms| SourceState::Failing {
            since_unix_ms,
            reason: FailureReason::Unreachable,
        };
        assert_eq!(told.standing[0].state, failing(41));
        assert_eq!(told.standing[0].as_of_unix_ms, Some(PUBLISHED));
        assert_eq!(figure(&metrics, FAILING), 1.0);
        assert_eq!(figure(&metrics, LAST_CHECK), (PUBLISHED + 5) as f64);
        // Three more ticks of the same, and nobody is told again. The worker counts the failures
        // of its reads; every look of this process's went well.
        let looks = copied.looks();
        until("three more looks", || copied.looks() >= looks + 3).await;
        assert!(!feed.generations.has_changed().unwrap());
        assert_eq!(failures(), 0.0);

        // New rows from before the origin failed again are read while it fails.
        copied.publish(20, PUBLISHED + 100);
        copied.says(
            Some(PUBLISHED + 100),
            PUBLISHED + 100,
            Some((42, origin_down())),
        );
        let told = feed.generations.wait_for(|g| rows_of(&g.app) == 20);
        let told = Arc::clone(&told.await.unwrap());
        assert_eq!(told.standing[0].as_of_unix_ms, Some(PUBLISHED + 100));
        assert_eq!(told.standing[0].state, failing(42));

        copied.says(Some(PUBLISHED + 100), PUBLISHED + 200, None);
        let told = feed
            .generations
            .wait_for(|g| g.standing[0].state == SourceState::Ok);
        let told = Arc::clone(&told.await.unwrap());
        assert_eq!(told.standing[0].as_of_unix_ms, Some(PUBLISHED + 100));

        // The store itself: this process's failure to read, counted as one, and dated by it.
        let before = unix_ms(SystemTime::now());
        copied.down.store(true, Ordering::SeqCst);
        let told = feed
            .generations
            .wait_for(|g| g.standing[0].state != SourceState::Ok);
        let told = Arc::clone(&told.await.unwrap());
        match told.standing[0].state {
            SourceState::Failing { since_unix_ms, .. } => assert!(since_unix_ms >= before),
            SourceState::Ok => unreachable!(),
        }
        assert_eq!(rows_of(&told.app), 20);
        assert!(failures() >= 1.0);
        assert_eq!(figure(&metrics, LAST_CHECK), (PUBLISHED + 200) as f64);
    }

    /// A line when it starts failing, one when it fails otherwise, one when it stops, and none for
    /// the thousand looks between them.
    #[test]
    fn a_copy_that_fails_is_a_line_for_each_change_and_none_for_each_look() {
        let app = Copied::of(10).app("60");
        let ok = standing_of(&app, None).as_ref().clone();
        let failing = |since_unix_ms, reason| {
            let mut standing = ok.clone();
            standing[0].state = SourceState::Failing {
                since_unix_ms,
                reason,
            };
            standing
        };
        let (error, had) = (origin_down(), "keeping the rows it had");
        let down = failing(41, FailureReason::Unreachable);
        assert_eq!(
            turned(&ok, &down, "sales", Some(&error), had).as_deref(),
            Some(
                "sales — url https://api.example/sales could not be reached: HTTP 503; keeping \
                 the rows it had"
            )
        );
        assert_eq!(turned(&down, &down, "sales", Some(&error), had), None);
        let other = failing(41, FailureReason::Refused);
        assert!(turned(&down, &other, "sales", Some(&error), had).is_some());
        assert_eq!(
            turned(&other, &ok, "sales", None, had).as_deref(),
            Some("sales — it can be read again")
        );
        assert_eq!(turned(&ok, &ok, "sales", None, had), None);
    }

    #[test]
    fn a_copy_that_is_failing_when_the_app_starts_is_said_then() {
        let copied = Copied::of(10);
        let app = copied.app("60");
        assert!(copies_failing(&door(), &app).is_empty());
        copied.says(Some(PUBLISHED), PUBLISHED, Some((41, origin_down())));
        assert_eq!(
            copies_failing(&door(), &app),
            [
                "dagpane: door: sales — url https://api.example/sales could not be reached: HTTP \
                 503; showing the rows published last"
            ]
        );
        // And the page says so from its opening frame.
        assert_eq!(
            standing_of(&app, None)[0].state,
            SourceState::Failing {
                since_unix_ms: 41,
                reason: FailureReason::Unreachable
            }
        );
    }

    /// Nobody looks at the copies of an app that nobody views, so what is known of them grows old
    /// by itself. That is not a worker that has stopped.
    #[tokio::test]
    async fn an_app_nobody_views_stands_as_it_did_when_it_was_last_looked_at() {
        let copied = Copied::of(10);
        let source = Arc::new(MemAppSource::new());
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("sales.csv"), csv(1)).unwrap();
        let id = AppId::parse("door").unwrap();
        source.publish("door.example.com", &id, MANIFEST, dir.path());
        let host = Arc::new(Host::new(
            source,
            Budget::new(u64::MAX / 2, Duration::from_secs(3600)),
        ));
        let slot = host.open_slot("door.example.com").unwrap().slot;
        // The app a host compiles reads its own file: it is given the copied one in its place.
        host.reload(&slot.key, slot.admission, copied.app("60"))
            .unwrap();
        let slot = host.open_slot("door.example.com").unwrap().slot;
        let metrics = Metrics::new(Role::Host, "0.0.0");
        let schedules = Schedules::hosted(host, metrics.sources().clone());
        metrics.report_sources(schedules.clone());

        schedules.compiled(&slot);
        assert_eq!(figure(&metrics, FAILING), 0.0);
        assert_eq!(figure(&metrics, DATA), PUBLISHED as f64);
        // What it would say of itself by now, if it were asked: nobody has been heard from.
        copied.says(Some(PUBLISHED), PUBLISHED, Some((PUBLISHED, origin_down())));
        assert_eq!(figure(&metrics, FAILING), 0.0);

        // The first viewer asks, and is told.
        let scope = Scope::Admission(slot.key.clone(), slot.admission);
        let feed = schedules
            .subscribe(scope, &slot.app, now(), None)
            .await
            .unwrap();
        assert!(matches!(
            feed.generations.borrow().standing[0].state,
            SourceState::Failing { .. }
        ));
        assert_eq!(figure(&metrics, FAILING), 1.0);
    }

    /// Never read is not the same as unreadable: what a page says of a source without rows is why
    /// the worker has none.
    #[test]
    fn a_copy_nobody_has_made_yet_stands_as_its_origin_does() {
        let never = |failing| {
            never_read(Some(Upstream {
                read_unix_ms: None,
                checked_unix_ms: None,
                failing,
            }))
        };
        let since_41 = Some(UpstreamFailure {
            since_unix_ms: 41,
            error: origin_down(),
        });
        assert_eq!(never(since_41.clone()), since_41);
        // Being read for the first time, or not looked at: there is nothing to pass on.
        assert_eq!(never(None), None);
        assert_eq!(never_read(None), None);
        // And one that has rows says why this process could not read them.
        let rows = Some(Upstream {
            read_unix_ms: Some(PUBLISHED),
            checked_unix_ms: Some(PUBLISHED),
            failing: since_41,
        });
        assert_eq!(never_read(rows), None);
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
        let schedules = Schedules::single(Arc::clone(&app), "door", Arc::default());
        let scope = Scope::Single("door".to_string());
        let mut feed = schedules
            .subscribe(scope.clone(), &app, now(), Some(alice()))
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
        let mut open = schedules.subscribe(scope, &app, now(), None).await.unwrap();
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
        let schedules = Schedules::hosted(host, Arc::default());
        let key = AppKey::new(
            AppId::parse("sales").unwrap(),
            dagpane_host::manifest_digest(MANIFEST),
        );
        let scope = Scope::Admission(key, 0);
        let first = schedules
            .subscribe(scope.clone(), &app, now(), None)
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
        let mut next = schedules.subscribe(scope, &app, now(), None).await.unwrap();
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
        let schedules = Schedules::single(Arc::clone(&app), "door", Arc::default());
        let scope = Scope::Single("door".to_string());

        // The first viewer goes before its subscribe can finish: polled once, as a connection
        // is before it waits on anything, and dropped, as it is when its socket closes.
        {
            let first = std::pin::pin!(schedules.subscribe(scope.clone(), &app, now(), None));
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            let _ = std::future::Future::poll(first, &mut cx);
        }

        let feed = schedules
            .subscribe(scope, &app, now(), None)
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
            options: BTreeMap::new(),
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
