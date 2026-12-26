//! The words for one object in a store, shared by the two things here that keep objects: a bucket's
//! client and a store of snapshots, which may be a directory.

use std::fmt;

/// What a write expects to find under its key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expect<'a> {
    /// Anything: the write replaces whatever is there.
    Any,
    /// Nothing: the write loses to an object already there.
    Absent,
    /// The object with this ETag, as a read or an earlier write gave it. An empty one is no
    /// ETag — a store that sends none cannot be held to one — and expects nothing.
    Tag(&'a str),
}

/// What became of a write the store answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Put {
    /// Written.
    Stored {
        /// The new object's ETag; empty when the store sent none.
        etag: String,
    },
    /// Not written: the key does not hold what the write [`Expect`]ed, or another write to it
    /// was under way. Read it again before deciding what to do.
    Lost,
}

/// An object's bytes, and the ETag they came with (empty when the store sent none).
#[derive(Clone, PartialEq, Eq)]
pub struct Got {
    /// The bytes asked for.
    pub bytes: Vec<u8>,
    /// The object's ETag.
    pub etag: String,
}

/// The length and the ETag. The bytes are somebody's rows.
impl fmt::Debug for Got {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Got")
            .field("bytes", &self.bytes.len())
            .field("etag", &self.etag)
            .finish()
    }
}
