//! What a source that reads a copy knows of the origin the copy was made from.

use crate::SourceError;

/// What a source's last look said of its **origin**, when the rows it hands over are a copy that
/// somebody else reads from there: see [`Source::upstream`](crate::Source::upstream).
///
/// Two things can be wrong with such a source and only one is a failed read of it. The copy may
/// not be readable, which is a [`SourceError`] like any other's; or it is, and is not being kept
/// up to date, which is this. The rows are good either way, and how old they are is
/// [`Upstream::read_unix_ms`] and not the time of anybody's read of the copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Upstream {
    /// When the read of the origin that brought the rows in the copy began, in milliseconds since
    /// the Unix epoch: what those rows are as of. `None` while there are none.
    pub read_unix_ms: Option<u64>,
    /// When the last check of the origin that succeeded began, whether or not it found anything
    /// new. `None` when none has.
    pub checked_unix_ms: Option<u64>,
    /// Why the copy is not being kept up to date. `None` while it is.
    pub failing: Option<UpstreamFailure>,
}

/// An origin that is not being read, or not successfully.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamFailure {
    /// Since when, in milliseconds since the Unix epoch.
    pub since_unix_ms: u64,
    /// Why, of the kind it was where the origin is read, and naming the origin rather than the
    /// copy.
    pub error: SourceError,
}
