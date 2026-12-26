//! The sources a worker is given to read: every `http`, `sql` and `bucket` source of some
//! manifests, each once however many apps have it.
//!
//! The manifests are parsed and their sources built, and nothing more: an app is not compiled,
//! which would read every one of its sources to check the cells over them. So a manifest whose
//! query is right and whose cells are not is one a worker pulls for, and `dagpane check` is what
//! finds it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dagpane_app::manifest::{self, ManifestError, SourceSpec};
use dagpane_app::snapshot::{SourceKey, WorkerSet};
use dagpane_app::source::{every_secs, is_pulled, source_key};
use dagpane_app::SourceReader;
use dagpane_host::AppId;

/// Makes the reader of a source, its paths resolved against a directory: [`SourceReader::new`],
/// and in a test whatever stands in for an origin.
pub(super) type MakeReader =
    Arc<dyn Fn(&SourceSpec, &Path) -> Result<SourceReader, ManifestError> + Send + Sync>;

/// One source to read, under every name some app has for it.
#[derive(Debug)]
pub(super) struct Sourced {
    pub(super) key: SourceKey,
    /// The app and the source's name in it, in the order the manifests were given. Never empty.
    pub(super) names: Vec<(String, String)>,
    /// The shortest interval any of them asks for, in seconds. `None` when none asks for one.
    pub(super) every_secs: Option<u64>,
    pub(super) reader: SourceReader,
    /// [`Source::describe`](dagpane_app::Source::describe), asked once.
    pub(super) from: String,
}

impl Sourced {
    /// Its interval in milliseconds.
    pub(super) fn every(&self) -> Option<u64> {
        self.every_secs.map(|secs| secs.saturating_mul(1000))
    }
}

/// `sales: orders`, as a log line names it, and that there are others.
impl fmt::Display for Sourced {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (app, source) = &self.names[0];
        write!(f, "{app}: {source}")?;
        match self.names.len() - 1 {
            0 => Ok(()),
            1 => write!(f, " (and 1 other app's)"),
            more => write!(f, " (and {more} other apps')"),
        }
    }
}

/// Every source some manifests have for a worker, and what is wrong with the rest of them.
#[derive(Clone, Debug)]
pub(super) struct Roster {
    /// What makes the workers that have these sources one set.
    pub(super) set: WorkerSet,
    pub(super) sources: BTreeMap<SourceKey, Arc<Sourced>>,
    /// How many apps were read, whether or not they have anything to pull.
    pub(super) apps: usize,
    /// The apps that have nothing for a worker.
    pub(super) idle: Vec<String>,
    /// What could not be read or cannot work, and why. Whatever was good before still counts.
    pub(super) problems: BTreeMap<PathBuf, Problem>,
    /// Manifests in the directories under names that no app can have.
    pub(super) skipped: BTreeSet<PathBuf>,
}

/// A manifest or a directory that is not as it should be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Problem {
    pub(super) reason: String,
    /// Whether an earlier version of it was good, and is what is still being read.
    pub(super) kept: bool,
}

/// One app's manifest, read.
#[derive(Debug)]
struct App {
    name: String,
    sources: Vec<Entry>,
}

/// A source of one app.
#[derive(Debug)]
struct Entry {
    name: String,
    key: SourceKey,
    every_secs: Option<u64>,
    reader: SourceReader,
}

/// A path somebody gave.
#[derive(Debug)]
enum Given {
    /// A manifest, read once, as `dagpane serve` reads its own: a rollout replaces the process.
    File(App),
    /// A directory of them, read again at every beat, as `dagpane host` does at every request.
    Dir {
        path: PathBuf,
        found: BTreeMap<PathBuf, Found>,
        /// Manifests in it under names that no app can have.
        skipped: BTreeSet<PathBuf>,
        /// Why it could not be listed last time.
        unlisted: Option<String>,
    },
}

/// A manifest in a directory.
#[derive(Debug, Default)]
struct Found {
    /// The text last looked at, good or bad: what it is not worth parsing twice.
    text: Option<String>,
    /// The last version of it that was good.
    app: Option<App>,
    /// Why the one there now is not.
    problem: Option<String>,
}

/// The manifests a worker was given, as last read.
pub(super) struct Manifests {
    given: Vec<Given>,
    make: MakeReader,
}

impl fmt::Debug for Manifests {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Manifests")
            .field("given", &self.given)
            .finish_non_exhaustive()
    }
}

impl Manifests {
    /// Read every one of `paths`: a manifest, or a directory of them.
    ///
    /// `Err` for a file that is not there, does not parse or has a source that cannot work, and for
    /// a directory that cannot be listed. A manifest *in* a directory that is any of those is a
    /// problem of the roster's and stops nothing: it is one app of however many.
    pub(super) fn open(paths: &[PathBuf], make: MakeReader) -> Result<Manifests, String> {
        let mut given = Vec::new();
        for path in paths {
            if path.is_dir() {
                // For the error alone: `reread` lists it again, and does the work.
                std::fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))?;
                given.push(Given::Dir {
                    path: path.clone(),
                    found: BTreeMap::new(),
                    skipped: BTreeSet::new(),
                    unlisted: None,
                });
            } else {
                let app = std::fs::read_to_string(path)
                    .map_err(|e| e.to_string())
                    .and_then(|text| read(path, &text, &make))
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                given.push(Given::File(app));
            }
        }
        let mut manifests = Manifests { given, make };
        manifests.reread();
        Ok(manifests)
    }

    /// Look at the directories again. A manifest that is new, or was edited, is read; one that no
    /// longer is good keeps the last version of it that was; and only one whose file is gone takes
    /// its sources with it. A directory that cannot be listed is as it was.
    ///
    /// Half-saved is what a manifest often is for a moment, and dropping its sources for that
    /// moment would have every page over them say that nobody is reading them.
    ///
    /// Whether anything is different now.
    pub(super) fn reread(&mut self) -> bool {
        let mut moved = false;
        for given in &mut self.given {
            let Given::Dir {
                path,
                found,
                skipped,
                unlisted,
            } = given
            else {
                continue;
            };
            let listed = match manifests_in(path) {
                Ok(listed) => listed,
                Err(e) => {
                    let why = Some(e.to_string());
                    moved |= *unlisted != why;
                    *unlisted = why;
                    continue;
                }
            };
            moved |= unlisted.take().is_some();
            let (apps, other): (BTreeSet<_>, BTreeSet<_>) =
                listed.into_iter().partition(|path| names_an_app(path));
            moved |= *skipped != other;
            *skipped = other;
            let before = found.len();
            found.retain(|path, _| apps.contains(path));
            moved |= found.len() != before;
            for path in apps {
                let text = match std::fs::read_to_string(&path) {
                    Ok(text) => text,
                    // Between the listing and the read.
                    Err(e) if e.kind() == ErrorKind::NotFound => {
                        moved |= found.remove(&path).is_some();
                        continue;
                    }
                    Err(e) => {
                        let why = Some(e.to_string());
                        let entry = found.entry(path).or_default();
                        entry.text = None;
                        moved |= entry.problem != why;
                        entry.problem = why;
                        continue;
                    }
                };
                let entry = found.entry(path.clone()).or_default();
                let edited = entry.text.as_ref() != Some(&text);
                // One that is bad is looked at again though nobody edited it: what is wrong may
                // be beside it, a file it names that is not mounted yet.
                if !edited && entry.problem.is_none() {
                    continue;
                }
                let problem = match read(&path, &text, &self.make) {
                    Ok(app) => {
                        entry.app = Some(app);
                        None
                    }
                    Err(problem) => Some(problem),
                };
                moved |= edited || entry.problem != problem;
                entry.problem = problem;
                entry.text = Some(text);
            }
        }
        moved
    }

    /// Every source there is to read, as the manifests stand.
    pub(super) fn roster(&self) -> Roster {
        let mut problems = BTreeMap::new();
        let mut all_skipped = BTreeSet::new();
        let mut apps: Vec<&App> = Vec::new();
        for given in &self.given {
            match given {
                Given::File(app) => apps.push(app),
                Given::Dir {
                    path,
                    found,
                    skipped,
                    unlisted,
                } => {
                    let mut problem = |path: &PathBuf, reason: &Option<String>, kept: bool| {
                        if let Some(reason) = reason.clone() {
                            problems.insert(path.clone(), Problem { reason, kept });
                        }
                    };
                    problem(path, unlisted, !found.is_empty());
                    for (path, found) in found {
                        apps.extend(&found.app);
                        problem(path, &found.problem, found.app.is_some());
                    }
                    all_skipped.extend(skipped.iter().cloned());
                }
            }
        }
        let mut sources: BTreeMap<SourceKey, Sourced> = BTreeMap::new();
        for (app, entry) in apps
            .iter()
            .flat_map(|app| app.sources.iter().map(move |entry| (app, entry)))
        {
            let name = (app.name.clone(), entry.name.clone());
            match sources.get_mut(&entry.key) {
                Some(there) => {
                    // The shortest, and any is shorter than none.
                    there.every_secs = match (there.every_secs, entry.every_secs) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    };
                    if !there.names.contains(&name) {
                        there.names.push(name);
                    }
                }
                None => {
                    let sourced = Sourced {
                        key: entry.key.clone(),
                        names: vec![name],
                        every_secs: entry.every_secs,
                        reader: entry.reader.clone(),
                        from: entry.reader.source().describe(),
                    };
                    sources.insert(entry.key.clone(), sourced);
                }
            }
        }
        Roster {
            set: WorkerSet::of(sources.values().map(|s| (&s.key, s.every_secs))),
            sources: sources
                .into_iter()
                .map(|(key, sourced)| (key, Arc::new(sourced)))
                .collect(),
            apps: apps.len(),
            idle: apps
                .iter()
                .filter(|app| app.sources.is_empty())
                .map(|app| app.name.clone())
                .collect(),
            problems,
            skipped: all_skipped,
        }
    }
}

/// Every `*.toml` in `dir`, in order.
fn manifests_in(dir: &Path) -> std::io::Result<BTreeSet<PathBuf>> {
    let mut found = BTreeSet::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "toml") {
            found.insert(path);
        }
    }
    Ok(found)
}

/// Whether a manifest in a directory is an app: whether its file's stem is a name `dagpane host`
/// could route to. One it would skip is one whose rows nobody would read.
fn names_an_app(path: &Path) -> bool {
    let stem = path.file_stem().and_then(|stem| stem.to_str());
    stem.is_some_and(|stem| AppId::parse(stem).is_ok())
}

/// What a worker needs of the manifest `text`, which was read from `path`.
fn read(path: &Path, text: &str, make: &MakeReader) -> Result<App, String> {
    let manifest = manifest::parse(text).map_err(|e| e.to_string())?;
    let base = path.parent().unwrap_or(Path::new("."));
    let entry = |spec: &SourceSpec| -> Result<Entry, ManifestError> {
        Ok(Entry {
            name: spec.name.clone(),
            key: source_key(spec)?,
            every_secs: every_secs(spec),
            reader: make(spec, base)?,
        })
    };
    let sources = manifest
        .source
        .iter()
        .filter(|spec| is_pulled(spec))
        .map(entry)
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    // As `dagpane serve` names an app whose file has no name that is text.
    let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("app");
    Ok(App {
        name: name.to_string(),
        sources,
    })
}
