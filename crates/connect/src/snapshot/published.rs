//! A source whose rows are what a worker published.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dagpane_core::frame::{Frame, FrameBuilder};
use dagpane_core::ColumnType;

use super::path::SourceKey;
use super::rows;
use super::status::{read_status, Snapshot, Status};
use super::store::{Store, StoreError};
use crate::label::Loaded;
use crate::text::{capped, shown};
use crate::upstream::{Upstream, UpstreamFailure};
use crate::version::{Version, VersionPart};
use crate::{Source, SourceError};

/// The time, in milliseconds since the Unix epoch. A function, so that a test can move it.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// The [`Clock`] of this machine.
pub fn system_clock() -> Clock {
    Arc::new(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| {
                u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
            })
    })
}

/// How old a status may be and still be the one a load reads. A refresh loads as soon as it has
/// the version; anything later is another question.
const FRESH: Duration = Duration::from_secs(30);

/// The most characters of an origin's description shown.
const SHOWN_ORIGIN: usize = 400;

/// A store, as something to read published sources from: what an app is compiled against in place
/// of the origins its manifest names.
#[derive(Clone)]
pub struct Published {
    store: Arc<dyn Store>,
    clock: Clock,
}

impl fmt::Debug for Published {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Published")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl Published {
    /// What is published in `store`.
    pub fn new(store: Arc<dyn Store>) -> Published {
        Published {
            store,
            clock: system_clock(),
        }
    }

    /// Told the time by `clock`. Only one thing asks: whether a status has gone unwritten for
    /// longer than its worker said to allow.
    pub fn with_clock(mut self, clock: Clock) -> Published {
        self.clock = clock;
        self
    }

    /// The store.
    pub fn store(&self) -> &Arc<dyn Store> {
        &self.store
    }

    /// The source published under `key`, which the app reading it calls `name`.
    pub fn source(&self, name: &str, key: SourceKey) -> PublishedSource {
        PublishedSource {
            store: Arc::clone(&self.store),
            clock: Arc::clone(&self.clock),
            name: name.to_string(),
            key,
            once: false,
            state: Mutex::default(),
        }
    }
}

/// Rows a worker read from their origin and put in a store, read from there.
///
/// Reads two things: the source's status, one small object, on every check; and the file it names,
/// when that holds other rows than before. Never the origin, whatever state that is in.
///
/// # What an equal version means here
///
/// The digest of the rows themselves, and their label, so an equal one is never wrong about rows
/// that were published. That the origin has moved and nobody has published it is
/// [`Source::upstream`]'s to say.
pub struct PublishedSource {
    store: Arc<dyn Store>,
    clock: Clock,
    name: String,
    key: SourceKey,
    /// Whether whoever reads this waits for no next read of the origin.
    once: bool,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The last status read, whatever it said.
    seen: Option<Arc<Status>>,
    /// The one a version was just taken from, for the load that follows it.
    offered: Option<Offered>,
}

struct Offered {
    status: Arc<Status>,
    at: Instant,
    /// The thread that asked for the version, and the only one that may load from it: a thread
    /// that took another's could load rows older than the version it holds, and then find nothing
    /// changed until the next publish.
    by: ThreadId,
}

impl fmt::Debug for PublishedSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PublishedSource")
            .field("name", &self.name)
            .field("key", &self.key)
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl PublishedSource {
    /// For an app that has this source read once: to it no read is ever overdue.
    ///
    /// The status is one for every app that has the source, and may carry a promise that was not
    /// made to this one: of a worker whose manifest gave the source an interval, before that was
    /// taken away or beside this app's own. Nobody takes it back, since whoever it was made to is
    /// to find out when it is not kept.
    pub fn read_once(mut self) -> PublishedSource {
        self.once = true;
        self
    }

    /// What it is published under.
    pub fn key(&self) -> &SourceKey {
        &self.key
    }

    /// Whether there are rows to load: the status names some, and the file it names is there, as
    /// long as it should be. Two small requests, and none of the rows.
    ///
    /// # Errors
    ///
    /// What a load would fail with, and retryable for a file that is not there or not whole: a
    /// worker that finds that publishes the rows again.
    pub fn look(&self) -> Result<(), SourceError> {
        let status = self.status()?;
        let Some(snapshot) = &status.snapshot else {
            return Err(self.unreachable("its status names no rows".to_string()));
        };
        match self.store.size(&self.key.snapshot(&snapshot.file)) {
            Ok(Some(bytes)) if bytes == snapshot.bytes => Ok(()),
            Ok(Some(_)) => Err(self.gone(snapshot, "not whole in")),
            Ok(None) => Err(self.gone(snapshot, "not in")),
            Err(e) => Err(self.refused(snapshot, e)),
        }
    }

    /// The last status read, by whichever call read one. `None` until one has been.
    pub fn last_status(&self) -> Option<Arc<Status>> {
        self.state().seen.clone()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn unreachable(&self, reason: String) -> SourceError {
        SourceError::Unreachable {
            source: self.describe(),
            reason,
        }
    }

    fn unreadable(&self, reason: String) -> SourceError {
        SourceError::Unreadable {
            source: self.describe(),
            reason,
        }
    }

    /// Where this source would be, for the person who has to find out why it is not.
    fn place(&self) -> String {
        format!("key {}, in {}", self.key, self.store.describe())
    }

    /// The status now. One that names no rows is an error and is remembered all the same: it may
    /// say why there are none.
    fn status(&self) -> Result<Arc<Status>, SourceError> {
        let read = match read_status(&*self.store, &self.key) {
            Ok(read) => read,
            // What S3 answers for an object that is not there, to a reader that may not list. To
            // be waited out, like a source that is not published: on a new store it is one.
            Err(StoreError::Denied { reason, .. }) => {
                return Err(self.unreachable(format!(
                    "`{}` is not published yet, or this process may not read it ({}): {reason}",
                    shown(&self.name),
                    self.place()
                )))
            }
            Err(StoreError::Unusable { reason, .. }) => {
                return Err(SourceError::Misconfigured {
                    source: self.describe(),
                    reason,
                })
            }
            Err(e) => return Err(self.unreachable(e.reason().to_string())),
        };
        let Some(status) = read.status.map(Arc::new) else {
            return Err(self.unreachable(format!(
                "no worker has published `{}` as this manifest describes it yet ({}); start \
                 `dagpane worker` with this manifest and the same `--snapshots`",
                shown(&self.name),
                self.place()
            )));
        };
        self.state().seen = Some(Arc::clone(&status));
        if status.snapshot.is_some() {
            return Ok(status);
        }
        // Never the kind it failed with: whatever is wrong at the origin is for the worker to
        // find mended, and this process has nothing to change but its patience.
        Err(self.unreachable(match &status.failing {
            Some(failing) => format!(
                "no worker has read `{}` yet ({}): {}",
                shown(&self.name),
                self.place(),
                failing.error(&status.from)
            ),
            None => format!(
                "a worker is reading `{}` for the first time ({})",
                shown(&self.name),
                self.place()
            ),
        }))
    }

    /// The status this thread's last version was taken from, once and while it is fresh; else the
    /// status now.
    fn status_to_load(&self) -> Result<Arc<Status>, SourceError> {
        let me = std::thread::current().id();
        let offered = self.state().offered.take_if(|offered| offered.by == me);
        match offered.filter(|offered| offered.at.elapsed() < FRESH) {
            Some(offered) => Ok(offered.status),
            None => self.status(),
        }
    }

    /// What is said of a file that `snapshot` names and that is `not in` the store.
    fn gone(&self, snapshot: &Snapshot, not_in: &str) -> SourceError {
        self.unreachable(format!(
            "its status names `{}`, which is {not_in} the store; a worker that finds that \
             publishes the rows again",
            snapshot.file
        ))
    }

    /// What is said when the store does not give the file `snapshot` names, nor say that there is
    /// none.
    fn refused(&self, snapshot: &Snapshot, error: StoreError) -> SourceError {
        // Its status could be read, so this is the file: gone, to a reader that may not be told so,
        // or a policy that allows the one and not the other.
        if let StoreError::Denied { reason, .. } = error {
            return self.unreachable(format!(
                "`{}` is gone, or this process may not read it: {reason}",
                snapshot.file
            ));
        }
        let mut error = SourceError::from(error);
        if let SourceError::Unreachable { source, .. } | SourceError::Misconfigured { source, .. } =
            &mut error
        {
            *source = self.describe();
        }
        error
    }

    /// The file `snapshot` names, or `None` when it is not there any more.
    fn file(&self, snapshot: &Snapshot) -> Result<Option<Vec<u8>>, SourceError> {
        let other_length = |holds: String| {
            self.unreadable(format!(
                "`{}` holds {holds} bytes, and its status says {}",
                snapshot.file, snapshot.bytes
            ))
        };
        let got = match self
            .store
            .get(&self.key.snapshot(&snapshot.file), snapshot.bytes)
        {
            Ok(Some(got)) => got,
            Ok(None) => return Ok(None),
            Err(StoreError::TooLarge { .. }) => return Err(other_length("more".to_string())),
            Err(e) => return Err(self.refused(snapshot, e)),
        };
        if got.bytes.len() as u64 != snapshot.bytes {
            return Err(other_length(got.bytes.len().to_string()));
        }
        Ok(Some(got.bytes))
    }

    /// The rows published now: a snapshot, and its file.
    fn published(&self) -> Result<(Snapshot, Vec<u8>), SourceError> {
        let status = self.status_to_load()?;
        let Some(first) = &status.snapshot else {
            return Err(self.unreachable("its status names no rows".to_string()));
        };
        let missing = match self.file(first) {
            Ok(Some(file)) => return Ok((first.clone(), file)),
            Ok(None) => self.gone(first, "not in"),
            // A refusal may be how the store says that it is not there.
            Err(e @ SourceError::Unreachable { .. }) => e,
            Err(e) => return Err(e),
        };
        // Replaced since the status was read, and swept: once, since a publish deletes nothing
        // that was named a few minutes ago.
        let status = self.status()?;
        match &status.snapshot {
            Some(second) if second.file != first.file => match self.file(second)? {
                Some(file) => Ok((second.clone(), file)),
                None => Err(self.gone(second, "not in")),
            },
            _ => Err(missing),
        }
    }
}

/// The version of the rows a snapshot holds: them and their label, and not when they were read or
/// which file they are in.
fn version_of(snapshot: &Snapshot) -> Version {
    fn text(field: &Option<String>) -> VersionPart<'_> {
        field
            .as_deref()
            .map_or(VersionPart::Absent, VersionPart::Text)
    }
    let digest = snapshot.digest.to_hex();
    let mut parts = vec![VersionPart::Text(&digest)];
    if let Some(label) = &snapshot.label {
        parts.push(text(&label.table));
        parts.push(text(&label.version));
        parts.push(VersionPart::Num(u64::from(label.withdrawn)));
        parts.push(
            label
                .made_unix_ms
                .map_or(VersionPart::Absent, VersionPart::Num),
        );
    }
    Version::of(b'w', &parts)
}

impl Source for PublishedSource {
    /// The store. What the rows were read from is in the status, and in the errors of
    /// [`Source::upstream`]: this process may never have heard of it.
    fn describe(&self) -> String {
        format!("snapshots in {}", self.store.describe())
    }

    fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
        let (snapshot, file) = self.published()?;
        rows::schema(file, snapshot.rows)
            .map_err(|e| self.unreadable(format!("`{}`: {e}", snapshot.file)))
    }

    fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
        self.load_labelled(into).map(|loaded| loaded.frame)
    }

    /// The rows published now, and the label they were published under.
    ///
    /// Their digest is not taken here to be compared with the status's: the engine digests every
    /// frame it is given, and what a different one would mean — that this release reads a file
    /// otherwise than the one that wrote it — is a dashboard this release can still show.
    fn load_labelled(&self, into: Box<dyn FrameBuilder>) -> Result<Loaded, SourceError> {
        let (snapshot, file) = self.published()?;
        let frame = rows::decode(file, snapshot.rows, into)
            .map_err(|e| self.unreadable(format!("`{}`: {e}", snapshot.file)))?;
        if frame.rows() as u64 != snapshot.rows {
            return Err(self.unreadable(format!(
                "`{}` holds {} rows, and its status says {}",
                snapshot.file,
                frame.rows(),
                snapshot.rows
            )));
        }
        Ok(Loaded {
            frame,
            label: snapshot.label,
        })
    }

    /// One read of the status. An origin that is failing is not an error here: there may be newer
    /// rows than the ones held all the same, and this is what finds them.
    fn version(&self) -> Result<Version, SourceError> {
        let status = self.status()?;
        let Some(snapshot) = &status.snapshot else {
            return Err(self.unreachable("its status names no rows".to_string()));
        };
        let version = version_of(snapshot);
        self.state().offered = Some(Offered {
            status,
            at: Instant::now(),
            by: std::thread::current().id(),
        });
        Ok(version)
    }

    /// What the last status read says, as of now. A worker that has gone quiet comes before
    /// whatever it said last: a failure it reported an hour ago is not what is wrong.
    fn upstream(&self) -> Option<Upstream> {
        let status = self.last_status()?;
        let now = (self.clock)();
        let promised = status.expect_by_unix_ms.filter(|_| !self.once);
        let failing = match promised.filter(|by| now > *by) {
            Some(by) => {
                let since = status.checked().unwrap_or(by);
                Some(UpstreamFailure {
                    since_unix_ms: since,
                    error: SourceError::Unreachable {
                        source: capped(&status.from, SHOWN_ORIGIN).into_owned(),
                        reason: format!(
                            "no worker has checked it since {}; is `dagpane worker` running with \
                             this manifest?",
                            crate::calendar::utc(since)
                        ),
                    },
                })
            }
            None => status.failing.as_ref().map(|failing| UpstreamFailure {
                since_unix_ms: failing.since_unix_ms,
                error: failing.error(&status.from),
            }),
        };
        Some(Upstream {
            read_unix_ms: status.snapshot.as_ref().map(|s| s.read_unix_ms),
            checked_unix_ms: status.checked(),
            failing,
        })
    }

    fn is_copy(&self) -> bool {
        true
    }
}
