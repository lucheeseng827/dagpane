//! What a store of snapshots has to do, and how one says that it could not.

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use super::dir::DirStore;
use super::path::{StoreDir, StorePath};
pub use crate::object::{Expect, Got, Put};
use crate::text::shown;
use crate::SourceError;

/// One name in a listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// Its name, relative to the directory listed; [`StoreDir::path`] makes a path of it. A deeper
    /// one holds a `/`.
    pub name: String,
    /// Its length in bytes.
    pub bytes: u64,
    /// When it was last written, by **the store's** clock and not this process's. Two of them from
    /// one store can be compared; one of them and a time read here cannot.
    pub modified_unix_ms: u64,
    /// Its ETag, or empty from a store whose listings carry none.
    pub etag: String,
}

/// Somewhere snapshots are kept: a directory, or a prefix of a bucket.
///
/// Six operations on small paths, and no lock, lease or transaction among them: whoever uses a
/// store is written so that a write that is lost, repeated or overtaken costs a wasted read and
/// never shows wrong rows. Everything above a store takes one as `Arc<dyn Store>`, so a test can
/// put its own in the way — one that skews times, drops writes or stalls.
pub trait Store: Send + Sync + fmt::Debug {
    /// What the store is, for a message. Holds no credential.
    fn describe(&self) -> String;

    /// The object at `path`, or `None` when there is none.
    ///
    /// # Errors
    ///
    /// [`StoreError::TooLarge`] for one of more than `limit` bytes, and
    /// [`StoreError::Denied`] when the store will not say — which is how S3 answers for an object
    /// that is not there, to a caller that may read objects and not list them.
    fn get(&self, path: &StorePath, limit: u64) -> Result<Option<Got>, StoreError>;

    /// How many bytes the object at `path` has, or `None` when there is none: whether it is there,
    /// for one small request and none of its bytes, however large it is.
    ///
    /// # Errors
    ///
    /// Any [`StoreError`], and [`StoreError::Denied`] where [`Store::get`] has it. Who may get an
    /// object may ask this of it.
    fn size(&self, path: &StorePath) -> Result<Option<u64>, StoreError>;

    /// Write `bytes` at `path`, if it holds what the write [`Expect`]s. A reader sees the whole of
    /// the old object or the whole of the new one.
    ///
    /// The expectation is a courtesy between writers and never what keeps rows right: a store may
    /// not support it (see [`Store::conditional_writes`]), and a directory cannot promise it
    /// between two machines.
    ///
    /// # Errors
    ///
    /// Any [`StoreError`]. A write that lost to another is [`Put::Lost`] and no error; one that
    /// failed without an answer may still have landed.
    fn put(&self, path: &StorePath, bytes: &[u8], expect: Expect<'_>) -> Result<Put, StoreError>;

    /// Delete the object at `path`. One that is not there is deleted already.
    ///
    /// # Errors
    ///
    /// Any [`StoreError`].
    fn delete(&self, path: &StorePath) -> Result<(), StoreError>;

    /// Everything under `dir`, at any depth, in the order of its names. A directory that is not
    /// there is empty.
    ///
    /// # Errors
    ///
    /// Any [`StoreError`].
    fn list(&self, dir: &StoreDir) -> Result<Vec<Listed>, StoreError>;

    /// Whether the store has not said that it cannot hold a write to what it [`Expect`]s. Known
    /// only once a write with an expectation has been answered.
    fn conditional_writes(&self) -> bool {
        true
    }
}

/// Why a store did not do what it was asked.
///
/// A type of its own, and not a [`SourceError`]: a store that is down and an origin that is down
/// are two failures, and the second is published to the first. [`SourceError`] is `From` this, for
/// the reader that has only a source to report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    /// It did not answer, or said "not now". Worth asking again.
    Unreachable {
        /// The store, as [`Store::describe`] has it.
        store: String,
        /// What happened.
        reason: String,
    },
    /// It will not let this process read that object, or will not say that there is none.
    Denied {
        /// The store.
        store: String,
        /// What it said.
        reason: String,
    },
    /// The object is longer than its reader would take.
    TooLarge {
        /// The store.
        store: String,
        /// Which object, and the limit.
        reason: String,
    },
    /// It cannot work as given, and asking again will not help: no such bucket or directory,
    /// credentials it does not accept, a store this build cannot reach.
    Unusable {
        /// The store.
        store: String,
        /// What about it cannot work.
        reason: String,
    },
}

impl StoreError {
    /// Whether asking again later could plausibly succeed without anybody changing anything.
    pub fn is_retryable(&self) -> bool {
        matches!(self, StoreError::Unreachable { .. })
    }

    /// The store it is about.
    pub fn store(&self) -> &str {
        match self {
            StoreError::Unreachable { store, .. }
            | StoreError::Denied { store, .. }
            | StoreError::TooLarge { store, .. }
            | StoreError::Unusable { store, .. } => store,
        }
    }

    /// What happened, without the store.
    pub fn reason(&self) -> &str {
        match self {
            StoreError::Unreachable { reason, .. }
            | StoreError::Denied { reason, .. }
            | StoreError::TooLarge { reason, .. }
            | StoreError::Unusable { reason, .. } => reason,
        }
    }
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Unreachable { store, reason } => {
                write!(f, "{store} could not be reached: {reason}")
            }
            StoreError::Denied { store, reason } => write!(f, "{store} did not allow it: {reason}"),
            StoreError::TooLarge { store, reason } => write!(f, "{store}: {reason}"),
            StoreError::Unusable { store, reason } => {
                write!(f, "{store} cannot be used: {reason}")
            }
        }
    }
}

impl std::error::Error for StoreError {}

/// A store that cannot be used is a source that cannot work as configured, which is the one
/// failure a scheduler does not wait out and an app does not start over.
impl From<StoreError> for SourceError {
    fn from(error: StoreError) -> SourceError {
        match error {
            StoreError::Unreachable { store, reason } => SourceError::Unreachable {
                source: store,
                reason,
            },
            StoreError::Denied { store, reason } | StoreError::TooLarge { store, reason } => {
                SourceError::Unreadable {
                    source: store,
                    reason,
                }
            }
            StoreError::Unusable { store, reason } => SourceError::Misconfigured {
                source: store,
                reason,
            },
        }
    }
}

/// The store `text` names, as `--snapshots` takes it: a directory that exists, or
/// `s3://bucket/prefix`. A slash at the end of either changes nothing.
///
/// Nothing is asked of a bucket here: whether it is there, and may be used, its first request says.
///
/// A bucket's credentials are those of where this process runs, its region `AWS_REGION` or
/// `AWS_DEFAULT_REGION`, and its endpoint, when it is not AWS's, `AWS_ENDPOINT_URL_S3` or
/// `AWS_ENDPOINT_URL`: a store belongs to the deployment and not to any manifest, so it is
/// configured the way every other tool in the deployment is.
///
/// # Errors
///
/// [`StoreError::Unusable`]: a directory that is not there, a URI of another kind of store, an
/// endpoint of plain `http` on another machine, and an `s3://` store in a build without the
/// `bucket` feature.
pub fn open_store(text: &str) -> Result<Arc<dyn Store>, StoreError> {
    open_store_with(text, &|name| std::env::var(name).ok())
}

/// [`open_store`], reading the environment through `environment`.
///
/// # Errors
///
/// As [`open_store`].
pub fn open_store_with(
    text: &str,
    environment: &dyn Fn(&str) -> Option<String>,
) -> Result<Arc<dyn Store>, StoreError> {
    let unusable = |reason: String| {
        // Only as far as the scheme: a URI may carry a password or a token, and one that is
        // refused here has not been read far enough to know which part.
        let shown = match text.split_once("://") {
            Some((scheme, _)) => format!("{}://\u{2026}", shown(scheme)),
            None => shown(text).into_owned(),
        };
        StoreError::Unusable {
            store: format!("the store `{shown}`"),
            reason,
        }
    };
    if text.trim().is_empty() {
        return Err(StoreError::Unusable {
            store: "the store".to_string(),
            reason: "it is empty; name a directory, or `s3://bucket/prefix`".to_string(),
        });
    }
    if BUCKETS.iter().any(|scheme| text.starts_with(scheme)) {
        return bucket(text, environment);
    }
    if let Some((scheme, _)) = text.split_once("://") {
        let lower = format!("{}://", scheme.to_ascii_lowercase());
        return Err(unusable(if BUCKETS.contains(&lower.as_str()) {
            format!("write it in lower case, `{lower}`")
        } else {
            "a store is a directory, or `s3://bucket/prefix` — any S3-compatible service, with \
             `AWS_ENDPOINT_URL_S3` naming its endpoint — `gs://bucket/prefix`, or \
             `abfss://container@account.dfs.core.windows.net/prefix`"
                .to_string()
        }));
    }
    // One slash short, it is a directory's name, and one nobody means.
    if text.starts_with("s3:") || text.starts_with("gs:") {
        return Err(unusable(
            "a bucket is written with two slashes, `s3://bucket/prefix`".to_string(),
        ));
    }
    Ok(Arc::new(DirStore::open(Path::new(text))?))
}

/// How a store that is a bucket starts.
const BUCKETS: [&str; 4] = ["s3://", "gs://", "abfss://", "https://"];

#[cfg(feature = "bucket")]
fn bucket(
    text: &str,
    environment: &dyn Fn(&str) -> Option<String>,
) -> Result<Arc<dyn Store>, StoreError> {
    Ok(Arc::new(super::bucket::BucketStore::open(
        text,
        environment,
    )?))
}

/// A bucket against a binary built without the feature, refused by name as a `bucket`
/// source is — and before anything waits on a store that can never answer.
#[cfg(not(feature = "bucket"))]
fn bucket(
    text: &str,
    _environment: &dyn Fn(&str) -> Option<String>,
) -> Result<Arc<dyn Store>, StoreError> {
    Err(StoreError::Unusable {
        store: format!(
            "the store `{}://\u{2026}`",
            text.split("://").next().unwrap_or_default()
        ),
        reason: "this build cannot reach a bucket: it was compiled without the `bucket` feature \
                 (`cargo build --features bucket`); a directory works in any build"
            .to_string(),
    })
}
