//! Snapshots: a source's rows, read from their origin by one process and served by others.
//!
//! ```text
//!   origin ──> dagpane worker ──> store ──> dagpane serve
//!                (reads the          │        (reads the store,
//!                 origin)            │         never the origin)
//!                                    ├─ v1/sources/<key>/status.json        what is known
//!                                    └─ v1/sources/<key>/<when>-<digest>.parquet   the rows
//! ```
//!
//! Here is everything the two sides share: the store itself, a directory or a bucket's prefix
//! ([`Store`], [`open_store`]); where things are in it ([`path`]); what is said of a source
//! ([`Status`]); its rows as a file ([`encode`], [`decode`]); and the source an app reads them
//! through ([`PublishedSource`]). When to read which origin is the worker's, in `dagpane-serve`.
//!
//! # What may be relied on
//!
//! - **A snapshot's file never changes**, and its name holds the digest of its rows. A status is
//!   the only object ever written twice, and a reader finds the old one or the new one whole.
//! - **What a replica loads digests as what the worker held** — for every type, null, NaN and
//!   empty table the engine has.
//! - **Nothing here has to survive.** Rows and statuses are copies of an origin that is still
//!   there; a store emptied by hand is filled again.
//! - **No secret is in a store.** Rows are, as they are in any copy of them: whoever may read the
//!   store may read them, and whoever may write to it decides what the dashboards show.

mod dir;
pub mod path;
mod published;
mod rows;
mod status;
mod store;

#[cfg(feature = "bucket")]
mod bucket;

use dagpane_core::frame::Frame;
use dagpane_core::Digest;

#[cfg(feature = "bucket")]
pub use bucket::BucketStore;
pub use dir::DirStore;
pub use path::{SnapshotFile, SourceKey, StoreDir, StorePath, WorkerId, WorkerSet};
pub use published::{system_clock, Clock, Published, PublishedSource};
pub use rows::{decode, encode};
pub use status::{read_status, write_status, Failing, FailureKind, Snapshot, Status, StatusRead};
pub use store::{open_store, open_store_with, Expect, Got, Listed, Put, Store, StoreError};

pub use crate::calendar::utc;
pub use crate::dsn_text::without_password;
use crate::label::Label;

/// Put `frame` in `store` as a new file of `key`'s, and return what a status is to say of it.
///
/// Nobody sees the file until a status names it. `digest` is the engine's of `frame`
/// (`dagpane_core::frame::frame_digest`), which the caller has taken already to know that there is
/// something to publish; `read_unix_ms` is when the read that brought the rows began.
///
/// # Errors
///
/// [`StoreError`].
pub fn write_snapshot(
    store: &dyn Store,
    key: &SourceKey,
    frame: &dyn Frame,
    digest: Digest,
    label: Option<&Label>,
    read_unix_ms: u64,
) -> Result<Snapshot, StoreError> {
    let file = SnapshotFile::new(read_unix_ms, digest);
    let bytes = encode(frame).map_err(|reason| StoreError::Unusable {
        store: store.describe(),
        reason: format!("the rows could not be written as Parquet: {reason}"),
    })?;
    // Whatever is there under this name is these rows, read at this moment.
    store.put(&key.snapshot(&file), &bytes, Expect::Any)?;
    Ok(Snapshot {
        file,
        digest,
        rows: frame.rows() as u64,
        bytes: bytes.len() as u64,
        read_unix_ms,
        label: label.and_then(status::kept),
    })
}
