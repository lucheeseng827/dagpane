//! What a replica that reads a store of snapshots does before it has an app: wait until a worker
//! has published what the app cannot be compiled without.
//!
//! A deployment starts its replicas and its worker together, and the worker needs a moment: it has
//! an origin to read. A replica that stopped with an error in that moment would be restarted into
//! the same error, at the pace its supervisor chooses, and a first deployment would look broken
//! for as long as that takes. So it waits, and says for what — in its log, and at `/readyz`. See
//! [`crate::serve_replica_when`], which answers the probes meanwhile.
//!
//! Only as long as waiting can help. A store that will not have this process — no such bucket, a
//! key nobody knows — is an error at once.

use std::sync::Arc;
use std::time::Duration;

use dagpane_app::manifest::{Manifest, SourceSpec};
use dagpane_app::snapshot::{Published, PublishedSource};
use dagpane_app::source::{is_pulled, published_source, starts_without_rows};
use dagpane_app::SourceError;
use tokio::time::Instant;

use crate::lifecycle::Lifecycle;

/// How often a source that is not published yet is looked for.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// How long a look may take when the time to wait is up, or was none: the last one begins then. A
/// bucket has thirty seconds to answer each request, and a mount that has lost its server for ever.
const LAST_LOOK: Duration = Duration::from_secs(5);

/// The sources of `manifest` that have to be published before it can be compiled: those a worker
/// reads, but for the ones that declare their columns and are read on a schedule, which an app
/// starts without rows of wherever they are read from.
pub fn awaited(manifest: &Manifest) -> Vec<&SourceSpec> {
    let sources = manifest.source.iter();
    sources
        .filter(|spec| is_pulled(spec) && !starts_without_rows(spec))
        .collect()
}

/// A source that is not published yet, and what is known of why.
struct Waiting {
    source: Arc<PublishedSource>,
    name: String,
    /// `None` when the store has not answered.
    why: Option<SourceError>,
    /// What was last printed of it: whether a worker has said anything, and since when it says the
    /// origin has been failing. A line for each change, and not for each look.
    said: Option<(bool, Option<u64>)>,
}

impl Waiting {
    /// `orders — no worker has published it yet`.
    fn line(&self) -> String {
        let why = self.why.as_ref().map(|e| match e {
            // That it could not be reached is what waiting for it means.
            SourceError::Unreachable { reason, .. } => reason.clone(),
            other => other.to_string(),
        });
        let why = why.unwrap_or_else(|| "the store has not answered".to_string());
        format!("{} — {why}", self.name)
    }

    /// Whether there is something to print of it that has not been.
    fn news(&mut self) -> bool {
        let status = self.source.last_status();
        let failing = status.as_ref().and_then(|s| s.failing.as_ref());
        let now = Some((status.is_some(), failing.map(|f| f.since_unix_ms)));
        let news = self.said != now;
        self.said = now;
        news
    }
}

/// Wait until every source [`awaited`] names is published in `published`, and its rows are there,
/// for `at_most`, telling `lifecycle` which are not yet.
///
/// Prints once what it waits for and why each is not there, again when the reason changes — the
/// first a worker says of an origin it cannot read, above all — and each source as it arrives.
/// Prints nothing when everything is there already.
///
/// Looks once more when the time is up, for five seconds at most, and so once when it is none. A
/// read of the store that does not come back is left behind on its thread: let the runtime go
/// without waiting for it.
///
/// # Errors
///
/// A sentence for the person who started this: the sources still not published when the time was
/// up, each with the reason; or, as soon as it is known, a store this process cannot use.
pub async fn until_published(
    manifest: &Manifest,
    published: &Published,
    at_most: Duration,
    lifecycle: &Lifecycle,
) -> Result<(), String> {
    let mut waiting = Vec::new();
    for spec in awaited(manifest) {
        waiting.push(Waiting {
            source: Arc::new(published_source(spec, published).map_err(|e| e.to_string())?),
            name: spec.name.clone(),
            why: None,
            said: None,
        });
    }
    let began = Instant::now();
    let left = || at_most.saturating_sub(began.elapsed());
    let mut first = true;
    while !waiting.is_empty() {
        lifecycle.waiting_for(waiting.iter().map(|w| w.name.clone()).collect());
        waiting = look(waiting, first, left().max(LAST_LOOK)).await?;
        if waiting.is_empty() {
            break;
        }
        if left().is_zero() {
            let why: Vec<String> = waiting.iter().map(Waiting::line).collect();
            let why = why.join("; ");
            return Err(match at_most.as_secs() {
                0 => format!("not every source of this app is published: {why}"),
                s => format!("not every source of this app was published within {s} s: {why}"),
            });
        }
        if first {
            let names: Vec<&str> = waiting.iter().map(|w| w.name.as_str()).collect();
            say!(
                "dagpane: waiting   up to {} s for a worker to publish {}",
                at_most.as_secs(),
                names.join(", ")
            );
        }
        first = false;
        for source in &mut waiting {
            if source.news() {
                say!("dagpane:   {}", source.line());
            }
        }
        tokio::time::sleep(left().min(LOOK_EVERY)).await;
    }
    lifecycle.waiting_for(Vec::new());
    Ok(())
}

/// Look for each of `waiting`, all at once: a store that takes long to answer takes as long for
/// ten sources as for one. The ones still not there, or not answered for `within` that time, in
/// the order they were in.
async fn look(
    waiting: Vec<Waiting>,
    first: bool,
    within: Duration,
) -> Result<Vec<Waiting>, String> {
    // A clock has an end, and what somebody may ask to wait for has none.
    let until = Instant::now() + within.min(Duration::from_secs(86_400));
    let looks: Vec<_> = waiting
        .into_iter()
        .map(|waiting| {
            let source = Arc::clone(&waiting.source);
            let look = tokio::task::spawn_blocking(move || source.look());
            (waiting, look)
        })
        .collect();
    let mut still = Vec::new();
    for (mut waiting, look) in looks {
        let Ok(found) = tokio::time::timeout_at(until, look).await else {
            waiting.why = None;
            still.push(waiting);
            continue;
        };
        match found.map_err(|e| e.to_string())? {
            Ok(()) if first => {}
            Ok(()) => say!("dagpane:   {} — published", waiting.name),
            Err(why) if why.is_retryable() => {
                waiting.why = Some(why);
                still.push(waiting);
            }
            // Nobody else will mend it: the store this process was given is one it cannot use.
            Err(why) => return Err(format!("source `{}`: {why}", waiting.name)),
        }
    }
    Ok(still)
}
