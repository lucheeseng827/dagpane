//! Every decision a worker takes, as a function of what it has seen: no store, no clock, no thread.
//!
//! Times are milliseconds. Those called `now` are this process's own clock's; those called
//! `modified` are the store's. **No function here compares one with the other**, or a clock of one
//! worker with another's, except to bound a wait by a wait: two clocks that disagree can make a
//! worker read a source sooner than it had to, and never keep one from being read. (And except in
//! [`is_newer`], which decides what is said of a read and not when there is one.)

use dagpane_app::snapshot::{Listed, SnapshotFile, SourceKey, Status, WorkerId, WorkerSet};

/// How often a worker says that it is there.
pub(super) const BEAT: u64 = 15_000;

/// How long after its last heartbeat a worker is taken to be there still: two may be lost.
pub(super) const LIVE: u64 = 45_000;

/// How old a heartbeat is when it is somebody's litter: of a worker that was killed, an hour ago.
const LITTER: u64 = 60 * 60 * 1000;

/// The shortest time between two writes of a status that says nothing new. A status written at
/// every check of a source read every few seconds is most of what a store on S3 would cost.
const STATUS_FLOOR: u64 = 60_000;

/// How much later than it might a status is written for want of a check to write it: enough that a
/// source checked about as often as its status is written has one write from the two, and little
/// beside what a reader allows.
const STATUS_SLACK: u64 = 15_000;

/// How long a snapshot is kept once another has taken its place: far longer than a reader takes
/// between a status and the file it names.
const SUPERSEDED: u64 = 10 * 60 * 1000;

/// How often a source's directory is looked over while the source is held.
pub(super) const SWEEP: u64 = 60 * 60 * 1000;

/// The shortest time between two looks for the sake of what a publish superseded.
pub(super) const SWEEP_AFTER_PUBLISH: u64 = 10 * 60 * 1000;

/// The wait after a first failure, for a source read no oftener than this, and the longest wait
/// after any number of them.
const RETRY: u64 = 30_000;
const RETRY_MOST: u64 = 5 * 60 * 1000;

/// The wait before a source is tried again that the *store* kept from being read or published.
const STORE_RETRY: u64 = 15_000;

/// A time to do something at, which holds against a clock that is set back.
///
/// `at` alone would not: a machine whose clock is corrected by an hour would leave every source
/// unread for that hour. So it carries how long the wait was when it was set, and is never further
/// off than that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Due {
    at: u64,
    wait: u64,
}

impl Due {
    /// `wait` from `now`.
    pub(super) fn after(now: u64, wait: u64) -> Due {
        Due {
            at: now.saturating_add(wait),
            wait,
        }
    }

    /// Hold it to the wait it was set with, the clock being at `now`.
    pub(super) fn hold(&mut self, now: u64) {
        self.at = self.at.min(now.saturating_add(self.wait));
    }

    /// No later than `wait` from `now`.
    pub(super) fn within(self, now: u64, wait: u64) -> Due {
        let sooner = Due::after(now, wait);
        if sooner.at < self.at {
            sooner
        } else {
            self
        }
    }

    pub(super) fn is_due(self, now: u64) -> bool {
        self.at <= now
    }

    /// When: to put the due in order.
    pub(super) fn at(self) -> u64 {
        self.at
    }

    /// How long until then.
    pub(super) fn wait_from(self, now: u64) -> u64 {
        self.at.saturating_sub(now)
    }
}

// ── who is there ──────────────────────────────────────────────────────────────────────────

/// A heartbeat, as a listing has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Beat {
    pub(super) set: WorkerSet,
    pub(super) id: WorkerId,
    pub(super) modified: u64,
}

/// When the store dated `me`'s own heartbeat. `None` when the listing has none, which is a beat
/// that nobody else can see either, whatever the store said when it was written.
pub(super) fn own_beat(beats: &[Beat], set: &WorkerSet, me: &WorkerId) -> Option<u64> {
    beats
        .iter()
        .find(|beat| beat.set == *set && beat.id == *me)
        .map(|beat| beat.modified)
}

/// The workers of `set` that are there, by the store's clock and against this worker's own
/// heartbeat of a moment ago, dated `own`: nobody's idea of the time is asked for.
///
/// One dated long after this worker's is not from the future. It is from before the store's clock
/// was set back, as the machine's is when the store is a directory, and whoever is still there has
/// written another or will at its next beat. Counted, a worker that has died since would hold its
/// sources, and nobody read them, for as long as the clock was wrong by.
pub(super) fn live(beats: &[Beat], set: &WorkerSet, own: u64) -> Vec<WorkerId> {
    let mut live: Vec<WorkerId> = beats
        .iter()
        .filter(|beat| beat.set == *set && beat.modified.abs_diff(own) <= LIVE)
        .map(|beat| beat.id.clone())
        .collect();
    live.sort();
    live
}

/// The heartbeats, of whatever set, that nobody has renewed for an hour.
pub(super) fn litter(beats: &[Beat], own: u64) -> impl Iterator<Item = &Beat> {
    beats
        .iter()
        .filter(move |beat| beat.modified.saturating_add(LITTER) < own)
}

/// Whether a worker whose last heartbeat that got through began at `last` has to take it that the
/// others have given it up.
pub(super) fn lost(last: u64, now: u64) -> bool {
    now.saturating_sub(last) > LIVE
}

/// Whether the store dates two heartbeats of one worker, one after the other, so far apart that
/// the others gave it up in between — which a worker that was stopped, or whose machine was, has
/// no other way to learn if its own clock stood still as well.
pub(super) fn was_given_up(before: u64, after: u64) -> bool {
    after.saturating_sub(before) > LIVE
}

/// Which of the `live` holds `key`: the one with the highest hash of the two together (rendezvous
/// hashing), so that each knows without asking, and a worker that comes or goes moves only the
/// sources it takes or leaves.
///
/// **Never to be changed**, short of a new version of the store's layout. Two releases with one
/// set of sources are one set of workers, through every rolling upgrade, and two that disagreed
/// about this would leave sources that each thinks is the other's.
pub(super) fn owner<'a>(
    key: &SourceKey,
    live: impl IntoIterator<Item = &'a WorkerId>,
) -> Option<&'a WorkerId> {
    let weight = |id: &WorkerId| {
        let mut both = ring::digest::Context::new(&ring::digest::SHA256);
        both.update(id.as_str().as_bytes());
        // No ID holds one, so no two pairs are the same bytes.
        both.update(b"/");
        both.update(key.as_str().as_bytes());
        let mut first = [0; 8];
        first.copy_from_slice(&both.finish().as_ref()[..8]);
        u64::from_be_bytes(first)
    };
    live.into_iter().max_by_key(|id| (weight(id), *id))
}

// ── when to read ──────────────────────────────────────────────────────────────────────────

/// How long to leave a source just taken over that was last checked at `checked`, by the clock of
/// whoever checked it: what is left of its interval, and never more than an interval, however far
/// ahead that clock was. Nothing for one with no rows in the store, or read only once: whoever
/// takes that over reads it.
pub(super) fn first_wait(
    checked: Option<u64>,
    has_rows: bool,
    every: Option<u64>,
    now: u64,
) -> u64 {
    match (checked, every) {
        (Some(checked), Some(every)) if has_rows => {
            checked.saturating_add(every).saturating_sub(now).min(every)
        }
        _ => 0,
    }
}

/// How long to wait after the `failures`th failure in a row.
pub(super) fn retry_wait(every: Option<u64>, failures: u32) -> u64 {
    let first = every.unwrap_or(RETRY).min(RETRY);
    first
        .saturating_mul(1 << failures.saturating_sub(1).min(32))
        .min(RETRY_MOST)
}

/// How long to wait when it was the store that failed: not the origin's fault, and not a reason to
/// ask it any less often once the store answers.
pub(super) fn store_wait(every: Option<u64>) -> u64 {
    every.unwrap_or(STORE_RETRY).min(STORE_RETRY)
}

// ── what to say ───────────────────────────────────────────────────────────────────────────

/// How often a source's status is written when it has nothing new to say.
fn period(every: Option<u64>) -> u64 {
    every.unwrap_or(0).max(STATUS_FLOOR)
}

/// How long without a word from a worker a reader allows, and how long a read may take before the
/// worker itself says that it is not going to end.
pub(super) fn allowance(every: Option<u64>) -> u64 {
    period(every).saturating_mul(3).saturating_add(STATUS_FLOOR)
}

/// When a reader may say that nobody is reading the source, of a status written `now`. `None` for
/// a source read once.
pub(super) fn expect_by(every: Option<u64>, now: u64) -> Option<u64> {
    every.map(|_| now.saturating_add(allowance(every)))
}

/// Whether what readers were promised runs out, at `by`, before the status has been looked at twice
/// more. Whoever made the promise and is still there does not let it come to that. So it was made by
/// a worker that has gone, or for a shorter interval than the source has now, and the next status
/// this worker would write of itself may be a day off.
fn runs_out(by: u64, now: u64) -> bool {
    by < now.saturating_add(2 * LOOK)
}

/// Whether a source that is read `every` so often is to be promised again: `promised` is what its
/// status says, whoever wrote that.
pub(super) fn must_promise(promised: Option<u64>, every: Option<u64>, now: u64) -> bool {
    every.is_some() && promised.is_none_or(|by| runs_out(by, now))
}

/// How long after a status was written it is written again whatever has happened, or has not.
pub(super) fn keep_wait(every: Option<u64>) -> u64 {
    period(every).saturating_add(STATUS_SLACK)
}

/// How often the status of a source that is held is read, and the file it names looked for, to see
/// that they are there: somebody who empties the store has not to wait for a source to be due,
/// which one read once a day is tomorrow.
pub(super) const LOOK: u64 = STATUS_FLOOR + STATUS_SLACK;

/// How long a source's first read may take before its status says that somebody is reading it.
/// Most are over by then, and say so themselves.
pub(super) const FIRST_WORD: u64 = 5_000;

/// Whether `next` has to be written over `there`: when it would change what a reader shows, and
/// otherwise when this worker's last write, `written`, is a period old — or was never, since what
/// is there then is another worker's promise. When a check was is not by itself something new.
pub(super) fn must_write(
    there: Option<&Status>,
    next: &Status,
    every: Option<u64>,
    written: Option<u64>,
    now: u64,
) -> bool {
    let Some(there) = there else {
        return true;
    };
    if there.snapshot != next.snapshot || there.failing != next.failing {
        return true;
    }
    match written {
        None => true,
        // A source read once has made nobody a promise to keep. Where another is read more than
        // once and there is none, somebody has run `--once` since, which makes none either.
        Some(at) => {
            must_promise(there.expect_by_unix_ms, every, now)
                || every.is_some() && is_due(every, at, now)
        }
    }
}

/// Whether a status written `at` is a period old: written again by the next check, whatever that
/// finds.
pub(super) fn is_due(every: Option<u64>, at: u64, now: u64) -> bool {
    now.abs_diff(at) >= period(every)
}

/// Whether what `there` says was found out by a read that began no earlier than `began`: one that
/// succeeded, or the first that failed.
///
/// The reads may be two workers', and so may the clocks. One that is ahead can make a worker keep
/// to itself that its own read hangs, of a source that another reads well.
pub(super) fn is_newer(there: &Status, began: u64) -> bool {
    let failing = there.failing.as_ref();
    there.checked_unix_ms >= began || failing.is_some_and(|f| f.since_unix_ms >= began)
}

// ── what to delete ────────────────────────────────────────────────────────────────────────

/// Whether a listing has `file`, whole.
pub(super) fn is_there(listing: &[Listed], file: &SnapshotFile, bytes: u64) -> bool {
    let name = file.to_string();
    listing.iter().any(|l| l.name == name && l.bytes == bytes)
}

/// The snapshots in `listing` that nobody can want: not `named` by the status, which was read
/// **after** the listing was made, and older than another that has itself been there ten minutes.
///
/// So the newest file is never one of them, whoever wrote it — a publish puts its file before the
/// status that names it — and a reader that has read a status has ten minutes to fetch the file.
/// Nothing that is not a snapshot is touched.
///
/// `beat` is when the store dated this worker's last heartbeat, if it has one. The latest time the
/// store has given anything is no later than its clock now, which is the side to be wrong on.
pub(super) fn superseded(
    listing: &[Listed],
    named: &SnapshotFile,
    beat: Option<u64>,
) -> Vec<SnapshotFile> {
    let now = listing.iter().map(|l| l.modified_unix_ms).chain(beat).max();
    let Some(now) = now else {
        return Vec::new();
    };
    let snapshots: Vec<(SnapshotFile, u64)> = listing
        .iter()
        .filter_map(|l| Some((SnapshotFile::parse(&l.name)?, l.modified_unix_ms)))
        .collect();
    // The latest that has been there long enough: whatever is older than any such is older than it.
    let settled = snapshots
        .iter()
        .map(|(_, at)| *at)
        .filter(|at| at.saturating_add(SUPERSEDED) <= now)
        .max();
    snapshots
        .iter()
        .filter(|(file, at)| file != named && settled.is_some_and(|settled| *at < settled))
        .map(|(file, _)| *file)
        .collect()
}

#[cfg(test)]
mod tests {
    use dagpane_app::snapshot::{Failing, FailureKind};
    use dagpane_core::Digest;

    use super::*;

    const S: u64 = 1000;
    const MIN: u64 = 60 * S;

    fn id(n: u64) -> WorkerId {
        WorkerId::new("w", n)
    }

    fn key(n: u64) -> SourceKey {
        SourceKey::of(&n.to_string())
    }

    fn set(n: u64) -> WorkerSet {
        WorkerSet::of([(&key(n), None)])
    }

    #[test]
    fn a_worker_that_comes_or_goes_moves_only_the_sources_it_takes_or_leaves() {
        let three = [id(1), id(2), id(3)];
        let four = [id(1), id(2), id(3), id(4)];
        let mut held = [0; 4];
        for n in 0..400 {
            let (before, after) = (owner(&key(n), &three), owner(&key(n), &four));
            let after = after.unwrap();
            assert!(
                Some(after) == before || *after == id(4),
                "source {n} moved between two workers that both stayed"
            );
            held[four.iter().position(|w| w == after).unwrap()] += 1;
        }
        // A hundred each, give or take. A hash that favoured one would show here.
        assert!(held.iter().all(|n| (60..=140).contains(n)), "{held:?}");
        assert_eq!(owner(&key(0), &[]), None);
    }

    #[test]
    fn who_holds_a_source_does_not_depend_on_the_order_the_workers_are_listed_in() {
        for n in 0..50 {
            assert_eq!(
                owner(&key(n), &[id(1), id(2), id(3)]),
                owner(&key(n), &[id(3), id(1), id(2)])
            );
        }
    }

    /// Computed apart from this code, by `printf '<id>/<key>' | sha256sum`, which gives the three
    /// `a3d0…`, `bfde…` and `5bf0…`. A release that hashes otherwise shares sources with this one
    /// that neither reads.
    #[test]
    fn every_release_agrees_on_who_holds_what() {
        let key = SourceKey::parse("44136fa355b3678a1146ad16f7e8649e").unwrap();
        assert_eq!(owner(&key, &[id(1), id(2), id(3)]), Some(&id(2)));
        assert_eq!(owner(&key, &[id(1), id(3)]), Some(&id(1)));
    }

    #[test]
    fn a_worker_is_there_while_its_heartbeat_is_within_45_seconds_of_ones_own() {
        let beat = |set, n, modified| Beat {
            set,
            id: id(n),
            modified,
        };
        let own = 1_000 * S;
        let beats = [
            beat(set(0), 1, own),
            beat(set(0), 2, own - 45 * S),
            beat(set(0), 3, own - 45 * S - 1),
            // Written since ours, or by a store that dates the two a little out of order.
            beat(set(0), 4, own + 5 * S),
            beat(set(1), 5, own),
            // From before the store's clock was set back.
            beat(set(0), 6, own + 45 * S + 1),
        ];
        assert_eq!(own_beat(&beats, &set(0), &id(1)), Some(own));
        assert_eq!(own_beat(&beats, &set(1), &id(1)), None);
        assert_eq!(live(&beats, &set(0), own), [id(1), id(2), id(4)]);
        // Of another set and dead, both: neither is asked to pull anything.
        assert_eq!(live(&beats, &set(1), own), [id(5)]);
    }

    #[test]
    fn a_heartbeat_an_hour_old_is_litter_whoever_left_it() {
        let own = 10_000 * S;
        let beats: Vec<Beat> = [(0, 0), (0, 60 * MIN), (1, 60 * MIN + 1)]
            .into_iter()
            .map(|(s, ago)| Beat {
                set: set(s),
                id: id(ago),
                modified: own - ago,
            })
            .collect();
        let gone: Vec<_> = litter(&beats, own).map(|b| b.id.clone()).collect();
        assert_eq!(gone, [id(60 * MIN + 1)]);
    }

    #[test]
    fn a_worker_nobody_has_heard_for_45_seconds_takes_it_that_it_is_given_up() {
        assert!(!lost(100 * S, 145 * S));
        assert!(lost(100 * S, 145 * S + 1));
        assert!(!was_given_up(100 * S, 145 * S));
        assert!(was_given_up(100 * S, 145 * S + 1));
        // A clock, or a store, set back is not an absence.
        assert!(!lost(100 * S, 10 * S));
        assert!(!was_given_up(100 * S, 10 * S));
    }

    #[test]
    fn a_source_taken_over_is_due_when_its_last_owner_would_have_read_it() {
        let every = Some(30 * S);
        let now = 1_000 * S;
        assert_eq!(first_wait(Some(now - 10 * S), true, every, now), 20 * S);
        assert_eq!(first_wait(Some(now - 500 * S), true, every, now), 0);
        // An owner whose clock ran an hour fast.
        assert_eq!(
            first_wait(Some(now + 60 * MIN), true, every, now),
            30 * S,
            "never more than an interval"
        );
        // No rows in the store, never checked, or read once and so by whoever holds it.
        assert_eq!(first_wait(Some(now), false, every, now), 0);
        assert_eq!(first_wait(None, true, every, now), 0);
        assert_eq!(first_wait(Some(now), true, None, now), 0);
    }

    #[test]
    fn a_failing_source_is_tried_soon_and_then_less_and_less_often() {
        let waits = |every: Option<u64>| -> Vec<u64> {
            (1..=7).map(|n| retry_wait(every, n) / S).collect()
        };
        // A daily source is not left for a day over a blip.
        assert_eq!(waits(Some(86_400 * S)), [30, 60, 120, 240, 300, 300, 300]);
        assert_eq!(waits(None), waits(Some(86_400 * S)));
        assert_eq!(waits(Some(5 * S)), [5, 10, 20, 40, 80, 160, 300]);
        assert_eq!(retry_wait(Some(S), u32::MAX), 300 * S);
        assert_eq!(store_wait(Some(5 * S)), 5 * S);
        assert_eq!(store_wait(None), 15 * S);
    }

    #[test]
    fn a_wait_outlives_a_clock_that_is_set_back() {
        let mut due = Due::after(5_000 * S, 30 * S);
        assert!(!due.is_due(5_029 * S) && due.is_due(5_030 * S));
        due.hold(5_010 * S);
        assert_eq!(due.wait_from(5_010 * S), 20 * S, "not begun again");
        // Set back by an hour and more: a wait, and not that hour and a wait.
        due.hold(1_000 * S);
        assert_eq!(due.wait_from(1_000 * S), 30 * S);
        assert_eq!(due.within(1_000 * S, 10 * S).wait_from(1_000 * S), 10 * S);
        assert_eq!(due.within(1_000 * S, 40 * S).wait_from(1_000 * S), 30 * S);
    }

    #[test]
    fn a_reader_is_told_to_allow_for_three_missed_statuses_and_a_minute() {
        assert_eq!(expect_by(Some(S), 0), Some(4 * MIN));
        assert_eq!(expect_by(Some(60 * S), 0), Some(4 * MIN));
        assert_eq!(expect_by(Some(60 * MIN), 5), Some(181 * MIN + 5));
        assert_eq!(expect_by(None, 0), None);
        // And is not made to say so by a wait of ours: neither the longest between two tries of a
        // failing source, which a status is written during, nor one between two writes.
        for every in [Some(S), Some(45 * S), Some(60 * MIN)] {
            assert!(2 * keep_wait(every) < allowance(every), "{every:?}");
        }
    }

    fn status() -> Status {
        Status::parse(
            br#"{"source":"orders","checked_unix_ms":5,"expect_by_unix_ms":240000,"snapshot":{
                "file":"1794636720900-0123456789abcdef0123456789abcdef.parquet",
                "digest":"0123456789abcdef0123456789abcdef","rows":3,"bytes":9,"read_unix_ms":5}}"#,
        )
        .unwrap()
    }

    #[test]
    fn a_status_is_written_when_a_reader_would_see_a_difference_or_a_minute_has_passed() {
        let there = status();
        let checked = Status {
            checked_unix_ms: 35 * S,
            ..status()
        };
        let every = Some(30 * S);
        let must =
            |next: &Status, written, now| must_write(Some(&there), next, every, written, now);
        assert!(!must(&checked, Some(0), 59 * S), "a check alone");
        assert!(must(&checked, Some(0), 60 * S));
        assert!(must(&checked, None, 0), "the promise there is another's");
        assert!(must_write(None, &checked, every, Some(0), 1));
        let failing = |since_unix_ms, reason: &str| Status {
            failing: Some(Failing {
                since_unix_ms,
                kind: FailureKind::Unreachable,
                reason: reason.into(),
            }),
            ..status()
        };
        assert!(must(&failing(1, "no route"), Some(0), 1));
        let there = failing(1, "no route");
        assert!(must_write(
            Some(&there),
            &failing(1, "refused"),
            every,
            Some(0),
            1
        ));
        assert!(must_write(Some(&there), &status(), every, Some(0), 1));
        assert!(!must_write(Some(&there), &there.clone(), every, Some(0), 1));
        // An hourly source is kept hourly, and one read once not at all.
        let hourly = Some(60 * MIN);
        let there = Status {
            expect_by_unix_ms: expect_by(hourly, 0),
            ..status()
        };
        let must = |every, now| must_write(Some(&there), &checked, every, Some(0), now);
        assert!(!must(hourly, 59 * MIN));
        assert!(must(hourly, 60 * MIN));
        assert!(!must(None, 1_000 * MIN));
        // Unless what was promised is what is promised of one read every half minute, and nobody
        // renews it.
        let there = status();
        let must = |every, now| must_write(Some(&there), &checked, every, Some(0), now);
        assert!(!must(hourly, keep_wait(Some(30 * S))));
        assert!(must(hourly, 2 * keep_wait(Some(30 * S))));
        assert!(!must(None, 1_000 * MIN));
        // And one whose status promises nothing, by whoever read it `--once`, at the next check.
        let there = Status {
            expect_by_unix_ms: None,
            ..status()
        };
        assert!(must_write(Some(&there), &checked, every, Some(0), 1));
        assert!(!must_write(Some(&there), &checked, None, Some(0), 1));
    }

    fn file(n: u64) -> SnapshotFile {
        SnapshotFile::new(
            n,
            Digest::from_hex("0123456789abcdef0123456789abcdef").unwrap(),
        )
    }

    fn listed(name: impl ToString, modified_unix_ms: u64) -> Listed {
        Listed {
            name: name.to_string(),
            bytes: 9,
            modified_unix_ms,
            etag: String::new(),
        }
    }

    #[test]
    fn a_snapshot_is_deleted_ten_minutes_after_another_took_its_place() {
        let listing = |after: u64| {
            [
                listed(file(1), 0),
                listed(file(2), 100 * MIN),
                listed("status.json", 100 * MIN + after),
            ]
        };
        // An hour and more old when it was superseded, and a reader may be about to fetch it.
        assert_eq!(superseded(&listing(5 * S), &file(2), None), []);
        assert_eq!(superseded(&listing(10 * MIN - 1), &file(2), None), []);
        assert_eq!(superseded(&listing(10 * MIN), &file(2), None), [file(1)]);
        // The same, told by the heartbeat and not by a status that has not been written since.
        assert_eq!(
            superseded(&listing(5 * S), &file(2), Some(110 * MIN)),
            [file(1)]
        );
    }

    #[test]
    fn neither_the_file_a_status_names_nor_the_newest_there_is_ever_deleted() {
        // Put, and its status not written yet; or never to be, its worker having died.
        let listing = [
            listed(file(1), 0),
            listed(file(2), 20 * MIN),
            listed(file(3), 40 * MIN),
            listed("README.md", 0),
            listed("status.json", 90 * MIN),
        ];
        assert_eq!(superseded(&listing, &file(2), None), [file(1)]);
        // An old one named again, by a worker that was slow: it is what readers read.
        assert_eq!(superseded(&listing, &file(1), None), [file(2)]);
        // Named, and written after the listing was made: everything else is older than something
        // settled, but the newest is not.
        assert_eq!(superseded(&listing, &file(4), None), [file(1), file(2)]);
        assert_eq!(superseded(&[], &file(1), None), []);
    }

    #[test]
    fn a_file_cut_short_is_not_there() {
        let listing = [listed(file(1), 0)];
        assert!(is_there(&listing, &file(1), 9));
        assert!(!is_there(&listing, &file(1), 10));
        assert!(!is_there(&listing, &file(2), 9));
    }
}
