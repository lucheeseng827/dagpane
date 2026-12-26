//! What a worker counts as it goes: its pulls, what it published, and every request its store did
//! not answer.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use dagpane_app::snapshot::{Expect, Got, Listed, Put, Store, StoreDir, StoreError, StorePath};

use crate::metrics::{Counter, Histogram, Page, SourceCounters};

/// The buckets a pull is timed into, in seconds: from a query that answers at once to a read that
/// takes as long as a short interval, and one that takes as long as any should.
const PULL_SECONDS: &[f64] = &[
    0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0,
];

/// Which half of a store's work a request was.
#[derive(Clone, Copy, Debug)]
enum Op {
    Read,
    /// A delete is one too: it needs what a write needs, and fails when a write does.
    Write,
    List,
}

const OPS: [(Op, &str); 3] = [(Op::Read, "read"), (Op::Write, "write"), (Op::List, "list")];

#[derive(Debug)]
pub(super) struct Counts {
    pulls: Histogram,
    store_errors: [Counter; 3],
    /// How many snapshots and how many bytes of them, by the labels a source has on the page.
    published: Mutex<BTreeMap<(String, String), (u64, u64)>>,
    /// Who gives those labels, and counts what each check came to.
    sources: Arc<SourceCounters>,
}

impl Counts {
    pub(super) fn new(sources: Arc<SourceCounters>) -> Counts {
        Counts {
            pulls: Histogram::new(PULL_SECONDS),
            store_errors: Default::default(),
            published: Mutex::default(),
            sources,
        }
    }

    pub(super) fn sources(&self) -> &SourceCounters {
        &self.sources
    }

    /// An origin was asked, and answered or not after this long.
    pub(super) fn pulled(&self, took: Duration) {
        self.pulls.observe(took);
    }

    /// Count `snapshots` of `bytes` altogether for a source, under each of its names: whoever asks
    /// how much an app's source writes is not to have to know which other app shares it. None of
    /// no bytes is how a source that is taken over is on the page before it has published, so
    /// that its first is seen as a rise.
    pub(super) fn published(&self, names: &[(String, String)], snapshots: u64, bytes: u64) {
        let mut published = self
            .published
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (app, source) in names {
            let (app, source) = self.sources.labels(app, source);
            let counted = published
                .entry((app.to_string(), source.to_string()))
                .or_default();
            counted.0 += snapshots;
            counted.1 += bytes;
        }
    }

    pub(super) fn write(&self, page: &mut Page) {
        page.histogram(
            "dagpane_worker_pull_duration_seconds",
            "How long a pull took, from the first question to the last write: asking a source \
             whether it has moved, reading it if it has, and publishing what is new.",
        )
        .distribution(&[], &self.pulls);
        let published = self
            .published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut family = page.counter(
            "dagpane_worker_published_total",
            "Snapshots of a source this worker has published. One whose rows had not changed is \
             not published again.",
        );
        for ((app, source), (snapshots, _)) in &published {
            family.sample(&[("app", app), ("source", source)], snapshots);
        }
        let mut family = page.counter(
            "dagpane_worker_published_bytes_total",
            "Bytes of those snapshots, as they are in the store.",
        );
        for ((app, source), (_, bytes)) in &published {
            family.sample(&[("app", app), ("source", source)], bytes);
        }
        let mut family = page.counter(
            "dagpane_worker_store_errors_total",
            "Requests the snapshot store did not answer, or refused, by what they were. A delete \
             is a write.",
        );
        for (op, label) in OPS {
            family.sample(&[("op", label)], self.store_errors[op as usize].get());
        }
    }
}

/// A store whose failures are counted, wherever in the worker they are met.
pub(super) struct Counted {
    store: Arc<dyn Store>,
    counts: Arc<Counts>,
}

impl Counted {
    pub(super) fn new(store: Arc<dyn Store>, counts: Arc<Counts>) -> Counted {
        Counted { store, counts }
    }

    fn count<T>(&self, op: Op, came: Result<T, StoreError>) -> Result<T, StoreError> {
        if came.is_err() {
            self.counts.store_errors[op as usize].inc();
        }
        came
    }
}

impl fmt::Debug for Counted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.store.fmt(f)
    }
}

impl Store for Counted {
    fn describe(&self) -> String {
        self.store.describe()
    }

    fn get(&self, path: &StorePath, limit: u64) -> Result<Option<Got>, StoreError> {
        self.count(Op::Read, self.store.get(path, limit))
    }

    fn size(&self, path: &StorePath) -> Result<Option<u64>, StoreError> {
        self.count(Op::Read, self.store.size(path))
    }

    fn put(&self, path: &StorePath, bytes: &[u8], expect: Expect<'_>) -> Result<Put, StoreError> {
        self.count(Op::Write, self.store.put(path, bytes, expect))
    }

    fn delete(&self, path: &StorePath) -> Result<(), StoreError> {
        self.count(Op::Write, self.store.delete(path))
    }

    fn list(&self, dir: &StoreDir) -> Result<Vec<Listed>, StoreError> {
        self.count(Op::List, self.store.list(dir))
    }

    fn conditional_writes(&self) -> bool {
        self.store.conditional_writes()
    }
}
