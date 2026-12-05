//! The ping deadline's ledger: which pings a connection has written that its client has not
//! answered yet, and when the first of them is overdue.
//!
//! **An answer proves how far a client has read, and nothing else a client sends does.** A
//! Pong echoes its Ping's payload, and a client can only echo a ping once it has read every
//! byte written before it — the stream is in order. A message from the client proves only that
//! it can write. So each ping carries a sequence number, and a Pong that echoes one answers it
//! and every ping before it; a Pong that echoes none — unsolicited, which RFC 6455 allows as a
//! one-way heartbeat, or a repeat — answers nothing. Beside the number goes a tag, its
//! HMAC-SHA256 under a key drawn per connection from the operating system's random source, and
//! an answer whose tag is not the number's answers nothing either. So a client that has stopped
//! reading cannot answer by counting, nor by arithmetic on a ping it did read: without the key,
//! the tag of the next ping is no function of this one's that it can compute, and the payload
//! has to be read to be echoed.
//!
//! **A ping is due within the timeout plus the time the [`SLOWEST_READER`] needs for every byte
//! written before it that the client had not shown it read.** It must read them all to reach
//! the ping, so a client reading a large frame over a slow link answers late and is given the
//! time — the same allowance the write deadline makes per frame, here made for the whole
//! stretch, because the backlog in front of a ping is exactly what delays its answer.
//!
//! **That allowance is fixed when the ping is written.** Pings written while the client is
//! still working through a large frame all wait behind it, so an answer to the first of them
//! says nothing about how long ago the rest could have been read. Re-timing them from that
//! answer would make every one of them overdue the moment the client caught up — the slow
//! reader dropped just as it reached the end. So each keeps its own deadline, and the earliest
//! is the one that counts: a ping written after an answer, owing nothing, can fall due before
//! older ones written behind a backlog.
//!
//! **A ping is also a read receipt.** The same proof answers a second question: has the client
//! read the refresh it was sent? A connection writes a [`Pings::receipt`] after the frames a
//! refresh sends, and takes no further refresh until it is answered — so new data that lands
//! meanwhile waits, merged, rather than piling up behind a client that is not reading. A receipt
//! is kept even when there is no deadline, since a connection that never asked a client to
//! answer pings still needs to know when it has read.
//!
//! **With no deadline, a receipt is waited on for [`RECEIPT_PATIENCE`], not for ever.** Nothing
//! drops a client that never answers then, so a receipt it never answered would hold its
//! refreshes back for the life of the connection. Past the patience the next refresh goes out
//! anyway: a client that is not reading is sent at most one an interval, and one that reads
//! slowly is not left on stale rows. Heartbeats written with no deadline are not kept, but an
//! answer to any ping this connection wrote answers every ping before it, kept or not — so a
//! client that answers only some of them, as RFC 6455 lets it, answers the receipt with any one
//! written after it. The ledger stays bounded either way: with no deadline, one receipt.

use std::collections::VecDeque;
use std::time::Duration;

use axum::extract::ws::Message;
use ring::hmac;
use ring::rand::SystemRandom;
use tokio::time::Instant;

use crate::SLOWEST_READER;

/// How long a read receipt holds a connection's refreshes back when there is no ping deadline to
/// drop a client that never answers it. See the module docs.
pub(crate) const RECEIPT_PATIENCE: Duration = Duration::from_secs(30);

/// The pings a connection has written and its client has not yet answered.
#[derive(Debug)]
pub(crate) struct Pings {
    /// The ping deadline. `None` keeps no ledger at all, so nothing is ever due.
    timeout: Option<Duration>,
    /// The key each sequence number's tag is a MAC under, so a payload cannot be guessed — from
    /// nothing, or from an earlier one.
    key: hmac::Key,
    /// The sequence number the next ping carries.
    next: u64,
    /// One past the newest ping written: an echo of a sequence number below it answers that
    /// ping, kept or not, and one at or above it — a ping made and never written — answers
    /// nothing.
    written: u64,
    /// What the client has shown it read: the data bytes written before the last ping it
    /// answered.
    read: u64,
    /// Written and unanswered, oldest first.
    waiting: VecDeque<Waiting>,
}

/// One unanswered ping.
#[derive(Debug)]
struct Waiting {
    seq: u64,
    /// The connection's data bytes written before it: what answering it proves was read.
    through: u64,
    /// When it is overdue, and the allowance that puts it there. `None` for a receipt written
    /// with no deadline: awaited, never overdue.
    due: Option<(Instant, Duration)>,
    /// Written as a read receipt — see the module docs.
    receipt: bool,
    /// For a receipt with no deadline, when it stops holding refreshes back.
    patience: Option<Instant>,
}

impl Pings {
    pub(crate) fn new(timeout: Option<Duration>) -> Pings {
        Pings {
            timeout,
            // A vetted MAC under a fresh key, rather than std's hasher, whose algorithm is not a
            // documented guarantee. The system's random source failing is not something a
            // connection can carry on from.
            key: hmac::Key::generate(hmac::HMAC_SHA256, &SystemRandom::new())
                .expect("the operating system's random source"),
            next: 0,
            written: 0,
            read: 0,
            waiting: VecDeque::new(),
        }
    }

    /// The next ping to write, and the sequence number its answer will echo.
    pub(crate) fn ping(&mut self) -> (u64, Message) {
        let seq = self.next;
        self.next += 1;
        let number = seq.to_be_bytes();
        let tag = hmac::sign(&self.key, &number);
        let payload = [&number[..], tag.as_ref()].concat();
        (seq, Message::Ping(payload.into()))
    }

    /// Ping `seq` was written at `at`, when the connection had written `through` bytes of data.
    pub(crate) fn sent(&mut self, seq: u64, at: Instant, through: u64) {
        self.written = self.written.max(seq + 1);
        let Some(due) = self.deadline(at, through) else {
            return;
        };
        self.waiting.push_back(Waiting {
            seq,
            through,
            due: Some(due),
            receipt: false,
            patience: None,
        });
    }

    /// Ping `seq` was written at `at` as a read receipt for everything before it, `through`
    /// bytes of data. Kept until answered, with the ordinary deadline when there is one and none
    /// when there is not.
    pub(crate) fn receipt_sent(&mut self, seq: u64, at: Instant, through: u64) {
        self.written = self.written.max(seq + 1);
        // A refresh goes out only once no receipt holds them back, so any still kept here has
        // run out of patience: it goes, and the ledger keeps one receipt at most.
        self.lapse(at);
        let due = self.deadline(at, through);
        self.waiting.push_back(Waiting {
            seq,
            through,
            due,
            receipt: true,
            patience: match due {
                Some(_) => None,
                None => Some(at.checked_add(RECEIPT_PATIENCE).unwrap_or(at)),
            },
        });
    }

    /// Whether a read receipt is holding refreshes back at `now`: the client has not yet shown
    /// it read the last refresh it was sent, and, with no deadline, its patience has not run out.
    pub(crate) fn awaiting_receipt(&self, now: Instant) -> bool {
        self.waiting
            .iter()
            .any(|w| w.receipt && w.patience.is_none_or(|until| until > now))
    }

    /// When a receipt with no deadline stops holding refreshes back, if one is waiting.
    pub(crate) fn patience(&self) -> Option<Instant> {
        self.waiting.iter().filter_map(|w| w.patience).min()
    }

    /// Forget receipts whose patience has run out at `now`, and the heartbeat kept beside them:
    /// what is left is only what a deadline still waits on.
    pub(crate) fn lapse(&mut self, now: Instant) {
        if self.awaiting_receipt(now) {
            return;
        }
        self.waiting.retain(|w| w.due.is_some());
    }

    /// When a ping written at `at`, behind `through` bytes, is overdue, and the allowance that
    /// puts it there — `None` with no deadline.
    fn deadline(&self, at: Instant, through: u64) -> Option<(Instant, Duration)> {
        let timeout = self.timeout?;
        let owed = through.saturating_sub(self.read);
        let allowed =
            timeout.saturating_add(Duration::from_secs_f64(owed as f64 / SLOWEST_READER as f64));
        // Saturating, and a deadline past the end of time is never — nothing to wait for, so
        // nothing kept: a timeout of `Duration::MAX` is a natural way to spell "off", and must
        // neither panic every connection nor grow a ledger nobody can reach the end of.
        at.checked_add(allowed).map(|due| (due, allowed))
    }

    /// A Pong arrived carrying `payload`. It answers the ping it echoes and every one before
    /// it, which the client read first; one that echoes no unanswered ping changes nothing.
    /// Whether it answered anything.
    pub(crate) fn answered(&mut self, payload: &[u8]) -> bool {
        let Some((number, tag)) = payload.split_first_chunk::<8>() else {
            return false;
        };
        // In constant time, so how long a wrong answer takes says nothing about the right one.
        if hmac::verify(&self.key, number, tag).is_err() {
            return false;
        }
        let seq = u64::from_be_bytes(*number);
        // Only a ping this connection wrote is an answer. One it did not keep — a heartbeat with
        // no deadline — still answers every ping before it: the client read them first.
        if seq >= self.written {
            return false;
        }
        let answered = self.waiting.iter().take_while(|w| w.seq <= seq).count();
        let Some(last) = answered.checked_sub(1) else {
            return false;
        };
        self.read = self.read.max(self.waiting[last].through);
        self.waiting.drain(..answered);
        true
    }

    /// When the first unanswered ping falls overdue, and the allowance it was given — or `None`
    /// when nothing is waiting, there is no deadline, or every deadline is too far off to name.
    pub(crate) fn due(&self) -> Option<(Instant, Duration)> {
        self.waiting
            .iter()
            .filter_map(|w| w.due)
            .min_by_key(|&(at, _)| at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(message: &Message) -> Vec<u8> {
        match message {
            Message::Ping(bytes) => bytes.to_vec(),
            other => panic!("not a ping: {other:?}"),
        }
    }

    #[test]
    fn a_ping_is_due_after_the_timeout_and_the_time_a_slow_link_needs_for_what_came_before_it() {
        let timeout = Duration::from_secs(30);
        let mut pings = Pings::new(Some(timeout));
        let start = Instant::now();

        // Nothing written, nothing due.
        assert_eq!(pings.due(), None);

        // A ping behind one second's worth of data at the slowest reader: one second more.
        let (seq, _) = pings.ping();
        pings.sent(seq, start, SLOWEST_READER);
        assert_eq!(
            pings.due(),
            Some((
                start + timeout + Duration::from_secs(1),
                timeout + Duration::from_secs(1)
            ))
        );
    }

    #[test]
    fn an_answer_proves_what_was_read_and_only_the_bytes_after_it_are_owed() {
        let timeout = Duration::from_secs(30);
        let mut pings = Pings::new(Some(timeout));
        let start = Instant::now();

        let (first, ping) = pings.ping();
        pings.sent(first, start, 10 * SLOWEST_READER);
        pings.answered(&payload(&ping));
        assert_eq!(pings.due(), None, "an answered ping is not waited on");

        // Ten seconds' worth was read before the first answer; only what came after it is owed.
        let (second, _) = pings.ping();
        let later = start + Duration::from_secs(25);
        pings.sent(second, later, 12 * SLOWEST_READER);
        assert_eq!(
            pings.due(),
            Some((
                later + timeout + Duration::from_secs(2),
                timeout + Duration::from_secs(2)
            ))
        );
    }

    #[test]
    fn a_ping_written_behind_a_backlog_keeps_its_time_when_an_earlier_one_is_answered() {
        // Two pings written behind the same large frame, a tenth of a second apart, then the
        // client reaches the first and answers it. The second is right behind it in the stream
        // and owes nothing more — but it was written long ago, and re-timing it from the bytes
        // after the answer would make it overdue on the spot.
        let timeout = Duration::from_secs(30);
        let mut pings = Pings::new(Some(timeout));
        let start = Instant::now();
        let frame = 100 * SLOWEST_READER;
        let backlog = timeout + Duration::from_secs(100);

        let (first, ping) = pings.ping();
        pings.sent(first, start, frame);
        let (second, _) = pings.ping();
        let then = start + Duration::from_millis(100);
        pings.sent(second, then, frame);
        pings.answered(&payload(&ping));
        assert_eq!(pings.due(), Some((then + backlog, backlog)));

        // A ping written after the answer owes nothing, and falls due first.
        let (third, _) = pings.ping();
        let caught_up = start + Duration::from_secs(5);
        pings.sent(third, caught_up, frame);
        assert_eq!(pings.due(), Some((caught_up + timeout, timeout)));
    }

    #[test]
    fn an_answer_to_a_later_ping_answers_the_earlier_ones() {
        // RFC 6455 lets a client answer only the most recent of several pings it read at once.
        let mut pings = Pings::new(Some(Duration::from_secs(30)));
        let start = Instant::now();
        let mut last = Vec::new();
        for i in 0..3 {
            let (seq, ping) = pings.ping();
            pings.sent(seq, start + Duration::from_secs(i), 100 * i);
            last = payload(&ping);
        }
        pings.answered(&last);
        assert_eq!(pings.due(), None, "the third answer covers all three");
    }

    #[test]
    fn a_pong_that_echoes_no_unanswered_ping_answers_nothing() {
        // An unsolicited Pong — a one-way heartbeat, which the RFC allows — or a repeat says
        // nothing about what the client has read, so a client that has stopped reading cannot
        // keep its connection by sending them.
        let mut pings = Pings::new(Some(Duration::from_secs(30)));
        let start = Instant::now();
        let (seq, ping) = pings.ping();
        pings.sent(seq, start, 0);
        let due = pings.due();

        // The next ping's payload, never written: an echo of it proves nothing either.
        let (_, unsent) = pings.ping();
        for forged in [&[][..], b"keepalive", &seq.to_be_bytes(), &payload(&unsent)] {
            assert!(!pings.answered(forged), "{forged:?} answered a ping");
        }
        assert_eq!(
            pings.due(),
            due,
            "an echo of nothing we sent moved the deadline"
        );

        assert!(pings.answered(&payload(&ping)));
        assert!(!pings.answered(&payload(&ping)), "a repeat answered again");
        assert_eq!(pings.due(), None);
    }

    #[test]
    fn a_client_cannot_answer_by_counting() {
        // A client that has stopped reading knows the protocol and can count, so a payload that
        // is just the sequence number could be echoed without being read. Two ledgers' first
        // pings differ, and neither is the bare number.
        let (mut one, mut two) = (Pings::new(None), Pings::new(None));
        let (first, ping) = one.ping();
        let (_, other) = two.ping();
        assert_ne!(payload(&ping), payload(&other));
        assert_ne!(payload(&ping), first.to_be_bytes().to_vec());
    }

    /// Nor by arithmetic on a ping it did read: the next ping's number is the last one's plus
    /// one, but its tag is not anything the client can work out from the last one's.
    #[test]
    fn a_client_that_read_one_ping_cannot_answer_the_next() {
        let start = Instant::now();
        let mut pings = Pings::new(Some(Duration::from_secs(30)));
        let (seq, read) = pings.ping();
        pings.sent(seq, start, 0);
        let (later, unread) = pings.ping();
        pings.sent(later, start, 100);
        let seen = payload(&read);
        let (number, tag) = seen.split_at(8);
        let next = (u64::from_be_bytes(number.try_into().unwrap()) + 1).to_be_bytes();
        let mut tag_flipped = tag.to_vec();
        *tag_flipped.last_mut().unwrap() ^= 1;
        for forged in [
            [&next[..], tag].concat(),
            [&next[..], &tag_flipped[..]].concat(),
            [&next[..], &tag[..8]].concat(),
            next.to_vec(),
        ] {
            assert!(
                !pings.answered(&forged),
                "{forged:?} answered the unread ping"
            );
        }
        assert_eq!(pings.waiting.len(), 2, "a forgery answered something");
        // The real ones answer, in order.
        assert!(pings.answered(&seen));
        assert!(pings.answered(&payload(&unread)));
        assert!(pings.waiting.is_empty());
    }

    #[test]
    fn with_no_deadline_nothing_is_kept_and_nothing_is_ever_due() {
        let mut pings = Pings::new(None);
        for i in 0..1_000 {
            let (seq, _) = pings.ping();
            pings.sent(seq, Instant::now(), i);
        }
        assert!(pings.waiting.is_empty(), "a ledger nobody reads grew");
        assert_eq!(pings.due(), None);
    }

    #[test]
    fn a_deadline_too_far_off_to_name_is_never_rather_than_a_panic() {
        let mut pings = Pings::new(Some(Duration::MAX));
        for i in 0..1_000 {
            let (seq, _) = pings.ping();
            pings.sent(seq, Instant::now(), u64::MAX - i);
        }
        assert_eq!(pings.due(), None);
        assert!(
            pings.waiting.is_empty(),
            "kept pings nobody could ever be late for"
        );
    }

    /// A read receipt is awaited until the client answers it or anything written after it —
    /// with no deadline when there is none, and the ordinary one when there is.
    #[test]
    fn a_read_receipt_is_awaited_until_the_client_reads_past_it() {
        let start = Instant::now();
        let mut off = Pings::new(None);
        let (seq, receipt) = off.ping();
        off.receipt_sent(seq, start, 1_000);
        assert!(off.awaiting_receipt(start));
        assert_eq!(off.due(), None, "with no deadline, nothing is ever overdue");
        assert!(off.answered(&payload(&receipt)));
        assert!(!off.awaiting_receipt(start));

        let timeout = Duration::from_secs(30);
        let mut on = Pings::new(Some(timeout));
        let (seq, _receipt) = on.ping();
        on.receipt_sent(seq, start, 0);
        assert_eq!(on.due(), Some((start + timeout, timeout)));
        // A later ping answered means the receipt before it was read too.
        let (later, heartbeat) = on.ping();
        on.sent(later, start, 0);
        assert!(on.answered(&payload(&heartbeat)));
        assert!(!on.awaiting_receipt(start));
        assert_eq!(on.due(), None);
        // With a deadline, the deadline is what ends the wait: no patience runs out first.
        let (seq, _receipt) = on.ping();
        on.receipt_sent(seq, start, 0);
        assert_eq!(on.patience(), None);
        assert!(on.awaiting_receipt(start + RECEIPT_PATIENCE * 10));
    }

    /// With no deadline, nothing drops a client that never answers, so a receipt it never
    /// answers stops holding its refreshes back once its patience is up — and the ledger is
    /// emptied of it rather than growing a receipt a refresh.
    #[test]
    fn with_no_deadline_a_receipt_holds_refreshes_back_only_so_long() {
        let start = Instant::now();
        let mut off = Pings::new(None);
        for round in 0..3u32 {
            let at = start + RECEIPT_PATIENCE * round;
            let (seq, _receipt) = off.ping();
            off.receipt_sent(seq, at, 0);
            assert_eq!(off.patience(), Some(at + RECEIPT_PATIENCE));
            assert!(off.awaiting_receipt(at + RECEIPT_PATIENCE - Duration::from_millis(1)));
            assert!(!off.awaiting_receipt(at + RECEIPT_PATIENCE));
            off.lapse(at + RECEIPT_PATIENCE);
            assert!(off.waiting.is_empty(), "round {round}: {:?}", off.waiting);
        }

        // And with nobody calling `lapse` at all — a connection busy elsewhere when patience ran
        // out — the next receipt takes the place of the last rather than piling up beside it.
        let mut busy = Pings::new(None);
        for round in 0..5u32 {
            let at = start + RECEIPT_PATIENCE * round;
            let (seq, _receipt) = busy.ping();
            busy.receipt_sent(seq, at, 0);
            assert_eq!(busy.waiting.len(), 1, "round {round}: {:?}", busy.waiting);
        }
    }

    /// RFC 6455 lets a client answer only some of the pings it has read. With no deadline the
    /// heartbeats are not kept, yet an answer to any one written after a receipt answers it —
    /// the newest, or an older one answered after a newer was written.
    #[test]
    fn with_no_deadline_an_answer_to_any_later_heartbeat_answers_the_receipt() {
        let start = Instant::now();
        for answer in ["newest", "older"] {
            let mut off = Pings::new(None);
            // No receipt waiting: a heartbeat is not kept.
            let (seq, _) = off.ping();
            off.sent(seq, start, 0);
            assert!(off.waiting.is_empty());

            let (seq, _receipt) = off.ping();
            off.receipt_sent(seq, start, 10);
            let heartbeats: Vec<Message> = (0..5)
                .map(|_| {
                    let (seq, heartbeat) = off.ping();
                    off.sent(seq, start, 10);
                    heartbeat
                })
                .collect();
            assert_eq!(
                off.waiting.len(),
                1,
                "only the receipt is kept: {:?}",
                off.waiting
            );
            let echoed = match answer {
                "newest" => heartbeats.last().unwrap(),
                _ => &heartbeats[0],
            };
            assert!(off.answered(&payload(echoed)), "{answer}");
            assert!(!off.awaiting_receipt(start), "{answer}");
            assert!(off.waiting.is_empty(), "{answer}");
        }
    }
}
