//! Where everything in a store is, and the only place that spells it.
//!
//! ```text
//! v1/workers/<set>/<worker id>                             a live worker's heartbeat
//! v1/sources/<key>/status.json                             one per source, rewritten
//! v1/sources/<key>/<read ms, 13 digits>-<rows digest>.parquet    immutable
//! ```
//!
//! A [`StorePath`] and a [`StoreDir`] can be made only from the pieces here, each checked as it is
//! made, so a store is never handed a path that somebody formatted — or one that a file name read
//! back from the store, which whoever can write to it chose, has walked out of the prefix.
//!
//! The format's version is in the path and nowhere else: two releases that disagree about the
//! format each keep a tree of their own, through a rolling upgrade and through a rollback.

use std::fmt;

use dagpane_core::digest::Hasher;
use dagpane_core::Digest;

/// The format's version, and so the top of the tree this release reads and writes.
const VERSION: &str = "v1";

/// The status's name in its source's directory.
const STATUS: &str = "status.json";

/// One object in a store, relative to the store's own prefix or directory.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StorePath(String);

impl StorePath {
    /// The path, `/` between its parts, with none before the first.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The last part.
    pub fn name(&self) -> &str {
        self.0.rsplit('/').next().unwrap_or(&self.0)
    }
}

impl fmt::Display for StorePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A directory in a store: what a listing is of.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StoreDir(String);

impl StoreDir {
    /// Every worker's heartbeat, of every set: names under it are [`heartbeat_named`]'s.
    pub fn workers() -> StoreDir {
        StoreDir(format!("{VERSION}/workers/"))
    }

    /// The path, ending in `/`.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The object a listing of this directory called `name`, or `None` for a name that no path
    /// here has: one that is empty, absolute, hidden, or holds `..` or anything but letters,
    /// digits, `.`, `_`, `-` and `/`.
    pub fn path(&self, name: &str) -> Option<StorePath> {
        name.split('/')
            .all(is_part)
            .then(|| StorePath(format!("{}{name}", self.0)))
    }
}

impl fmt::Display for StoreDir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether `part` may be one part of a path. None starts with a dot: `.` and `..` are not names,
/// and a directory's own temporary files start with one.
fn is_part(part: &str) -> bool {
    !part.is_empty()
        && !part.starts_with('.')
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// 32 lowercase hexadecimal digits, which is what a key, a set and a digest each are.
fn is_hex32(text: &str) -> bool {
    Digest::from_hex(text).is_some()
}

/// What a source is published under: a digest of everything about it that decides its rows, so
/// one source in ten apps is one key, and a changed query is another.
///
/// What goes into it is the manifest's to say; see `dagpane_app::manifest::source_key`.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceKey(String);

impl SourceKey {
    /// The key of the source that `canonical` spells: the first 32 hexadecimal digits of its
    /// SHA-256. A key names rows that decide what a dashboard shows, and the store may be shared
    /// between apps, so it is a hash nobody can find a second preimage of — unlike the engine's
    /// own digest, which says of itself that it is not one.
    pub fn of(canonical: &str) -> SourceKey {
        let hash = ring::digest::digest(&ring::digest::SHA256, canonical.as_bytes());
        let mut hex = String::with_capacity(32);
        for byte in &hash.as_ref()[..16] {
            use fmt::Write;
            let _ = write!(hex, "{byte:02x}");
        }
        SourceKey(hex)
    }

    /// A key as [`SourceKey::as_str`] spelt it, or `None`.
    pub fn parse(text: &str) -> Option<SourceKey> {
        is_hex32(text).then(|| SourceKey(text.to_string()))
    }

    /// 32 lowercase hexadecimal digits.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The directory of everything published for this source.
    pub fn dir(&self) -> StoreDir {
        StoreDir(format!("{VERSION}/sources/{}/", self.0))
    }

    /// Its status.
    pub fn status(&self) -> StorePath {
        StorePath(format!("{VERSION}/sources/{}/{STATUS}", self.0))
    }

    /// One of its snapshots.
    pub fn snapshot(&self, file: &SnapshotFile) -> StorePath {
        StorePath(format!("{VERSION}/sources/{}/{file}", self.0))
    }
}

impl fmt::Display for SourceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for SourceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SourceKey({})", self.0)
    }
}

/// A snapshot's file: when the read of its rows began, and the digest of those rows. Unique per
/// publish, so a file in a store is never rewritten with other rows; and sorted by name, a
/// directory's files are in the order they were read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SnapshotFile {
    read_unix_ms: u64,
    digest: Digest,
}

impl SnapshotFile {
    /// The latest time 13 digits hold, in the year 2286. A clock past it is wrong.
    const LATEST: u64 = 9_999_999_999_999;

    /// The file of the rows that digest to `digest`, whose read began at `read_unix_ms`.
    pub fn new(read_unix_ms: u64, digest: Digest) -> SnapshotFile {
        SnapshotFile {
            read_unix_ms: read_unix_ms.min(SnapshotFile::LATEST),
            digest,
        }
    }

    /// A file's name read back, or `None` for a name no snapshot has — which is what a status, or
    /// anything else in a store, is held to before it is made a path of.
    pub fn parse(name: &str) -> Option<SnapshotFile> {
        let (read, digest) = name.strip_suffix(".parquet")?.split_once('-')?;
        if read.len() != 13 || !read.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(SnapshotFile {
            read_unix_ms: read.parse().ok()?,
            digest: Digest::from_hex(digest)?,
        })
    }

    /// When the read of its rows began, in milliseconds since the Unix epoch.
    pub fn read_unix_ms(&self) -> u64 {
        self.read_unix_ms
    }

    /// The digest of its rows.
    pub fn digest(&self) -> Digest {
        self.digest
    }
}

impl fmt::Display for SnapshotFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:013}-{}.parquet",
            self.read_unix_ms,
            self.digest.to_hex()
        )
    }
}

/// Which sources a worker holds, and how often each is read: workers share their sources out only
/// among those of one set, so none is ever asked for a source it has never heard of.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WorkerSet(String);

impl WorkerSet {
    /// The set of these sources, each with its interval in seconds. In any order, and one given
    /// twice is one.
    pub fn of<'a>(held: impl IntoIterator<Item = (&'a SourceKey, Option<u64>)>) -> WorkerSet {
        let mut held: Vec<_> = held.into_iter().collect();
        held.sort();
        held.dedup();
        let mut h = Hasher::new();
        h.tag(b'W').u64(held.len() as u64);
        for (key, every) in held {
            h.str(key.as_str());
            match every {
                Some(secs) => h.tag(1).u64(secs),
                None => h.tag(0),
            };
        }
        WorkerSet(h.finish().to_hex())
    }

    /// A set as [`WorkerSet::as_str`] spelt it, or `None`.
    pub fn parse(text: &str) -> Option<WorkerSet> {
        is_hex32(text).then(|| WorkerSet(text.to_string()))
    }

    /// 32 lowercase hexadecimal digits.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for WorkerSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One worker process: the name of the host it runs on, and a random part, since a host's name
/// comes back with the pod that replaces it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WorkerId(String);

impl WorkerId {
    /// The most characters of the host's name kept: what a host name may have.
    const HOST: usize = 63;

    /// The worker on `host` that drew `random`. Characters of the host's name that a path does not
    /// take become `-`.
    pub fn new(host: &str, random: u64) -> WorkerId {
        let host: String = host
            .chars()
            .take(WorkerId::HOST)
            .map(|c| match c {
                c if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') => c,
                _ => '-',
            })
            .collect();
        let host = match host.trim_start_matches(['.', '-']) {
            "" => "worker",
            host => host,
        };
        WorkerId(format!("{host}-{random:016x}"))
    }

    /// An ID as [`WorkerId::as_str`] spelt it, or `None` for a name no path takes.
    pub fn parse(text: &str) -> Option<WorkerId> {
        (is_part(text) && text.len() <= 128).then(|| WorkerId(text.to_string()))
    }

    /// The ID.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for WorkerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where the worker `id` of `set` keeps its heartbeat.
pub fn heartbeat(set: &WorkerSet, id: &WorkerId) -> StorePath {
    StorePath(format!("{VERSION}/workers/{set}/{id}"))
}

/// Whose heartbeat a name in a listing of [`StoreDir::workers`] is, or `None` for something else
/// that somebody put there.
pub fn heartbeat_named(name: &str) -> Option<(WorkerSet, WorkerId)> {
    let (set, id) = name.split_once('/')?;
    Some((WorkerSet::parse(set)?, WorkerId::parse(id)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> SourceKey {
        SourceKey::of("{}")
    }

    #[test]
    fn a_key_is_the_first_half_of_a_sha_256() {
        // `printf '{}' | sha256sum`
        assert_eq!(key().as_str(), "44136fa355b3678a1146ad16f7e8649e");
        assert_eq!(SourceKey::parse(key().as_str()), Some(key()));
        for not in [
            "",
            "44136FA355B3678A1146AD16F7E8649E",
            "../../../etc/passwd",
        ] {
            assert_eq!(SourceKey::parse(not), None, "{not}");
        }
    }

    #[test]
    fn every_path_is_where_the_format_says() {
        let digest = Digest::from_hex("0123456789abcdef0123456789abcdef").unwrap();
        let file = SnapshotFile::new(1_794_636_720_900, digest);
        let k = key();
        assert_eq!(k.dir().as_str(), format!("v1/sources/{k}/"));
        assert_eq!(k.status().as_str(), format!("v1/sources/{k}/status.json"));
        assert_eq!(
            k.snapshot(&file).as_str(),
            format!("v1/sources/{k}/1794636720900-0123456789abcdef0123456789abcdef.parquet")
        );
        assert_eq!(StoreDir::workers().as_str(), "v1/workers/");
        let set = WorkerSet::of([(&k, Some(30))]);
        let id = WorkerId::new("worker-0", 0xbeef);
        assert_eq!(
            heartbeat(&set, &id).as_str(),
            format!("v1/workers/{set}/worker-0-000000000000beef")
        );
        assert_eq!(
            heartbeat_named(&format!("{set}/{id}")),
            Some((set.clone(), id))
        );
        assert_eq!(heartbeat_named("README"), None);
        assert_eq!(heartbeat_named(&format!("{set}/a/b")), None);
        assert_eq!(heartbeat_named(&format!("{set}/..")), None);
    }

    #[test]
    fn a_snapshots_name_reads_back_and_nothing_else_is_one() {
        let digest = Digest::from_hex("00000000000000000000000000000abc").unwrap();
        for at in [0, 7, 1_794_636_720_900, SnapshotFile::LATEST] {
            let file = SnapshotFile::new(at, digest);
            assert_eq!(SnapshotFile::parse(&file.to_string()), Some(file));
            assert_eq!((file.read_unix_ms(), file.digest()), (at, digest));
        }
        // A clock that is centuries out still makes a name that reads back.
        let wild = SnapshotFile::new(u64::MAX, digest);
        assert_eq!(SnapshotFile::parse(&wild.to_string()), Some(wild));
        let good = SnapshotFile::new(1_794_636_720_900, digest).to_string();
        for bad in [
            "status.json",
            "",
            &good[1..],
            &format!("../{good}"),
            &format!("{good}/.."),
            &good.to_uppercase(),
            &good.replace(".parquet", ".csv"),
            "+794636720900-00000000000000000000000000000abc.parquet",
        ] {
            assert_eq!(SnapshotFile::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_listed_name_cannot_lead_out_of_its_directory() {
        let dir = key().dir();
        assert_eq!(dir.path("status.json"), Some(key().status()));
        assert_eq!(
            StoreDir::workers()
                .path("a/b")
                .map(|p| p.name().to_string()),
            Some("b".to_string())
        );
        for bad in [
            "",
            "/",
            "/etc/passwd",
            "..",
            "../x",
            "a/../../x",
            "a//b",
            "a/",
            ".",
            ".tmp-1",
            "a\\..\\b",
            "c:x",
            "a b",
            "a\nb",
            "caf\u{e9}",
        ] {
            assert_eq!(dir.path(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_set_is_its_sources_and_their_intervals_in_any_order() {
        let (a, b) = (SourceKey::of("a"), SourceKey::of("b"));
        let set = WorkerSet::of([(&a, Some(30)), (&b, None)]);
        assert_eq!(set, WorkerSet::of([(&b, None), (&a, Some(30)), (&b, None)]));
        for other in [
            WorkerSet::of([(&a, Some(31)), (&b, None)]),
            WorkerSet::of([(&a, Some(30))]),
            WorkerSet::of([(&a, None), (&b, Some(30))]),
            WorkerSet::of([(&a, Some(30)), (&b, Some(0))]),
            WorkerSet::of([]),
        ] {
            assert_ne!(set, other);
        }
        assert_eq!(WorkerSet::parse(set.as_str()), Some(set));
    }

    #[test]
    fn any_host_name_makes_an_id_a_path_takes() {
        let long = "h".repeat(300);
        for host in ["worker-0", "", "..", "a/b", "caf\u{e9}\n", "-x", &long] {
            let id = WorkerId::new(host, 1);
            assert_eq!(WorkerId::parse(id.as_str()), Some(id.clone()), "{host:?}");
            assert!(id.as_str().ends_with("-0000000000000001"), "{id}");
        }
        assert_ne!(WorkerId::new("a", 1), WorkerId::new("a", 2));
        assert_eq!(WorkerId::parse("a/b"), None);
        assert_eq!(WorkerId::parse(".."), None);
    }
}
