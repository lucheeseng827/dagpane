//! `dagpane worker`: the process that reads the origins, so that the ones showing dashboards need
//! not.
//!
//! It is given manifests and a store of snapshots. Every `http`, `sql` and `bucket` source of those
//! manifests is read at its own `refresh_secs`, whether or not anybody is looking, and what has
//! changed is published to the store, where any number of servers started with the same manifests
//! and the same store find it (`dagpane_app::snapshot`).
//!
//! # Any number of them, and no leader
//!
//! Workers with the same sources share them out. Each writes a heartbeat every fifteen seconds and
//! lists the others', and a source belongs to whichever of the ones that are there hashes highest
//! with it. So there is nothing to elect, nothing to lock and nothing to configure: one that comes
//! or goes moves only the sources it takes or leaves, within a heartbeat or two — or three, for one
//! that was killed and could not say so.
//!
//! **Two workers that think they hold one source cost a read and nothing else.** Each publishes
//! files of its own, and a status is written only over the one it was compared with. That is what
//! everything else rests on, and it is why a worker that was paused, or cut off from the store,
//! has only to notice before it writes that it might have been given up.
//!
//! # What it keeps
//!
//! Which version of each source it loaded last, and no rows. Everything else is in the store, and
//! everything in the store can be deleted at any time: what is missing is read again.
//!
//! # What it does not do
//!
//! It does not compile the apps. That would read every source of every one, and the sources are
//! all it is for: a cell that does not work is what `dagpane check` finds, before a manifest is
//! deployed.

use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use dagpane_app::snapshot::{system_clock, Clock, Store, WorkerId};
use dagpane_app::SourceReader;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::{sleep, sleep_until, timeout, Instant};

use crate::metrics::{self, Collect, Metrics, Page, Role, Standing, Standings};

mod counts;
mod engine;
mod jobs;
mod roster;
mod rules;

use counts::{Counted, Counts};
use engine::{Engine, Line, Ticket};
use jobs::{Came, Common};
use roster::{MakeReader, Manifests};

/// How many origins a worker reads at once when nobody says.
pub const PARALLEL: usize = 4;

/// How long a worker on its way out waits for the store to take its heartbeat away. The others
/// find out without it, only later.
const FAREWELL: Duration = Duration::from_secs(5);

/// What a worker is to pull, and where it is to put it.
#[derive(Clone)]
pub struct Options {
    manifests: Vec<PathBuf>,
    store: Arc<dyn Store>,
    metrics: Arc<Metrics>,
    version: String,
    parallel: usize,
    once: bool,
    clock: Clock,
    make: MakeReader,
}

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Options")
            .field("manifests", &self.manifests)
            .field("store", &self.store)
            .field("version", &self.version)
            .field("parallel", &self.parallel)
            .field("once", &self.once)
            .finish_non_exhaustive()
    }
}

impl Options {
    /// Pull what `manifests` — files, and directories of them — name, into `store`. `version` is
    /// the program's own, which every status and heartbeat carries.
    pub fn new(
        manifests: impl IntoIterator<Item = PathBuf>,
        store: Arc<dyn Store>,
        version: impl Into<String>,
    ) -> Options {
        let version = version.into();
        Options {
            manifests: manifests.into_iter().collect(),
            store,
            metrics: Arc::new(Metrics::new(Role::Worker, version.clone())),
            version,
            parallel: PARALLEL,
            once: false,
            clock: system_clock(),
            make: Arc::new(SourceReader::new),
        }
    }

    /// Read at most this many origins at once, and at least one. [`PARALLEL`] unless it is said.
    pub fn parallel(mut self, at_once: usize) -> Options {
        self.parallel = at_once.max(1);
        self
    }

    /// Read every source once, whoever else has it, and be done: for [`Worker::once`].
    pub fn once(mut self) -> Options {
        self.once = true;
        self
    }

    /// Report to `metrics`, which should be [`Role::Worker`]'s.
    pub fn metrics(mut self, metrics: Arc<Metrics>) -> Options {
        self.metrics = metrics;
        self
    }

    /// Tell the time by `clock`, for a test.
    pub fn clock(mut self, clock: Clock) -> Options {
        self.clock = clock;
        self
    }
}

/// What a worker found in its manifests as it started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    /// How many sources there are to pull. One that several apps have is one.
    pub sources: usize,
    /// How many apps were read.
    pub apps: usize,
    /// The apps that have nothing to pull.
    pub idle: Vec<String>,
    /// How many manifests in the directories could not be used. Each is printed with its reason as
    /// the worker starts.
    pub refused: usize,
}

/// What [`Worker::once`] came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Once {
    /// How many sources there were.
    pub sources: usize,
    /// The ones that were not read, or whose rows are not in the store: `app: source`.
    pub failed: Vec<String>,
    /// Whether it was told to stop before it was done.
    pub interrupted: bool,
}

/// A worker, with its manifests read and nothing asked of anybody yet.
#[derive(Debug)]
pub struct Worker {
    shared: Shared,
    metrics: Arc<Metrics>,
}

/// What the loop and the probes both ask.
#[derive(Clone, Debug)]
struct Shared(Arc<Mutex<Engine>>);

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Engine> {
        // A panic in here is a fault in this file, and a worker that then answered every probe
        // with another would be no easier to understand.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Standings for Shared {
    fn standings(&self) -> Vec<Standing> {
        self.lock().standings()
    }

    fn last_checks(&self) -> Option<Vec<(String, String, u64)>> {
        Some(self.lock().last_checks())
    }
}

impl Collect for Shared {
    fn collect(&self, page: &mut Page) {
        self.lock().write_metrics(page);
    }
}

impl Worker {
    /// Read the manifests and make their sources.
    ///
    /// # Errors
    ///
    /// For a manifest named by itself that is not there, does not parse, or has a source that
    /// cannot work or that this build does not have; and for a directory that cannot be listed. A
    /// manifest *in* a directory that is any of those is printed as the worker starts, and the
    /// others are pulled.
    pub fn open(options: Options) -> Result<Worker, String> {
        let manifests = Manifests::open(&options.manifests, options.make)?;
        let counts = Arc::new(Counts::new(Arc::clone(options.metrics.sources())));
        let common = Common {
            store: Arc::new(Counted::new(options.store, Arc::clone(&counts))),
            clock: options.clock,
            me: identity(),
            dagpane: options.version.into(),
            once: options.once,
            heard: Arc::new(AtomicU64::new(0)),
        };
        let engine = Engine::new(common, counts, manifests, options.parallel);
        let shared = Shared(Arc::new(Mutex::new(engine)));
        options.metrics.report_sources(Arc::new(shared.clone()));
        options.metrics.report(Arc::new(shared.clone()));
        Ok(Worker {
            shared,
            metrics: options.metrics,
        })
    }

    /// Which worker this is, to the others and in every status it writes.
    pub fn id(&self) -> String {
        self.shared.lock().common().me.to_string()
    }

    /// Be `id`, so that a test knows who will hold what.
    #[cfg(test)]
    fn rename(&mut self, id: WorkerId) {
        self.shared.lock().rename(id);
    }

    /// What there is to pull.
    pub fn plan(&self) -> Plan {
        let engine = self.shared.lock();
        let roster = engine.roster();
        Plan {
            sources: roster.sources.len(),
            apps: roster.apps,
            idle: roster.idle.clone(),
            refused: roster.problems.len(),
        }
    }

    /// Pull until `stop`, answering `/healthz`, `/readyz` and `/metrics` on `admin`.
    ///
    /// Then: not ready, nothing new started, the reads under way waited for — for at most `drain`,
    /// and what has not finished by then is dropped — and the heartbeat taken away, so that the
    /// other workers take over at their next one. A read that never ends keeps its thread and not
    /// this: a caller that is to exit must not wait for its runtime's blocking threads.
    pub async fn run(self, admin: TcpListener, drain: Duration, stop: impl Future<Output = ()>) {
        let router = admin_router(self.shared.clone(), Arc::clone(&self.metrics));
        let probes = tokio::spawn(async move { axum::serve(admin, router).await });
        let (came, mut coming) = mpsc::unbounded_channel();
        tokio::pin!(stop);
        let mut deadline: Option<Instant> = None;
        loop {
            let (wait, drained) = self.turn(&came);
            if deadline.is_some() && drained {
                break;
            }
            tokio::select! {
                Some((ticket, came)) = coming.recv() => self.take(ticket, came),
                () = sleep(wait) => {}
                () = &mut stop, if deadline.is_none() => {
                    deadline = Some(Instant::now() + drain);
                    let mut engine = self.shared.lock();
                    engine.stop();
                    let reading = engine.being_read();
                    say!("{}", stopping(&reading, drain));
                }
                () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                    let left = self.shared.lock().being_read();
                    warn!(
                        "dagpane: stopping without {}, which had not come back; what is \
                         published stays as it is",
                        left.join(", ")
                    );
                    break;
                }
            }
        }
        self.leave(&mut coming).await;
        probes.abort();
    }

    /// Read every source once, whoever else has it, publish what is new, and say what failed. No
    /// heartbeat, no share and no probes: what is running beside it goes on as it was.
    ///
    /// For a worker opened with [`Options::once`].
    pub async fn once(self, stop: impl Future<Output = ()>) -> Once {
        let (came, mut coming) = mpsc::unbounded_channel();
        tokio::pin!(stop);
        let sources = self.plan().sources;
        loop {
            let (wait, _) = self.turn(&came);
            if let Some(failed) = self.shared.lock().outcome() {
                return Once {
                    sources,
                    failed,
                    interrupted: false,
                };
            }
            tokio::select! {
                Some((ticket, came)) = coming.recv() => self.take(ticket, came),
                () = sleep(wait) => {}
                () = &mut stop => {
                    let mut engine = self.shared.lock();
                    let failed = engine.unsettled();
                    engine.let_go_of_all();
                    return Once { sources, failed, interrupted: true };
                }
            }
        }
    }

    /// Start what is due and print what there is to say: how long until there is more to do, and
    /// whether nothing is being read.
    fn turn(&self, came: &mpsc::UnboundedSender<(Ticket, Came)>) -> (Duration, bool) {
        let mut engine = self.shared.lock();
        let now = engine.common().now();
        let jobs = engine.start(now);
        let (wait, drained) = (engine.wait(now), engine.is_drained(now));
        let common = engine.common().clone();
        let lines = engine.lines();
        drop(engine);
        print(lines);
        for (ticket, job) in jobs {
            let (common, came) = (common.clone(), came.clone());
            tokio::task::spawn_blocking(move || {
                // Nobody is listening any more to a worker that has stopped.
                let _ = came.send((ticket, job.run(&common)));
            });
        }
        (Duration::from_millis(wait), drained)
    }

    fn take(&self, ticket: Ticket, came: Came) {
        let mut engine = self.shared.lock();
        let now = engine.common().now();
        engine.finished(ticket, came, now);
        let lines = engine.lines();
        drop(engine);
        print(lines);
    }

    async fn leave(&self, coming: &mut mpsc::UnboundedReceiver<(Ticket, Came)>) {
        // First, so that a read that comes back from here on writes nothing beside whoever takes
        // its source over.
        self.shared.lock().let_go_of_all();
        // A heartbeat still on its way would be back after the one that is deleted.
        let beat_is_over = async {
            while self.shared.lock().is_beating() {
                match coming.recv().await {
                    Some((ticket, came)) => self.shared.lock().land(ticket, came),
                    None => break,
                }
            }
        };
        let _ = timeout(FAREWELL, beat_is_over).await;
        let (common, set) = {
            let engine = self.shared.lock();
            (engine.common().clone(), engine.set().cloned())
        };
        let Some(set) = set else { return };
        let gone = tokio::task::spawn_blocking(move || jobs::leave(&common, &set));
        match timeout(FAREWELL, gone).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(e))) => warn!(
                "dagpane: this worker's heartbeat could not be taken away — {e}; the others take \
                 its sources over in 45 s"
            ),
            Ok(Err(_)) | Err(_) => warn!(
                "dagpane: the store did not say in time that this worker's heartbeat is gone; the \
                 others take its sources over within 45 s"
            ),
        }
    }
}

/// The line for a worker that was told to stop.
fn stopping(reading: &[String], drain: Duration) -> String {
    match reading {
        [] => "dagpane: stopping".to_string(),
        some => format!(
            "dagpane: stopping — waiting up to {} s for {}",
            drain.as_secs(),
            some.join(", ")
        ),
    }
}

fn print(lines: Vec<Line>) {
    for line in lines {
        match line {
            Line::Did(line) => say!("{line}"),
            Line::Trouble(line) => warn!("{line}"),
        }
    }
}

/// A name for this process: the host's, and a random part, since a host's name comes back with the
/// pod that takes its place.
fn identity() -> WorkerId {
    use ring::rand::SecureRandom;
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok());
    let mut random = [0; 8];
    if ring::rand::SystemRandom::new().fill(&mut random).is_err() {
        // A system with no randomness to give still has a clock and process numbers.
        let since = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
        let now = since.as_nanos() as u64;
        random = (now ^ u64::from(std::process::id()).rotate_left(32)).to_be_bytes();
    }
    let host = host.as_deref().map_or("worker", str::trim);
    WorkerId::new(host, u64::from_be_bytes(random))
}

// ── what a supervisor asks ────────────────────────────────────────────────────────────────

/// What the probes are answered from.
#[derive(Clone, Debug)]
struct Probed {
    shared: Shared,
    metrics: Arc<Metrics>,
}

/// The same three endpoints a server has, about a worker.
fn admin_router(shared: Shared, metrics: Arc<Metrics>) -> axum::Router {
    axum::Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/metrics", get(metrics_page))
        .with_state(Probed { shared, metrics })
}

/// Liveness, and what this worker holds. `200` for as long as the process runs, whatever the store
/// or an origin does: neither is mended by starting it again.
async fn healthz(State(probed): State<Probed>) -> Response {
    let body = probed.shared.lock().describe();
    axum::Json(body).into_response()
}

/// Whether a rollout may go on past this worker, and what it is waiting for if not.
async fn readyz(State(probed): State<Probed>) -> Response {
    let engine = probed.shared.lock();
    let ready = engine.is_ready();
    let body = serde_json::json!({
        "state": engine.state(),
        "ready": ready,
        "awaiting": engine.awaited(),
    });
    drop(engine);
    let status = match ready {
        true => StatusCode::OK,
        false => StatusCode::SERVICE_UNAVAILABLE,
    };
    (status, axum::Json(body)).into_response()
}

async fn metrics_page(State(probed): State<Probed>) -> Response {
    let ready = probed.shared.lock().is_ready();
    let page = probed.metrics.render(ready);
    ([(header::CONTENT_TYPE, metrics::CONTENT_TYPE)], page).into_response()
}

#[cfg(test)]
mod tests;
