//! `dagpane-connect` — where a source's rows come from.
//!
//! One trait, an implementation for each place rows come from, and no query engine. A source
//! produces a whole frame; the engine's contract with a value is *produce it, digest it, compare
//! the digest*, and nothing here changes that contract. Predicate pushdown, incremental loading
//! and streaming are all deliberately absent: they change how long [`Source::load`] takes, never
//! what it means. A feed of changes is no exception: [`ChangesSource`] reads the whole feed and
//! folds it to the table it describes.
//!
//! # The two questions, and why they are two
//!
//! ```text
//!   version()  — cheap. "has anything changed?"   metadata only, no rows read
//!   load()     — the rows.                        a file, a request, a query
//! ```
//!
//! Splitting them is the whole point of the trait. A scheduled refresh asks the cheap
//! question on every tick and the expensive one only when the answer moved, and when it does
//! not move the refresh costs one `stat` — which is the exit criterion the roadmap sets for
//! refresh, stated as a shape rather than as an optimisation somebody remembers to apply.
//!
//! **A [`Version`] is not a content digest, and confusing the two is the mistake this module
//! is arranged to prevent.** See its own documentation: it is the source's own claim about
//! its own metadata, comparable only against an earlier claim by the same source, and it can
//! be wrong in one direction. What makes that safe is that a version is never the last word —
//! an unequal version causes a *load*, and the engine's digest of the loaded frame is what
//! decides whether anything recomputes. A version that changes when the data did not costs
//! one wasted read; the case it must never do is the other one, and [`Version`] says exactly
//! when it can.
//!
//! # What is not here
//!
//! No async runtime a caller has to supply, no socket this crate listens on, and nothing above [`dagpane_core`] in
//! the dependency arrow — `connect` does not know what a pane is. The network-capable
//! implementations are **off by default**: a default build of this workspace links no HTTP
//! stack and no database driver, and CI checks that this crate's manifest is the only place
//! either can appear.

#![forbid(unsafe_code)]
#![deny(missing_debug_implementations)]
#![deny(missing_docs)]

#[cfg(feature = "bucket")]
pub mod bucket;
#[cfg(any(feature = "bucket", feature = "parquet", feature = "sql"))]
mod calendar;
pub mod changes;
pub mod csv;
mod decode;
#[cfg(any(feature = "sql", feature = "snapshots"))]
mod dsn_text;
pub mod file;
pub mod folder;
#[cfg(feature = "http")]
pub mod http;
pub mod json;
mod label;
pub mod memory;
#[cfg(feature = "http")]
pub mod network;
#[cfg(any(feature = "bucket", feature = "snapshots"))]
mod object;
#[cfg(feature = "parquet")]
pub mod parquet;
pub mod push;
mod read;
mod several;
mod shape;
#[cfg(feature = "snapshots")]
pub mod snapshot;
#[cfg(feature = "sql")]
pub mod sql;

mod error;
mod text;
mod upstream;
mod version;

#[cfg(feature = "bucket")]
pub use bucket::BucketSource;
pub use changes::{Changes, ChangesSource};
pub use error::SourceError;
pub use file::FileSource;
pub use folder::FolderSource;
#[cfg(feature = "http")]
pub use http::HttpSource;
pub use label::{Label, Loaded};
pub use memory::{BytesSource, SchemaSource};
#[cfg(feature = "http")]
pub use network::{Credential, Resolve, ResolveError};
pub use push::{Appended, PushRefused, PushWindow};
#[cfg(feature = "sql")]
pub use sql::SqlSource;
pub use upstream::{Upstream, UpstreamFailure};
pub use version::Version;

/// Bytes a bounded source accepts unless told otherwise: an HTTP body, a Parquet file, and what
/// a Parquet file decodes to.
///
/// One figure for all of them so that the same mart, read from a file or fetched over HTTP, is
/// held to one limit.
pub const DEFAULT_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// Rows a bounded source accepts unless told otherwise. Checked against a Parquet footer before
/// any row is read. About a hundred thousand rows is comfortably interactive, and a dashboard
/// reads the aggregated table; a million is room for a wide daily mart and still refuses a raw
/// event table pointed at a dashboard by mistake.
pub const DEFAULT_MAX_ROWS: u64 = 1_000_000;

use std::fmt;
use std::sync::Arc;

use dagpane_core::frame::{Frame, FrameBuilder};
use dagpane_core::ColumnType;

/// Somewhere rows come from.
///
/// # The signature that differs from the plan that asked for this
///
/// The roadmap's sketch had `fn load(&self) -> Result<Table, SourceError>`, and it was
/// written before the `Frame` seam existed. Returning a `Table` would mean every source
/// materialising `Vec<Option<T>>` and a backend converting it — which is exactly the cost
/// the seam was built to remove, and where the measured memory win on the bundled example
/// comes from. So `load` takes the builder it should fill: the caller chooses the
/// representation, the source fills it directly, and nothing in between builds a copy for
/// somebody else to convert.
pub trait Source: Send + Sync + fmt::Debug {
    /// What this source is, for a log line, an error message and `dagpane check`.
    ///
    /// **Must never carry a credential.** A DSN with a password in it, a URL with a token in
    /// its query string, a bearer header — none of them may appear here, because this string
    /// ends up in error text that ends up in a log that ends up in a bug report. Each
    /// implementation states what it redacts.
    fn describe(&self) -> String;

    /// The columns this source will produce, without producing them.
    ///
    /// Not free for every implementation and not promised to be: a CSV's types are decided
    /// by reading it, so [`FileSource`] reads the file. What this method promises is only
    /// that it costs no *more* than a load.
    ///
    /// # Errors
    ///
    /// [`SourceError`] if the source cannot be reached or cannot be understood.
    fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError>;

    /// Read every row into `into` and return the frame it built.
    ///
    /// # Errors
    ///
    /// [`SourceError`] if the source cannot be reached, cannot be parsed, or changes shape
    /// mid-read.
    fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError>;

    /// [`Source::load`], and what the rows said about themselves **in the same read**: which
    /// table, which version, made when (see [`Label`]). A refresh calls this one, so the label a
    /// page shows is always the label of the rows it holds.
    ///
    /// The default is the load and no label, which is right for every source whose rows say
    /// nothing about themselves. A source that reads a label overrides this, and has `load`
    /// return its frame.
    ///
    /// # Errors
    ///
    /// As [`Source::load`]. A label that cannot be read is no label, never an error.
    fn load_labelled(&self, into: Box<dyn FrameBuilder>) -> Result<Loaded, SourceError> {
        Ok(Loaded {
            frame: self.load(into)?,
            label: None,
        })
    }

    /// The cheap staleness check. See [`Version`] for what an equal one does and does not
    /// mean.
    ///
    /// # Errors
    ///
    /// [`SourceError`] if the source cannot be reached. A source that is *temporarily*
    /// unreachable returns an error here rather than a made-up version — a refresh that
    /// cannot ask must report that it could not ask, and never that nothing changed.
    fn version(&self) -> Result<Version, SourceError>;

    /// This source, reading the file at `path` instead of its own and in every other way the
    /// same: its format, the columns it reads, its bounds, what a CSV is told. `None` for a
    /// source that is not a file (`http`, `sql`, a bucket), which has no file to swap.
    ///
    /// What `dagpane explain --replace-source` reads: a file the upstream might write, read
    /// exactly the way this source would read it.
    fn at_path(&self, path: &std::path::Path) -> Option<Arc<dyn Source>> {
        let _ = path;
        None
    }

    /// What the last look at this source said of the **origin** of its rows, for a source that
    /// hands over a copy somebody else keeps up to date: one read from a store of snapshots.
    /// `None` from every source that reads its origin itself, whose own [`Source::version`] and
    /// [`Source::load`] are what say how that went — and from a copy nobody has looked at yet.
    ///
    /// Costs nothing: it asks nobody, and says what the last [`Source::version`] or
    /// [`Source::load`] learned, as of now. An origin that is failing is said here and never by
    /// [`Source::version`], so that a copy newer than the rows held is still read while it fails.
    fn upstream(&self) -> Option<Upstream> {
        None
    }

    /// The bytes this source keeps between one read and the next, to ask its store for less: a
    /// bucket's objects, as they were fetched. Beside the rows it built, which weigh themselves
    /// ([`Frame::memory_size`]). `0` for a source that keeps nothing.
    fn held_bytes(&self) -> u64 {
        0
    }

    /// Whether this source hands over a copy that somebody else keeps up to date. Known before
    /// anybody has looked, where [`Source::upstream`] is `None` until somebody has: what decides
    /// how often a source is checked cannot wait for the first check.
    fn is_copy(&self) -> bool {
        false
    }
}

/// A boxed source. What a compiled app holds, one per `[[source]]`.
pub type BoxSource = Arc<dyn Source>;
