//! `select = "all"` over many objects, fetched several at a time.
//!
//! The objects are still read in key order, one after the other, into one frame: that is what
//! makes the rows' order and the first refusal the same every time. What takes long is the
//! requests, so they are made before the reading starts, up to [`AT_ONCE`] at a time, into the
//! source's cache; the reading then asks for the same bytes and finds them there. Whatever is
//! not there — an object with no ETag, a range past the byte limit — it asks for itself, as it
//! would have without any of this.
//!
//! Nothing is fetched that a read would refuse to fetch: a prefix of two formats, or one whose
//! listing is already over the byte limit, is left for the read to say so.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use super::client::AT_ONCE;
use super::listing::Object;
use super::BucketSource;
use crate::file::FileFormat;
use crate::SourceError;

/// Bytes a read will ask for: an object's, all of them or a range.
type Wanted<'a> = (&'a Object, Option<(u64, usize)>);

impl BucketSource {
    /// Fetch what reading `objects` will ask for and the cache does not hold.
    ///
    /// # Errors
    ///
    /// The first request that failed, in the order the objects are read.
    pub(super) fn prefetch(&self, objects: &[Object]) -> Result<(), SourceError> {
        let kept: Vec<&Object> = objects.iter().filter(|o| self.keeps(o)).collect();
        let formats = objects.iter().map(|o| self.format_of(o));
        let Ok(formats) = formats.collect::<Result<Vec<_>, _>>() else {
            return Ok(());
        };
        let one_format = formats.windows(2).all(|pair| pair[0] == pair[1]);
        let parquet = formats.first() == Some(&FileFormat::Parquet);
        if kept.is_empty() || !one_format || (self.columns.is_some() && !parquet) {
            return Ok(());
        }
        let by_ranges = |o: &Object| parquet && self.ranged(o).is_some();
        let whole = objects.iter().filter(|o| !by_ranges(o));
        let total = whole.map(|o| o.size).fold(0, u64::saturating_add);
        if total > self.max_bytes {
            return Ok(());
        }
        // An object read by ranges is asked for its end first, where its footer says which.
        let ranges = at_once(&kept, |object| {
            if by_ranges(object) {
                self.ranges_wanted(object)
            } else {
                Ok(vec![None])
            }
        })?;
        let mut room = self.cache.room(self.max_bytes);
        let wanted: Vec<Wanted<'_>> = kept
            .iter()
            .zip(ranges)
            .flat_map(|(object, ranges)| ranges.into_iter().map(|range| (*object, range)))
            .filter(|(object, range)| {
                let (start, len) = span(object, *range);
                !self.cache.holds(object, start, len)
            })
            // As far as they can be held: what is past that would be fetched twice.
            .take_while(|(object, range)| {
                let (_, len) = span(object, *range);
                let fits = len <= room;
                room = room.saturating_sub(len);
                fits
            })
            .collect();
        at_once(&wanted, |(object, range)| {
            let bytes = self.fetch(object, *range)?;
            let (start, _) = span(object, *range);
            self.cache.keep(object, start, bytes, self.max_bytes);
            Ok(())
        })?;
        Ok(())
    }
}

/// Where the bytes asked for start in their object, and how many they are.
pub(super) fn span(object: &Object, range: Option<(u64, usize)>) -> (u64, u64) {
    range.map_or((0, object.size), |(start, len)| (start, len as u64))
}

/// What `ask` answers for each of `items`, in their order, asked up to [`AT_ONCE`] at a time. An
/// error stops anything more from being asked, and is the first in the items' order: everything
/// before the item that failed had been asked already, and is waited for.
fn at_once<T: Sync, R: Send>(
    items: &[T],
    ask: impl Fn(&T) -> Result<R, SourceError> + Sync,
) -> Result<Vec<R>, SourceError> {
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let answers = Mutex::new(Vec::with_capacity(items.len()));
    let work = || {
        while !failed.load(Ordering::Relaxed) {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(i) else { break };
            let answer = ask(item);
            if answer.is_err() {
                failed.store(true, Ordering::Relaxed);
            }
            answers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((i, answer));
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..AT_ONCE.min(items.len()) {
            // A process at its limit of threads reads with the ones it gets.
            let _ = std::thread::Builder::new().spawn_scoped(scope, work);
        }
        work();
    });
    let mut answers = answers.into_inner().unwrap_or_else(PoisonError::into_inner);
    answers.sort_unstable_by_key(|(i, _)| *i);
    answers.into_iter().map(|(_, answer)| answer).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(i: usize) -> SourceError {
        SourceError::Unreachable {
            source: "s".into(),
            reason: format!("{i}"),
        }
    }

    #[test]
    fn answers_come_back_in_order_and_never_more_are_asked_than_allowed() {
        let items: Vec<usize> = (0..50).collect();
        let (now, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let doubled = at_once(&items, |i| {
            most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(2));
            now.fetch_sub(1, Ordering::SeqCst);
            Ok(i * 2)
        })
        .unwrap();
        assert_eq!(doubled, (0..50).map(|i| i * 2).collect::<Vec<_>>());
        let most = most.load(Ordering::SeqCst);
        assert!((2..=AT_ONCE).contains(&most), "{most} at once");
        let nothing: Vec<()> = at_once(&[] as &[usize], |_| Ok(())).unwrap();
        assert!(nothing.is_empty());
    }

    /// Item 3 fails slowly and item 5 at once: the error is still item 3's, every time, and
    /// what comes long after is not asked.
    #[test]
    fn the_first_error_in_order_is_the_one_reported() {
        let items: Vec<usize> = (0..200).collect();
        for _ in 0..20 {
            let asked = AtomicUsize::new(0);
            let err = at_once(&items, |&i| {
                asked.fetch_add(1, Ordering::SeqCst);
                match i {
                    3 => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        Err(failed(3))
                    }
                    5 => Err(failed(5)),
                    _ => {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                        Ok(())
                    }
                }
            })
            .unwrap_err();
            assert_eq!(err, failed(3));
            assert!(asked.load(Ordering::SeqCst) < 100);
        }
    }
}
