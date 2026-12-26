//! What a process has done and where its sources stand, as Prometheus reads it: `GET /metrics`
//! on the probe listener, beside `/healthz` and `/readyz` and never on the app's port.
//!
//! # What is counted and what is asked
//!
//! There are two kinds of number here, and they are kept two different ways.
//!
//! **What has happened is counted as it happens.** A connection, a pass, a frame: each is an
//! atomic add on the task it happened on ([`Counter`], [`Histogram`]), with no lock and no
//! allocation, because it is on the path of somebody moving a slider. What a source's check came
//! to is counted under a lock ([`SourceCounters`]), because it is on nobody's path: it happens
//! once per source per interval.
//!
//! **How things stand is not kept here at all.** Whether a source is failing, how many rows it
//! holds, whether anything is checking it: each is asked of whoever knows ([`Standings`]) at the
//! moment of the scrape. A gauge set from every place that changes what it measures is a gauge
//! that is wrong after the first place somebody forgets, and it is wrong for good.
//!
//! So a scrape costs its own output. It reads atomics, takes two short locks one after the other,
//! and touches no source and no store: a scrape every five seconds is not a poll of anybody's
//! database.
//!
//! # What a label may hold
//!
//! An app's name, a source's name, and words from sets closed in this file. Never who a viewer
//! is, what they asked for, the `Host` they sent, an address, a path, a digest or the text of an
//! error. The page is read by a monitoring system that keeps it for years and shows it to
//! people who may not open the apps; and a label whose values a *sender* chooses is a way to fill
//! that system's memory. At most [`MAX_LABELLED`] app and source pairs have series of their own,
//! and the rest are counted together: see [`SourceCounters`].
//!
//! # Why it is written by hand
//!
//! The format is lines of text, and what makes a page of it valid is short enough to be a test:
//! one `HELP` and one `TYPE` per family, a family's samples together, no series twice, buckets
//! that add up. `tests/support/exposition.rs` reads every page the tests take and holds it to
//! that. A client library would add a registry that hands out series by name at run time, which
//! is how a label nobody meant to publish gets published.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use dagpane_app::FailureReason;
use dagpane_core::{StepOutcome, Trace};
use dagpane_host::{EvictReason, Host};

/// The `Content-Type` a page is sent as: the text format, by its version.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// How many app and source pairs have series of their own.
///
/// A pair costs some fifteen series, so five hundred is a few thousand: a page a Prometheus takes
/// without noticing. It is a bound on a mistake, not a budget to plan against. A directory of
/// four hundred manifests has fewer pairs than this; a process that passes it is one whose names
/// are being generated.
pub const MAX_LABELLED: usize = 500;

/// The app and the source a pair past [`MAX_LABELLED`] is counted under.
const OTHER: &str = "other";

/// The buckets a pass is timed into, in seconds: from a tenth of a millisecond, which is an
/// interaction with a small app, to ten seconds, which is somebody waiting.
const PASS_SECONDS: &[f64] = &[
    0.0001, 0.00025, 0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5,
    5.0, 10.0,
];

/// What a process is, as `dagpane_build_info` labels it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// One replica of one app: `dagpane serve`.
    Serve,
    /// A directory of apps on one port: `dagpane host`.
    Host,
    /// A process that pulls sources and serves nobody.
    Worker,
}

impl Role {
    fn label(self) -> &'static str {
        match self {
            Role::Serve => "serve",
            Role::Host => "host",
            Role::Worker => "worker",
        }
    }
}

// ── counting ──────────────────────────────────────────────────────────────────────────────

/// A number that only goes up. Lock-free: adding to one is a single atomic instruction.
#[derive(Debug, Default)]
pub struct Counter(AtomicU64);

impl Counter {
    /// Count one more.
    pub fn inc(&self) {
        self.add(1);
    }

    /// Count `n` more.
    pub fn add(&self, n: u64) {
        // Release here and Acquire below, so that a reader who has seen one count has seen what
        // was counted before it. It is what lets the open connections be the opened less the
        // closed, and never fewer than none: see `Serving::write`.
        self.0.fetch_add(n, Ordering::Release);
    }

    /// What it has counted.
    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
}

/// How long things took, counted into buckets. Lock-free, like [`Counter`].
#[derive(Debug)]
pub struct Histogram {
    /// Each bucket's upper bound in seconds, rising. Whatever is over the last is counted in one
    /// more bucket, which the format calls `+Inf`.
    bounds: &'static [f64],
    /// How many fell in each bucket and no lower one. Added up into the cumulative counts the
    /// format wants when a page is written, so that observing is one add and not one per bucket
    /// — and so that `_count` and the `+Inf` bucket are one number and cannot disagree.
    counts: Box<[Counter]>,
    /// The sum, in nanoseconds: an integer, so that adding to it is an add and not a loop. It
    /// holds five hundred years of them.
    nanos: Counter,
}

impl Histogram {
    /// One that has observed nothing, with these upper bounds in seconds, rising.
    pub fn new(bounds: &'static [f64]) -> Histogram {
        debug_assert!(bounds.windows(2).all(|w| w[0] < w[1]), "{bounds:?} rises");
        Histogram {
            bounds,
            counts: (0..=bounds.len()).map(|_| Counter::default()).collect(),
            nanos: Counter::default(),
        }
    }

    /// Count something that took this long.
    pub fn observe(&self, took: Duration) {
        let secs = took.as_secs_f64();
        // A bucket holds what is at most its bound: `le`, less or equal.
        self.counts[self.bounds.partition_point(|bound| *bound < secs)].inc();
        self.nanos
            .add(u64::try_from(took.as_nanos()).unwrap_or(u64::MAX));
    }

    /// How many have been observed.
    pub fn count(&self) -> u64 {
        self.counts.iter().map(Counter::get).sum()
    }
}

// ── the page ──────────────────────────────────────────────────────────────────────────────

/// A page of metrics being written: one family after another, each whole before the next.
///
/// The shape is the rule. The format wants a family's `HELP` and `TYPE` once and its samples
/// together, so a family is something this hands out and takes back: there is no way to go back
/// to one, and naming one twice is a mistake the tests' builds stop at.
#[derive(Debug, Default)]
pub struct Page {
    text: String,
    families: Vec<&'static str>,
}

impl Page {
    /// Begin a family of counters. The name ends in `_total`.
    pub fn counter(&mut self, name: &'static str, help: &'static str) -> Family<'_> {
        self.family(name, "counter", help)
    }

    /// Begin a family of gauges.
    pub fn gauge(&mut self, name: &'static str, help: &'static str) -> Family<'_> {
        self.family(name, "gauge", help)
    }

    /// Begin a family of histograms. The name ends in its unit.
    pub fn histogram(&mut self, name: &'static str, help: &'static str) -> Family<'_> {
        self.family(name, "histogram", help)
    }

    fn family(&mut self, name: &'static str, kind: &'static str, help: &'static str) -> Family<'_> {
        debug_assert!(!self.families.contains(&name), "{name} is written twice");
        self.families.push(name);
        Family {
            page: self,
            name,
            header: Some((kind, help)),
        }
    }

    fn finish(self) -> String {
        self.text
    }
}

/// One family, being written: see [`Page`].
#[derive(Debug)]
pub struct Family<'p> {
    page: &'p mut Page,
    name: &'static str,
    /// The family's type and what it is, until its first sample writes them. A family that turns
    /// out to have no samples — the rows of the sources of an app that has none — is left out
    /// whole, rather than announced and empty.
    header: Option<(&'static str, &'static str)>,
}

impl Family<'_> {
    /// One sample: `value`, an integer or a finite number of anything, under `labels`. A family's
    /// samples each have labels of their own.
    pub fn sample(&mut self, labels: &[(&str, &str)], value: impl fmt::Display) -> &mut Self {
        self.line("", labels, None, value);
        self
    }

    /// One histogram's samples: its buckets, its sum and its count.
    pub fn distribution(&mut self, labels: &[(&str, &str)], of: &Histogram) -> &mut Self {
        let mut so_far = 0;
        for (n, count) in of.counts.iter().enumerate() {
            so_far += count.get();
            let le = of
                .bounds
                .get(n)
                .map_or_else(|| "+Inf".to_string(), f64::to_string);
            self.line("_bucket", labels, Some(&le), so_far);
        }
        self.line("_sum", labels, None, of.nanos.get() as f64 / 1e9);
        self.line("_count", labels, None, so_far);
        self
    }

    fn line(
        &mut self,
        suffix: &str,
        labels: &[(&str, &str)],
        le: Option<&str>,
        value: impl fmt::Display,
    ) {
        let name = self.name;
        let text = &mut self.page.text;
        if let Some((kind, help)) = self.header.take() {
            // Writing to a `String` cannot fail, here or below.
            let _ = writeln!(text, "# HELP {name} {help}\n# TYPE {name} {kind}");
        }
        let _ = write!(text, "{name}{suffix}");
        let mut labelled = false;
        for (label, value) in labels.iter().copied().chain(le.map(|le| ("le", le))) {
            text.push(if labelled { ',' } else { '{' });
            labelled = true;
            let _ = write!(text, "{label}=\"");
            escape(text, value);
            text.push('"');
        }
        if labelled {
            text.push('}');
        }
        let _ = writeln!(text, " {value}");
    }
}

/// A label's value, as the format quotes one: a backslash, a quote and a newline escaped, and
/// everything else as it is. A source is named by whoever wrote its manifest, and a name with a
/// quote in it would otherwise end the label early and take the whole page with it.
fn escape(text: &mut String, value: &str) {
    for c in value.chars() {
        match c {
            '\\' => text.push_str("\\\\"),
            '"' => text.push_str("\\\""),
            '\n' => text.push_str("\\n"),
            c => text.push(c),
        }
    }
}

// ── serving ───────────────────────────────────────────────────────────────────────────────

/// How a connection ended. Every one ends in exactly one of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Closed {
    /// The page closed it, which is how most end.
    Client,
    /// The socket failed under it, with no close: a network that went away, a process killed.
    Lost,
    /// A frame was not written in time — [`crate::WRITE_TIMEOUT`].
    WriteTimeout,
    /// A ping was not answered in time — [`crate::PING_TIMEOUT`].
    PingTimeout,
    /// Its token ran out before new rows arrived for it — [`crate::TOKEN_EXPIRED`].
    TokenExpired,
    /// The app refused an embed's lock as the session opened — [`crate::LOCK_REFUSED`].
    LockRefused,
    /// The server is stopping — [`crate::GOING_AWAY`].
    GoingAway,
    /// Its task ended without saying how: a pass panicked.
    Aborted,
}

impl Closed {
    const ALL: [Closed; 8] = [
        Closed::Client,
        Closed::Lost,
        Closed::WriteTimeout,
        Closed::PingTimeout,
        Closed::TokenExpired,
        Closed::LockRefused,
        Closed::GoingAway,
        Closed::Aborted,
    ];

    fn label(self) -> &'static str {
        match self {
            Closed::Client => "client_closed",
            Closed::Lost => "connection_lost",
            Closed::WriteTimeout => "write_timeout",
            Closed::PingTimeout => "ping_timeout",
            Closed::TokenExpired => "token_expired",
            Closed::LockRefused => "lock_refused",
            Closed::GoingAway => "going_away",
            Closed::Aborted => "aborted",
        }
    }
}

/// Why a request was refused: a page, or a socket before it was one. The first four are the front
/// door's; the rest are `dagpane host`'s, about the app a name routes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// A page on another origin tried to open the socket.
    Origin,
    /// No token, or one that does not hold.
    Unauthenticated,
    /// A token that holds, whose holder may not open this app.
    Forbidden,
    /// An embed: its token, the page it was framed in, or a lock the app does not admit.
    Embed,
    /// No app is served at that name.
    UnknownApp,
    /// The name is under no domain this server answers for.
    OutsideDomains,
    /// The app did not compile.
    CompileFailed,
    /// A source the app cannot be compiled without has not been published yet, or cannot be read
    /// from where it is.
    Unpublished,
    /// The app's manifest changed while it was being opened.
    DigestMismatch,
    /// The app's sources are larger than the whole budget.
    OverBudget,
}

impl Refused {
    const ALL: [Refused; 10] = [
        Refused::Origin,
        Refused::Unauthenticated,
        Refused::Forbidden,
        Refused::Embed,
        Refused::UnknownApp,
        Refused::OutsideDomains,
        Refused::CompileFailed,
        Refused::Unpublished,
        Refused::DigestMismatch,
        Refused::OverBudget,
    ];

    fn label(self) -> &'static str {
        match self {
            Refused::Origin => "origin",
            Refused::Unauthenticated => "unauthenticated",
            Refused::Forbidden => "forbidden",
            Refused::Embed => "embed",
            Refused::UnknownApp => "unknown_app",
            Refused::OutsideDomains => "outside_domains",
            Refused::CompileFailed => "compile_failed",
            Refused::Unpublished => "unpublished",
            Refused::DigestMismatch => "digest_mismatch",
            Refused::OverBudget => "over_budget",
        }
    }
}

/// What a pass was run for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pass {
    /// A connection opened.
    Open,
    /// A viewer moved a control.
    Input,
    /// A source's new rows reached a session.
    Refresh,
}

impl Pass {
    const ALL: [Pass; 3] = [Pass::Open, Pass::Input, Pass::Refresh];

    fn label(self) -> &'static str {
        match self {
            Pass::Open => "open",
            Pass::Input => "input",
            Pass::Refresh => "refresh",
        }
    }
}

/// What a pass did with a cell, in the order [`Serving::cells`] counts them. Every cell of the
/// app is in exactly one per pass, so they add up to the cells there were — and a cell that ran
/// and came out as it was is `evaluated` like any other that ran.
const CELL_OUTCOMES: [&str; 5] = ["set", "evaluated", "reused", "failed", "untouched"];

/// What serving viewers came to: every connection's, added together. Shared by every connection
/// and locked by none.
#[derive(Debug)]
pub(crate) struct Serving {
    opened: Counter,
    closed: [Counter; 8],
    refused: [Counter; 10],
    /// Whether the apps read a store of snapshots, so that one can be refused as unpublished.
    reads_snapshots: AtomicBool,
    passes: [Histogram; 3],
    cells: [Counter; 5],
    rejected: Counter,
    sent_frames: Counter,
    sent_bytes: Counter,
}

impl Default for Serving {
    fn default() -> Serving {
        Serving {
            opened: Counter::default(),
            closed: Default::default(),
            refused: Default::default(),
            reads_snapshots: AtomicBool::new(false),
            passes: std::array::from_fn(|_| Histogram::new(PASS_SECONDS)),
            cells: Default::default(),
            rejected: Counter::default(),
            sent_frames: Counter::default(),
            sent_bytes: Counter::default(),
        }
    }
}

impl Serving {
    /// A connection is up. It is open until what this returns is told how it ended, or dropped.
    pub(crate) fn opened(self: &Arc<Self>) -> Connected {
        self.opened.inc();
        Connected {
            serving: Arc::clone(self),
            ended: Closed::Aborted,
        }
    }

    /// The apps' sources are read from a store that a worker publishes to. The page then has the
    /// one reason to refuse a request that nothing else can have, from the first scrape on; without
    /// this it has the reasons it always had.
    pub(crate) fn reads_snapshots(&self) {
        self.reads_snapshots.store(true, Ordering::Relaxed);
    }

    /// A request was refused.
    pub(crate) fn refused(&self, why: Refused) {
        self.refused[why as usize].inc();
    }

    /// A pass ran, and took this long.
    pub(crate) fn passed(&self, kind: Pass, took: Duration, trace: &Trace) {
        self.passes[kind as usize].observe(took);
        // Counted on the stack first: a pass over a hundred cells is five adds, not a hundred.
        let mut cells = [0u64; 5];
        for step in &trace.steps {
            cells[match step.outcome {
                StepOutcome::Set => 0,
                StepOutcome::Evaluated { .. } => 1,
                StepOutcome::Reused => 2,
                StepOutcome::Failed { .. } => 3,
            }] += 1;
        }
        cells[4] = trace.untouched() as u64;
        for (counter, n) in self.cells.iter().zip(cells) {
            counter.add(n);
        }
    }

    /// A message was answered with `rejected`: a control's value it could not take, or a message
    /// it could not read.
    pub(crate) fn rejected(&self) {
        self.rejected.inc();
    }

    /// A message of `bytes` was written to a page. Pings and closes are not messages.
    pub(crate) fn sent(&self, bytes: u64) {
        self.sent_frames.inc();
        self.sent_bytes.add(bytes);
    }

    fn write(&self, page: &mut Page) {
        // The closed before the opened. A connection is counted opened before it is counted
        // closed, so every one of these was opened by the time it is read — and the difference is
        // the connections open, never fewer than none, and never a third number that could drift
        // from the two beside it.
        let closed = Closed::ALL.map(|why| self.closed[why as usize].get());
        let opened = self.opened.get();
        page.gauge(
            "dagpane_connections",
            "WebSocket connections open now. One per page that is showing an app.",
        )
        .sample(&[], opened.saturating_sub(closed.iter().sum()));
        page.counter(
            "dagpane_connections_opened_total",
            "WebSocket connections opened: upgrades that completed.",
        )
        .sample(&[], opened);
        let mut family = page.counter(
            "dagpane_connections_closed_total",
            "WebSocket connections that ended, by how.",
        );
        for (why, n) in Closed::ALL.into_iter().zip(closed) {
            family.sample(&[("reason", why.label())], n);
        }
        let mut family = page.counter(
            "dagpane_requests_refused_total",
            "Requests for a page or a socket that were refused, by why.",
        );
        let published = self.reads_snapshots.load(Ordering::Relaxed);
        for why in Refused::ALL {
            if why == Refused::Unpublished && !published {
                continue;
            }
            family.sample(&[("reason", why.label())], self.refused[why as usize].get());
        }
        let mut family = page.counter(
            "dagpane_passes_total",
            "Recompute passes run, by what for: a page opening, a control moving, or a source's \
             new rows. One session's each.",
        );
        for kind in Pass::ALL {
            family.sample(
                &[("kind", kind.label())],
                self.passes[kind as usize].count(),
            );
        }
        let mut family = page.histogram(
            "dagpane_pass_duration_seconds",
            "How long a recompute pass took in this process, by what it was for. Not the network \
             and not the browser.",
        );
        for kind in Pass::ALL {
            family.distribution(&[("kind", kind.label())], &self.passes[kind as usize]);
        }
        let mut family = page.counter(
            "dagpane_cells_total",
            "Cells, by what a pass did with them, added over every pass. Each cell of the app is \
             in one outcome per pass, so the outcomes add up.",
        );
        for (outcome, n) in CELL_OUTCOMES.iter().zip(&self.cells) {
            family.sample(&[("outcome", outcome)], n.get());
        }
        page.counter(
            "dagpane_inputs_rejected_total",
            "Messages from a page answered with a refusal: a value its control could not have \
             produced, or a message that could not be read.",
        )
        .sample(&[], self.rejected.get());
        page.counter(
            "dagpane_sent_frames_total",
            "Messages written to pages. Pings and closes are not counted.",
        )
        .sample(&[], self.sent_frames.get());
        page.counter(
            "dagpane_sent_bytes_total",
            "Bytes of those messages, before the WebSocket's own framing and any TLS.",
        )
        .sample(&[], self.sent_bytes.get());
    }
}

/// One open connection's place in the counts, for as long as it is open.
///
/// Counted closed when this is dropped and nowhere else, which is what makes it exactly once: a
/// connection ends by returning, by panicking in a pass, or by its task being dropped, and each
/// of the three drops this.
#[derive(Debug)]
pub(crate) struct Connected {
    serving: Arc<Serving>,
    ended: Closed,
}

impl Connected {
    /// It ended, and this is how.
    pub(crate) fn ended(mut self, how: Closed) {
        self.ended = how;
    }
}

impl Drop for Connected {
    fn drop(&mut self) {
        self.serving.closed[self.ended as usize].inc();
    }
}

// ── sources ───────────────────────────────────────────────────────────────────────────────

/// What asking a source whether it had moved came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    /// It had not, so it was not read.
    Unchanged,
    /// Its rows were read.
    Reloaded,
    /// It could not be asked or read, or its rows were refused.
    Failed(FailureReason),
}

/// Why a source could not be read, in the order they are counted and shown.
const FAILURES: [FailureReason; 6] = [
    FailureReason::Unreachable,
    FailureReason::Unreadable,
    FailureReason::Misconfigured,
    FailureReason::Refused,
    FailureReason::OverBudget,
    FailureReason::Internal,
];

/// The same words the wire uses for them, so that a label here and a message to a page can be
/// told to be about one thing.
fn failure_label(reason: FailureReason) -> &'static str {
    match reason {
        FailureReason::Unreachable => "unreachable",
        FailureReason::Unreadable => "unreadable",
        FailureReason::Misconfigured => "misconfigured",
        FailureReason::Refused => "refused",
        FailureReason::OverBudget => "over_budget",
        FailureReason::Internal => "internal",
    }
}

/// What every check of every source came to: the counters of `dagpane_source_*`, for whatever
/// checks sources — the schedules a server runs, or a worker.
///
/// **A pair is labelled the first time it is named, and keeps its labels for the life of the
/// process**, so a counter never goes back to nothing because its app was let go of. The first
/// [`MAX_LABELLED`] pairs are; one named after that is counted as app `other`, source `other`,
/// with every other such, and `dagpane_metrics_labels_dropped_total` says that is happening.
#[derive(Debug, Default)]
pub struct SourceCounters(Mutex<Counted>);

#[derive(Debug, Default)]
struct Counted {
    /// By app and then by source, so that a pair is found from two borrowed names, and in order,
    /// so that two scrapes of one process list the same series the same way round.
    apps: BTreeMap<String, BTreeMap<String, Checks>>,
    /// How many of them have labels because they were named, and not because they are `other`.
    pairs: usize,
    /// Checks counted under `other` for want of labels of their own.
    dropped: u64,
}

/// What the checks of one source came to.
#[derive(Clone, Debug, Default)]
struct Checks {
    unchanged: u64,
    reloaded: u64,
    /// By reason, in the order of [`FAILURES`]. What failed altogether is these added up, so the
    /// two families that count failures cannot disagree.
    failed: [u64; 6],
    /// When the last one that did not fail was, in milliseconds since the Unix epoch.
    succeeded_unix_ms: Option<u64>,
}

impl SourceCounters {
    /// Count one check of `app`'s source `source`, made at `at_unix_ms`.
    ///
    /// Every read is a check, the one an app starts with included: `app`'s first rows were read
    /// by the same code from the same source, and leaving that read out would leave a source that
    /// failed at start-up showing as failing with no failure counted.
    ///
    /// `at_unix_ms` is when the source itself was asked. A replica that reads what a worker
    /// published passes on when the worker asked it, and `0` when no worker has: the check is
    /// counted, and no time is recorded for it.
    pub fn checked(&self, app: &str, source: &str, check: Check, at_unix_ms: u64) {
        let mut counted = self.lock();
        let labels = counted.claim(app, source);
        if labels != (app, source) {
            counted.dropped += 1;
        }
        let Some(checks) = counted
            .apps
            .get_mut(labels.0)
            .and_then(|app| app.get_mut(labels.1))
        else {
            return; // Claimed on the line above.
        };
        match check {
            Check::Unchanged => checks.unchanged += 1,
            Check::Reloaded => checks.reloaded += 1,
            Check::Failed(reason) => {
                checks.failed[reason as usize] += 1;
                return;
            }
        }
        // The latest and not the last to arrive: under `other`, and for an app a host holds two
        // copies of, two checks can be counted in the other order than they were made.
        if at_unix_ms > 0 {
            checks.succeeded_unix_ms = checks.succeeded_unix_ms.max(Some(at_unix_ms));
        }
    }

    /// The labels `app`'s source `source` has: its own names, or `other` and `other`. For a
    /// family of a role's own that is labelled by both, so that one pair is one pair everywhere
    /// on the page. Claims them if there is room.
    pub fn labels<'n>(&self, app: &'n str, source: &'n str) -> (&'n str, &'n str) {
        self.lock().claim(app, source)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Counted> {
        // A poisoned count is still a count: nothing that holds this can panic, and if something
        // ever did, a page with one number a little off is worth more than no page.
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `last` is when each was last checked, by somebody who knows better: see
    /// [`Standings::last_checks`].
    fn write(
        &self,
        page: &mut Page,
        standings: Vec<Standing>,
        last: Option<Vec<(String, String, u64)>>,
    ) {
        // Where each stands, by the labels it has. Two that share labels — the ones past the cap
        // — are one row, and `Standing::beside` says what it shows.
        let mut now: BTreeMap<(String, String), Standing> = BTreeMap::new();
        let mut counted = self.lock();
        for standing in standings {
            let (app, source) = counted.claim(&standing.app, &standing.source);
            let labels = (app.to_string(), source.to_string());
            let standing = match now.remove(&labels) {
                Some(other) => other.beside(&standing),
                None => standing,
            };
            now.insert(labels, standing);
        }
        let last = last.map(|last| {
            let mut by_labels: BTreeMap<(String, String), u64> = BTreeMap::new();
            for (app, source, at) in last {
                let (app, source) = counted.claim(&app, &source);
                by_labels
                    .entry((app.to_string(), source.to_string()))
                    // As old as the oldest: see `Standing::beside`.
                    .and_modify(|there| *there = at.min(*there))
                    .or_insert(at);
            }
            by_labels
        });
        let dropped = counted.dropped;
        let mut checks: Vec<((String, String), Checks)> = counted
            .apps
            .iter()
            .flat_map(|(app, sources)| {
                sources
                    .iter()
                    .map(|(source, checks)| ((app.clone(), source.clone()), checks.clone()))
            })
            .collect();
        drop(counted);
        if let Some(last) = last {
            for (labels, checks) in &mut checks {
                checks.succeeded_unix_ms = last.get(labels).copied();
            }
        }

        let mut family = page.counter(
            "dagpane_source_checks_total",
            "Checks of a source, by what came of them: unchanged was not read, reloaded was read, \
             failed was neither or was refused. The read an app starts with is one.",
        );
        for ((app, source), checks) in &checks {
            for (outcome, n) in [
                ("unchanged", checks.unchanged),
                ("reloaded", checks.reloaded),
                ("failed", checks.failed.iter().sum()),
            ] {
                family.sample(&[("app", app), ("source", source), ("outcome", outcome)], n);
            }
        }
        let mut family = page.counter(
            "dagpane_source_failures_total",
            "Failed checks of a source, by why. The log has the error.",
        );
        for ((app, source), checks) in &checks {
            for (reason, n) in FAILURES.into_iter().zip(checks.failed) {
                family.sample(
                    &[
                        ("app", app),
                        ("source", source),
                        ("reason", failure_label(reason)),
                    ],
                    n,
                );
            }
        }
        let mut family = page.gauge(
            "dagpane_source_last_check_timestamp_seconds",
            "When a source was last checked without failing, whether or not its rows had moved: \
             by the worker that publishes it, for a source read from a store of snapshots. Absent \
             for one that never has been.",
        );
        for ((app, source), checks) in &checks {
            if let Some(at) = checks.succeeded_unix_ms {
                family.sample(&[("app", app), ("source", source)], seconds(at));
            }
        }

        // Each of these for what this process holds now, and a source it has no figure for left
        // out rather than given a zero that would read as one.
        type Figure = fn(&Standing) -> Option<f64>;
        let gauges: [(&'static str, &'static str, Figure); 5] = [
            (
                "dagpane_source_data_timestamp_seconds",
                "When the rows being shown were read. It stands still while a source is checked \
                 and has not moved. Absent for a source that has never been read.",
                |s| s.read_unix_ms.map(seconds),
            ),
            (
                "dagpane_source_failing",
                "1 while a source's last check failed. The rows it had are still shown.",
                |s| Some(f64::from(u8::from(s.failing))),
            ),
            (
                "dagpane_source_rows",
                "Rows held for a source. Absent for one that has never been read, which is not \
                 the same as one that is empty.",
                |s| s.rows.map(|rows| rows as f64),
            ),
            (
                "dagpane_source_scheduled",
                "1 while a schedule is checking a source. A server's run only while somebody is \
                 viewing the app, so 0 is a source nobody is waiting on.",
                |s| Some(f64::from(u8::from(s.scheduled))),
            ),
            (
                "dagpane_source_refresh_interval_seconds",
                "How often a source is checked while it is scheduled. Absent for one read once.",
                |s| s.every_secs.map(|every| every as f64),
            ),
        ];
        for (name, help, figure) in gauges {
            let mut family = page.gauge(name, help);
            for ((app, source), standing) in &now {
                if let Some(value) = figure(standing) {
                    family.sample(&[("app", app), ("source", source)], value);
                }
            }
        }

        page.counter(
            "dagpane_metrics_labels_dropped_total",
            "Checks counted under app and source \"other\", because five hundred pairs already \
             had labels of their own.",
        )
        .sample(&[], dropped);
    }
}

impl Counted {
    /// The labels a pair is counted under, with a place made for them.
    fn claim<'n>(&mut self, app: &'n str, source: &'n str) -> (&'n str, &'n str) {
        let known = |counted: &Counted, app: &str, source: &str| {
            counted
                .apps
                .get(app)
                .is_some_and(|sources| sources.contains_key(source))
        };
        if known(self, app, source) {
            return (app, source);
        }
        let labels = if self.pairs < MAX_LABELLED {
            self.pairs += 1;
            (app, source)
        } else {
            (OTHER, OTHER)
        };
        if !known(self, labels.0, labels.1) {
            self.apps
                .entry(labels.0.to_string())
                .or_default()
                .insert(labels.1.to_string(), Checks::default());
        }
        labels
    }
}

/// Where one source stands at the moment somebody asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    /// The app it is a source of: the app's id under `dagpane host`, the manifest file's stem
    /// under `dagpane serve`.
    pub app: String,
    /// The `[[source]]`'s name.
    pub source: String,
    /// How many rows are held for it. `None` for a source that has never been read: an empty
    /// table is a fact about the source, and this is the lack of one.
    pub rows: Option<u64>,
    /// When those rows were read, in milliseconds since the Unix epoch. `None` with no rows.
    pub read_unix_ms: Option<u64>,
    /// Whether the last check of it failed.
    pub failing: bool,
    /// Whether something is checking it on a schedule.
    pub scheduled: bool,
    /// How often, in seconds. `None` for a source that is read once.
    pub every_secs: Option<u64>,
}

impl Standing {
    /// Two sources shown as one, which is what `other` is. The rows are all of theirs; for the
    /// rest it is the one an operator would want to be told about: failing if either is, as old
    /// as the older, and checked as seldom as the more seldom, so that an age held against it is
    /// not called late for the sake of a source that is on time.
    fn beside(self, other: &Standing) -> Standing {
        // An absent figure is no figure, and neither the older nor the smaller.
        fn both<T: Copy>(a: Option<T>, b: Option<T>, pick: fn(T, T) -> T) -> Option<T> {
            match (a, b) {
                (Some(a), Some(b)) => Some(pick(a, b)),
                (a, b) => a.or(b),
            }
        }
        Standing {
            rows: both(self.rows, other.rows, u64::saturating_add),
            read_unix_ms: both(self.read_unix_ms, other.read_unix_ms, u64::min),
            failing: self.failing || other.failing,
            scheduled: self.scheduled || other.scheduled,
            every_secs: both(self.every_secs, other.every_secs, u64::max),
            ..self
        }
    }
}

/// Milliseconds since the Unix epoch as the seconds a timestamp is written in.
fn seconds(unix_ms: u64) -> f64 {
    unix_ms as f64 / 1e3
}

/// Whoever holds sources, and can say where each one stands. Asked at every scrape, so it
/// answers from what it holds: it reads no source and waits on nobody who does.
pub trait Standings: Send + Sync + fmt::Debug {
    /// Every source held, once each.
    fn standings(&self) -> Vec<Standing>;

    /// When each of them was last checked without failing — app, source, and milliseconds since
    /// the Unix epoch — for whoever knows better than the counters do.
    ///
    /// `None`, as for a server, leaves it to the counters, which have the last check **this
    /// process** made. That is not what a worker has to say: a source it has just taken over was
    /// checked by the worker before it, and one it has handed on is being checked by another, so
    /// that a time of its own for either would be older every minute with nothing wrong.
    fn last_checks(&self) -> Option<Vec<(String, String, u64)>> {
        None
    }
}

/// A role's own families, beside the ones every role has. Asked at every scrape, on the same
/// terms as [`Standings`].
pub trait Collect: Send + Sync + fmt::Debug {
    /// Write them, each under a name nothing else on the page has.
    fn collect(&self, page: &mut Page);
}

// ── the host ──────────────────────────────────────────────────────────────────────────────

/// What `dagpane host` holds, against what it may.
impl Collect for Host {
    fn collect(&self, page: &mut Page) {
        // One snapshot for both, for the reason `Fleet::describe` gives: an app evicted between
        // two would leave a count and a sum about two different moments.
        let resident = self.resident();
        page.gauge(
            "dagpane_apps_resident",
            "Apps compiled and held in memory now.",
        )
        .sample(&[], resident.len());
        page.gauge(
            "dagpane_resident_bytes",
            "Bytes of source data those apps hold. What the budget is spent against; what viewers \
             hold on top is not in it.",
        )
        .sample(
            &[],
            resident
                .iter()
                .map(|slot| slot.footprint.source_bytes)
                .sum::<u64>(),
        );
        page.gauge(
            "dagpane_budget_bytes",
            "Bytes of source data this process may hold before it evicts an app to make room.",
        )
        .sample(&[], self.budget().max_bytes);
        let compiles = self.compiles();
        let mut family = page.counter(
            "dagpane_apps_compiled_total",
            "Apps compiled because somebody asked for one that was not resident. failed is one \
             that did not compile, or was larger than the whole budget; unpublished one that waits \
             for a source to be published.",
        );
        family
            .sample(&[("outcome", "ok")], compiles.ok)
            .sample(&[("outcome", "failed")], compiles.failed);
        if let Some(unpublished) = self.unpublished() {
            family.sample(&[("outcome", "unpublished")], unpublished);
        }
        let mut family = page.counter(
            "dagpane_apps_evicted_total",
            "Apps let go of, by why. The next request for one compiles it again.",
        );
        for (reason, label) in [
            (EvictReason::Redeployed, "redeployed"),
            (EvictReason::OverBudget, "over_budget"),
            (EvictReason::Idle, "idle"),
        ] {
            family.sample(&[("reason", label)], self.evicted(reason));
        }
    }
}

// ── the process ───────────────────────────────────────────────────────────────────────────

/// What Linux says about this process, under the names every Prometheus client library uses for
/// them, so that the dashboards and alerts written against those work here.
///
/// Read from `/proc/self`, which a container built from nothing still has. A figure that cannot
/// be read is left out.
#[cfg(target_os = "linux")]
mod process {
    use std::fs::read_to_string;

    use super::Page;

    /// The unit `/proc` counts processor time and start times in, per second: `USER_HZ`.
    ///
    /// A constant, where C asks `sysconf(_SC_CLK_TCK)`. The kernel's own tick rate is a build
    /// option, and `USER_HZ` exists so that programs need not know it: what `/proc` shows is
    /// converted to a hundred a second on every architecture Rust has a Linux target for. The two
    /// that ever used another number, Alpha and Itanium, are not among them. Asking would take a
    /// dependency on `libc` and an `unsafe` block, for the answer 100.
    const TICKS_PER_SECOND: f64 = 100.0;

    /// The fields of `/proc/self/stat` this reads: processor time and start time, in ticks.
    #[derive(Debug, PartialEq)]
    pub(super) struct Stat {
        pub(super) cpu: u64,
        pub(super) started: u64,
    }

    /// From the **last** parenthesis on. The second field is the program's name in parentheses,
    /// as it is: a name with a space or a parenthesis in it would move every field after it for a
    /// reader that split the whole line.
    pub(super) fn stat(line: &str) -> Option<Stat> {
        let (_, after) = line.rsplit_once(')')?;
        // What follows the name is field 3, so field `n` is at `n - 3`.
        let field = |n: usize| -> Option<u64> { after.split_whitespace().nth(n - 3)?.parse().ok() };
        Some(Stat {
            cpu: field(14)? + field(15)?, // utime and stime
            started: field(22)?,
        })
    }

    /// `VmRSS` in `/proc/self/status`, in bytes. There and not in `stat`, which counts pages:
    /// a page is not 4 KiB on every arm64 kernel, and here the kernel has done the arithmetic.
    pub(super) fn resident(status: &str) -> Option<u64> {
        let line = status.lines().find_map(|l| l.strip_prefix("VmRSS:"))?;
        let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
        Some(kib * 1024)
    }

    /// When the process started, in seconds since the Unix epoch.
    ///
    /// Asked once and kept. The kernel works out when the machine booted from the two clocks it
    /// has now, so asked twice it can answer a second apart, and a start time that moves is how a
    /// restart is detected.
    pub(super) fn started() -> Option<f64> {
        let started = stat(&read_to_string("/proc/self/stat").ok()?)?.started;
        let boot: u64 = read_to_string("/proc/stat")
            .ok()?
            .lines()
            .find_map(|l| l.strip_prefix("btime "))?
            .trim()
            .parse()
            .ok()?;
        Some(boot as f64 + started as f64 / TICKS_PER_SECOND)
    }

    pub(super) fn write(page: &mut Page, started: Option<f64>) {
        if let Some(at) = started {
            page.gauge(
                "process_start_time_seconds",
                "When the process started, in seconds since the Unix epoch.",
            )
            .sample(&[], at);
        }
        if let Some(bytes) = read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| resident(&status))
        {
            page.gauge(
                "process_resident_memory_bytes",
                "Memory the process has resident, in bytes.",
            )
            .sample(&[], bytes);
        }
        if let Some(stat) = read_to_string("/proc/self/stat")
            .ok()
            .and_then(|line| stat(&line))
        {
            page.counter(
                "process_cpu_seconds_total",
                "Processor time the process has used, in user and system together.",
            )
            .sample(&[], stat.cpu as f64 / TICKS_PER_SECOND);
        }
        if let Ok(entries) = std::fs::read_dir("/proc/self/fd") {
            page.gauge("process_open_fds", "File descriptors the process has open.")
                // Less the one that is open to count them.
                .sample(&[], entries.count().saturating_sub(1));
        }
    }
}

// ── all of it ─────────────────────────────────────────────────────────────────────────────

/// Everything one process reports, and the page it reports it on.
///
/// Held by the [`crate::Lifecycle`], which is what the probe listener already asks what the
/// process is. A server fills in the rest as it starts; a role of its own makes one with
/// [`Metrics::new`], counts its checks in [`Metrics::sources`], and registers what it holds:
///
/// ```
/// use std::sync::Arc;
/// use dagpane_serve::metrics::{Check, Collect, Counter, Metrics, Page, Role};
///
/// #[derive(Debug, Default)]
/// struct Pulls(Counter);
///
/// impl Collect for Pulls {
///     fn collect(&self, page: &mut Page) {
///         page.counter("example_pulls_total", "Pulls made.")
///             .sample(&[], self.0.get());
///     }
/// }
///
/// let metrics = Metrics::new(Role::Worker, "1.2.3");
/// let pulls = Arc::new(Pulls::default());
/// metrics.report(pulls.clone());
///
/// pulls.0.inc();
/// metrics.sources().checked("sales", "orders", Check::Reloaded, 1_764_475_260_000);
///
/// let page = metrics.render(true);
/// assert!(page.contains("example_pulls_total 1\n"));
/// assert!(page.contains(
///     "dagpane_source_checks_total{app=\"sales\",source=\"orders\",outcome=\"reloaded\"} 1\n"
/// ));
/// ```
#[derive(Debug)]
pub struct Metrics {
    role: Role,
    version: String,
    /// When the process started, once it has been asked: see [`process::started`].
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    started: OnceLock<Option<f64>>,
    serving: Arc<Serving>,
    sources: Arc<SourceCounters>,
    /// Registered as a process starts, and read at every scrape after it.
    standings: RwLock<Vec<Arc<dyn Standings>>>,
    collectors: RwLock<Vec<Arc<dyn Collect>>>,
}

impl Metrics {
    /// For a process that is `role`, at `version` — the program's own, which is what its
    /// `--version` prints, and not this crate's.
    pub fn new(role: Role, version: impl Into<String>) -> Metrics {
        Metrics {
            role,
            version: version.into(),
            started: OnceLock::new(),
            serving: Arc::default(),
            sources: Arc::default(),
            standings: RwLock::default(),
            collectors: RwLock::default(),
        }
    }

    /// Where a role counts what each check of a source came to.
    pub fn sources(&self) -> &Arc<SourceCounters> {
        &self.sources
    }

    /// Ask `standings` where its sources stand, at every scrape from here on.
    pub fn report_sources(&self, standings: Arc<dyn Standings>) {
        self.standings
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push(standings);
    }

    /// Have `collector` write its families, at every scrape from here on.
    pub fn report(&self, collector: Arc<dyn Collect>) {
        self.collectors
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push(collector);
    }

    /// Where a server counts what its connections do.
    pub(crate) fn serving(&self) -> &Arc<Serving> {
        &self.serving
    }

    /// The page as it stands now. `ready` is what `/readyz` would answer.
    pub fn render(&self, ready: bool) -> String {
        let mut page = Page::default();
        page.gauge(
            "dagpane_build_info",
            "Always 1. The version this process is running, and what it was started as.",
        )
        .sample(
            &[("version", &self.version), ("role", self.role.label())],
            1,
        );
        page.gauge(
            "dagpane_ready",
            "1 while the process asks to be sent work, 0 from the moment it starts to stop. What \
             /readyz answers.",
        )
        .sample(&[], u8::from(ready));
        #[cfg(target_os = "linux")]
        process::write(&mut page, *self.started.get_or_init(process::started));
        // A worker has no connections and never will, and a row of zeros for each of these would
        // say it is a server nobody is using.
        if self.role != Role::Worker {
            self.serving.write(&mut page);
        }
        // Every one asked before the counters are locked: a provider takes locks of its own, and
        // whoever holds those may be about to count something.
        let holders = self.standings.read().unwrap_or_else(|e| e.into_inner());
        let standings = holders.iter().flat_map(|held| held.standings()).collect();
        let last = holders
            .iter()
            .filter_map(|held| held.last_checks())
            .reduce(|mut all, more| {
                all.extend(more);
                all
            });
        drop(holders);
        self.sources.write(&mut page, standings, last);
        for collector in self
            .collectors
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            collector.collect(&mut page);
        }
        page.finish()
    }
}

#[cfg(test)]
#[path = "../tests/support/exposition.rs"]
pub(crate) mod exposition;

#[cfg(test)]
mod tests {
    use dagpane_core::Step;

    use super::exposition::Exposition;
    use super::*;

    fn read(metrics: &Metrics) -> Exposition {
        Exposition::parse(&metrics.render(true))
    }

    /// Whoever holds sources, holding whatever a test says.
    #[derive(Debug)]
    struct Held(Vec<Standing>);

    impl Standings for Held {
        fn standings(&self) -> Vec<Standing> {
            self.0.clone()
        }
    }

    fn standing(app: &str, source: &str) -> Standing {
        Standing {
            app: app.to_string(),
            source: source.to_string(),
            rows: Some(10),
            read_unix_ms: Some(1_000),
            failing: false,
            scheduled: false,
            every_secs: Some(60),
        }
    }

    #[test]
    fn a_label_with_a_quote_a_backslash_or_a_newline_in_it_reads_back_as_it_was() {
        let metrics = Metrics::new(Role::Serve, "0.0.0");
        let odd = "a \"b\" \\n c\nd } , = é";
        metrics.sources().checked("app", odd, Check::Unchanged, 0);
        metrics.report_sources(Arc::new(Held(vec![standing("app", odd)])));
        let page = read(&metrics);
        assert_eq!(
            page.value("dagpane_source_rows", &[("app", "app"), ("source", odd)]),
            10.0
        );
        // The text itself, once, so that this does not rest on the reader and the writer having
        // made the same mistake.
        assert!(metrics
            .render(true)
            .contains(r#"source="a \"b\" \\n c\nd } , = é""#));
    }

    #[test]
    fn a_histogram_counts_what_is_at_a_bound_in_that_bucket_and_what_is_over_the_last_in_inf() {
        let histogram = Histogram::new(&[0.001, 0.01]);
        for micros in [0, 1_000, 1_001, 10_000, 10_001, 60_000_000] {
            histogram.observe(Duration::from_micros(micros));
        }
        let mut page = Page::default();
        page.histogram("took_seconds", "How long.")
            .distribution(&[("kind", "x")], &histogram);
        let page = Exposition::parse(&page.finish());
        let bucket = |le| page.value("took_seconds_bucket", &[("kind", "x"), ("le", le)]);
        assert_eq!(bucket("0.001"), 2.0);
        assert_eq!(bucket("0.01"), 4.0);
        assert_eq!(bucket("+Inf"), 6.0);
        assert_eq!(page.value("took_seconds_count", &[("kind", "x")]), 6.0);
        let sum = page.value("took_seconds_sum", &[("kind", "x")]);
        assert!((sum - 60.022_002).abs() < 1e-9, "{sum}");
        assert_eq!(histogram.count(), 6);
    }

    /// Every test of a page leans on it.
    #[test]
    fn the_reader_of_the_tests_refuses_a_histogram_that_has_not_all_its_parts() {
        let took = |lines: &[&str]| {
            let head = "# HELP took_seconds How long.\n# TYPE took_seconds histogram\n";
            let page = format!("{head}{}\n", lines.join("\n"));
            std::panic::catch_unwind(|| Exposition::parse(&page)).is_ok()
        };
        let [first, inf, sum, count] = [
            "took_seconds_bucket{kind=\"x\",le=\"0.1\"} 1",
            "took_seconds_bucket{kind=\"x\",le=\"+Inf\"} 2",
            "took_seconds_sum{kind=\"x\"} 3",
            "took_seconds_count{kind=\"x\"} 2",
        ];
        assert!(took(&[first, inf, sum, count]));
        assert!(!took(&[sum, count]), "no buckets");
        assert!(!took(&[first, sum, count]), "no last bucket");
        assert!(!took(&[first, inf, count]), "no sum");
        assert!(!took(&[first, inf, sum]), "no count");
        // Nor when it is one of two that has not.
        let (other_sum, other) = (sum.replace('x', "y"), count.replace('x', "y"));
        assert!(!took(&[first, inf, sum, count, &other_sum]));
        assert!(!took(&[first, inf, sum, count, &other_sum, &other]));
    }

    #[test]
    fn a_connection_that_never_says_how_it_ended_is_counted_aborted_and_only_once() {
        let metrics = Metrics::new(Role::Serve, "0.0.0");
        let serving = metrics.serving();
        let open = serving.opened();
        assert_eq!(read(&metrics).value("dagpane_connections", &[]), 1.0);
        open.ended(Closed::Client);

        // A pass that panics takes its connection's task with it.
        let theirs = Arc::clone(serving);
        let ended = std::thread::spawn(move || {
            let _open = theirs.opened();
            panic!("a pass panicked, as this test means it to");
        })
        .join();
        assert!(ended.is_err());

        let page = read(&metrics);
        let closed = |why| page.value("dagpane_connections_closed_total", &[("reason", why)]);
        assert_eq!(closed("client_closed"), 1.0);
        assert_eq!(closed("aborted"), 1.0);
        assert_eq!(page.sum("dagpane_connections_closed_total"), 2.0);
        assert_eq!(page.value("dagpane_connections_opened_total", &[]), 2.0);
        assert_eq!(page.value("dagpane_connections", &[]), 0.0);
    }

    #[test]
    fn connections_opening_and_closing_during_a_scrape_never_read_as_fewer_than_none() {
        let metrics = Arc::new(Metrics::new(Role::Serve, "0.0.0"));
        let churn: Vec<_> = (0..2)
            .map(|_| {
                let serving = Arc::clone(metrics.serving());
                std::thread::spawn(move || {
                    for _ in 0..20_000 {
                        serving.opened().ended(Closed::Client);
                    }
                })
            })
            .collect();
        while churn.iter().any(|thread| !thread.is_finished()) {
            let page = read(&metrics);
            let open = page.value("dagpane_connections", &[]);
            let opened = page.value("dagpane_connections_opened_total", &[]);
            let closed = page.sum("dagpane_connections_closed_total");
            assert!(opened >= closed, "{closed} closed of {opened}");
            assert_eq!(open, opened - closed, "the three are one reading");
        }
        for thread in churn {
            thread.join().unwrap();
        }
        assert_eq!(read(&metrics).value("dagpane_connections", &[]), 0.0);
    }

    #[test]
    fn every_reason_is_counted_as_itself() {
        // The arrays are indexed by the variants, so a variant added in the wrong place would
        // count one thing as another.
        let metrics = Metrics::new(Role::Host, "0.0.0");
        metrics.serving().reads_snapshots();
        for (n, why) in Closed::ALL.into_iter().enumerate() {
            for _ in 0..=n {
                metrics.serving().opened().ended(why);
            }
        }
        for (n, why) in Refused::ALL.into_iter().enumerate() {
            for _ in 0..=n {
                metrics.serving().refused(why);
            }
        }
        for (n, why) in FAILURES.into_iter().enumerate() {
            for _ in 0..=n {
                metrics.sources().checked("a", "s", Check::Failed(why), 0);
            }
        }
        let page = read(&metrics);
        for (n, why) in Closed::ALL.into_iter().enumerate() {
            let labels = [("reason", why.label())];
            let counted = page.value("dagpane_connections_closed_total", &labels);
            assert_eq!(counted, (n + 1) as f64, "{why:?}");
        }
        for (n, why) in Refused::ALL.into_iter().enumerate() {
            let labels = [("reason", why.label())];
            let counted = page.value("dagpane_requests_refused_total", &labels);
            assert_eq!(counted, (n + 1) as f64, "{why:?}");
        }
        for (n, why) in FAILURES.into_iter().enumerate() {
            let labels = [
                ("app", "a"),
                ("source", "s"),
                ("reason", failure_label(why)),
            ];
            let counted = page.value("dagpane_source_failures_total", &labels);
            assert_eq!(counted, (n + 1) as f64, "{why:?}");
            // And under the word the wire has for it.
            assert_eq!(
                serde_json::to_value(why).unwrap(),
                failure_label(why),
                "{why:?}"
            );
        }
        let failed = [("app", "a"), ("source", "s"), ("outcome", "failed")];
        assert_eq!(page.value("dagpane_source_checks_total", &failed), 21.0);
    }

    #[test]
    fn a_pass_puts_every_cell_in_one_outcome() {
        let step = |outcome| Step {
            cell: "c".into(),
            // Issued by a graph and by nobody else, except to a reader of a trace.
            id: serde_json::from_str("0").unwrap(),
            outcome,
        };
        let trace = Trace {
            steps: vec![
                step(StepOutcome::Set),
                step(StepOutcome::Evaluated { changed: true }),
                step(StepOutcome::Evaluated { changed: false }),
                step(StepOutcome::Reused),
            ],
            total_cells: 9,
            ..Trace::default()
        };
        let metrics = Metrics::new(Role::Serve, "0.0.0");
        metrics
            .serving()
            .passed(Pass::Input, Duration::from_millis(3), &trace);
        let page = read(&metrics);
        let cells = |outcome| page.value("dagpane_cells_total", &[("outcome", outcome)]);
        assert_eq!(cells("set"), 1.0);
        assert_eq!(cells("evaluated"), 2.0);
        assert_eq!(cells("reused"), 1.0);
        assert_eq!(cells("failed"), 0.0);
        assert_eq!(cells("untouched"), 5.0);
        assert_eq!(page.sum("dagpane_cells_total"), 9.0);
        assert_eq!(
            page.value("dagpane_passes_total", &[("kind", "input")]),
            1.0
        );
    }

    #[test]
    fn past_the_cap_sources_are_counted_together_and_the_page_says_so() {
        let metrics = Metrics::new(Role::Host, "0.0.0");
        let held: Vec<Standing> = (0..MAX_LABELLED + 3)
            .map(|n| Standing {
                failing: n == MAX_LABELLED + 1,
                read_unix_ms: Some(1_000 * n as u64),
                ..standing(&format!("app{n:04}"), "sales")
            })
            .collect();
        for held in &held {
            let check = Check::Reloaded;
            metrics.sources().checked(&held.app, "sales", check, 5_000);
        }
        metrics.report_sources(Arc::new(Held(held)));

        let page = read(&metrics);
        let other = [("app", "other"), ("source", "other")];
        // Its own five hundred, and one more for everything after them.
        assert_eq!(page.of("dagpane_source_rows").len(), MAX_LABELLED + 1);
        assert_eq!(page.value("dagpane_source_rows", &other), 30.0);
        assert_eq!(page.value("dagpane_source_failing", &other), 1.0);
        // As old as the oldest of the three.
        assert_eq!(
            page.value("dagpane_source_data_timestamp_seconds", &other),
            500.0
        );
        assert_eq!(page.sum("dagpane_source_checks_total"), 503.0);
        assert_eq!(page.value("dagpane_metrics_labels_dropped_total", &[]), 3.0);

        // One that had labels keeps them, and one that had none does not get them.
        metrics
            .sources()
            .checked("app0000", "sales", Check::Unchanged, 6_000);
        assert_eq!(
            metrics.sources().labels("app0000", "sales"),
            ("app0000", "sales")
        );
        assert_eq!(
            metrics.sources().labels("app0502", "sales"),
            ("other", "other")
        );
        let page = read(&metrics);
        assert_eq!(page.value("dagpane_metrics_labels_dropped_total", &[]), 3.0);
        assert_eq!(page.of("dagpane_source_rows").len(), MAX_LABELLED + 1);
    }

    #[test]
    fn an_app_that_is_called_other_shares_a_series_with_the_overflow_and_not_a_name() {
        // The reader panics at a series written twice, which is what this is about.
        let metrics = Metrics::new(Role::Host, "0.0.0");
        metrics
            .sources()
            .checked("other", "other", Check::Reloaded, 0);
        for n in 0..MAX_LABELLED {
            let app = format!("app{n}");
            metrics.sources().checked(&app, "s", Check::Reloaded, 0);
        }
        metrics.report_sources(Arc::new(Held(vec![
            standing("other", "other"),
            standing(&format!("app{}", MAX_LABELLED - 1), "s"),
        ])));
        let page = read(&metrics);
        let other = [("app", "other"), ("source", "other")];
        assert_eq!(page.value("dagpane_source_rows", &other), 20.0);
        assert_eq!(page.value("dagpane_metrics_labels_dropped_total", &[]), 1.0);
    }

    #[test]
    fn a_check_that_failed_does_not_move_when_the_last_good_one_was() {
        let metrics = Metrics::new(Role::Serve, "0.0.0");
        let labels = [("app", "a"), ("source", "s")];
        let last = |metrics: &Metrics| {
            read(metrics).get("dagpane_source_last_check_timestamp_seconds", &labels)
        };
        let failed = Check::Failed(FailureReason::Unreachable);
        metrics.sources().checked("a", "s", failed, 1_000);
        assert_eq!(last(&metrics), None, "never checked without failing");
        metrics.sources().checked("a", "s", Check::Reloaded, 2_500);
        assert_eq!(last(&metrics), Some(2.5));
        metrics.sources().checked("a", "s", failed, 3_000);
        assert_eq!(last(&metrics), Some(2.5));
        metrics.sources().checked("a", "s", Check::Unchanged, 4_000);
        assert_eq!(last(&metrics), Some(4.0));
        // Two counted in the other order than they were made.
        metrics.sources().checked("a", "s", Check::Unchanged, 3_500);
        assert_eq!(last(&metrics), Some(4.0));
    }

    #[test]
    fn a_worker_has_its_own_families_and_the_shared_ones_and_none_of_a_servers() {
        #[derive(Debug)]
        struct Peers(u64);
        impl Collect for Peers {
            fn collect(&self, page: &mut Page) {
                page.gauge("dagpane_worker_peers", "Workers alive.")
                    .sample(&[], self.0);
            }
        }
        let metrics = Metrics::new(Role::Worker, "1.2.3");
        metrics.report(Arc::new(Peers(3)));
        metrics.report_sources(Arc::new(Held(vec![Standing {
            scheduled: true,
            ..standing("sales", "orders")
        }])));
        let page = read(&metrics);
        let build = [("version", "1.2.3"), ("role", "worker")];
        assert_eq!(page.value("dagpane_build_info", &build), 1.0);
        assert_eq!(page.value("dagpane_worker_peers", &[]), 3.0);
        let labels = [("app", "sales"), ("source", "orders")];
        assert_eq!(page.value("dagpane_source_scheduled", &labels), 1.0);
        for family in page.families.keys() {
            assert!(
                ![
                    "dagpane_conn",
                    "dagpane_pass",
                    "dagpane_cells",
                    "dagpane_sent"
                ]
                .iter()
                .any(|servers| family.starts_with(servers)),
                "a process that serves nobody reports {family}"
            );
        }
        let ready = |ready| Exposition::parse(&metrics.render(ready)).value("dagpane_ready", &[]);
        assert_eq!((ready(true), ready(false)), (1.0, 0.0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_program_named_to_look_like_the_fields_after_it_does_not_move_them() {
        let after = "S 1 2 3 4 5 6 7 8 9 10 250 50 13 14 15 16 17 18 123456 20 21";
        for name in ["dagpane", "a b", "x) S 1 2 (y", ")"] {
            let stat = process::stat(&format!("4242 ({name}) {after}\n"));
            let expected = process::Stat {
                cpu: 300,
                started: 123_456,
            };
            assert_eq!(stat, Some(expected), "{name}");
        }
        assert_eq!(process::stat("4242 (dagpane) S 1 2"), None);
        assert_eq!(process::stat(""), None);

        let status = "Name:\tVmRSS: 1 kB\nVmHWM:\t  999 kB\nVmRSS:\t   22436 kB\nThreads:\t5\n";
        assert_eq!(process::resident(status), Some(22_436 * 1024));
        assert_eq!(process::resident("Name:\tkthreadd\n"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn this_process_started_before_now_and_says_so_the_same_way_twice() {
        let metrics = Metrics::new(Role::Serve, "0.0.0");
        let first = read(&metrics);
        let started = first.value("process_start_time_seconds", &[]);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        // A second either way: the kernel gives when it booted to the second.
        assert!(started <= now + 1.0, "{started} is after {now}");
        assert!(
            now - started < 24.0 * 3600.0,
            "{started} is long before {now}"
        );
        assert!(first.value("process_resident_memory_bytes", &[]) > 100_000.0);
        assert!(first.value("process_open_fds", &[]) >= 3.0);
        assert!(first.get("process_cpu_seconds_total", &[]).is_some());
        let again = read(&metrics).value("process_start_time_seconds", &[]);
        assert_eq!(started, again);
    }
}
