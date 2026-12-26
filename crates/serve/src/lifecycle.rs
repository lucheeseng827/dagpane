//! Being one replica of however many: the states a supervisor can see, and the order they
//! change in.
//!
//! `dagpane run` is a person and a laptop — the process stops when the person stops it, and
//! nothing but that person is watching. A replica behind a load balancer is the other shape:
//! something else decides when it starts, when it stops, and whether traffic goes to it, and
//! it decides those by asking. This module is what it asks.
//!
//! # Why a drain is a sequence and not a flag
//!
//! The mistake that makes a rolling update visible to viewers is stopping in the wrong order.
//! A replica that closes its listener the moment it is signalled is still in the load
//! balancer's pool — the balancer finds out at its own pace, and every connection it routes
//! in the meantime is a reset. So the order here is:
//!
//! 1. **Go unready.** [`State::Draining`], and `/readyz` starts answering `503`. The listener
//!    is still open and in-flight work is untouched.
//! 2. **Wait.** Long enough for whatever is in front to have asked and been told. That is a
//!    property of the balancer, not of this process, so it is a number the operator sets.
//! 3. **Stop accepting**, and let what is in flight finish. `axum` does that for requests. A
//!    socket stops being one the moment it upgrades, so the sockets are closed by this crate
//!    instead: each with `1001`, *going away*, between passes, and then waited for, up to
//!    [`crate::CLOSE_GRACE`]. See `Connections` in `lib.rs`.
//!
//! Skipping step 2 is the whole bug, and it is invisible in a test that stops one process.
//!
//! # Liveness is not readiness, and conflating them kills the pod
//!
//! [`State::Draining`] fails `/readyz` and **passes** `/healthz`. A liveness probe that went
//! red during a drain would have the supervisor conclude the process had hung and `SIGKILL`
//! it — turning a graceful stop into exactly the ungraceful one this module exists to avoid.
//! Liveness answers *is this process alive*; readiness answers *should it be sent work*.
//!
//! # Which signal
//!
//! Every supervisor that matters sends `SIGTERM`: `systemd` by default, Kubernetes on every
//! pod deletion, Docker on `stop`. This waits for that one **and** `SIGINT`, so Ctrl-C at a
//! terminal and a rolling update take the same path.
//!
//! That fixes a measured hang rather than a hypothetical one. The published image is
//! `scratch` plus a static binary, so the binary is **PID 1** — and PID 1 has no default
//! disposition to apply, so an unhandled `SIGTERM` is not a termination, it is *ignored*. A
//! pod that ignores `SIGTERM` runs until its termination grace period expires and `SIGKILL`
//! lands. `OPERATIONS.md` measured 11 s for a `podman stop` that should have taken
//! milliseconds, paid once per replica per rollout.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::watch;

use crate::metrics::{self, Metrics, Role};

/// Where a process is in its life, as a probe sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Not accepting yet: waiting for what the app cannot be compiled without, or compiling it.
    /// Only a replica made by [`Lifecycle::starting`] is ever here; any other is compiled before
    /// there is anything to ask.
    Starting,
    /// Accepting, and asking to be sent work.
    Serving,
    /// Asking **not** to be sent more, while still accepting and still finishing what it has.
    /// The window in which a load balancer is expected to notice.
    Draining,
    /// The app listener is closed and the process is on its way out.
    Stopped,
}

impl State {
    /// Whether a load balancer should send this replica a new connection.
    pub fn ready(self) -> bool {
        matches!(self, State::Serving)
    }
}

/// What a process says it is, when a probe asks.
///
/// A trait rather than a struct because the two shapes answer differently in kind. A single
/// app is **fixed at start-up** — it compiled one manifest and will serve that one until it
/// stops. A hosting process is not: apps arrive on first request, leave under budget pressure
/// or an idle sweep, and a manifest edited on disk replaces the one before it. Describing that
/// from a snapshot taken at start-up would report a fleet the process stopped holding.
///
/// So this is asked **per request**, and what it returns is what the process holds now.
pub trait Health: Send + Sync + std::fmt::Debug {
    /// A JSON object. `state` and `ready` are added by the probe and must not be set here.
    fn describe(&self) -> serde_json::Value;
}

/// What a replica says it is, so a rollout can check that its replicas agree.
///
/// `OPERATIONS.md` states the failure this exists to make visible: *a manifest's bytes are its
/// identity, so two replicas holding different bytes are serving two different apps under one
/// name.* Nothing in the process could previously be asked which bytes it held, so a rollout
/// that half-succeeded — some pods on the new manifest, some on the old — served two apps
/// under one hostname with no symptom but viewers disagreeing with each other.
///
/// [`Identity::fingerprint`] is [`dagpane_host::manifest_digest`], the same identity
/// `dagpane host` already routes and evicts by. One digest across every replica is the check;
/// two is a rollout that is not finished, or one that is stuck.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Identity {
    /// The app's name — the manifest's file stem, the same string a token's per-app claim
    /// names and `dagpane host` routes on.
    pub app: String,
    /// The digest of the manifest's bytes.
    pub fingerprint: String,
    /// How many cells the compiled graph has.
    pub cells: usize,
    /// How many panes it draws.
    pub panes: usize,
    /// The binary's version.
    pub version: &'static str,
}

impl Identity {
    /// Describe a compiled app. `app` is its name; `manifest` is the manifest's own bytes.
    pub fn of(app_name: impl Into<String>, manifest: &str, app: &dagpane_app::App) -> Identity {
        Identity {
            app: app_name.into(),
            fingerprint: dagpane_host::manifest_digest(manifest).to_string(),
            cells: app.graph.len(),
            panes: app.panes.len(),
            version: env!("CARGO_PKG_VERSION"),
        }
    }
}

impl Health for Identity {
    fn describe(&self) -> serde_json::Value {
        serde_json::json!({
            // Which shape is answering. A probe pointed at the wrong one should be able to
            // tell, rather than finding the field it wanted missing.
            "kind": "app",
            "app": self.app,
            "fingerprint": self.fingerprint,
            "cells": self.cells,
            "panes": self.panes,
            "version": self.version,
        })
    }
}

/// What a **hosting** process says it is: the apps it is holding, right now.
///
/// The interesting field is `apps`, and it is interesting because it changes. Each entry is an
/// app id and the digest of the manifest bytes behind it — the same pair `dagpane host` routes
/// and evicts by — so the fleet question a rollout asks of one app ("do the replicas agree?")
/// can be asked of every app at once.
///
/// `resident_bytes` against `budget_bytes` is the other number worth watching, because it is
/// the one that decides what gets evicted next.
///
/// `session_bytes` is the one it does not see. The budget is written in source bytes, and a
/// viewer costs what their pipeline materialises on top of the sources they share — about the
/// rows again for a pipeline that keeps rows, next to nothing for one that aggregates. Each
/// app's entry says how many sessions it has and what they hold; `held_after_eviction` lists
/// versions the budget has let go of that a connected viewer is still holding, sources and
/// all. Nothing acts on either figure. They are here so that the memory a process holds
/// stops being a sum an operator does by hand.
#[derive(Debug)]
pub struct Fleet {
    host: Arc<dagpane_host::Host>,
    version: &'static str,
}

impl Fleet {
    /// Describe this host.
    pub fn new(host: Arc<dagpane_host::Host>) -> Fleet {
        Fleet {
            host,
            version: env!("CARGO_PKG_VERSION"),
        }
    }
}

impl Health for Fleet {
    fn describe(&self) -> serde_json::Value {
        // ONE snapshot. `resident()` drops its read lock before returning and
        // `resident_bytes()` takes a fresh one, so asking both would let an admission or an
        // eviction land between them — and the probe would report a list of apps beside a
        // total that does not add up to it. Nothing is corrupted by that; it is just a payload
        // nobody can trust, which for a probe is the whole of its job.
        let resident = self.host.resident();
        let resident_bytes: u64 = resident.iter().map(|s| s.footprint.source_bytes).sum();
        // And one of the sessions, taken beside it. They are separate locks, so a viewer can
        // connect between the two and move a count by one; each total below is summed from its
        // own list, so neither ever disagrees with the entries printed next to it.
        let sessions = self.host.sessions();
        let session_bytes: u64 = sessions.iter().map(|s| s.bytes).sum();
        // Grouped by admission and not by key. A key evicted and opened again is compiled
        // again, with a second copy of its sources, and a viewer who connected before the
        // eviction is still holding the first. Matched by key, they would be booked against
        // the copy that is resident and the one they actually hold would vanish from here.
        type Tally = (u64, u64, u64); // sessions, what they hold, their admission's source bytes
        let mut by_admission: HashMap<(&dagpane_host::AppKey, u64), Tally> = HashMap::new();
        for live in &sessions {
            let entry = by_admission.entry((&live.key, live.admission)).or_default();
            entry.0 += 1;
            entry.1 += live.bytes;
            entry.2 = live.source_bytes;
        }
        let mut apps: Vec<serde_json::Value> = resident
            .iter()
            .map(|slot| {
                let (count, held, _) = by_admission
                    .remove(&(&slot.key, slot.admission))
                    .unwrap_or_default();
                serde_json::json!({
                    "app": slot.key.app_id.as_str(),
                    "manifest": slot.key.manifest_digest.to_string(),
                    "bytes": slot.footprint.source_bytes,
                    "sessions": count,
                    "session_bytes": held,
                })
            })
            .collect();
        // Whatever is left has sessions and no residency: an admission evicted — by a redeploy,
        // the budget or the sweep — while somebody was still looking at it. Its graph, and so
        // its sources, stay alive until they leave, and `resident_bytes` stopped counting them.
        // One entry per version, and `bytes` sums its admissions: two of them still held are
        // two copies of the same sources.
        let mut held_by_key: HashMap<&dagpane_host::AppKey, Tally> = HashMap::new();
        for ((key, _), (count, held, source_bytes)) in by_admission {
            let entry = held_by_key.entry(key).or_default();
            entry.0 += count;
            entry.1 += held;
            entry.2 += source_bytes;
        }
        let mut held_after_eviction: Vec<serde_json::Value> = held_by_key
            .into_iter()
            .map(|(key, (count, held, source_bytes))| {
                serde_json::json!({
                    "app": key.app_id.as_str(),
                    "manifest": key.manifest_digest.to_string(),
                    "bytes": source_bytes,
                    "sessions": count,
                    "session_bytes": held,
                })
            })
            .collect();
        // Residency is a map, so its order is whatever the hash gave. Sorted, because a probe
        // output that reshuffles between two identical requests is one nobody can diff.
        let by_name = |a: &serde_json::Value, b: &serde_json::Value| {
            (a["app"].as_str(), a["manifest"].as_str())
                .cmp(&(b["app"].as_str(), b["manifest"].as_str()))
        };
        apps.sort_by(by_name);
        held_after_eviction.sort_by(by_name);
        serde_json::json!({
            "kind": "host",
            "apps": apps,
            "resident_bytes": resident_bytes,
            "budget_bytes": self.host.budget().max_bytes,
            "sessions": sessions.len(),
            "session_bytes": session_bytes,
            "held_after_eviction": held_after_eviction,
            "version": self.version,
        })
    }
}

/// The replica's state, and the drain that moves it.
///
/// One of these is shared by the app listener and the probe listener, which is what makes the
/// two agree: the probes report the same value the shutdown sequence is setting, rather than
/// a second copy of it that could be stale.
#[derive(Debug)]
pub struct Lifecycle {
    state: watch::Sender<State>,
    stop: watch::Sender<bool>,
    drain: Duration,
    /// Behind a lock because a replica that is starting says less of itself than one that has
    /// compiled its app.
    health: Mutex<Arc<dyn Health>>,
    /// The sources a replica that is starting waits for.
    waiting_for: Mutex<Vec<String>>,
    metrics: Arc<Metrics>,
}

/// What a replica says it is before its app is compiled: an [`Identity`] without the counts, which
/// nobody knows yet. The digest is there, because the manifest has been read, and because a
/// rollout that is stuck here is one where somebody will want to know which manifest is waiting.
#[derive(Debug)]
struct NotYet {
    app: String,
    fingerprint: String,
}

impl Health for NotYet {
    fn describe(&self) -> serde_json::Value {
        serde_json::json!({
            "kind": "app",
            "app": self.app,
            "fingerprint": self.fingerprint,
            "version": env!("CARGO_PKG_VERSION"),
        })
    }
}

/// What a lock guards here is never left half-written, so one a panic poisoned is still good.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Lifecycle {
    /// A replica that will pause `drain` between going unready and closing its listener.
    ///
    /// `drain` should exceed the load balancer's own interval times its unhealthy threshold —
    /// that product is how long the balancer may take to notice, and this is the window it has
    /// to notice in. Too short and the last few connections are reset; too long and a rollout
    /// is slow. Neither is silent, which is why it is a number and not a guess.
    ///
    /// Its metrics say `role="serve"` and this crate's version. [`Lifecycle::with_metrics`] is
    /// how a program says its own.
    pub fn new(identity: Identity, drain: Duration) -> Lifecycle {
        Lifecycle::describing(Arc::new(identity), drain)
            .with_metrics(Metrics::new(Role::Serve, env!("CARGO_PKG_VERSION")))
    }

    /// [`Lifecycle::new`], for a process whose description changes while it runs — a
    /// [`Fleet`], or anything else implementing [`Health`].
    ///
    /// Its metrics say `role="host"` until [`Lifecycle::with_metrics`] says otherwise.
    pub fn describing(health: Arc<dyn Health>, drain: Duration) -> Lifecycle {
        Lifecycle {
            state: watch::channel(State::Serving).0,
            stop: watch::channel(false).0,
            drain,
            health: Mutex::new(health),
            waiting_for: Mutex::default(),
            metrics: Arc::new(Metrics::new(Role::Host, env!("CARGO_PKG_VERSION"))),
        }
    }

    /// [`Lifecycle::new`], for a replica whose app is not compiled yet: [`State::Starting`] until
    /// [`Lifecycle::serving`]. `app` is its name and `manifest` the manifest's own bytes, as
    /// [`Identity::of`] takes them. For [`crate::serve_replica_when`].
    pub fn starting(app: impl Into<String>, manifest: &str, drain: Duration) -> Lifecycle {
        let health = NotYet {
            app: app.into(),
            fingerprint: dagpane_host::manifest_digest(manifest).to_string(),
        };
        let lifecycle = Lifecycle::describing(Arc::new(health), drain)
            .with_metrics(Metrics::new(Role::Serve, env!("CARGO_PKG_VERSION")));
        lifecycle.state.send_replace(State::Starting);
        lifecycle
    }

    /// Say what a replica that is starting waits for, by name: what `/readyz` answers with, beside
    /// its `503`. Replaces what was said before; none is a replica that waits for nothing more and
    /// is compiling.
    pub fn waiting_for(&self, sources: Vec<String>) {
        *locked(&self.waiting_for) = sources;
    }

    /// The app is compiled, and is being served: it describes itself as `identity` from now on,
    /// and asks to be sent work — unless it has been asked to stop meanwhile, which is only ever
    /// followed by stopping.
    pub fn serving(&self, identity: Identity) {
        *locked(&self.health) = Arc::new(identity);
        self.state.send_if_modified(|state| {
            let starting = *state == State::Starting;
            if starting {
                *state = State::Serving;
            }
            starting
        });
    }

    /// The same replica, reporting `metrics` at `/metrics`. Before it is served: a server counts
    /// into whichever it finds here when it starts.
    pub fn with_metrics(mut self, metrics: impl Into<Arc<Metrics>>) -> Lifecycle {
        self.metrics = metrics.into();
        self
    }

    /// What this process counts, and the page it reports it on.
    pub fn metrics(&self) -> &Arc<Metrics> {
        &self.metrics
    }

    /// What this process says it is, asked now.
    pub fn describe(&self) -> serde_json::Value {
        // Let go of before it is asked: a fleet describes itself at some length.
        let health = Arc::clone(&locked(&self.health));
        health.describe()
    }

    /// How long this replica will answer `/readyz` with `503` before it stops accepting.
    pub fn drain_for(&self) -> Duration {
        self.drain
    }

    /// Where it is now.
    pub fn state(&self) -> State {
        *self.state.borrow()
    }

    /// The future to hand [`axum::serve()`]'s graceful shutdown: wait for a stop signal, then
    /// run the drain.
    pub async fn on_signal(&self) {
        tokio::select! {
            _ = stop_signal() => {}
            _ = self.requested() => {}
        }
        self.drain().await;
    }

    /// Ask this replica to stop, as a signal would.
    ///
    /// A signal is not the only thing that can decide a replica should go away, and a caller
    /// that has decided so takes **this** path rather than a shorter one of its own: the
    /// ordering in this module's docs is the part that matters, and a second way to stop
    /// would be a second place for it to be wrong.
    ///
    /// It is also how the ordering is tested. `kill(2)` is not the property worth asserting;
    /// what `/readyz` says while the listener is still open is.
    pub fn request_stop(&self) {
        self.stop.send_replace(true);
    }

    /// Resolve once [`Lifecycle::request_stop`] has been called — including if it already was
    /// before this was awaited, which is why it is a watch and not a notification.
    pub(crate) async fn requested(&self) {
        let mut rx = self.stop.subscribe();
        while !*rx.borrow_and_update() {
            if rx.changed().await.is_err() {
                return;
            }
        }
    }

    /// The drain itself, from the moment something asked to stop.
    ///
    /// Separate from [`Lifecycle::on_signal`] so a test can drive the real sequence without a
    /// real signal — the ordering property in this module's docs is the part worth testing,
    /// and `kill(2)` is not.
    ///
    /// Returning is the caller's cue to stop accepting. It does **not** set
    /// [`State::Stopped`]: the listener is still open until `axum` says otherwise, and a probe
    /// answered before then should say `draining`, which is true, rather than `stopped`, which
    /// is not yet.
    pub async fn drain(&self) {
        // Unready first, and only then the wait. A replica that closed its listener here
        // would still be in the balancer's pool, and every connection routed to it between
        // now and the balancer's next health check would be a reset.
        self.state.send_if_modified(|s| {
            if matches!(*s, State::Starting | State::Serving) {
                *s = State::Draining;
                true
            } else {
                // Only ever forwards. This is public, so "something asked to stop" can arrive
                // after the listeners have already closed — a supervisor sending a second
                // `SIGTERM` because the first appeared to do nothing, which is what a drain
                // looks like from outside. A replica that answered `draining` again after it
                // had stopped would have that supervisor waiting on a drain that was over.
                //
                // It is not what keeps the drain window to one window: `on_signal` calls this
                // exactly once, and a second signal arrives at a future nobody is awaiting.
                false
            }
        });
        tokio::time::sleep(self.drain).await;
    }

    /// Record that the app listener has closed.
    pub fn stopped(&self) {
        self.state.send_replace(State::Stopped);
    }

    /// Resolve once [`Lifecycle::stopped`] has been called.
    ///
    /// The probe listener shuts down on this rather than on the signal, because a supervisor
    /// has to be able to *see* the drain it asked for. Probes that died with the signal would
    /// make every drain indistinguishable from a crash.
    pub async fn until_stopped(&self) {
        let mut rx = self.state.subscribe();
        while *rx.borrow_and_update() != State::Stopped {
            if rx.changed().await.is_err() {
                return;
            }
        }
    }
}

/// Wait for whichever of `SIGTERM` and `SIGINT` arrives first.
///
/// On a platform with no `SIGTERM` this is `SIGINT` alone, which is the behaviour every mode
/// of this binary had before there was a reason to care.
///
/// Public so a caller of [`crate::serve_on_until`] can stop on it as well as on its own reason.
pub async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            // Registering a handler can fail; losing the graceful stop entirely because of it
            // would be worse than losing one of the two signals.
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// The probe listener's three endpoints, and nothing else: `/healthz`, `/readyz` and
/// `/metrics`.
///
/// **A separate listener on purpose.** The app's port has four endpoints and no others, and
/// that is a claim worth keeping — a health surface on the same port is a fifth, it collides
/// with the renderer route's namespace, and it goes out through whatever ingress publishes
/// the app. The supervisor is not the public, so it gets its own door, and so does whatever
/// scrapes the metrics.
///
/// Bind it on an address the supervisor can reach and leave it out of the Service, the target
/// group, or the upstream. It carries no row of anybody's data — app names, source names,
/// manifest digests, counts and a state — but it is still not a page to publish.
pub fn admin_router(lifecycle: Arc<Lifecycle>) -> axum::Router {
    use axum::routing::get;
    axum::Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .route("/metrics", get(metrics_page))
        .with_state(lifecycle)
}

/// What this process counts and where its sources stand, for a Prometheus to scrape. See
/// [`crate::metrics`].
///
/// `200` for as long as the process runs, draining included, as `/healthz` is: the counts of a
/// replica on its way out are the ones that say how its viewers were let go.
async fn metrics_page(
    axum::extract::State(lifecycle): axum::extract::State<Arc<Lifecycle>>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let page = lifecycle.metrics.render(lifecycle.state().ready());
    (
        [(axum::http::header::CONTENT_TYPE, metrics::CONTENT_TYPE)],
        page,
    )
        .into_response()
}

/// Liveness, and the replica's identity.
///
/// `200` for as long as the process is running, **including while it drains** — see this
/// module's docs on why a liveness probe that fails during a drain ends the drain with a
/// `SIGKILL`.
async fn healthz(
    axum::extract::State(lifecycle): axum::extract::State<Arc<Lifecycle>>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let state = lifecycle.state();
    let mut body = lifecycle.describe();
    // Added here rather than by the describer, so that every shape reports its state the same
    // way and no implementation can disagree with the readiness the probe beside it reports.
    if let Some(fields) = body.as_object_mut() {
        fields.insert("state".into(), serde_json::json!(state));
        fields.insert("ready".into(), serde_json::json!(state.ready()));
    }
    axum::Json(body).into_response()
}

/// Readiness: whether to send this replica a new connection — and of one that is starting, which
/// sources it waits for, so that whoever asks why a rollout does not move need not go and find its
/// log.
async fn readyz(
    axum::extract::State(lifecycle): axum::extract::State<Arc<Lifecycle>>,
) -> axum::response::Response {
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    let state = lifecycle.state();
    let status = if state.ready() {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let mut body = serde_json::json!({ "state": state, "ready": state.ready() });
    if state == State::Starting {
        body["waiting_for"] = serde_json::json!(*locked(&lifecycle.waiting_for));
    }
    (status, axum::Json(body)).into_response()
}
