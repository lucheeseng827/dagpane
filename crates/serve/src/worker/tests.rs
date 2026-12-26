//! Workers, over a store and origins that a test holds in its hand, and a clock it moves.
//!
//! Nothing here waits. A [`Process`] is an engine whose jobs are run where the test says, so a read
//! that hangs is one that is not run, a paused worker is one that is not asked, and an hour goes by
//! as fast as it can be counted. The loop that sleeps, and the listener, have tests of their own at
//! the end, on a real clock and for well under a second each.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use dagpane_app::csv;
use dagpane_app::manifest::SourceSpec;
use dagpane_app::snapshot::path::heartbeat;
use dagpane_app::snapshot::{
    decode, read_status, Expect, FailureKind, Got, Listed, Published, Put, SourceKey, Status,
    StoreDir, StoreError, StorePath,
};
use dagpane_app::source::published_source;
use dagpane_app::{BytesSource, FileFormat, Label, Loaded, Source, SourceError, Version};
use dagpane_core::frame::{Frame, FrameBuilder};
use dagpane_core::{ColumnType, Value};

use super::engine::{Engine, Line, Ticket};
use super::jobs::{Came, Common, Job};
use super::*;
use crate::metrics::exposition::Exposition;

const S: u64 = 1000;
const MIN: u64 = 60 * S;
const HOUR: u64 = 60 * MIN;

/// When every test begins: some time in 2026.
const START: u64 = 1_794_636_720_000;

// ── a store ───────────────────────────────────────────────────────────────────────────────

/// What a store does with a write.
enum Verdict {
    /// What it was asked.
    Go,
    /// It says that it has, and has not.
    Swallow,
    /// It says that it has, and will: at [`MemStore::land`].
    Late,
    Fail(StoreError),
}

type Fault = Arc<dyn Fn(&str, &str) -> Verdict + Send + Sync>;

struct Object {
    bytes: Vec<u8>,
    modified: u64,
    etag: String,
}

struct MemStore {
    /// The time by the store's own clock.
    now: Arc<AtomicU64>,
    objects: Mutex<BTreeMap<String, Object>>,
    conditional: AtomicBool,
    etags: AtomicU64,
    fault: Mutex<Option<Fault>>,
    late: Mutex<Vec<(String, Vec<u8>)>>,
    /// How many bytes it has room for, as a disk has: a file with nothing in it takes none.
    room: AtomicU64,
    /// Every write of a status, by its path, and when.
    status_writes: Mutex<Vec<(String, u64)>>,
}

impl fmt::Debug for MemStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MemStore")
    }
}

impl MemStore {
    fn ask(&self, op: &str, path: &str) -> Verdict {
        // Not under the lock: what a fault does may be to use the store.
        let fault = self.fault.lock().unwrap().clone();
        fault.map_or(Verdict::Go, |fault| fault(op, path))
    }

    fn write(&self, path: &str, bytes: &[u8]) -> String {
        let etag = format!("e{}", self.etags.fetch_add(1, Ordering::SeqCst));
        let now = self.now.load(Ordering::SeqCst);
        if path.ends_with("status.json") {
            self.status_writes.lock().unwrap().push((path.into(), now));
        }
        self.objects.lock().unwrap().insert(
            path.to_string(),
            Object {
                bytes: bytes.to_vec(),
                modified: now,
                etag: etag.clone(),
            },
        );
        etag
    }

    /// Have every write that was late arrive.
    fn land(&self) {
        for (path, bytes) in std::mem::take(&mut *self.late.lock().unwrap()) {
            self.write(&path, &bytes);
        }
    }

    fn names(&self, under: &str) -> Vec<String> {
        let objects = self.objects.lock().unwrap();
        objects
            .keys()
            .filter(|path| path.starts_with(under))
            .cloned()
            .collect()
    }

    fn empty(&self) {
        self.objects.lock().unwrap().clear();
    }
}

impl Store for MemStore {
    fn describe(&self) -> String {
        "the store of a test".to_string()
    }

    fn get(&self, path: &StorePath, _: u64) -> Result<Option<Got>, StoreError> {
        if let Verdict::Fail(e) = self.ask("get", path.as_str()) {
            return Err(e);
        }
        let objects = self.objects.lock().unwrap();
        Ok(objects.get(path.as_str()).map(|object| Got {
            bytes: object.bytes.clone(),
            etag: object.etag.clone(),
        }))
    }

    fn size(&self, path: &StorePath) -> Result<Option<u64>, StoreError> {
        match self.ask("size", path.as_str()) {
            Verdict::Fail(e) => return Err(e),
            Verdict::Swallow => return Ok(None),
            Verdict::Go | Verdict::Late => {}
        }
        let objects = self.objects.lock().unwrap();
        Ok(objects.get(path.as_str()).map(|o| o.bytes.len() as u64))
    }

    fn put(&self, path: &StorePath, bytes: &[u8], expect: Expect<'_>) -> Result<Put, StoreError> {
        let path = path.as_str();
        let verdict = self.ask("put", path);
        if let Verdict::Fail(e) = verdict {
            return Err(e);
        }
        // Beside what it is to replace, which goes when the new one is whole.
        let used: usize = {
            let objects = self.objects.lock().unwrap();
            objects.values().map(|object| object.bytes.len()).sum()
        };
        if !bytes.is_empty() && (used + bytes.len()) as u64 > self.room.load(Ordering::SeqCst) {
            return Err(full(path));
        }
        if self.conditional.load(Ordering::SeqCst) {
            let objects = self.objects.lock().unwrap();
            let there = objects.get(path).map(|object| object.etag.as_str());
            let holds = match expect {
                Expect::Any => true,
                Expect::Absent => there.is_none(),
                Expect::Tag(tag) => tag.is_empty() || there == Some(tag),
            };
            if !holds {
                return Ok(Put::Lost);
            }
        }
        let etag = match verdict {
            Verdict::Swallow => "swallowed".to_string(),
            Verdict::Late => {
                let late = (path.to_string(), bytes.to_vec());
                self.late.lock().unwrap().push(late);
                "late".to_string()
            }
            _ => self.write(path, bytes),
        };
        Ok(Put::Stored { etag })
    }

    fn delete(&self, path: &StorePath) -> Result<(), StoreError> {
        match self.ask("delete", path.as_str()) {
            Verdict::Fail(e) => return Err(e),
            Verdict::Swallow => return Ok(()),
            _ => {}
        }
        self.objects.lock().unwrap().remove(path.as_str());
        Ok(())
    }

    fn list(&self, dir: &StoreDir) -> Result<Vec<Listed>, StoreError> {
        if let Verdict::Fail(e) = self.ask("list", dir.as_str()) {
            return Err(e);
        }
        let objects = self.objects.lock().unwrap();
        Ok(objects
            .iter()
            .filter_map(|(path, object)| {
                Some(Listed {
                    name: path.strip_prefix(dir.as_str())?.to_string(),
                    bytes: object.bytes.len() as u64,
                    modified_unix_ms: object.modified,
                    etag: object.etag.clone(),
                })
            })
            .collect())
    }

    fn conditional_writes(&self) -> bool {
        self.conditional.load(Ordering::SeqCst)
    }
}

fn down() -> StoreError {
    StoreError::Unreachable {
        store: "the store of a test".into(),
        reason: "no route to it".into(),
    }
}

fn full(path: &str) -> StoreError {
    StoreError::Unreachable {
        store: "the store of a test".into(),
        reason: format!("writing `{path}`: No space left on device"),
    }
}

// ── an origin ─────────────────────────────────────────────────────────────────────────────

/// Something to do in the middle of a read.
type Meanwhile = Box<dyn FnOnce() + Send>;

struct Answer {
    csv: String,
    version: Option<u64>,
    label: Option<Label>,
    error: Option<String>,
    /// Done as the next read of the rows begins, and once they have been read.
    before: Option<Meanwhile>,
    after: Option<Meanwhile>,
}

/// Where a source's rows come from, counting how often it is asked.
struct Origin {
    from: Mutex<String>,
    answer: Mutex<Answer>,
    asked: AtomicU64,
    loaded: AtomicU64,
}

impl fmt::Debug for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Origin")
    }
}

impl Origin {
    fn new(name: &str) -> Origin {
        Origin {
            from: Mutex::new(format!("url https://origin.example/{name}")),
            answer: Mutex::new(Answer {
                csv: "id,amount\n1,10\n2,20\n".to_string(),
                version: Some(1),
                label: None,
                error: None,
                before: None,
                after: None,
            }),
            asked: AtomicU64::new(0),
            loaded: AtomicU64::new(0),
        }
    }

    fn set(&self, change: impl FnOnce(&mut Answer)) {
        change(&mut self.answer.lock().unwrap());
    }

    /// Other rows, and a version to go with them.
    fn moves_to(&self, amount: u64) {
        self.set(|answer| {
            answer.csv = format!("id,amount\n1,{amount}\n");
            answer.version = Some(1000 + amount);
        });
    }

    fn fails(&self, reason: Option<&str>) {
        self.set(|answer| answer.error = reason.map(str::to_string));
    }

    /// How many times it was asked anything of: every read asks once for the version.
    fn asked(&self) -> u64 {
        self.asked.load(Ordering::SeqCst)
    }

    fn loaded(&self) -> u64 {
        self.loaded.load(Ordering::SeqCst)
    }

    fn check(&self) -> Result<(), SourceError> {
        match &self.answer.lock().unwrap().error {
            None => Ok(()),
            Some(reason) if reason == "panic" => panic!("a fault in a source"),
            Some(reason) => Err(SourceError::Unreachable {
                source: self.describe(),
                reason: reason.clone(),
            }),
        }
    }
}

impl Source for Origin {
    fn describe(&self) -> String {
        self.from.lock().unwrap().clone()
    }

    fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
        unreachable!("a worker reads the rows")
    }

    fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
        self.loaded.fetch_add(1, Ordering::SeqCst);
        let before = self.answer.lock().unwrap().before.take();
        if let Some(meanwhile) = before {
            meanwhile();
        }
        self.check()?;
        let text = self.answer.lock().unwrap().csv.clone();
        let after = self.answer.lock().unwrap().after.take();
        if let Some(meanwhile) = after {
            meanwhile();
        }
        csv::parse_into(&text, into).map_err(|e| SourceError::Unreadable {
            source: self.describe(),
            reason: e.to_string(),
        })
    }

    fn load_labelled(&self, into: Box<dyn FrameBuilder>) -> Result<Loaded, SourceError> {
        let label = self.answer.lock().unwrap().label.clone();
        Ok(Loaded {
            frame: self.load(into)?,
            label,
        })
    }

    fn version(&self) -> Result<Version, SourceError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.check()?;
        match self.answer.lock().unwrap().version {
            // A version is only ever made by a source, so one is borrowed that has one per text.
            Some(n) => BytesSource::new("v", FileFormat::Csv, format!("v\n{n}\n")).version(),
            None => Ok(Version::unknowable()),
        }
    }
}

// ── a cluster ─────────────────────────────────────────────────────────────────────────────

/// A store, some origins, a directory of manifests, and what time it is.
struct World {
    now: Arc<AtomicU64>,
    store: Arc<MemStore>,
    origins: Arc<Mutex<BTreeMap<String, Arc<Origin>>>>,
    dir: tempfile::TempDir,
    workers: AtomicU64,
}

/// `[[source]]`s, each named and read every so many seconds, from a URL of its own.
fn manifest(sources: &[(&str, Option<u64>)]) -> String {
    let mut text = "[app]\ntitle = \"t\"\n".to_string();
    for (name, every) in sources {
        text += &format!(
            "[[source]]\nname = \"{name}\"\n\
             http = {{ url = \"https://origin.example/{name}\" }}\n"
        );
        if let Some(every) = every {
            text += &format!("refresh_secs = {every}\n");
        }
    }
    text
}

impl World {
    fn new() -> World {
        let now = Arc::new(AtomicU64::new(START));
        World {
            store: Arc::new(MemStore {
                now: Arc::clone(&now),
                objects: Mutex::default(),
                conditional: AtomicBool::new(true),
                etags: AtomicU64::new(1),
                fault: Mutex::default(),
                late: Mutex::default(),
                room: AtomicU64::new(u64::MAX),
                status_writes: Mutex::default(),
            }),
            now,
            origins: Arc::default(),
            dir: tempfile::tempdir().unwrap(),
            workers: AtomicU64::new(0),
        }
    }

    /// A manifest of these sources in a file of its own, `app.toml`.
    fn of(sources: &[(&str, Option<u64>)]) -> World {
        let world = World::new();
        world.write("app.toml", &manifest(sources));
        world
    }

    fn write(&self, name: &str, text: &str) -> PathBuf {
        let path = self.dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn origin(&self, name: &str) -> Arc<Origin> {
        let mut origins = self.origins.lock().unwrap();
        let origin = origins.entry(name.to_string());
        Arc::clone(origin.or_insert_with(|| Arc::new(Origin::new(name))))
    }

    /// What makes a worker of this world's: its store, its clock, and its origins by the names the
    /// sources have.
    fn options(&self, manifests: &[&str]) -> Options {
        let now = Arc::clone(&self.now);
        let origins = Arc::clone(&self.origins);
        let store: Arc<dyn Store> = Arc::clone(&self.store) as Arc<dyn Store>;
        let mut options = Options::new(manifests.iter().map(|m| self.path(m)), store, "0.0.0-test")
            .clock(Arc::new(move || now.load(Ordering::SeqCst)));
        options.make = Arc::new(move |spec: &SourceSpec, _| {
            let mut origins = origins.lock().unwrap();
            let origin = origins
                .entry(spec.name.clone())
                .or_insert_with(|| Arc::new(Origin::new(&spec.name)));
            SourceReader::over(spec, Arc::clone(origin) as Arc<dyn Source>)
        });
        options
    }

    fn worker(&self) -> Process {
        self.start(self.options(&["app.toml"]))
    }

    fn start(&self, options: Options) -> Process {
        let mut worker = Worker::open(options).unwrap();
        // A name that is the same in every run of a test, so that who holds what is too.
        let n = self.workers.fetch_add(1, Ordering::SeqCst) + 1;
        worker.rename(WorkerId::new("w", n));
        let clock = Arc::clone(&self.now);
        Process {
            worker,
            clock,
            lines: Vec::new(),
            running: Vec::new(),
        }
    }

    fn now(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }

    fn pass(&self, ms: u64) {
        self.now.fetch_add(ms, Ordering::SeqCst);
    }

    /// Let `ms` go by, second by second, with these workers doing whatever comes due.
    fn run(&self, workers: &mut [&mut Process], ms: u64) {
        let until = self.now() + ms;
        loop {
            for worker in workers.iter_mut() {
                worker.settle();
            }
            if self.now() >= until {
                return;
            }
            self.pass(S.min(until - self.now()));
        }
    }

    fn key(&self, source: &str) -> SourceKey {
        let text = manifest(&[(source, None)]);
        let manifest = dagpane_app::manifest::parse(&text).unwrap();
        dagpane_app::source::source_key(&manifest.source[0]).unwrap()
    }

    fn status(&self, source: &str) -> Option<Status> {
        read_status(&*self.store, &self.key(source)).unwrap().status
    }

    /// The snapshots there are of a source.
    fn files(&self, source: &str) -> Vec<String> {
        let mut files = self.store.names(self.key(source).dir().as_str());
        files.retain(|path| path.ends_with(".parquet"));
        files
    }

    /// The rows a reader is given: the file its status names, read whole, the second column of the
    /// first row.
    fn amount(&self, source: &str) -> Option<i64> {
        let snapshot = self.status(source)?.snapshot?;
        let path = self.key(source).snapshot(&snapshot.file);
        let got = self.store.get(&path, u64::MAX).unwrap()?;
        assert_eq!(got.bytes.len() as u64, snapshot.bytes);
        let into = dagpane_app::source_builder();
        let frame = decode(got.bytes, snapshot.rows, into).unwrap();
        assert_eq!(dagpane_core::frame::frame_digest(&*frame), snapshot.digest);
        match frame.value_at(0, 1) {
            Value::Int { v } => Some(v),
            other => panic!("{other:?} is no amount"),
        }
    }

    /// What a replica is told is wrong with `source`, whose manifest has it read this often.
    fn told(&self, source: &str, every: Option<u64>) -> Option<String> {
        let text = manifest(&[(source, every)]);
        let manifest = dagpane_app::manifest::parse(&text).unwrap();
        let store: Arc<dyn Store> = Arc::clone(&self.store) as Arc<dyn Store>;
        let now = Arc::clone(&self.now);
        let published =
            Published::new(store).with_clock(Arc::new(move || now.load(Ordering::SeqCst)));
        let reader = published_source(&manifest.source[0], &published).unwrap();
        reader.version().unwrap();
        Some(reader.upstream()?.failing?.error.to_string())
    }

    fn fault(&self, fault: impl Fn(&str, &str) -> Verdict + Send + Sync + 'static) {
        *self.store.fault.lock().unwrap() = Some(Arc::new(fault));
    }

    fn mend(&self) {
        *self.store.fault.lock().unwrap() = None;
    }

    /// How many times a status of `source` has been written since the last time this was asked.
    fn status_writes(&self, source: &str) -> usize {
        let path = self.key(source).status().to_string();
        let mut writes = self.store.status_writes.lock().unwrap();
        let before = writes.len();
        writes.retain(|(written, _)| *written != path);
        before - writes.len()
    }
}

/// A worker, and the jobs of it that have been started and not finished.
struct Process {
    worker: Worker,
    clock: Arc<AtomicU64>,
    lines: Vec<Line>,
    /// What a test has started and is holding up.
    running: Vec<(Ticket, Job)>,
}

impl Process {
    fn engine(&self) -> MutexGuard<'_, Engine> {
        self.worker.shared.lock()
    }

    fn common(&self) -> Common {
        self.engine().common().clone()
    }

    /// Everything that is due, started.
    fn due(&mut self) -> Vec<(Ticket, Job)> {
        let now = self.clock.load(Ordering::SeqCst);
        let jobs = self.engine().start(now);
        self.listen();
        jobs
    }

    fn listen(&mut self) {
        let mut lines = self.engine().lines();
        self.lines.append(&mut lines);
    }

    fn finish(&mut self, ticket: Ticket, came: Came) {
        let now = self.clock.load(Ordering::SeqCst);
        self.engine().finished(ticket, came, now);
        self.listen();
    }

    /// Do everything that is due, and everything that comes of it.
    fn settle(&mut self) {
        self.settle_but(|_| false);
    }

    /// The same, but for what `held_up` picks: that is started, and left in `running`.
    fn settle_but(&mut self, held_up: impl Fn(&Ticket) -> bool) {
        let common = self.common();
        for _ in 0..1000 {
            let jobs = self.due();
            if jobs.is_empty() {
                return;
            }
            for (ticket, job) in jobs {
                if held_up(&ticket) {
                    self.running.push((ticket, job));
                } else {
                    let came = job.run(&common);
                    self.finish(ticket, came);
                }
            }
        }
        panic!("it never comes to rest");
    }

    /// Run what was held up.
    fn catch_up(&mut self) {
        let common = self.common();
        for (ticket, job) in std::mem::take(&mut self.running) {
            let came = job.run(&common);
            self.finish(ticket, came);
        }
    }

    /// The sources it holds, by the first of their names.
    fn holds(&self) -> Vec<String> {
        let described = self.engine().describe();
        let sources = described["sources"].as_array().unwrap();
        sources
            .iter()
            .filter(|source| source["held"] == true)
            .map(|source| source["source"].as_str().unwrap().to_string())
            .collect()
    }

    /// What it has said since the last time this was asked: what went wrong, or all of it.
    fn troubles(&mut self) -> Vec<String> {
        let lines = std::mem::take(&mut self.lines);
        lines
            .into_iter()
            .filter_map(|line| match line {
                Line::Trouble(line) => Some(line),
                Line::Did(_) => None,
            })
            .collect()
    }

    fn page(&self) -> Exposition {
        let ready = self.engine().is_ready();
        Exposition::parse(&self.worker.metrics.render(ready))
    }

    fn is_ready(&self) -> bool {
        self.engine().is_ready()
    }

    /// As `kill -9` leaves it: its heartbeat where it was.
    fn kill(self) {}
}

fn is_pull(ticket: &Ticket) -> bool {
    matches!(ticket, Ticket::Pull { .. })
}

const HALF_MINUTE: Option<u64> = Some(30);

// ── a source and one worker ───────────────────────────────────────────────────────────────

#[test]
fn a_source_is_read_at_its_interval_and_published_when_it_has_changed() {
    let world = World::of(&[("orders", HALF_MINUTE)]);
    let mut worker = world.worker();
    worker.settle();
    let origin = world.origin("orders");
    assert_eq!(origin.loaded(), 1);
    let first = world.status("orders").unwrap();
    assert_eq!(first.source, "orders");
    assert_eq!(first.from, "url https://origin.example/orders");
    assert_eq!(first.dagpane, "0.0.0-test");
    assert_eq!(first.every_secs, Some(30));
    assert_eq!(first.checked(), Some(START));
    assert_eq!(first.expect_by_unix_ms, Some(START + 4 * MIN));
    assert_eq!(world.amount("orders"), Some(10));

    // Asked whether it has moved, and not read, for as long as it has not.
    world.run(&mut [&mut worker], 5 * MIN);
    assert_eq!((origin.asked(), origin.loaded()), (11, 1));
    assert_eq!(world.files("orders").len(), 1);
    let still = world.status("orders").unwrap();
    assert_eq!(still.snapshot, first.snapshot, "read when it was read");
    assert!(still.checked() > first.checked());

    origin.moves_to(77);
    world.run(&mut [&mut worker], 30 * S);
    assert_eq!(origin.loaded(), 2);
    assert_eq!(world.amount("orders"), Some(77));
    assert_eq!(
        world.files("orders").len(),
        2,
        "the old one is kept a while"
    );
}

#[test]
fn a_status_with_nothing_new_to_say_is_written_once_a_minute_and_not_at_every_check() {
    let world = World::of(&[("fast", Some(5)), ("slow", Some(600))]);
    let mut worker = world.worker();
    worker.settle();
    assert_eq!(world.status_writes("fast"), 1);
    assert_eq!(world.status_writes("slow"), 1);
    world.run(&mut [&mut worker], HOUR);
    let fast = world.status_writes("fast");
    assert!((55..=60).contains(&fast), "{fast}");
    let slow = world.status_writes("slow");
    assert!((5..=7).contains(&slow), "{slow}");
    // And a reader is never let believe that nobody is there.
    let status = world.status("slow").unwrap();
    assert!(status.expect_by_unix_ms.unwrap() > world.now() + 15 * MIN);
}

#[test]
fn a_source_that_cannot_say_whether_it_moved_is_read_whole_and_published_once() {
    let world = World::of(&[("orders", HALF_MINUTE)]);
    world.origin("orders").set(|answer| answer.version = None);
    let mut worker = world.worker();
    world.run(&mut [&mut worker], 5 * MIN);
    assert_eq!(world.origin("orders").loaded(), 11);
    assert_eq!(world.files("orders").len(), 1);
}

#[test]
fn the_same_rows_under_another_label_are_published_again() {
    let world = World::of(&[("orders", HALF_MINUTE)]);
    let mut worker = world.worker();
    worker.settle();
    let first = world.status("orders").unwrap().snapshot.unwrap();
    assert_eq!(first.label, None);
    let label = Label {
        table: Some("marts/orders".into()),
        version: Some("2".into()),
        ..Label::default()
    };
    let of_the_rows = label.clone();
    world.origin("orders").set(|answer| {
        answer.version = Some(2);
        answer.label = Some(of_the_rows);
    });
    world.run(&mut [&mut worker], 30 * S);
    let second = world.status("orders").unwrap().snapshot.unwrap();
    assert_eq!(second.label, Some(label));
    assert_eq!(second.digest, first.digest);
    assert_ne!(second.file, first.file);
}

#[test]
fn a_worker_that_starts_reads_every_source_whatever_the_last_one_knew() {
    let world = World::of(&[("orders", Some(600))]);
    let mut before = world.worker();
    before.settle();
    before.kill();
    world.pass(2 * MIN);
    let mut after = world.worker();
    after.settle();
    let origin = world.origin("orders");
    // Not yet: whoever had it read it two minutes ago, and it is read every ten.
    assert_eq!(origin.loaded(), 1);
    assert!(after.is_ready(), "with the rows of the last one");
    // Its version is the same, and that is not taken from another process.
    origin.set(|answer| answer.csv = "id,amount\n1,11\n".into());
    world.run(&mut [&mut after], 8 * MIN);
    assert_eq!(origin.loaded(), 2);
    assert_eq!(world.amount("orders"), Some(11));
}

#[test]
fn a_worker_whose_source_is_somewhere_else_than_the_last_ones_says_both() {
    let world = World::of(&[("orders", HALF_MINUTE)]);
    let mut before = world.worker();
    before.settle();
    before.kill();
    world.pass(MIN);
    *world.origin("orders").from.lock().unwrap() = "url https://elsewhere.example/orders".into();
    let mut after = world.worker();
    after.settle();
    let troubles = after.troubles();
    assert_eq!(troubles.len(), 1, "{troubles:?}");
    assert!(
        troubles[0].contains("https://origin.example/orders")
            && troubles[0].contains("https://elsewhere.example/orders"),
        "{troubles:?}"
    );
}

#[test]
fn a_source_that_fails_is_tried_less_and_less_often_and_spoken_of_once() {
    let world = World::of(&[("orders", HALF_MINUTE)]);
    let mut worker = world.worker();
    worker.settle();
    worker.troubles();
    let origin = world.origin("orders");
    origin.fails(Some("no route to host"));
    let good = world.status("orders").unwrap();
    let before = origin.asked();
    world.run(&mut [&mut worker], 20 * MIN);
    // After 30 s, and then 30, 60, 120, 240, 300, 300 apart.
    let tries = origin.asked() - before;
    assert_eq!(tries, 7);
    let status = world.status("orders").unwrap();
    let failing = status.failing.clone().unwrap();
    assert_eq!(failing.kind, FailureKind::Unreachable);
    assert_eq!(failing.reason, "no route to host");
    assert_eq!(failing.since_unix_ms, START + 30 * S, "the first of them");
    assert_eq!(status.snapshot, good.snapshot, "the rows there are stay");
    assert_eq!(status.checked(), good.checked());
    assert!(
        status.expect_by_unix_ms.unwrap() > world.now(),
        "it is there"
    );
    let troubles = worker.troubles();
    assert_eq!(troubles.len(), 1, "{troubles:?}");
    assert!(troubles[0].contains("app: orders — "), "{troubles:?}");
    assert!(troubles[0].contains("no route to host"), "{troubles:?}");
    assert!(
        troubles[0].contains("keep the rows of 2026-"),
        "{troubles:?}"
    );

    origin.fails(None);
    worker.lines.clear();
    world.run(&mut [&mut worker], 5 * MIN);
    assert_eq!(world.status("orders").unwrap().failing, None);
    let said = [Line::Did("dagpane: app: orders — can be read again".into())];
    assert_eq!(worker.lines, said);
}

#[test]
fn a_source_with_no_interval_is_tried_until_it_has_been_read_and_then_left() {
    let world = World::of(&[("orders", None)]);
    let origin = world.origin("orders");
    origin.fails(Some("not yet"));
    let mut worker = world.worker();
    worker.settle();
    let status = world.status("orders").unwrap();
    assert_eq!((status.snapshot, status.expect_by_unix_ms), (None, None));
    assert!(!worker.is_ready());
    world.run(&mut [&mut worker], 31 * S);
    assert_eq!(origin.asked(), 2);
    origin.fails(None);
    world.run(&mut [&mut worker], 2 * MIN);
    assert_eq!(origin.asked(), 3, "twice in vain, and once");
    assert!(worker.is_ready());
    let status = world.status("orders").unwrap();
    assert_eq!((status.failing, status.expect_by_unix_ms), (None, None));
    let (asked, _) = (origin.asked(), world.status_writes("orders"));
    world.run(&mut [&mut worker], 3 * HOUR);
    assert_eq!(origin.asked(), asked);
    assert_eq!(world.status_writes("orders"), 0);
}

/// The alert on a failing source is only for one that something goes on checking, and this one is:
/// it is tried again until it answers. Said to have no schedule, it would fail for as long as its
/// origin is down and nobody would be told, its readers least of all.
#[test]
fn a_source_with_no_interval_has_a_schedule_for_as_long_as_it_is_tried_again() {
    let world = World::of(&[("orders", None)]);
    let labels = [("app", "app"), ("source", "orders")];
    let stands = |worker: &Process| {
        let page = worker.page();
        (
            page.value("dagpane_source_failing", &labels),
            page.value("dagpane_source_scheduled", &labels),
        )
    };
    let mut first = world.worker();
    first.settle();
    assert_eq!(stands(&first), (0.0, 0.0), "read, and left");
    first.kill();

    // There are rows in the store, so nothing else says that anything is wrong.
    world.pass(MIN);
    world.origin("orders").fails(Some("down"));
    let mut worker = world.worker();
    worker.settle();
    assert!(worker.is_ready());
    assert_eq!(stands(&worker), (1.0, 1.0));
    world.run(&mut [&mut worker], 20 * MIN);
    assert_eq!(stands(&worker), (1.0, 1.0));

    world.origin("orders").fails(None);
    world.run(&mut [&mut worker], 6 * MIN);
    assert_eq!(stands(&worker), (0.0, 0.0));
}

// ── what is in the store ──────────────────────────────────────────────────────────────────

#[test]
fn everything_in_the_store_can_be_deleted_while_a_worker_runs() {
    let world = World::of(&[
        ("orders", HALF_MINUTE),
        ("daily", Some(86_400)),
        ("regions", None),
    ]);
    let mut worker = world.worker();
    worker.settle();
    let sources = ["orders", "daily", "regions"];
    let first = sources.map(|source| world.amount(source));
    assert_eq!(first, [Some(10); 3]);
    world.store.empty();
    world.run(&mut [&mut worker], 2 * MIN);
    assert_eq!(world.amount("orders"), Some(10), "at its next check");
    assert_eq!(world.amount("regions"), Some(10), "though it is read once");
    assert_eq!(
        world.amount("daily"),
        Some(10),
        "though it is read once a day"
    );
    // Which is a look at a store that has everything, and not a write.
    for source in sources {
        world.status_writes(source);
    }
    world.run(&mut [&mut worker], HOUR);
    assert_eq!(world.status_writes("daily"), 0);
    assert_eq!(world.origin("daily").asked(), 2);
}

/// Until its status says so, whoever waits for a source is told that nobody is reading it, and to
/// start a worker.
#[test]
fn a_first_read_that_takes_a_while_is_said_to_be_under_way() {
    let world = World::of(&[
        ("slow", HALF_MINUTE),
        ("slow_once", None),
        ("quick", HALF_MINUTE),
    ]);
    let mut worker = world.worker();
    let slow = ["slow", "slow_once"];
    let keys = slow.map(|source| world.key(source));
    let is_slow =
        |ticket: &Ticket| matches!(ticket, Ticket::Pull { key, .. } if keys.contains(key));
    worker.settle_but(is_slow);
    for source in slow {
        assert!(world.status(source).is_none(), "it may be over in a moment");
    }
    for _ in 0..6 {
        world.pass(S);
        worker.settle_but(is_slow);
    }
    for source in slow {
        let status = world.status(source).unwrap();
        assert_eq!((status.checked(), status.snapshot), (None, None));
        assert_eq!(status.failing, None);
    }
    let expect_by = |source| world.status(source).unwrap().expect_by_unix_ms;
    assert!(expect_by("slow").unwrap() > world.now());
    assert_eq!(expect_by("slow_once"), None);
    assert_eq!(world.status_writes("quick"), 1, "with its rows");

    worker.catch_up();
    for source in slow {
        assert_eq!(world.amount(source), Some(10));
        assert!(world.status(source).unwrap().checked().is_some());
    }
}

#[test]
fn a_status_that_names_a_file_that_is_not_there_is_no_snapshot() {
    let world = World::of(&[("orders", Some(600)), ("regions", None)]);
    let mut before = world.worker();
    before.settle();
    before.kill();
    for source in ["orders", "regions"] {
        let file = world.files(source).remove(0);
        world.store.objects.lock().unwrap().remove(&file);
    }
    world.pass(MIN);
    let mut worker = world.worker();
    worker.settle();
    // The same rows, by the digest its status has, and a file of their own all the same.
    assert_eq!(world.amount("orders"), Some(10));
    assert_eq!(world.amount("regions"), Some(10));
    // And one that goes while the source is held is found as well.
    for source in ["orders", "regions"] {
        let file = world.files(source).remove(0);
        world.store.objects.lock().unwrap().remove(&file);
        assert_eq!(world.amount(source), None);
    }
    world.run(&mut [&mut worker], HOUR + MIN);
    assert_eq!(world.amount("orders"), Some(10));
    assert_eq!(world.amount("regions"), Some(10));
}

/// A rule that deletes by age takes the rows of a source that does not change, and leaves its status,
/// which is written every minute.
#[test]
fn a_snapshot_that_goes_while_its_source_is_held_is_missed_as_soon_as_a_status_is() {
    let sources = [
        ("orders", HALF_MINUTE),
        ("daily", Some(86_400)),
        ("regions", None),
    ];
    let world = World::of(&sources);
    let mut worker = world.worker();
    world.run(&mut [&mut worker], 5 * MIN);
    for (source, _) in sources {
        assert_eq!(world.origin(source).loaded(), 1);
        let file = world.files(source).remove(0);
        world.store.objects.lock().unwrap().remove(&file);
    }
    world.run(&mut [&mut worker], 80 * S);
    for (source, _) in sources {
        assert_eq!(world.amount(source), Some(10), "{source}");
        assert_eq!(world.origin(source).loaded(), 2, "{source}: once");
    }
    // It is asked after about once a minute, however often the source is read.
    let asked = Arc::new(AtomicU64::new(0));
    let counts = Arc::clone(&asked);
    world.fault(move |op, _| {
        counts.fetch_add(u64::from(op == "size"), Ordering::SeqCst);
        Verdict::Go
    });
    world.run(&mut [&mut worker], HOUR);
    let asked = asked.load(Ordering::SeqCst);
    assert!((3 * 45..=3 * 60).contains(&asked), "{asked}");
}

/// Whoever answers may be wrong: a cache in front of the store, or one that has yet to hear of the
/// file. Taken at its word it would have a source that has not changed read once a minute, and the
/// rows taken from every replica that starts while the origin is down.
#[test]
fn a_file_that_the_store_still_lists_is_not_gone() {
    let world = World::of(&[("orders", HALF_MINUTE), ("daily", Some(86_400))]);
    let mut worker = world.worker();
    worker.settle();
    world.fault(|op, _| match op {
        "size" => Verdict::Swallow,
        _ => Verdict::Go,
    });
    world.origin("daily").fails(Some("down"));
    world.run(&mut [&mut worker], 10 * MIN);
    assert_eq!(world.origin("orders").loaded(), 1);
    assert_eq!(world.origin("daily").asked(), 1, "when it began");
    assert_eq!(world.amount("daily"), Some(10));
}

#[test]
fn a_file_that_is_gone_is_not_named_again_by_a_status_that_says_why_there_is_no_other() {
    let world = World::of(&[("orders", HALF_MINUTE)]);
    let mut before = world.worker();
    before.settle();
    before.kill();
    let file = world.files("orders").remove(0);
    world.store.objects.lock().unwrap().remove(&file);
    world.origin("orders").fails(Some("no route to host"));
    world.pass(MIN);
    let mut worker = world.worker();
    worker.settle();
    let status = world.status("orders").unwrap();
    assert!(status.failing.is_some());
    assert_eq!(status.snapshot, None);
    assert!(!worker.is_ready());
}

#[test]
fn a_file_cut_short_is_not_taken_over() {
    let world = World::of(&[("orders", Some(600))]);
    let mut before = world.worker();
    before.settle();
    before.kill();
    let file = world.files("orders").remove(0);
    let mut objects = world.store.objects.lock().unwrap();
    objects.get_mut(&file).unwrap().bytes.truncate(10);
    drop(objects);
    world.pass(MIN);
    world.worker().settle();
    assert_eq!(world.amount("orders"), Some(10));
}

#[test]
fn a_store_that_loses_a_write_it_took_is_written_again() {
    let world = World::of(&[("orders", HALF_MINUTE)]);
    world.fault(
        |op, path| match op == "put" && path.ends_with("status.json") {
            true => Verdict::Swallow,
            false => Verdict::Go,
        },
    );
    let mut worker = world.worker();
    worker.settle();
    assert_eq!(world.status("orders"), None);
    world.mend();
    world.run(&mut [&mut worker], 30 * S);
    assert_eq!(world.amount("orders"), Some(10));

    // And the file, with a status that names it.
    world.origin("orders").moves_to(77);
    world.fault(|op, path| match op == "put" && path.ends_with(".parquet") {
        true => Verdict::Swallow,
        false => Verdict::Go,
    });
    world.run(&mut [&mut worker], 30 * S);
    assert_eq!(world.amount("orders"), None, "a status with no file");
    world.mend();
    world.run(&mut [&mut worker], HOUR);
    assert_eq!(world.amount("orders"), Some(77));
}

#[test]
fn a_status_that_arrives_late_shows_older_rows_for_one_interval_and_never_wrong_ones() {
    let world = World::of(&[("orders", HALF_MINUTE)]);
    world.store.conditional.store(false, Ordering::SeqCst);
    let mut worker = world.worker();
    worker.settle();
    let origin = world.origin("orders");
    origin.moves_to(20);
    world.fault(
        |op, path| match op == "put" && path.ends_with("status.json") {
            true => Verdict::Late,
            false => Verdict::Go,
        },
    );
    world.run(&mut [&mut worker], 30 * S);
    assert_eq!(world.amount("orders"), Some(10));
    world.mend();
    origin.moves_to(30);
    world.run(&mut [&mut worker], 30 * S);
    assert_eq!(world.amount("orders"), Some(30));
    world.store.land();
    assert_eq!(world.amount("orders"), Some(20), "older, and whole");
    world.run(&mut [&mut worker], 30 * S);
    assert_eq!(world.amount("orders"), Some(30));
}

#[test]
fn a_store_that_is_down_is_spoken_of_once_and_is_no_reason_to_read_an_origin() {
    let world = World::of(&[("orders", Some(5)), ("regions", Some(5))]);
    let mut worker = world.worker();
    world.run(&mut [&mut worker], 10 * S);
    worker.troubles();
    let asked = world.origin("orders").asked();
    world.fault(|_, _| Verdict::Fail(down()));
    world.run(&mut [&mut worker], 25 * S);
    assert_eq!(
        world.origin("orders").asked(),
        asked,
        "with nowhere to put it"
    );
    let troubles = worker.troubles();
    assert_eq!(troubles.len(), 1, "{troubles:?}");
    assert!(troubles[0].contains("no route to it"), "{troubles:?}");
    let errors = |op: &str| {
        let page = worker.page();
        page.value("dagpane_worker_store_errors_total", &[("op", op)])
    };
    assert!(errors("write") > 0.0 && errors("read") > 0.0);
    world.mend();
    worker.lines.clear();
    world.run(&mut [&mut worker], 40 * S);
    assert!(world.origin("orders").asked() > asked);
    let back = Line::Did("dagpane: the store of a test answers again".into());
    assert!(worker.lines.contains(&back), "{:?}", worker.lines);
}

#[test]
fn an_origin_is_not_read_over_and_over_for_a_store_that_takes_no_rows() {
    let world = World::of(&[("orders", Some(5))]);
    world.fault(|op, path| match op == "put" && path.ends_with(".parquet") {
        true => Verdict::Fail(StoreError::Denied {
            store: "the store of a test".into(),
            reason: "it may not be written".into(),
        }),
        false => Verdict::Go,
    });
    let mut worker = world.worker();
    world.run(&mut [&mut worker], HOUR);
    let loaded = world.origin("orders").loaded();
    assert!(loaded < 20, "{loaded}");
    assert!(!worker.is_ready());
}

/// A disk with little left takes a status and not the rows it would be of. Written as if all were
/// well, it tells every page over the source that it is up to date.
#[test]
fn rows_the_store_will_not_take_are_a_source_that_is_failing_and_not_one_that_was_checked() {
    let world = World::of(&[("orders", HALF_MINUTE)]);
    let mut worker = world.worker();
    worker.settle();
    worker.troubles();
    let origin = world.origin("orders");
    let good = world.status("orders").unwrap();
    origin.moves_to(77);
    world.fault(
        move |op, path| match op == "put" && path.ends_with(".parquet") {
            true => Verdict::Fail(full(path)),
            false => Verdict::Go,
        },
    );
    world.run(&mut [&mut worker], 20 * MIN);
    let status = world.status("orders").unwrap();
    assert_eq!(world.amount("orders"), Some(10), "the rows there are stay");
    assert_eq!(status.checked(), good.checked());
    let failing = status
        .failing
        .expect("the rows are not what the origin has");
    assert_eq!(failing.since_unix_ms, START + 30 * S);
    assert!(failing.reason.contains("No space left"), "{failing:?}");
    assert!(status.expect_by_unix_ms.unwrap() > world.now());
    let of_orders = [("app", "app"), ("source", "orders")];
    let failing = |worker: &Process| {
        let page = worker.page();
        page.value("dagpane_source_failing", &of_orders)
    };
    assert_eq!(failing(&worker), 1.0);
    assert!(origin.loaded() < 12, "{} reads", origin.loaded());
    let troubles = worker.troubles();
    assert_eq!(troubles.len(), 1, "{troubles:?}");
    assert!(troubles[0].contains("app: orders — "), "{troubles:?}");
    assert!(troubles[0].contains("No space left"), "{troubles:?}");

    // The rows are taken and the status that would name them is not: they are no better known.
    world.fault(
        move |op, path| match op == "put" && path.ends_with("status.json") {
            true => Verdict::Fail(full(path)),
            false => Verdict::Go,
        },
    );
    world.run(&mut [&mut worker], 20 * MIN);
    world.fault(
        move |op, path| match op == "put" && path.ends_with(".parquet") {
            true => Verdict::Fail(full(path)),
            false => Verdict::Go,
        },
    );
    world.run(&mut [&mut worker], 4 * MIN);
    assert_eq!(world.status("orders").unwrap().checked(), good.checked());

    world.mend();
    world.run(&mut [&mut worker], 6 * MIN);
    assert_eq!(world.amount("orders"), Some(77));
    assert_eq!(world.status("orders").unwrap().failing, None);
    assert_eq!(failing(&worker), 0.0);
}

/// What fills the disk is what the workers themselves have replaced, so it is theirs to empty.
#[test]
fn a_disk_that_replaced_snapshots_have_filled_is_emptied_of_them_and_goes_on() {
    let world = World::of(&[("orders", Some(5))]);
    let origin = world.origin("orders");
    let mut worker = world.worker();
    worker.settle();
    let of_one = world.status("orders").unwrap().snapshot.unwrap().bytes;
    // Room for three minutes of them, where ten are kept.
    world.store.room.store(of_one * 36, Ordering::SeqCst);
    let mut longest = 0;
    let mut since = 0;
    for n in 0..720 {
        origin.moves_to(100 + n);
        world.run(&mut [&mut worker], 5 * S);
        since = match world.amount("orders") == Some(100 + n as i64) {
            true => 0,
            false => since + 5,
        };
        longest = longest.max(since);
    }
    assert!(longest > 60, "it was never full");
    // Until the last of them is ten minutes old, the next look round, and the next read.
    assert!(longest <= 25 * 60, "no new rows for {longest} s");
    // And with nothing more to replace, whatever state it was left in.
    world.run(&mut [&mut worker], 30 * MIN);
    assert_eq!(world.amount("orders"), Some(819));
    assert_eq!(world.status("orders").unwrap().failing, None);
}

#[test]
fn snapshots_that_have_been_replaced_are_deleted_and_the_one_there_is_never_is() {
    let world = World::of(&[("orders", HALF_MINUTE)]);
    let mut worker = world.worker();
    let mut most = 0;
    for n in 0..360 {
        world.origin("orders").moves_to(100 + n);
        world.run(&mut [&mut worker], 30 * S);
        assert_eq!(world.amount("orders"), Some(100 + n as i64));
        most = most.max(world.files("orders").len());
    }
    // Ten minutes of them are kept, and they are looked for every ten minutes: forty, and one.
    assert!((20..=43).contains(&most), "{most}");
    // Nothing new, and the last look round takes all but the one.
    world.run(&mut [&mut worker], 2 * HOUR);
    assert_eq!(world.files("orders").len(), 1);
    assert_eq!(world.amount("orders"), Some(459));
}

// ── more than one worker ──────────────────────────────────────────────────────────────────

/// Twelve sources, each read every half minute.
const DOZEN: [&str; 12] = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"];

fn dozen() -> World {
    World::of(&DOZEN.map(|name| (name, HALF_MINUTE)))
}

/// How often the dozen have been asked for since the last time, altogether and at the most and
/// the least.
fn asked(world: &World) -> (u64, u64, u64) {
    let asked = DOZEN.map(|name| world.origin(name).asked.swap(0, Ordering::SeqCst));
    let (most, least) = (asked.iter().max(), asked.iter().min());
    (asked.iter().sum(), *most.unwrap(), *least.unwrap())
}

#[test]
fn three_workers_share_the_reads_through_one_being_killed_and_one_being_added() {
    let world = dozen();
    let (mut one, mut two, mut three) = (world.worker(), world.worker(), world.worker());
    let (all, _, _) = {
        world.run(&mut [&mut one, &mut two, &mut three], MIN);
        asked(&world)
    };
    // Each had them all until it saw the others, a heartbeat later: a few reads too many, once.
    assert!((24..=60).contains(&all), "{all}");
    let holds = [one.holds(), two.holds(), three.holds()];
    assert_eq!(holds.iter().map(Vec::len).sum::<usize>(), 12, "{holds:?}");
    assert!(holds.iter().all(|held| !held.is_empty()), "{holds:?}");

    // Ten minutes: twenty intervals of twelve sources, and not three times that.
    world.run(&mut [&mut one, &mut two, &mut three], 10 * MIN);
    assert_eq!(asked(&world), (240, 20, 20));

    // One is killed. What the others held stays theirs, and what it held is read again within a
    // minute and a half: 45 seconds to be sure that it is gone, a heartbeat, and the interval.
    let of_two = two.holds();
    two.kill();
    world.run(&mut [&mut one, &mut three], 90 * S);
    let (all, most, least) = asked(&world);
    assert!(least >= 1 && most <= 4, "{most} {least}");
    assert!(all <= 40, "{all}");
    for (before, now) in [(&holds[0], one.holds()), (&holds[2], three.holds())] {
        assert!(before.iter().all(|source| now.contains(source)), "{now:?}");
    }
    let taken = one.holds().len() + three.holds().len();
    assert_eq!(taken, 12, "{of_two:?} went somewhere");
    world.run(&mut [&mut one, &mut three], 10 * MIN);
    assert_eq!(asked(&world), (240, 20, 20));

    // One is added. It takes what is its own from the two, and leaves the rest where it was.
    let before = [one.holds(), three.holds()];
    let mut four = world.worker();
    world.run(&mut [&mut one, &mut three, &mut four], MIN);
    let (all, _, least) = asked(&world);
    assert!(least >= 1 && all <= 40, "{all} {least}");
    let taken = four.holds();
    assert!(!taken.is_empty());
    for (before, now) in before.iter().zip([one.holds(), three.holds()]) {
        assert!(now.iter().all(|source| before.contains(source)));
        let gone = before.iter().filter(|source| !now.contains(source));
        assert!(gone.into_iter().all(|source| taken.contains(source)));
    }
    world.run(&mut [&mut one, &mut three, &mut four], 10 * MIN);
    assert_eq!(asked(&world), (240, 20, 20));

    // And through all of it, nobody who looked was told that nobody was reading.
    for source in DOZEN {
        let status = world.status(source).unwrap();
        assert!(status.expect_by_unix_ms.unwrap() > world.now() + MIN);
        assert!(status.checked().unwrap() + 31 * S >= world.now());
    }
}

#[test]
fn a_worker_that_stops_in_order_is_replaced_at_the_next_heartbeat() {
    let world = dozen();
    let (mut one, mut two) = (world.worker(), world.worker());
    world.run(&mut [&mut one, &mut two], MIN);
    let set = one.engine().set().unwrap().clone();
    jobs::leave(&two.common(), &set).unwrap();
    world.run(&mut [&mut one], 16 * S);
    assert_eq!(one.holds().len(), 12);
}

#[test]
fn two_workers_that_both_think_a_source_is_theirs_cost_a_read_and_no_rows() {
    // The one that has it is in the middle of a read as the other takes it over; and once on a
    // store that holds a write to what it expects, and once on one that does not.
    for conditional in [true, false] {
        let world = World::of(&[("orders", HALF_MINUTE)]);
        world.store.conditional.store(conditional, Ordering::SeqCst);
        let mut old = world.worker();
        old.settle();
        old.kill();
        world.origin("orders").moves_to(20);

        // It reads 20, and before it has published, the other has read 30 and published that.
        let mut slow = world.worker();
        world.pass(MIN);
        slow.settle_but(is_pull);
        assert_eq!(slow.running.len(), 1);
        let mut other = world.worker();
        let origin = world.origin("orders");
        let moves = Arc::clone(&origin);
        let after = Arc::new(Mutex::new(None));
        let done = Arc::clone(&after);
        let store = Arc::clone(&world.store);
        origin.set(|answer| {
            answer.after = Some(Box::new(move || {
                moves.moves_to(30);
                // The slow one's last heartbeat is as good as too old: only it does not know.
                for beat in store.names("v1/workers/") {
                    store.objects.lock().unwrap().remove(&beat);
                }
                other.settle();
                *done.lock().unwrap() = Some(other.holds());
            }));
        });
        slow.catch_up();
        assert_eq!(after.lock().unwrap().take(), Some(vec!["orders".into()]));
        assert_eq!(world.amount("orders"), Some(30), "{conditional}");
        // It has let its own go, and what it has now is the other's.
        world.run(&mut [&mut slow], 30 * S);
        assert_eq!(world.amount("orders"), Some(30));
        assert_eq!(world.status("orders").unwrap().failing, None);
    }
}

#[test]
fn a_write_that_loses_to_another_is_made_again_over_what_is_there_now() {
    let world = World::of(&[("orders", HALF_MINUTE)]);
    let mut worker = world.worker();
    worker.settle();
    world.origin("orders").moves_to(20);
    // Between the last read of the status and the write of it, somebody of another set writes
    // the same status again, with a check of its own.
    let store = Arc::clone(&world.store);
    let path = world.key("orders").status().to_string();
    let once = AtomicBool::new(true);
    world.fault(move |op, asked| {
        if op == "put" && asked == path && once.swap(false, Ordering::SeqCst) {
            let bytes = store.objects.lock().unwrap()[&path].bytes.clone();
            store.write(&path, &bytes);
        }
        Verdict::Go
    });
    world.run(&mut [&mut worker], 30 * S);
    assert_eq!(world.amount("orders"), Some(20));
    assert_eq!(worker.troubles(), Vec::<String>::new());
}

#[test]
fn two_releases_on_one_store_each_read_a_source_they_share_and_do_not_fight_over_it() {
    // A rolling upgrade: the new manifest has one source more, so its workers are another set.
    let world = World::new();
    world.write("old.toml", &manifest(&[("orders", HALF_MINUTE)]));
    let more = [("orders", HALF_MINUTE), ("regions", HALF_MINUTE)];
    world.write("new.toml", &manifest(&more));
    let mut old = world.start(world.options(&["old.toml"]));
    world.run(&mut [&mut old], MIN);
    let mut new = world.start(world.options(&["new.toml"]));
    world.run(&mut [&mut old, &mut new], MIN);
    // Neither asked the other for what only one of them has heard of.
    assert_eq!(old.holds(), ["orders"]);
    assert_eq!(new.holds(), ["orders", "regions"]);
    let origin = world.origin("orders");
    origin.asked.store(0, Ordering::SeqCst);
    for n in 0..20 {
        origin.moves_to(100 + n);
        world.run(&mut [&mut old, &mut new], 30 * S);
        assert_eq!(world.amount("orders"), Some(100 + n as i64));
    }
    assert_eq!(origin.asked(), 40, "twice, for as long as it takes");
    assert!(old.troubles().is_empty() && new.troubles().is_empty());
    // A status that two write says the same of the rows whoever wrote it last, and is not
    // written more often than two would.
    world.status_writes("orders");
    world.run(&mut [&mut old, &mut new], 10 * MIN);
    let writes = world.status_writes("orders");
    assert!(writes <= 21, "{writes}");
}

/// There is one status for all who read a source and all who show it, and a rollout that takes its
/// `refresh_secs` away has some of each who have a schedule and some who have none. The old worker's
/// promise is for the old replicas, and stays there when it has gone.
#[test]
fn a_source_whose_interval_was_taken_away_is_overdue_only_to_whoever_still_has_one() {
    let world = World::new();
    world.write("old.toml", &manifest(&[("orders", HALF_MINUTE)]));
    world.write("new.toml", &manifest(&[("orders", None)]));
    let told = |every| world.told("orders", every);
    let mut old = world.start(world.options(&["old.toml"]));
    world.run(&mut [&mut old], MIN);
    let promised = world.status("orders").unwrap().expect_by_unix_ms;
    let mut new = world.start(world.options(&["new.toml"]));
    new.settle();
    // Neither takes back what the other has promised, or the old replicas would not be told if
    // their worker died; nor do the two of them write it back and forth.
    assert_eq!(world.origin("orders").loaded(), 2);
    assert_eq!(world.status("orders").unwrap().expect_by_unix_ms, promised);
    world.run(&mut [&mut old, &mut new], MIN);
    world.status_writes("orders");
    for _ in 0..10 {
        world.run(&mut [&mut old, &mut new], MIN);
        let status = world.status("orders").unwrap();
        assert!(status.expect_by_unix_ms.unwrap() > world.now());
        assert_eq!((told(HALF_MINUTE), told(None)), (None, None));
    }
    let writes = world.status_writes("orders");
    assert!(writes <= 10, "{writes}");

    old.kill();
    world.run(&mut [&mut new], 10 * MIN);
    assert_eq!(told(None), None, "it is not to be read again");
    let overdue = told(HALF_MINUTE).unwrap();
    assert!(overdue.contains("no worker has checked it"), "{overdue}");
    drop(new);

    // And one worker whose own manifest is edited.
    world.write("old.toml", &manifest(&[("orders", HALF_MINUTE)]));
    std::fs::remove_file(world.path("new.toml")).unwrap();
    let mut worker = world.start(world.options(&["."]));
    world.run(&mut [&mut worker], MIN);
    assert_eq!(told(HALF_MINUTE), None);
    world.write("old.toml", &manifest(&[("orders", None)]));
    world.run(&mut [&mut worker], HOUR);
    assert_eq!(told(None), None);
}

/// What was promised for a source that is read every half minute runs out long before one that is
/// read once a day is due. Its key is the same, so it has the status that says so.
#[test]
fn a_source_that_is_read_less_often_than_it_was_is_not_overdue_until_its_next_read() {
    const DAILY: Option<u64> = Some(86_400);
    let never_overdue = |world: &World, worker: &mut Process| {
        for _ in 0..3 * 60 {
            world.run(&mut [&mut *worker], MIN);
            assert_eq!(world.told("orders", DAILY), None);
        }
    };
    // Edited under one worker; or another app that had it, and asked for it more often, removed.
    let world = World::new();
    world.write("a.toml", &manifest(&[("orders", HALF_MINUTE)]));
    world.write("b.toml", &manifest(&[("orders", DAILY)]));
    let mut worker = world.start(world.options(&["."]));
    world.run(&mut [&mut worker], 5 * MIN);
    std::fs::remove_file(world.path("a.toml")).unwrap();
    never_overdue(&world, &mut worker);

    // Or rolled out, by workers that are there together for a while. The new one makes a promise of
    // its own as it takes the source over, and the old one its shorter one again.
    let world = World::new();
    world.write("old.toml", &manifest(&[("orders", HALF_MINUTE)]));
    world.write("new.toml", &manifest(&[("orders", DAILY)]));
    let mut old = world.start(world.options(&["old.toml"]));
    world.run(&mut [&mut old], MIN);
    let mut new = world.start(world.options(&["new.toml"]));
    world.run(&mut [&mut old, &mut new], 3 * MIN);
    for _ in 0..10 * 60 {
        world.run(&mut [&mut old, &mut new], S);
        let last = world.status("orders").unwrap().every_secs;
        assert_eq!(last, HALF_MINUTE, "what the one keeps, the other lets be");
    }
    old.kill();
    never_overdue(&world, &mut new);

    // And when that one dies as well, it is.
    new.kill();
    world.pass(4 * 24 * HOUR);
    let overdue = world.told("orders", DAILY).unwrap();
    assert!(overdue.contains("no worker has checked it"), "{overdue}");
}

#[test]
fn of_two_reads_published_in_one_moment_one_stands_until_the_source_is_read_again() {
    // Two releases that have a source in common both read it. Whichever of their rows is there, it
    // is one that was read, and what OPERATIONS.md says of how long an older one stays is this.
    for (conditional, every) in [
        (true, HALF_MINUTE),
        (true, None),
        (false, HALF_MINUTE),
        (false, None),
    ] {
        let two = || {
            let world = World::new();
            world.store.conditional.store(conditional, Ordering::SeqCst);
            world.write("old.toml", &manifest(&[("orders", every)]));
            world.write("new.toml", &manifest(&[("orders", every), ("more", every)]));
            let old = world.start(world.options(&["old.toml"]));
            let new = world.start(world.options(&["new.toml"]));
            world.origin("orders").moves_to(20);
            (world, old, new)
        };
        let case = format!("conditional {conditional}, every {every:?}");

        // One has read 20 and seen that nobody has published; before its write arrives, the other
        // reads 30 and publishes that.
        let (world, mut slow, quick) = two();
        let origin = world.origin("orders");
        let path = world.key("orders").status().to_string();
        let quick = Arc::new(Mutex::new(quick));
        let (once, meanwhile) = (AtomicBool::new(true), Arc::clone(&quick));
        world.fault(move |op, asked| {
            if op == "put" && asked == path && once.swap(false, Ordering::SeqCst) {
                origin.moves_to(30);
                meanwhile.lock().unwrap().settle();
            }
            Verdict::Go
        });
        slow.settle();
        world.mend();
        let stands = if conditional { 30 } else { 20 };
        assert_eq!(world.amount("orders"), Some(stands), "{case}");
        let mut quick = quick.lock().unwrap();
        world.run(&mut [&mut slow, &mut quick], 30 * S);
        let stands = if conditional || every.is_some() {
            30
        } else {
            20
        };
        assert_eq!(world.amount("orders"), Some(stands), "{case}");
        world.run(&mut [&mut slow, &mut quick], 10 * MIN);
        assert_eq!(world.amount("orders"), Some(stands), "{case}");
        // One that starts reads it, whatever is there.
        world.start(world.options(&["new.toml"])).settle();
        world.run(&mut [&mut slow, &mut quick], MIN);
        assert_eq!(world.amount("orders"), Some(30), "{case}");

        // The other way about: the one with 20 publishes while the other is reading 30, which
        // then finds rows it did not know of and drops its own, on any store.
        let (world, mut first, mut last) = two();
        let origin = world.origin("orders");
        first.settle_but(is_pull);
        let reading = Arc::clone(&origin);
        origin.set(|answer| {
            answer.before = Some(Box::new(move || {
                first.catch_up();
                reading.moves_to(30);
            }));
        });
        last.settle();
        assert_eq!(world.amount("orders"), Some(20), "{case}");
        world.run(&mut [&mut last], every.unwrap_or(15) * S);
        assert_eq!(world.amount("orders"), Some(30), "{case}");
    }
}

#[test]
fn a_worker_that_was_paused_in_a_read_writes_nothing_when_it_comes_back() {
    for conditional in [true, false] {
        let world = World::of(&[("orders", HALF_MINUTE)]);
        world.store.conditional.store(conditional, Ordering::SeqCst);
        let mut paused = world.worker();
        paused.settle();
        // It has read 20 when it stops, for ten minutes.
        world.origin("orders").moves_to(20);
        world.pass(30 * S);
        paused.settle_but(is_pull);
        let mut other = world.worker();
        let asleep = {
            let now = Arc::clone(&world.now);
            move || {
                now.fetch_add(10 * MIN, Ordering::SeqCst);
            }
        };
        world
            .origin("orders")
            .set(|answer| answer.after = Some(Box::new(asleep)));
        let writes = world.store.etags.load(Ordering::SeqCst);
        let common = paused.common();
        let (ticket, job) = paused.running.remove(0);
        let came = job.run(&common);
        // Not even a file: it knew before it began to write.
        assert_eq!(world.store.etags.load(Ordering::SeqCst), writes);

        world.origin("orders").moves_to(30);
        world.run(&mut [&mut other], MIN);
        assert_eq!(world.amount("orders"), Some(30));
        paused.finish(ticket, came);
        paused.troubles();
        let jobs = paused.due();
        assert_eq!(
            paused.holds(),
            Vec::<String>::new(),
            "until it is heard again"
        );
        let troubles = paused.troubles();
        assert!(
            troubles.len() == 1 && troubles[0].contains("no heartbeat"),
            "{troubles:?}"
        );
        for (ticket, job) in jobs {
            assert_eq!(ticket, Ticket::Beat);
            let came = job.run(&common);
            paused.finish(ticket, came);
        }
        world.run(&mut [&mut paused, &mut other], MIN);
        let held = [paused.holds(), other.holds()].concat();
        assert_eq!(held, ["orders"]);
        assert_eq!(world.amount("orders"), Some(30));
    }
}

#[test]
fn a_worker_whose_own_clock_stood_still_learns_from_the_store_that_it_was_gone() {
    let world = World::of(&[("orders", HALF_MINUTE)]);
    let mut worker = world.worker();
    // A virtual machine that is suspended, clock and all: this one's own clock is slow by what
    // it slept, from then on.
    let own = Arc::new(AtomicU64::new(START));
    let clock = Arc::clone(&own);
    worker
        .engine()
        .set_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    worker.clock = Arc::clone(&own);
    worker.settle();
    worker.troubles();
    let loaded = world.origin("orders").loaded();
    world.pass(HOUR);
    own.fetch_add(15 * S, Ordering::SeqCst);
    worker.settle();
    let troubles = worker.troubles();
    assert!(
        troubles.len() == 1 && troubles[0].contains("3600 s apart"),
        "{troubles:?}"
    );
    assert_eq!(worker.holds(), ["orders"], "taken over, as new");
    own.fetch_add(15 * S, Ordering::SeqCst);
    world.pass(15 * S);
    worker.settle();
    assert_eq!(
        world.origin("orders").loaded(),
        loaded + 1,
        "read, not compared"
    );
}

#[test]
fn a_worker_cut_off_from_the_store_gives_its_sources_up_and_takes_them_again() {
    let world = World::of(&[("orders", Some(5))]);
    let mut worker = world.worker();
    world.run(&mut [&mut worker], 20 * S);
    assert!(worker.is_ready());
    world.fault(|_, _| Verdict::Fail(down()));
    world.run(&mut [&mut worker], 70 * S);
    assert_eq!(worker.holds(), Vec::<String>::new());
    assert!(!worker.is_ready());
    let page = worker.page();
    let sources = |state| page.value("dagpane_worker_sources", &[("state", state)]);
    assert_eq!((sources("held"), sources("elsewhere")), (0.0, 1.0));
    assert_eq!(page.value("dagpane_worker_peers", &[]), 0.0);
    world.mend();
    world.run(&mut [&mut worker], 20 * S);
    assert_eq!(worker.holds(), ["orders"]);
    assert!(worker.is_ready());
}

#[test]
fn a_heartbeat_that_nobody_can_see_is_none() {
    let world = World::of(&[("orders", HALF_MINUTE)]);
    world.fault(|op, path| match op == "put" && path.contains("/workers/") {
        true => Verdict::Swallow,
        false => Verdict::Go,
    });
    let mut worker = world.worker();
    world.run(&mut [&mut worker], MIN);
    assert_eq!(worker.holds(), Vec::<String>::new());
    assert_eq!(world.origin("orders").asked(), 0);
    let troubles = worker.troubles();
    assert!(
        troubles.len() == 1 && troubles[0].contains("does not list it"),
        "{troubles:?}"
    );
}

#[test]
fn the_heartbeats_of_the_dead_are_cleared_away() {
    let world = World::of(&[("orders", HALF_MINUTE)]);
    let mut dead = world.worker();
    dead.settle();
    dead.kill();
    let mut worker = world.worker();
    world.run(&mut [&mut worker], 30 * MIN);
    assert_eq!(world.store.names("v1/workers/").len(), 2);
    world.run(&mut [&mut worker], 31 * MIN);
    assert_eq!(world.store.names("v1/workers/").len(), 1);
}

#[test]
fn a_clock_that_is_set_back_leaves_no_source_unread() {
    let world = World::of(&[("orders", HALF_MINUTE)]);
    let mut worker = world.worker();
    // The machine's own, corrected by an hour; the store's goes on as it was.
    let own = Arc::new(AtomicU64::new(START));
    let clock = Arc::clone(&own);
    worker
        .engine()
        .set_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    worker.clock = Arc::clone(&own);
    worker.settle();
    own.fetch_sub(HOUR, Ordering::SeqCst);
    let before = world.origin("orders").asked();
    for _ in 0..60 {
        worker.settle();
        own.fetch_add(S, Ordering::SeqCst);
        world.pass(S);
    }
    let tries = world.origin("orders").asked() - before;
    assert!((1..=2).contains(&tries), "{tries}");
    assert_eq!(worker.holds(), ["orders"]);
    assert_eq!(worker.troubles(), Vec::<String>::new());
}

/// Of a store that is a directory the dates are the machine's, whose clock can be put right by an
/// hour. What a worker that died before that left behind is dated in what is now the future.
#[test]
fn a_worker_that_died_before_the_clock_was_set_back_holds_no_source() {
    let world = dozen();
    let (mut worker, mut dead) = (world.worker(), world.worker());
    world.run(&mut [&mut worker, &mut dead], MIN);
    assert!(worker.holds().len() < 12, "{:?}", worker.holds());
    dead.kill();
    world.now.fetch_sub(HOUR, Ordering::SeqCst);
    world.run(&mut [&mut worker], MIN);
    assert_eq!(worker.holds().len(), 12);
    asked(&world);
    world.run(&mut [&mut worker], MIN);
    let (_, _, least) = asked(&world);
    assert!(least >= 1, "a source that nobody reads");
}

// ── reads that take their time ────────────────────────────────────────────────────────────

#[test]
fn no_more_origins_are_read_at_once_than_was_said_and_the_longest_due_goes_first() {
    let world = dozen();
    let mut worker = world.start(world.options(&["app.toml"]).parallel(3));
    worker.settle_but(is_pull);
    assert_eq!(worker.running.len(), 3);
    // One comes back, and one more goes.
    let (ticket, job) = worker.running.remove(0);
    let came = job.run(&worker.common());
    worker.finish(ticket, came);
    worker.settle_but(is_pull);
    assert_eq!(worker.running.len(), 3);
    // A slow origin puts the others off and starves none of them.
    for _ in 0..40 {
        let common = worker.common();
        let (ticket, job) = worker.running.remove(0);
        world.pass(20 * S);
        let came = job.run(&common);
        worker.finish(ticket, came);
        worker.settle_but(is_pull);
    }
    let (_, most, least) = asked(&world);
    assert!(least >= 2 && most <= least + 2, "{most} {least}");
}

/// Twelve sources that take a minute each to read, one after the other: none of them hangs, and each
/// is read every twelve minutes where every half was asked for.
#[test]
fn a_source_whose_turn_does_not_come_is_not_promised_to_be_read() {
    let world = dozen();
    let mut worker = world.start(world.options(&["app.toml"]).parallel(1));
    let mut longest = 0;
    for _ in 0..60 {
        worker.settle_but(is_pull);
        for _ in 0..60 {
            world.pass(S);
            worker.settle_but(is_pull);
            for source in DOZEN {
                let Some(status) = world.status(source) else {
                    continue;
                };
                let promised = status.expect_by_unix_ms.unwrap() >= world.now();
                if let Some(checked) = status.checked().filter(|_| promised) {
                    longest = longest.max(world.now() - checked);
                }
            }
        }
        worker.catch_up();
    }
    assert!(
        longest < 10 * MIN,
        "one last read {} s ago was as good as new",
        longest / S
    );
    let troubles = worker.troubles();
    assert_eq!(troubles.len(), 1, "{troubles:?}");
    assert!(troubles[0].contains("--parallel"), "{troubles:?}");
    assert_eq!(worker.holds().len(), 12);

    // Quick again: every promise is one that is kept.
    world.run(&mut [&mut worker], 10 * MIN);
    for source in DOZEN {
        let status = world.status(source).unwrap();
        assert!(status.expect_by_unix_ms.unwrap() > world.now() + 2 * MIN);
    }
}

#[test]
fn a_read_that_never_ends_is_said_to_and_holds_nothing_else_up() {
    let world = World::of(&[("orders", HALF_MINUTE), ("regions", HALF_MINUTE)]);
    let mut worker = world.start(world.options(&["app.toml"]).parallel(1));
    worker.settle();
    worker.troubles();
    let hangs = world.key("orders");
    let is_orders = |ticket: &Ticket| matches!(ticket, Ticket::Pull { key, .. } if *key == hangs);
    let run = |worker: &mut Process, ms: u64| {
        for _ in 0..ms / S {
            world.pass(S);
            worker.settle_but(is_orders);
        }
    };
    run(&mut worker, 30 * S);
    assert_eq!(worker.running.len(), 1);
    let began = world.now();
    // For as long as it might yet end, somebody is reading it, and it has the one place there is.
    let others = world.origin("regions").asked();
    run(&mut worker, 3 * MIN);
    let status = world.status("orders").unwrap();
    assert!(status.expect_by_unix_ms.unwrap() > began + 5 * MIN);
    assert_eq!(status.failing, None);
    assert_eq!(world.origin("regions").asked(), others);
    // And then not: the status says so, once, and the place is another's.
    run(&mut worker, 10 * MIN);
    let status = world.status("orders").unwrap();
    let failing = status.failing.unwrap();
    assert!(
        failing.reason.starts_with("a read started at 2026-")
            && failing.reason.ends_with(" has not finished"),
        "{failing:?}"
    );
    assert_eq!(failing.since_unix_ms, began);
    let promised = status.expect_by_unix_ms.unwrap();
    assert!(promised < world.now(), "nobody promises that it will end");
    assert!(world.origin("regions").asked() >= others + 18);
    let troubles = worker.troubles();
    assert_eq!(troubles.len(), 1, "{troubles:?}");
    assert!(troubles[0].contains("has not finished"), "{troubles:?}");
    let failing = |worker: &Process, source| {
        let page = worker.page();
        page.value(
            "dagpane_source_failing",
            &[("app", "app"), ("source", source)],
        )
    };
    assert_eq!(failing(&worker, "orders"), 1.0);
    assert_eq!(failing(&worker, "regions"), 0.0);

    // It ends after all, and is a read like any other.
    world.origin("orders").moves_to(20);
    worker.catch_up();
    let status = world.status("orders").unwrap();
    assert_eq!(status.failing, None);
    assert_eq!(world.amount("orders"), Some(20));
    assert_eq!(failing(&worker, "orders"), 0.0);
    world.run(&mut [&mut worker], MIN);
    assert!(world.status("orders").unwrap().checked().unwrap() > world.now() - 40 * S);
}

/// That a read does not end is written down by another thread than the one it is on, which may have
/// come back, and said what it found, by the time that is done.
#[test]
fn a_read_that_ends_after_all_is_not_said_afterwards_to_hang() {
    let hangs =
        |ticket: &Ticket| is_pull(ticket) || matches!(ticket, Ticket::Keep { hung, .. } if *hung);
    // One that is read once: what is written of it last is what is said of it for good.
    for fails in [None, Some("HTTP 500")] {
        let world = World::of(&[("orders", None)]);
        world.worker().settle();
        let mut worker = world.worker();
        for _ in 0..6 * 60 {
            worker.settle_but(hangs);
            world.pass(S);
        }
        assert_eq!(worker.running.len(), 2, "the read, and what is said of it");
        world.origin("orders").fails(fails);
        worker.catch_up();
        let status = world.status("orders").unwrap();
        let failing = status.failing.map(|failing| failing.reason);
        assert_eq!(failing.as_deref(), fails);
        assert_eq!(world.amount("orders"), Some(10));
    }

    // Nor is it of a source that a worker of another set has read since.
    let world = World::new();
    world.write("old.toml", &manifest(&[("orders", HALF_MINUTE)]));
    world.write("new.toml", &manifest(&[("orders", Some(120))]));
    let mut old = world.start(world.options(&["old.toml"]));
    let mut new = world.start(world.options(&["new.toml"]));
    old.settle();
    for _ in 0..5 * 60 {
        old.settle_but(is_pull);
        new.settle();
        world.pass(S);
    }
    assert_eq!(old.running.len(), 1);
    assert_eq!(old.troubles().len(), 1, "it says so itself");
    let status = world.status("orders").unwrap();
    assert_eq!(status.checked(), Some(START + 120 * S), "by the other");
    assert_eq!(status.failing, None);
}

/// Nor is a failure news of a source that another worker has begun to read since the one that failed
/// began, and has read: one that runs into its time limit is half a minute old when it says so.
/// Written all the same, it would stand until the other's next check when this worker has gone.
#[test]
fn a_read_that_fails_is_not_said_to_over_one_that_began_later_and_did_not() {
    let world = World::new();
    let daily = ("daily", Some(86_400));
    world.write("old.toml", &manifest(&[daily]));
    world.write("new.toml", &manifest(&[daily, ("regions", HALF_MINUTE)]));
    world.start(world.options(&["old.toml"])).settle();
    world.pass(24 * HOUR);
    let mut old = world.start(world.options(&["old.toml"]));
    let mut new = world.start(world.options(&["new.toml"]));

    let origin = world.origin("daily");
    let (times_out, now) = (Arc::clone(&origin), Arc::clone(&world.now));
    origin.set(|answer| {
        answer.before = Some(Box::new(move || {
            now.fetch_add(S, Ordering::SeqCst);
            new.settle();
            now.fetch_add(30 * S, Ordering::SeqCst);
            times_out.fails(Some("timed out"));
        }));
    });
    old.settle();
    assert_eq!(origin.loaded(), 3);
    assert_eq!(old.troubles().len(), 1, "it says so itself");
    let status = world.status("daily").unwrap();
    assert_eq!(status.checked(), Some(START + 24 * HOUR + S), "by the new");
    assert_eq!(status.failing, None);

    // What it finds out when it tries again is news.
    world.run(&mut [&mut old], 30 * S);
    let failing = world.status("daily").unwrap().failing.unwrap();
    assert_eq!(failing.reason, "timed out");
}

#[test]
fn a_source_that_panics_is_one_that_fails() {
    let world = World::of(&[("orders", HALF_MINUTE), ("regions", HALF_MINUTE)]);
    let mut worker = world.worker();
    worker.settle();
    worker.troubles();
    world.origin("orders").fails(Some("panic"));
    world.run(&mut [&mut worker], MIN);
    let failing = world.status("orders").unwrap().failing.unwrap();
    assert!(failing.reason.contains("whose log says how"), "{failing:?}");
    let page = worker.page();
    let internal = [("app", "app"), ("source", "orders"), ("reason", "internal")];
    assert!(page.value("dagpane_source_failures_total", &internal) >= 1.0);
    assert_eq!(world.status("regions").unwrap().failing, None);
    // The lock on the origin's answer is poisoned by the panic it was held through, which is
    // this test's affair and not the worker's.
}

#[test]
fn a_worker_that_is_stopping_starts_no_read_and_goes_on_being_there() {
    let world = World::of(&[("orders", HALF_MINUTE), ("regions", HALF_MINUTE)]);
    let mut worker = world.start(world.options(&["app.toml"]).parallel(1));
    worker.settle_but(is_pull);
    let reading = worker.engine().being_read();
    assert_eq!((worker.running.len(), reading.len()), (1, 1));
    worker.engine().stop();
    assert!(!worker.is_ready());
    assert_eq!(worker.engine().state(), crate::lifecycle::State::Draining);
    for _ in 0..60 {
        world.pass(S);
        worker.settle_but(is_pull);
    }
    assert_eq!(worker.running.len(), 1, "no other");
    let set = worker.engine().set().unwrap().clone();
    let me = worker.common().me;
    let beat = heartbeat(&set, &me).to_string();
    let modified = world.store.objects.lock().unwrap()[&beat].modified;
    assert!(modified >= world.now() - 15 * S);
    let now = world.now();
    assert!(!worker.engine().is_drained(now));
    worker.catch_up();
    assert!(worker.engine().is_drained(now));
    let rows = ["orders", "regions"].map(|source| world.amount(source));
    assert_eq!(
        rows.iter().flatten().count(),
        1,
        "the one that was under way"
    );
}

// ── manifests ─────────────────────────────────────────────────────────────────────────────

#[test]
fn a_source_that_many_apps_have_is_read_once_and_as_often_as_the_most_impatient_asks() {
    let world = World::new();
    world.write("a.toml", &manifest(&[("orders", Some(300))]));
    world.write("b.toml", &manifest(&[("orders", Some(60))]));
    world.write("c.toml", &manifest(&[("orders", None)]));
    let mut worker = world.start(world.options(&["a.toml", "b.toml", "c.toml"]));
    assert_eq!(
        worker.worker.plan(),
        Plan {
            sources: 1,
            apps: 3,
            idle: vec![],
            refused: 0
        }
    );
    world.run(&mut [&mut worker], 10 * MIN);
    assert_eq!(world.origin("orders").asked(), 11);
    assert_eq!(world.status("orders").unwrap().every_secs, Some(60));
    // Each app is told of its own.
    let page = worker.page();
    for app in ["a", "b", "c"] {
        let of = [("app", app), ("source", "orders")];
        assert_eq!(page.value("dagpane_source_rows", &of), 2.0);
        assert_eq!(page.value("dagpane_worker_published_total", &of), 1.0);
    }
    assert_eq!(
        page.value("dagpane_worker_sources", &[("state", "held")]),
        1.0
    );
}

#[test]
fn a_manifest_in_a_directory_that_stops_parsing_keeps_what_it_said_before() {
    let world = World::new();
    world.write("sales.toml", &manifest(&[("orders", HALF_MINUTE)]));
    world.write("stock.toml", &manifest(&[("regions", HALF_MINUTE)]));
    let mut worker = world.start(world.options(&["."]));
    world.run(&mut [&mut worker], MIN);
    assert_eq!(worker.troubles(), Vec::<String>::new());
    assert_eq!(worker.holds(), ["orders", "regions"]);

    // Half saved.
    world.write("sales.toml", "[app]\ntitle = \"Sales");
    let asked = world.origin("orders").asked();
    world.run(&mut [&mut worker], 5 * MIN);
    assert_eq!(worker.holds(), ["orders", "regions"]);
    assert!(world.origin("orders").asked() >= asked + 9);
    let troubles = worker.troubles();
    assert_eq!(troubles.len(), 1, "once: {troubles:?}");
    assert!(
        troubles[0].contains("sales.toml") && troubles[0].contains("what it said before"),
        "{troubles:?}"
    );
    let refused = |worker: &Process| worker.engine().describe()["manifests_refused"].clone();
    let refused_now = refused(&worker);
    assert_eq!(refused_now[0]["reading_the_last_good_one"], true);
    assert!(worker.is_ready());

    // A source that cannot work is as bad as text that does not parse: nothing of it is taken.
    let bad = manifest(&[("orders", HALF_MINUTE), ("fourth", HALF_MINUTE)])
        + "column = [{ name = \"id\", type = \"int\" }, { name = \"id\", type = \"int\" }]\n";
    world.write("sales.toml", &bad);
    world.run(&mut [&mut worker], MIN);
    assert_eq!(worker.holds(), ["orders", "regions"]);
    assert_eq!(worker.troubles().len(), 1);

    // Mended, with a source more; and the other is taken away.
    world.write(
        "sales.toml",
        &manifest(&[("orders", HALF_MINUTE), ("third", None)]),
    );
    std::fs::remove_file(world.path("stock.toml")).unwrap();
    world.run(&mut [&mut worker], MIN);
    assert_eq!(worker.holds(), ["orders", "third"]);
    assert_eq!(refused(&worker), serde_json::json!([]));
    assert_eq!(world.amount("third"), Some(10));
    let asked = world.origin("regions").asked();
    world.run(&mut [&mut worker], 5 * MIN);
    assert_eq!(world.origin("regions").asked(), asked);
    assert_eq!(worker.troubles(), Vec::<String>::new());
    // One worker, and one heartbeat, however many sets it has been in.
    assert_eq!(world.store.names("v1/workers/").len(), 1);
}

#[test]
fn a_manifest_that_is_bad_for_what_is_beside_it_is_good_once_that_is_there() {
    let world = World::new();
    world.write("sales.toml", &manifest(&[("orders", HALF_MINUTE)]));
    let mut options = world.options(&["."]);
    let (make, mounted) = (Arc::clone(&options.make), world.path("ca.pem"));
    options.make = Arc::new(move |spec, base_dir| match mounted.exists() {
        true => make(spec, base_dir),
        false => Err(dagpane_app::ManifestError::Source {
            name: spec.name.clone(),
            reason: "ca.pem is not there".into(),
        }),
    });
    let mut worker = world.start(options);
    world.run(&mut [&mut worker], 5 * MIN);
    assert_eq!(worker.holds(), Vec::<String>::new());
    let troubles = worker.troubles();
    assert!(
        troubles.len() == 1 && troubles[0].contains("nothing is pulled for it"),
        "{troubles:?}"
    );
    world.write("ca.pem", "");
    world.run(&mut [&mut worker], MIN);
    assert_eq!(worker.holds(), ["orders"]);
}

#[test]
fn a_directory_that_cannot_be_listed_for_a_while_is_as_it_was() {
    let world = World::new();
    let apps = world.path("apps");
    std::fs::create_dir(&apps).unwrap();
    world.write("apps/sales.toml", &manifest(&[("orders", HALF_MINUTE)]));
    let mut worker = world.start(world.options(&["apps"]));
    world.run(&mut [&mut worker], MIN);
    std::fs::rename(&apps, world.path("elsewhere")).unwrap();
    world.run(&mut [&mut worker], MIN);
    assert_eq!(worker.holds(), ["orders"]);
    assert_eq!(worker.troubles().len(), 1);
    std::fs::rename(world.path("elsewhere"), &apps).unwrap();
    world.run(&mut [&mut worker], MIN);
    assert_eq!(worker.holds(), ["orders"]);
    assert_eq!(worker.troubles(), Vec::<String>::new());
}

#[test]
fn a_manifest_that_no_request_could_reach_is_skipped_and_said_to_be() {
    let world = World::new();
    world.write("sales.toml", &manifest(&[("orders", HALF_MINUTE)]));
    world.write("My App.toml", &manifest(&[("regions", HALF_MINUTE)]));
    let mut worker = world.start(world.options(&["."]));
    world.run(&mut [&mut worker], MIN);
    assert_eq!(worker.holds(), ["orders"]);
    let troubles = worker.troubles();
    assert!(
        troubles.len() == 1 && troubles[0].contains("skipping"),
        "{troubles:?}"
    );
}

#[test]
fn a_manifest_named_by_itself_is_read_once_and_must_be_good() {
    let world = World::of(&[("orders", HALF_MINUTE)]);
    world.write("bad.toml", "[app");
    for bad in ["bad.toml", "missing.toml"] {
        let error = Worker::open(world.options(&["app.toml", bad])).unwrap_err();
        assert!(error.contains(bad), "{error}");
    }
    let mut worker = world.worker();
    worker.settle();
    world.write("app.toml", "[app");
    world.run(&mut [&mut worker], MIN);
    assert_eq!(worker.holds(), ["orders"]);
    assert_eq!(worker.troubles(), Vec::<String>::new());
}

#[test]
fn a_worker_with_nothing_to_pull_is_there_and_ready() {
    let world = World::new();
    world.write("app.toml", "[app]\ntitle = \"t\"\n");
    let mut worker = world.worker();
    assert_eq!(worker.worker.plan().idle, ["app"]);
    assert!(!worker.is_ready());
    worker.settle();
    assert!(worker.is_ready());
}

#[test]
fn rows_that_change_shape_are_spoken_of() {
    let world = World::new();
    let declared = manifest(&[("orders", HALF_MINUTE)])
        + "column = [{ name = \"id\", type = \"int\" }]\n[[source]]\nname = \"regions\"\n\
           http = { url = \"https://origin.example/regions\" }\nrefresh_secs = 30\n";
    world.write("app.toml", &declared);
    let mut worker = world.worker();
    worker.settle();
    let troubles = worker.troubles();
    assert!(
        troubles.len() == 1
            && troubles[0].contains("does not declare")
            && troubles[0].contains("amount"),
        "{troubles:?}"
    );
    world.origin("regions").set(|answer| {
        answer.csv = "id,total\n1,10\n".into();
        answer.version = Some(2);
    });
    world.run(&mut [&mut worker], 5 * MIN);
    let troubles = worker.troubles();
    assert!(
        troubles.len() == 1
            && troubles[0].contains("regions has other columns than it had: id int, total int"),
        "{troubles:?}"
    );
}

// ── being asked ───────────────────────────────────────────────────────────────────────────

#[test]
fn a_worker_is_ready_when_every_source_of_its_set_has_rows_whoever_reads_them() {
    let world = World::of(&[("orders", HALF_MINUTE), ("regions", HALF_MINUTE)]);
    let (mut one, mut two) = (world.worker(), world.worker());
    world.origin("regions").fails(Some("no such table"));
    world.run(&mut [&mut one, &mut two], MIN);
    // The query of the new release does not work, and the rollout waits, whichever of the two
    // has found that out.
    assert!(!one.is_ready() && !two.is_ready());
    let awaited = one.engine().awaited();
    assert_eq!(awaited, ["a first snapshot of app: regions"]);
    world.origin("regions").fails(None);
    world.run(&mut [&mut one, &mut two], 5 * MIN);
    assert!(one.is_ready() && two.is_ready());
    // Rows that are old are rows.
    world.origin("regions").fails(Some("gone again"));
    world.run(&mut [&mut one, &mut two], 5 * MIN);
    assert!(one.is_ready() && two.is_ready());
}

#[test]
fn a_worker_says_of_every_source_who_has_it_and_of_its_own_how_it_stands() {
    let world = dozen();
    let (mut one, mut two) = (world.worker(), world.worker());
    world.origin("a").fails(Some("the password is hunter2"));
    world.run(&mut [&mut one, &mut two], MIN);
    let described = one.engine().describe();
    assert_eq!(described["kind"], "worker");
    assert_eq!(described["peers"], 2);
    let sources = described["sources"].as_array().unwrap();
    let names: Vec<_> = sources.iter().map(|s| s["source"].clone()).collect();
    assert_eq!(names, DOZEN);
    let ids = [one.worker.id(), two.worker.id()];
    for source in sources {
        let name = source["source"].as_str().unwrap();
        assert_eq!(source["key"], world.key(name).as_str());
        let held = source["held"].as_bool().unwrap();
        assert_eq!(source["worker"], ids[usize::from(!held)]);
        assert_eq!(source["rows"].is_null(), !held || name == "a");
        assert_eq!(source["checked_unix_ms"].is_null(), !held || name == "a");
        assert_eq!(source["failing"].is_null(), !held || name != "a");
    }
    let either = [&one, &two].map(|worker| worker.engine().describe().to_string());
    assert!(either.iter().any(|said| said.contains("unreachable")));
    // Why is in the log and in the status, where whoever may read the rows may read it.
    assert!(either.iter().all(|said| !said.contains("hunter2")));
}

#[test]
fn a_worker_has_figures_for_the_sources_it_holds_now_and_for_no_other() {
    let world = dozen();
    let mut one = world.worker();
    one.settle();
    let page = one.page();
    let gauges = [
        "dagpane_source_rows",
        "dagpane_source_failing",
        "dagpane_source_scheduled",
        "dagpane_source_refresh_interval_seconds",
        "dagpane_source_data_timestamp_seconds",
        "dagpane_source_last_check_timestamp_seconds",
    ];
    for gauge in gauges {
        assert_eq!(page.of(gauge).len(), 12, "{gauge}");
    }
    assert_eq!(page.value("dagpane_ready", &[]), 1.0);
    assert_eq!(page.of("dagpane_connections").len(), 0);
    assert_eq!(
        page.value("dagpane_worker_pull_duration_seconds_count", &[]),
        12.0
    );

    let mut two = world.worker();
    world.run(&mut [&mut one, &mut two], 5 * MIN);
    let (mine, all) = (one.holds().len(), one.page());
    assert!(mine < 12);
    for gauge in gauges {
        assert_eq!(all.of(gauge).len(), mine, "{gauge}");
    }
    let sources = |state| all.value("dagpane_worker_sources", &[("state", state)]);
    assert_eq!(sources("held") + sources("elsewhere"), 12.0);
    assert_eq!(all.value("dagpane_worker_peers", &[]), 2.0);
    // What was counted stays counted.
    assert_eq!(all.of("dagpane_source_checks_total").len(), 36);
    assert_eq!(all.sum("dagpane_worker_published_total"), 12.0);

    // One that takes a source over says of it at once what the last one knew.
    let last = world.status("a").unwrap();
    one.kill();
    two.kill();
    world.pass(MIN);
    world.origin("a").fails(Some("down"));
    let mut three = world.worker();
    three.settle_but(is_pull);
    let page = three.page();
    let a = [("app", "app"), ("source", "a")];
    let last_check = page.value("dagpane_source_last_check_timestamp_seconds", &a);
    assert_eq!(last_check, last.checked_unix_ms as f64 / 1e3);
    assert_eq!(page.value("dagpane_source_rows", &a), 2.0);
    let bytes = page.value("dagpane_worker_published_bytes_total", &a);
    assert_eq!(bytes, 0.0, "there, so that the first is a rise");
}

// ── once ──────────────────────────────────────────────────────────────────────────────────

#[test]
fn once_reads_every_source_whoever_has_it_and_leaves_no_heartbeat() {
    let world = dozen();
    let mut resident = world.worker();
    resident.settle();
    let resident_beats = world.store.names("v1/workers/");
    asked(&world);
    world.pass(S);
    for name in DOZEN {
        // Its version is the same, and it is read all the same.
        world
            .origin(name)
            .set(|answer| answer.csv = "id,amount\n1,12\n".into());
    }
    let mut once = world.start(world.options(&["app.toml"]).once());
    assert_eq!(once.engine().outcome(), None);
    once.settle();
    assert_eq!(once.engine().outcome(), Some(vec![]));
    assert_eq!(asked(&world), (12, 1, 1));
    assert_eq!(world.store.names("v1/workers/"), resident_beats);
    for name in DOZEN {
        assert_eq!(world.amount(name), Some(12));
        assert_eq!(world.status(name).unwrap().expect_by_unix_ms, None);
    }
    // The one that lives there goes on: it finds rows that it has not read, and reads them.
    world.run(&mut [&mut resident], MIN);
    let status = world.status("a").unwrap();
    assert!(status.expect_by_unix_ms.is_some());
    assert_eq!(world.amount("a"), Some(12));
}

/// Or, for up to a day, no reader of it would notice that the worker that lives there has died.
#[test]
fn a_worker_promises_again_what_a_read_of_everything_once_did_not() {
    let world = World::of(&[("daily", Some(86_400))]);
    let mut resident = world.worker();
    resident.settle();
    for change in [false, true] {
        if change {
            world.origin("daily").moves_to(20);
        }
        let mut once = world.start(world.options(&["app.toml"]).once());
        once.settle();
        assert_eq!(world.status("daily").unwrap().expect_by_unix_ms, None);
        world.run(&mut [&mut resident], 80 * S);
        let status = world.status("daily").unwrap();
        assert!(status.expect_by_unix_ms.is_some(), "{change}: {status:?}");
    }
    assert_eq!(world.amount("daily"), Some(20));
    assert_eq!(world.origin("daily").asked(), 3, "once by the resident");
}

/// Nor does it put that off until it has read the source, when it is doing so and that takes hours.
#[test]
fn a_worker_in_the_middle_of_a_long_read_promises_again_as_well() {
    let world = World::of(&[("daily", Some(86_400))]);
    let mut resident = world.worker();
    resident.settle();
    world.run(&mut [&mut resident], 24 * HOUR - S);
    world.pass(S);
    resident.settle_but(is_pull);
    assert_eq!(resident.running.len(), 1);
    world.origin("daily").moves_to(20);
    let mut once = world.start(world.options(&["app.toml"]).once());
    once.settle();
    assert_eq!(world.status("daily").unwrap().expect_by_unix_ms, None);
    for _ in 0..80 {
        world.pass(S);
        resident.settle_but(is_pull);
    }
    assert_eq!(resident.running.len(), 1);
    let status = world.status("daily").unwrap();
    assert!(status.expect_by_unix_ms.is_some(), "{status:?}");
    assert_eq!(world.amount("daily"), Some(20));
}

#[test]
fn once_says_which_sources_failed() {
    let world = World::of(&[("orders", None), ("regions", HALF_MINUTE)]);
    world.origin("regions").fails(Some("no such table"));
    let mut once = world.start(world.options(&["app.toml"]).once());
    once.settle();
    let failed = Some(vec!["app: regions".to_string()]);
    assert_eq!(once.engine().outcome(), failed);
    assert_eq!(world.origin("regions").asked(), 1, "once");
    assert_eq!(once.troubles().len(), 1);
    assert!(world.status("regions").unwrap().failing.is_some());

    // And of a store that does not answer, all of them.
    world.fault(|_, _| Verdict::Fail(down()));
    let mut once = world.start(world.options(&["app.toml"]).once());
    once.settle();
    assert_eq!(once.engine().outcome().unwrap().len(), 2);
}

/// The one that gets in between may have read its rows before the run began. Whoever gets in after
/// that one has seen its rows there before it read its own, or could not have published them.
#[test]
fn once_that_is_overtaken_at_every_try_leaves_rows_that_were_read_since_it_began() {
    let world = World::of(&[("orders", None)]);
    let origin = world.origin("orders");
    // One that is the only one there, as far as it knows.
    let another = || {
        for beat in world.store.names("v1/workers/") {
            world.store.objects.lock().unwrap().remove(&beat);
        }
        let mut worker = world.worker();
        worker.settle_but(is_pull);
        assert_eq!(worker.running.len(), 1);
        worker
    };
    another().catch_up();
    assert_eq!(world.amount("orders"), Some(10));

    // It has read 20, and has not published it when the run begins.
    origin.moves_to(20);
    let (has_read, read) = std::sync::mpsc::channel();
    let (publish, may_publish) = std::sync::mpsc::channel();
    origin.set(|answer| {
        answer.after = Some(Box::new(move || {
            has_read.send(()).unwrap();
            may_publish.recv().unwrap();
        }));
    });
    let mut early = another();
    let early = std::thread::spawn(move || early.catch_up());
    read.recv().unwrap();

    origin.moves_to(30);
    let mut once = world.start(world.options(&["app.toml"]).once());
    let mut try_again = |meanwhile: Meanwhile| {
        once.settle_but(is_pull);
        assert_eq!(once.running.len(), 1);
        origin.set(|answer| answer.after = Some(meanwhile));
        once.catch_up();
        (world.amount("orders"), once.engine().outcome())
    };
    let first = try_again(Box::new(move || {
        publish.send(()).unwrap();
        early.join().unwrap();
    }));
    assert_eq!(
        first,
        (Some(20), None),
        "older than what it has read itself"
    );
    for (amount, outcome) in [(40, None), (50, Some(vec![]))] {
        let (moves, mut other) = (Arc::clone(&origin), another());
        let tried = try_again(Box::new(move || {
            moves.moves_to(amount);
            other.catch_up();
        }));
        assert_eq!(tried, (Some(amount as i64), outcome));
    }
}

#[test]
fn once_gives_up_on_a_read_that_never_ends() {
    let world = World::of(&[("orders", None)]);
    let mut once = world.start(world.options(&["app.toml"]).once());
    once.settle_but(is_pull);
    world.pass(3 * MIN);
    once.settle_but(is_pull);
    assert_eq!(once.engine().outcome(), None);
    world.pass(2 * MIN);
    once.settle_but(is_pull);
    assert_eq!(once.engine().outcome().unwrap().len(), 1);
    let failing = world.status("orders").unwrap().failing.unwrap();
    assert!(failing.reason.contains("has not finished"), "{failing:?}");
}

// ── on a clock that runs ──────────────────────────────────────────────────────────────────

/// `GET path` from the listener at `at`, and the status it is answered with.
async fn get(at: std::net::SocketAddr, path: &str) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut socket = tokio::net::TcpStream::connect(at).await.unwrap();
    let ask = format!("GET {path} HTTP/1.1\r\nHost: worker\r\nConnection: close\r\n\r\n");
    socket.write_all(ask.as_bytes()).await.unwrap();
    let mut answer = String::new();
    socket.read_to_string(&mut answer).await.unwrap();
    let status = answer.split(' ').nth(1).unwrap().parse().unwrap();
    let (_, body) = answer.split_once("\r\n\r\n").unwrap();
    (status, body.to_string())
}

/// Wait for `true`, for a second at the most.
async fn until(mut what: impl AsyncFnMut() -> bool) {
    for _ in 0..200 {
        if what().await {
            return;
        }
        sleep(Duration::from_millis(5)).await;
    }
    panic!("it did not come to pass");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_worker_answers_its_probes_and_stops_when_it_is_told_with_a_read_under_way() {
    let world = World::of(&[("orders", Some(1)), ("regions", None)]);
    // A read that ends when the test does.
    let (end, hangs) = std::sync::mpsc::channel::<()>();
    world.origin("regions").set(|answer| {
        answer.before = Some(Box::new(move || {
            let _ = hangs.recv();
        }));
    });
    let mut options = world.options(&["app.toml"]);
    options.clock = system_clock();
    let worker = Worker::open(options).unwrap();
    let admin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = admin.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let drain = Duration::from_millis(300);
    let running = tokio::spawn(worker.run(admin, drain, async {
        let _ = stopped.await;
    }));

    until(async || world.amount("orders").is_some()).await;
    let (status, body) = get(at, "/healthz").await;
    assert_eq!(status, 200);
    let healthz: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(healthz["sources"].as_array().unwrap().len(), 2);
    assert_eq!(
        (&healthz["state"], &healthz["ready"]),
        (&"serving".into(), &false.into())
    );
    let (status, body) = get(at, "/readyz").await;
    assert_eq!(status, 503);
    assert!(body.contains("a first snapshot of app: regions"), "{body}");
    let (status, page) = get(at, "/metrics").await;
    assert_eq!(status, 200);
    let page = Exposition::parse(&page);
    assert_eq!(page.value("dagpane_ready", &[]), 0.0);
    assert_eq!(world.store.names("v1/workers/").len(), 1);

    let told = Instant::now();
    stop.send(()).unwrap();
    until(async || get(at, "/readyz").await.1.contains("draining")).await;
    assert_eq!(get(at, "/healthz").await.0, 200, "alive, until it is not");
    running.await.unwrap();
    let took = told.elapsed();
    assert!(
        took >= drain && took < drain + Duration::from_millis(700),
        "{took:?}"
    );
    assert_eq!(world.store.names("v1/workers/"), Vec::<String>::new());
    // The read comes back to a worker that has gone, and writes nothing beside the next one.
    end.send(()).unwrap();
    let origin = world.origin("regions");
    until(async || origin.loaded() == 1).await;
    sleep(Duration::from_millis(50)).await;
    assert_eq!(world.status("regions"), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_that_is_told_to_stop_lets_a_read_finish_and_publishes_it() {
    let world = World::of(&[("orders", Some(1))]);
    let (end, slow) = std::sync::mpsc::channel::<()>();
    world.origin("orders").set(|answer| {
        answer.before = Some(Box::new(move || {
            let _ = slow.recv();
        }));
    });
    let mut options = world.options(&["app.toml"]);
    options.clock = system_clock();
    let worker = Worker::open(options).unwrap();
    let admin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = world.origin("orders");
    let stop = async move {
        until(async || origin.loaded() == 1).await;
        // Once it has been told, and not before.
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            let _ = end.send(());
        });
    };
    let told = Instant::now();
    worker.run(admin, Duration::from_secs(60), stop).await;
    assert!(told.elapsed() < Duration::from_secs(2));
    assert_eq!(world.amount("orders"), Some(10));
    assert_eq!(world.origin("orders").loaded(), 1, "and no other is begun");
    assert_eq!(world.store.names("v1/workers/"), Vec::<String>::new());
}

#[tokio::test]
async fn once_is_over_when_everything_has_been_read() {
    let world = dozen();
    let mut options = world.options(&["app.toml"]).once();
    options.clock = system_clock();
    let done = Worker::open(options)
        .unwrap()
        .once(std::future::pending())
        .await;
    assert_eq!(
        done,
        Once {
            sources: 12,
            failed: vec![],
            interrupted: false
        }
    );
    assert_eq!(asked(&world), (12, 1, 1));
}

#[tokio::test]
async fn once_can_be_interrupted() {
    let world = World::of(&[("orders", None)]);
    let (end, hangs) = std::sync::mpsc::channel::<()>();
    world.origin("orders").set(|answer| {
        answer.before = Some(Box::new(move || {
            let _ = hangs.recv();
        }));
    });
    let mut options = world.options(&["app.toml"]).once();
    options.clock = system_clock();
    let soon = sleep(Duration::from_millis(50));
    let done = Worker::open(options).unwrap().once(soon).await;
    assert!(done.interrupted);
    assert_eq!(done.failed, ["app: orders"]);
    end.send(()).unwrap();
}
