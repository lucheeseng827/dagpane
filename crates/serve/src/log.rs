//! What a running server says on stdout and stderr, and nothing that depends on being heard.
//!
//! `println!` and `eprintln!` make whoever has something to say depend on whoever reads it, twice.
//!
//! **They panic when the write fails**, and it fails when whatever read the output has gone, when
//! the disk the log is on is full, and when the terminal it was started from was closed. The panic
//! lands in the task that had something to say. In a refresh schedule that ended the schedule while
//! the process, the page and `/metrics` all went on looking healthy, so the rows on a screen
//! stopped moving for good and nothing said so.
//!
//! **They wait while nobody reads.** A log driver that has lost its server stops reading and keeps
//! the pipe open, so the pipe fills and the next line waits for as long as that lasts, on a thread
//! that serves requests, with stdout locked. Every other thread with something to say then waits
//! for that lock, until none is left: no page, no probe answered, and no stopping when asked to.
//!
//! So a line is written by a thread that does nothing else, one for each stream. Whoever says it
//! waits a moment to see it written, so that what a process says last is there when it exits; and
//! while the stream is stuck nobody waits, and what does not fit in the queue is lost and counted.
//!
//! Anybody who can reach the server can fill that queue, with requests it refuses. A line that is
//! the record of something done is therefore given room there that no other line can take.
//!
//! A panic would wait like any other line. The hook a process starts with writes to stderr itself,
//! and the thread that panicked does not unwind until it has, so whoever waits for that thread
//! waits for the reader too: see [`log_panics`].

use std::backtrace::Backtrace;
use std::fmt::Arguments;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// How long a line is waited for before its stream counts as stuck. A write to a pipe or a file
/// takes microseconds; this is what the first ones to find it stuck pay, once.
const PATIENCE: Duration = Duration::from_millis(250);

/// The same for a line the process ends after. Nothing writes it later, and it says why; and a
/// container that is short of CPU may take longer than [`PATIENCE`] to run the writer at all.
const LAST_PATIENCE: Duration = Duration::from_secs(5);

/// Lines kept for a stream that is stuck, to be written if it comes back; and as many again for
/// the records among them.
const KEPT: usize = 1024;

struct Line {
    text: String,
    written: SyncSender<()>,
}

/// What the sayers and the writer of one stream both see.
#[derive(Default)]
struct Shared {
    /// Said and not written yet.
    pending: AtomicUsize,
    /// A line was not written in time, and the ones after it have not all been written since.
    stuck: AtomicBool,
    /// Lines that did not fit.
    lost: AtomicU64,
}

/// One stream and the thread that writes it.
struct Stream {
    lines: SyncSender<Line>,
    shared: Arc<Shared>,
    /// How many may wait before a line that is no record is lost: [`KEPT`], outside a test.
    kept: usize,
    /// How long a line is waited for: [`PATIENCE`], outside a test.
    patience: Duration,
}

impl Stream {
    /// `None` when there is no thread to be had for it.
    fn to(sink: impl Write + Send + 'static, kept: usize, patience: Duration) -> Option<Stream> {
        let (lines, said) = sync_channel(2 * kept);
        let shared = Arc::new(Shared::default());
        let theirs = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("dagpane-log".to_string())
            .spawn(move || write_all(sink, &said, &theirs))
            .ok()?;
        Some(Stream {
            lines,
            shared,
            kept,
            patience,
        })
    }

    fn say(&self, text: String) {
        // The line being written, and the ones kept behind it.
        self.say_among(text, self.kept + 1);
    }

    /// [`Stream::say`], for a line that no number of others is to have lost.
    fn record(&self, text: String) {
        // As many as the channel takes, which is what refuses one.
        self.say_among(text, usize::MAX);
    }

    /// [`Stream::queue`], and wait for the line unless one before it was waited for in vain.
    fn say_among(&self, text: String, most: usize) {
        if let Some(written) = self.queue(text, most) {
            if !self.shared.stuck.load(Ordering::SeqCst) {
                self.wait(&written, self.patience);
            }
        }
    }

    /// [`Stream::record`], for the line the process ends after. It is waited for whatever became of
    /// the ones before it, since they may only have been slow.
    fn last(&self, text: String) {
        if let Some(written) = self.queue(text, usize::MAX) {
            self.wait(&written, LAST_PATIENCE);
        }
    }

    fn wait(&self, written: &Receiver<()>, patience: Duration) {
        if written.recv_timeout(patience).is_err() {
            self.shared.stuck.store(true, Ordering::SeqCst);
        }
    }

    /// Have `text` written, and hear when it has been; or lose it, when `most` lines are waiting.
    fn queue(&self, text: String, most: usize) -> Option<Receiver<()>> {
        let (written, seen) = sync_channel(1);
        // Counted first, so that the writer never finds fewer than it has been given.
        let more = |pending: usize| (pending < most).then_some(pending + 1);
        let pending = &self.shared.pending;
        if pending
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, more)
            .is_err()
        {
            self.shared.lost.fetch_add(1, Ordering::SeqCst);
            return None;
        }
        if self.lines.try_send(Line { text, written }).is_err() {
            self.shared.pending.fetch_sub(1, Ordering::SeqCst);
            self.shared.lost.fetch_add(1, Ordering::SeqCst);
            return None;
        }
        Some(seen)
    }
}

/// Write what is said until nobody is left to say anything. A write that fails is a line lost.
fn write_all(mut sink: impl Write, said: &Receiver<Line>, shared: &Shared) {
    for line in said {
        let _ = writeln!(sink, "{}", line.text);
        if shared.pending.fetch_sub(1, Ordering::SeqCst) == 1 {
            let lost = shared.lost.swap(0, Ordering::SeqCst);
            if lost > 0 {
                let _ = writeln!(
                    sink,
                    "dagpane: {lost} line(s) before this one were lost: nothing was reading them"
                );
            }
            shared.stuck.store(false, Ordering::SeqCst);
        }
        let _ = line.written.try_send(());
    }
}

/// Write one line to stdout, or lose it.
pub(crate) fn out(line: Arguments<'_>) {
    static STDOUT: OnceLock<Option<Stream>> = OnceLock::new();
    match STDOUT.get_or_init(|| Stream::to(std::io::stdout(), KEPT, PATIENCE)) {
        Some(stream) => stream.say(line.to_string()),
        None => drop(writeln!(std::io::stdout(), "{line}")),
    }
}

/// Stderr's, for [`err`] and [`record`] alike: they are written in the order they were said.
fn stderr() -> Option<&'static Stream> {
    static STDERR: OnceLock<Option<Stream>> = OnceLock::new();
    STDERR
        .get_or_init(|| Stream::to(std::io::stderr(), KEPT, PATIENCE))
        .as_ref()
}

/// Write one line to stderr, or lose it.
pub(crate) fn err(line: Arguments<'_>) {
    match stderr() {
        Some(stream) => stream.say(line.to_string()),
        None => drop(writeln!(std::io::stderr(), "{line}")),
    }
}

/// [`err`], for the record of something done: other lines do not have it lost.
pub(crate) fn record(line: Arguments<'_>) {
    match stderr() {
        Some(stream) => stream.record(line.to_string()),
        None => drop(writeln!(std::io::stderr(), "{line}")),
    }
}

/// [`err`], for the line the process ends after.
pub(crate) fn last(line: Arguments<'_>) {
    match stderr() {
        Some(stream) => stream.last(line.to_string()),
        None => drop(writeln!(std::io::stderr(), "{line}")),
    }
}

/// Say every panic from now on as a server says its other lines, and as `program`'s.
///
/// For a process that serves, before it does anything else. Without it a thread that panics while
/// stderr is open and nobody reads it waits there, before it unwinds, for as long as that lasts:
/// the request it had is never answered, and the refresh it was making never ends and is never
/// made again, while the process goes on looking healthy. With it the thread waits a moment at
/// most, and the panic is then what it would have been: an error page, a refresh that failed.
///
/// `RUST_BACKTRACE` is read here, once: `1` adds a backtrace and `full` a longer one, both with the
/// frames of this hook in them.
///
/// A panic that may not unwind, such as one in a destructor during another, aborts the process.
/// Rust says so on stderr itself before it does, and that still waits for a reader.
pub fn log_panics(program: &'static str) {
    // Has its thread from now on: a panic may be for want of one.
    let _ = stderr();
    let backtrace = std::env::var_os("RUST_BACKTRACE").filter(|asked| asked != "0");
    std::panic::set_hook(Box::new(move |panic| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>");
        let mut said = format!("{program}: thread '{name}' {panic}");
        if let Some(asked) = &backtrace {
            let trace = Backtrace::force_capture();
            said.push_str("\nstack backtrace:\n");
            said.push_str(&match asked == "full" {
                true => format!("{trace:#}"),
                false => format!("{trace}"),
            });
        }
        // A panic there ends the process.
        match name {
            "main" => last(format_args!("{said}")),
            _ => err(format_args!("{said}")),
        }
    }));
}

/// `println!`, for a process that goes on when nobody can read it.
macro_rules! say {
    ($($line:tt)+) => { $crate::log::out(format_args!($($line)+)) };
}

/// `eprintln!`, for a process that goes on when nobody can read it.
macro_rules! warn {
    ($($line:tt)+) => { $crate::log::err(format_args!($($line)+)) };
}

#[cfg(test)]
mod tests {
    use std::sync::{Condvar, Mutex};
    use std::time::Instant;

    use super::*;

    /// Longer than a loaded machine takes to run a thread, for a stream that is not stuck.
    const LONG: Duration = Duration::from_secs(30);

    /// A sink that takes nothing until it is let go.
    #[derive(Clone, Default)]
    struct Pipe(Arc<(Mutex<Held>, Condvar)>);

    #[derive(Default)]
    struct Held {
        read: bool,
        text: Vec<u8>,
    }

    impl Pipe {
        fn read_from_now_on(&self) {
            self.0 .0.lock().unwrap().read = true;
            self.0 .1.notify_all();
        }

        fn text(&self) -> String {
            String::from_utf8(self.0 .0.lock().unwrap().text.clone()).unwrap()
        }
    }

    impl Write for Pipe {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let held = self.0 .0.lock().unwrap();
            let mut held = self.0 .1.wait_while(held, |held| !held.read).unwrap();
            held.text.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_line_is_written_by_the_time_it_has_been_said() {
        let pipe = Pipe::default();
        pipe.read_from_now_on();
        let stream = Stream::to(pipe.clone(), 4, LONG).unwrap();
        for i in 0..50 {
            stream.say(format!("line {i}"));
            assert!(pipe.text().ends_with(&format!("line {i}\n")));
        }
    }

    #[test]
    fn a_stream_nobody_reads_holds_up_one_line_and_says_what_it_lost_when_it_is_read_again() {
        let pipe = Pipe::default();
        let stream = Stream::to(pipe.clone(), 4, PATIENCE).unwrap();
        let started = Instant::now();
        for i in 0..100 {
            stream.say(format!("line {i}"));
        }
        // As many records as lines are kept, however many lines were lost before them.
        for i in 0..5 {
            stream.record(format!("record {i}"));
        }
        let took = started.elapsed();
        assert!(
            took >= PATIENCE,
            "{took:?}: the first line was not waited for"
        );
        assert!(
            took < PATIENCE * 20,
            "{took:?}: more than one line was waited for"
        );

        pipe.read_from_now_on();
        let since = Instant::now();
        while !pipe.text().contains("were lost") {
            assert!(since.elapsed() < Duration::from_secs(10), "{}", pipe.text());
            std::thread::sleep(Duration::from_millis(5));
        }
        // One being written, four kept, four records, and the rest counted.
        let text = pipe.text();
        assert!(
            text.starts_with(
                "line 0\nline 1\nline 2\nline 3\nline 4\n\
                 record 0\nrecord 1\nrecord 2\nrecord 3\ndagpane: 96 line(s)"
            ),
            "{text}"
        );
        // And what is said next is written.
        while stream.shared.stuck.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        stream.say("after".to_string());
        while !pipe.text().ends_with("after\n") {
            assert!(since.elapsed() < Duration::from_secs(10), "{}", pipe.text());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_last_line_is_waited_for_though_the_one_before_it_was_slow() {
        let pipe = Pipe::default();
        let stream = Stream::to(pipe.clone(), 4, Duration::from_millis(1)).unwrap();
        stream.say("slow".to_string());
        assert!(stream.shared.stuck.load(Ordering::SeqCst));
        let reader = pipe.clone();
        let read = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            reader.read_from_now_on();
        });
        stream.last("why".to_string());
        assert_eq!(pipe.text(), "slow\nwhy\n");
        read.join().unwrap();
    }

    #[test]
    fn a_stream_that_refuses_every_line_costs_nobody_anything() {
        struct Gone;
        impl Write for Gone {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let stream = Stream::to(Gone, 4, LONG).unwrap();
        let started = Instant::now();
        for _ in 0..100 {
            stream.say("unheard".to_string());
        }
        assert!(started.elapsed() < LONG);
    }
}
