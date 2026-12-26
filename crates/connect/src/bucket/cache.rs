//! What a bucket source remembers between one call and the next: the listing a version was
//! taken from, for the load that follows it, and the bytes of the objects `select = "all"`
//! reads, for the load after that.
//!
//! Neither is ever an answer about the store: the listing is one that was asked for a moment
//! ago, and bytes are found only under the key, ETag, size and time a listing gives for them now —
//! everything a version is made of, so bytes held are never of an object a version says moved. So
//! nothing here can show rows the store does not have, and dropping all of it costs requests
//! and nothing else.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use super::listing::Object;
use super::Selection;

/// How old a listing may be and still be the one a load reads. A refresh loads as soon as it has
/// the version; anything later is another question, which gets a listing of its own.
const FRESH: Duration = Duration::from_secs(30);

/// Shared by a source and its clones, which read the same objects.
#[derive(Default)]
pub(super) struct Cache {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    listing: Option<Listing>,
    /// By key. An object replaced under its key has a new ETag, and replaces what was held.
    objects: HashMap<String, Held>,
    /// The bytes of every span held.
    bytes: u64,
    /// How many loads have begun: what a span is marked with when it is used.
    loads: u64,
}

struct Listing {
    selection: Selection,
    at: Instant,
    /// The thread that asked for the version, and the only one that may load from it. With two
    /// at once, one listing being kept, a thread that took the other's could load rows older
    /// than the version it holds — and then find nothing changed until the prefix next moved.
    by: ThreadId,
}

struct Held {
    etag: String,
    size: u64,
    /// Beside the ETag, because not every store makes one of the content: MinIO gives a file it
    /// did not write itself, whatever is in it, the ETag `00000000000000000000000000000000-1`.
    last_modified: String,
    spans: Vec<Span>,
}

/// Bytes of an object, at their offset in it: all of them, or a range that was asked for.
struct Span {
    start: u64,
    bytes: Arc<Vec<u8>>,
    /// The last load that read it.
    used: u64,
}

impl Span {
    fn covers(&self, start: u64, len: u64) -> bool {
        self.start <= start && start + len <= self.start + self.bytes.len() as u64
    }
}

/// How much is held, and none of it: the bytes are somebody's rows.
impl fmt::Debug for Cache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state();
        f.debug_struct("Cache")
            .field("objects", &state.objects.len())
            .field("bytes", &state.bytes)
            .finish()
    }
}

impl Cache {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keep the listing a version was just taken from, for this thread's next load.
    pub(super) fn offer(&self, selection: Selection) {
        self.state().listing = Some(Listing {
            selection,
            at: Instant::now(),
            by: std::thread::current().id(),
        });
    }

    /// The listing this thread's last version was taken from, once, while it is fresh.
    pub(super) fn take(&self) -> Option<Selection> {
        let me = std::thread::current().id();
        self.state()
            .listing
            .take_if(|listing| listing.by == me)
            .filter(|listing| listing.at.elapsed() < FRESH)
            .map(|listing| listing.selection)
    }

    /// A load of `objects` begins: what is held of any other object, or of another version of
    /// one of these, is dropped to make room. The mark [`Cache::end`] is given when it is done.
    pub(super) fn begin(&self, objects: &[Object]) -> u64 {
        let wanted: HashMap<&str, &Object> = objects.iter().map(|o| (o.key.as_str(), o)).collect();
        let mut state = self.state();
        state.loads += 1;
        state.objects.retain(|key, held| {
            wanted
                .get(key.as_str())
                .is_some_and(|object| held.is(object))
        });
        state.recount();
        state.loads
    }

    /// The load that began with `mark` is done: what neither it nor a load begun since has read
    /// is dropped.
    pub(super) fn end(&self, mark: u64) {
        let mut state = self.state();
        state.objects.retain(|_, held| {
            held.spans.retain(|span| span.used >= mark);
            !held.spans.is_empty()
        });
        state.recount();
    }

    /// `len` bytes at `start` of `object`, when they are held for the version of it named.
    #[cfg(any(test, feature = "parquet"))]
    pub(super) fn find(&self, object: &Object, start: u64, len: u64) -> Option<Vec<u8>> {
        let (bytes, from) = {
            let mut state = self.state();
            let load = state.loads;
            let held = state.objects.get_mut(&object.key)?;
            if !held.is(object) {
                return None;
            }
            let span = held.spans.iter_mut().find(|s| s.covers(start, len))?;
            span.used = load;
            (Arc::clone(&span.bytes), (start - span.start) as usize)
        };
        // Copied outside the lock: this may be most of the source's bytes.
        Some(bytes[from..from + len as usize].to_vec())
    }

    /// All of `object`'s bytes, when they are held for the version of it named.
    pub(super) fn whole(&self, object: &Object) -> Option<Arc<Vec<u8>>> {
        let mut state = self.state();
        let load = state.loads;
        let held = state.objects.get_mut(&object.key)?;
        if !held.is(object) {
            return None;
        }
        let span = held.spans.iter_mut().find(|s| s.covers(0, object.size))?;
        span.used = load;
        Some(Arc::clone(&span.bytes))
    }

    /// Whether [`Cache::find`] would find them.
    pub(super) fn holds(&self, object: &Object, start: u64, len: u64) -> bool {
        self.state()
            .objects
            .get(&object.key)
            .is_some_and(|held| held.is(object) && held.spans.iter().any(|s| s.covers(start, len)))
    }

    /// How many bytes are held.
    pub(super) fn bytes(&self) -> u64 {
        self.state().bytes
    }

    /// How many more bytes may be held under `limit`.
    pub(super) fn room(&self, limit: u64) -> u64 {
        limit.saturating_sub(self.state().bytes)
    }

    /// Hold `bytes`, at `start` of `object`, if they and all that is held stay within `limit`.
    /// Bytes that do not fit are asked for again by the next load that wants them.
    pub(super) fn keep(
        &self,
        object: &Object,
        start: u64,
        bytes: impl Into<Arc<Vec<u8>>>,
        limit: u64,
    ) {
        let bytes = bytes.into();
        let len = bytes.len() as u64;
        let mut state = self.state();
        let load = state.loads;
        if state
            .objects
            .get(&object.key)
            .is_some_and(|held| !held.is(object))
        {
            let old = state.objects.remove(&object.key);
            state.bytes -= old.map_or(0, |held| held.bytes());
        }
        if state.bytes.saturating_add(len) > limit {
            return;
        }
        let held = state
            .objects
            .entry(object.key.clone())
            .or_insert_with(|| Held {
                etag: object.etag.clone(),
                size: object.size,
                last_modified: object.last_modified.clone(),
                spans: Vec::new(),
            });
        // Two loads at once may both have asked for them.
        if held.spans.iter().any(|s| s.covers(start, len)) {
            return;
        }
        held.spans.push(Span {
            start,
            bytes,
            used: load,
        });
        state.bytes += len;
    }
}

impl Held {
    /// Whether these are bytes of the version of the object named.
    fn is(&self, object: &Object) -> bool {
        self.etag == object.etag
            && self.size == object.size
            && self.last_modified == object.last_modified
    }

    fn bytes(&self) -> u64 {
        self.spans.iter().map(|s| s.bytes.len() as u64).sum()
    }
}

impl State {
    fn recount(&mut self) {
        self.bytes = self.objects.values().map(Held::bytes).sum();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(key: &str, etag: &str, size: u64) -> Object {
        Object {
            key: key.into(),
            etag: etag.into(),
            size,
            last_modified: String::new(),
        }
    }

    #[test]
    fn a_listing_is_taken_once_and_only_while_it_is_fresh() {
        let listing = || Selection {
            pages: 1,
            objects: vec![object("a", "1", 3)],
            marker: None,
            partition_types: Vec::new(),
        };
        let cache = Cache::default();
        assert!(cache.take().is_none());
        cache.offer(listing());
        assert_eq!(cache.take().unwrap().objects[0].key, "a");
        assert!(cache.take().is_none());
        cache.offer(listing());
        let long_ago = Instant::now().checked_sub(FRESH).unwrap();
        cache.state().listing.as_mut().unwrap().at = long_ago;
        assert!(cache.take().is_none());
    }

    #[test]
    fn bytes_are_found_only_of_the_version_and_inside_the_range_they_are_of() {
        let cache = Cache::default();
        let a = object("a", "1", 100);
        cache.begin(std::slice::from_ref(&a));
        cache.keep(&a, 10, (10..20).collect::<Vec<_>>(), 1_000);
        assert_eq!(cache.find(&a, 10, 10), Some((10..20).collect()));
        assert_eq!(cache.find(&a, 12, 3), Some(vec![12, 13, 14]));
        assert!(cache.holds(&a, 19, 1) && !cache.holds(&a, 19, 2));
        assert_eq!(cache.find(&a, 9, 2), None);
        assert_eq!(cache.find(&a, 0, 100), None);
        assert_eq!(cache.whole(&a), None, "a range is not all of it");
        assert_eq!(cache.find(&object("a", "2", 100), 10, 10), None);
        assert_eq!(cache.find(&object("a", "1", 101), 10, 10), None);
        assert_eq!(cache.find(&object("b", "1", 100), 10, 10), None);
        let later = Object {
            last_modified: "2026-11-14T00:00:01.000Z".into(),
            ..a.clone()
        };
        assert_eq!(cache.find(&later, 10, 10), None);
        // A new version under the key takes the old one's place, and its room.
        let moved = object("a", "2", 100);
        cache.keep(&moved, 0, vec![7; 995], 1_000);
        assert_eq!(cache.find(&a, 10, 10), None);
        assert_eq!(cache.find(&moved, 0, 1), Some(vec![7]));
        assert_eq!(cache.whole(&a), None);
        assert_eq!(cache.room(1_000), 5);
    }

    #[test]
    fn what_is_held_stays_within_the_limit_and_within_the_last_load() {
        let cache = Cache::default();
        let (a, b) = (object("a", "1", 6), object("b", "1", 6));
        let both = [a.clone(), b.clone()];
        let first = cache.begin(&both);
        cache.keep(&a, 0, vec![1; 6], 10);
        cache.keep(&b, 0, vec![2; 6], 10);
        assert!(cache.holds(&a, 0, 6) && !cache.holds(&b, 0, 6), "no room");
        cache.keep(&b, 0, vec![2; 4], 10);
        // Asked for by two loads at once and kept by the first: counted once.
        cache.keep(&b, 0, vec![2; 4], 100);
        assert_eq!(cache.room(10), 0);
        cache.end(first);
        assert_eq!(cache.room(10), 0, "all of it was read");

        // A load that finds `a` and not `b`, though it names both.
        let second = cache.begin(&both);
        assert!(cache.find(&a, 0, 6).is_some());
        // One that began before it and ends inside it takes nothing of its.
        cache.end(first);
        assert_eq!(cache.room(10), 0);
        cache.end(second);
        assert!(cache.holds(&a, 0, 6) && !cache.holds(&b, 0, 4));
        assert_eq!(cache.room(10), 4);
        cache.begin(&[b]);
        assert_eq!(cache.room(10), 10);
    }
}
