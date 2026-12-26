//! Something a workload is given for a while — a key, a token — held until shortly before it
//! expires and found again then, by one request at a time.
//!
//! The others go on with what is held while that is good, and wait only when there is nothing. A
//! failure is remembered for [`RETRY_AFTER`], so a metadata service that is down is asked every ten
//! seconds and not once a request; while the old one lasts, it is not an error at all.

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

/// How long before it expires something held is found again. AWS has new credentials ready by
/// then, and so has a metadata server a new token.
const REFRESH_BEFORE: Duration = Duration::from_secs(5 * 60);

/// How long a failure is remembered before the same question is asked again.
pub(super) const RETRY_AFTER: Duration = Duration::from_secs(10);

/// What a request that failed for want of credentials reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Failure {
    pub kind: Kind,
    pub why: String,
}

/// Whether asking again could help, as the three kinds of
/// [`SourceError`](crate::SourceError) a source reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// Nothing answered, or it said "not now".
    Later,
    /// It answered, and said no.
    Refused,
    /// What this process was given cannot work.
    Misconfigured,
}

/// What was given, and when it stops being any use.
pub(super) struct Held<T> {
    pub what: T,
    pub until: SystemTime,
}

impl<T> Held<T> {
    /// Whether it is good for longer than `margin` from now.
    pub(super) fn outlasts(&self, margin: Duration) -> bool {
        self.until
            .duration_since(SystemTime::now())
            .is_ok_and(|left| left > margin)
    }
}

pub(super) struct State<T> {
    pub held: Option<Held<T>>,
    /// The last refresh's failure, when it failed.
    pub failed: Option<Failure>,
    /// Not before this is a refresh tried again: set when one failed, or gave what is due
    /// for another already.
    pub again: Option<Instant>,
    pub refreshing: bool,
}

/// A refresh under way. Dropped, it is over — also when the thread doing it panicked, or
/// everybody waiting for it would wait for good.
struct Refreshing<'a, T>(&'a Kept<T>);

impl<T> Drop for Refreshing<'_, T> {
    fn drop(&mut self) {
        self.0.state().refreshing = false;
        self.0.refreshed.notify_all();
    }
}

/// One such thing. See the module's documentation.
pub(super) struct Kept<T> {
    pub(super) retry_after: Duration,
    state: Mutex<State<T>>,
    /// Signalled when a refresh ends, however it ends.
    refreshed: Condvar,
}

impl<T> Kept<T> {
    /// Nothing yet, and a failure to find it remembered for `retry_after`.
    pub(super) fn retrying_after(retry_after: Duration) -> Kept<T> {
        Kept {
            retry_after,
            state: Mutex::new(State {
                held: None,
                failed: None,
                again: None,
                refreshing: false,
            }),
            refreshed: Condvar::new(),
        }
    }

    pub(super) fn state(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T: Clone> Kept<T> {
    /// What is held, or what `find` finds when it is time to look.
    pub(super) fn get(
        &self,
        find: impl FnOnce() -> Result<Held<T>, Failure>,
    ) -> Result<T, Failure> {
        let mut state = self.state();
        loop {
            let resting = state.again.is_some_and(|at| Instant::now() < at);
            match &state.held {
                Some(held) if held.outlasts(REFRESH_BEFORE) => return Ok(held.what.clone()),
                // Due for a refresh and good until it is done.
                Some(held) if (state.refreshing || resting) && held.outlasts(Duration::ZERO) => {
                    return Ok(held.what.clone())
                }
                _ => {}
            }
            if state.refreshing {
                state = self
                    .refreshed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            match &state.failed {
                Some(failure) if resting => return Err(failure.clone()),
                _ => break,
            }
        }
        state.refreshing = true;
        drop(state);
        let refreshing = Refreshing(self);
        let found = find();
        let answer = self.keep(found);
        drop(refreshing);
        answer
    }

    /// Record what a refresh found, and what the request that made it goes on with.
    fn keep(&self, found: Result<Held<T>, Failure>) -> Result<T, Failure> {
        let mut state = self.state();
        match found {
            Ok(held) => {
                let what = held.what.clone();
                // Handed out this close to its end it is used, and not asked about again by every
                // request until then.
                state.again =
                    (!held.outlasts(REFRESH_BEFORE)).then(|| Instant::now() + self.retry_after);
                state.failed = None;
                state.held = Some(held);
                Ok(what)
            }
            Err(failure) => {
                state.again = Some(Instant::now() + self.retry_after);
                state.failed = Some(failure.clone());
                match &state.held {
                    Some(held) if held.outlasts(Duration::ZERO) => Ok(held.what.clone()),
                    _ => Err(failure),
                }
            }
        }
    }
}
