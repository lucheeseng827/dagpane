//! What an [`Engine`] says of itself: to a rollout, to a person, and to whatever keeps its metrics.

use std::sync::Arc;

use dagpane_app::snapshot::WorkerId;

use super::{rules, Engine, Holding, Sourced};
use crate::lifecycle::State;
use crate::metrics::{Page, Standing};

impl Engine {
    /// Whether a rollout may go on past this worker: it is there, and every source it was given
    /// has rows in the store, whoever put them there and however old they are.
    pub(in crate::worker) fn is_ready(&self) -> bool {
        !self.stopping && self.heard.is_some() && self.without_rows().next().is_none()
    }

    /// The sources that have no rows in the store, as far as this worker knows.
    fn without_rows(&self) -> impl Iterator<Item = &Arc<Sourced>> {
        self.roster
            .sources
            .iter()
            .filter(|(key, _)| match self.held.get(*key) {
                Some(holding) => !holding.has_rows(),
                None => !self.with_rows.contains(*key),
            })
            .map(|(_, sourced)| sourced)
    }

    /// What it is not ready for want of.
    pub(in crate::worker) fn awaited(&self) -> Vec<String> {
        if self.stopping {
            return Vec::new();
        }
        let beat = self.heard.is_none().then(|| {
            format!(
                "a heartbeat of this worker in {}",
                self.common.store.describe()
            )
        });
        let rows = self
            .without_rows()
            .map(|sourced| format!("a first snapshot of {sourced}"));
        beat.into_iter().chain(rows).collect()
    }

    /// In the words a server uses.
    pub(in crate::worker) fn state(&self) -> State {
        match self.stopping {
            true => State::Draining,
            false => State::Serving,
        }
    }

    pub(in crate::worker) fn describe(&self) -> serde_json::Value {
        let mut named: Vec<(&(String, String), serde_json::Value)> = Vec::new();
        for (key, sourced) in &self.roster.sources {
            let holding = self.held.get(key);
            let known = holding.filter(|h| h.known);
            let status = known.and_then(|h| h.status.as_ref());
            let failing = status.and_then(|status| status.failing.as_ref());
            let snapshot = status.and_then(|status| status.snapshot.as_ref());
            let snapshot = snapshot.filter(|_| known.is_some_and(Holding::has_rows));
            let owner = rules::owner(key, &self.live);
            for name in &sourced.names {
                let source = serde_json::json!({
                    "app": name.0,
                    "source": name.1,
                    "key": key.as_str(),
                    "held": holding.is_some(),
                    "worker": owner.map(WorkerId::as_str),
                    "every_secs": sourced.every_secs,
                    "checked_unix_ms": known.and_then(Holding::last_checked),
                    "failing": failing.map(|failing| serde_json::json!({
                        "since_unix_ms": failing.since_unix_ms,
                        "kind": failing.kind,
                    })),
                    "rows": snapshot.map(|snapshot| snapshot.rows),
                });
                named.push((name, source));
            }
        }
        // By app and then by source, which is how somebody looks for one.
        named.sort_by_key(|(name, _)| *name);
        let sources: Vec<serde_json::Value> = named.into_iter().map(|(_, json)| json).collect();
        let problems: Vec<serde_json::Value> = self
            .roster
            .problems
            .iter()
            .map(|(path, problem)| {
                serde_json::json!({
                    "path": path.display().to_string(),
                    "reason": problem.reason,
                    "reading_the_last_good_one": problem.kept,
                })
            })
            .collect();
        serde_json::json!({
            "kind": "worker",
            "version": *self.common.dagpane,
            "worker": self.common.me.as_str(),
            "set": self.roster.set.as_str(),
            "store": self.common.store.describe(),
            "peers": self.live.len(),
            "sources": sources,
            "manifests_refused": problems,
            "state": self.state(),
            "ready": self.is_ready(),
        })
    }

    /// Where every source held stands, under each of its names. One that nothing is known of yet
    /// is left out, and so is one that is somebody else's: two workers that each had a figure for
    /// it would have two, one of them older every minute.
    pub(in crate::worker) fn standings(&self) -> Vec<Standing> {
        let known = self.held.values().filter(|holding| holding.known);
        known
            .flat_map(|h| {
                let snapshot = h.status.as_ref().and_then(|s| s.snapshot.as_ref());
                let snapshot = snapshot.filter(|_| h.has_rows());
                h.sourced.names.iter().map(move |(app, source)| Standing {
                    app: app.clone(),
                    source: source.clone(),
                    rows: snapshot.map(|s| s.rows),
                    read_unix_ms: snapshot.map(|s| s.read_unix_ms),
                    failing: h.is_failing(),
                    // One that is read once has a schedule too for as long as it could not be: it
                    // is tried again until it has been, and the alert on a source that fails asks
                    // for this.
                    scheduled: h.sourced.every_secs.is_some() || h.is_failing(),
                    every_secs: h.sourced.every_secs,
                })
            })
            .collect()
    }

    /// When each of those was last checked without failing.
    pub(in crate::worker) fn last_checks(&self) -> Vec<(String, String, u64)> {
        let known = self.held.values().filter(|holding| holding.known);
        known
            .filter_map(|h| Some((h, h.last_checked()?)))
            .flat_map(|(h, at)| {
                let names = h.sourced.names.iter();
                names.map(move |(app, source)| (app.clone(), source.clone(), at))
            })
            .collect()
    }

    pub(in crate::worker) fn write_metrics(&self, page: &mut Page) {
        let held = self.held.len();
        page.gauge(
            "dagpane_worker_sources",
            "Sources this worker was given, by who holds each: held is this worker, and elsewhere \
             another, or nobody. A source several apps have is one.",
        )
        .sample(&[("state", "held")], held)
        .sample(
            &[("state", "elsewhere")],
            self.roster.sources.len().saturating_sub(held),
        );
        page.gauge(
            "dagpane_worker_peers",
            "Workers with the same sources that are there now, this one included. 0 while this \
             one cannot reach the store.",
        )
        .sample(&[], self.live.len());
        self.counts.write(page);
    }
}
