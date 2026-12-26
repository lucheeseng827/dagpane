//! A source that is a folder of files on this machine: the newest of them, or all of them as one
//! table.
//!
//! ```text
//!   data/orders/               newest: one file, the last one written
//!     2026-12/part-0.csv       all:    every file, in the order of their paths
//!     2026-12/part-1.csv
//!     _tmp/part-2.csv          not read: `_` and `.` hide a name, as they do in a bucket
//! ```
//!
//! It is what [`crate::file`] is for one file and the `bucket` source is for a prefix, and it reads
//! as they do: every file in the folder and the folders in it, of one format, held together to one
//! limit of rows and one of bytes. Several CSV or JSON files have the columns any of them has;
//! several Parquet files must have the same ones.
//!
//! **A file half written is read half written.** Nothing on a disk says that a writer has finished.
//! One that writes beside the folder, or under a name that starts with `.` or `_`, and renames the
//! file into place when it is whole is never read too early.
//!
//! **Links are followed**, to files and to folders, because that is how a mounted `ConfigMap` and a
//! checkout that is swapped whole are laid out. A folder that is reached twice is refused: its rows
//! would be counted twice.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use dagpane_core::frame::{Frame, FrameBuilder};
use dagpane_core::ColumnType;

use crate::file::{FileFormat, FileSource};
use crate::read::Part;
#[cfg(feature = "parquet")]
use crate::several::Several;
use crate::several::{hidden, lake_refusal, lake_tables, wanted};
use crate::version::{Version, VersionPart};
use crate::{Loaded, Source, SourceError};

/// The most files a folder may have under it.
pub const MAX_FILES: usize = 100_000;

/// Which files of the folder a source reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// The one written last; of two written at once, the one whose path sorts last.
    Newest,
    /// Every one, in the order of their paths — or, of them, this many of the newest.
    All {
        /// How many of the newest; every file for `None`.
        last: Option<usize>,
    },
}

/// The files in a folder, read as one source.
#[derive(Clone, Debug)]
pub struct FolderSource {
    path: PathBuf,
    pick: Pick,
    pattern: Option<String>,
    /// What every file is read as; what its name says for `None`.
    format: Option<FileFormat>,
    /// What each file is read with, whichever it is.
    read: FileSource,
}

/// One file under the folder.
#[derive(Clone, Debug)]
struct Entry {
    /// Its path beneath the folder, with `/` between the parts.
    name: String,
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
}

impl FolderSource {
    /// The files of the folder at `path`. `read` is how each is read — its limits, columns and the
    /// rest — and its own path and format count for nothing. `format` is what every file is, and
    /// `None` leaves it to their names.
    pub fn new(
        path: impl Into<PathBuf>,
        pick: Pick,
        format: Option<FileFormat>,
        read: FileSource,
    ) -> FolderSource {
        FolderSource {
            path: path.into(),
            pick,
            pattern: None,
            format,
            read,
        }
    }

    /// Read only the files whose name — the last part of the path — matches `pattern`: `*` any run
    /// of characters, `?` any one. Without one, every file whose name does not start with `_` or
    /// `.`. A folder that starts so is never looked in.
    pub fn with_match(mut self, pattern: impl Into<String>) -> FolderSource {
        self.pattern = Some(pattern.into());
        self
    }

    /// Every file there is now, whichever of them would be read: what somebody watching the folder
    /// watches.
    ///
    /// # Errors
    ///
    /// [`SourceError`] for a folder that cannot be listed.
    pub fn files(&self) -> Result<Vec<PathBuf>, SourceError> {
        let (entries, _) = self.list()?;
        Ok(entries.into_iter().map(|entry| entry.path).collect())
    }

    /// The files under the folder that match, in the order of their paths, and the paths that show
    /// a lake table.
    fn list(&self) -> Result<(Vec<Entry>, Vec<String>), SourceError> {
        let mut entries = Vec::new();
        let mut lake = Vec::new();
        let mut seen: HashMap<PathBuf, String> = HashMap::new();
        let mut folders = vec![(self.path.clone(), String::new())];
        while let Some((folder, prefix)) = folders.pop() {
            let real = std::fs::canonicalize(&folder).map_err(|e| self.failed(&folder, &e))?;
            if let Some(before) = seen.insert(real, prefix.clone()) {
                return Err(self.unreadable(format!(
                    "`{prefix}` and `{before}` are one folder, by a link, and its rows would be \
                     counted twice; point the source at one of them"
                )));
            }
            for entry in std::fs::read_dir(&folder).map_err(|e| self.failed(&folder, &e))? {
                let path = entry.map_err(|e| self.failed(&folder, &e))?.path();
                let Some(last) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                    continue;
                };
                let name = format!("{prefix}{last}");
                if last == "_delta_log" {
                    lake.push(format!("{name}/"));
                }
                // Before it is looked at: what a writer hides may be gone by the time it is.
                if hidden(&last) && !wanted(self.pattern.as_deref(), &last) {
                    continue;
                }
                let meta = std::fs::metadata(&path).map_err(|e| self.failed(&path, &e))?;
                if meta.is_dir() {
                    if !hidden(&last) {
                        folders.push((path, format!("{name}/")));
                    }
                    continue;
                }
                if !meta.is_file() {
                    continue;
                }
                if name.contains("metadata/") {
                    lake.push(name.clone());
                }
                if !wanted(self.pattern.as_deref(), &last) {
                    continue;
                }
                if entries.len() == MAX_FILES {
                    return Err(self.unreadable(format!(
                        "there are more than {MAX_FILES} files under it; point the source at a \
                         folder in it, or have whatever writes them write fewer, larger ones"
                    )));
                }
                entries.push(Entry {
                    name,
                    path,
                    len: meta.len(),
                    modified: meta.modified().ok(),
                });
            }
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok((entries, lake))
    }

    /// The files read now, in the order of their paths.
    fn chosen(&self) -> Result<Vec<Entry>, SourceError> {
        let (mut entries, lake) = self.list()?;
        if let Pick::All { .. } = self.pick {
            let tables = lake_tables(lake.iter().map(String::as_str));
            let read = |table: &str| entries.iter().any(|e| e.name.starts_with(table));
            if let Some((table, format)) = tables.iter().find(|(table, _)| read(table)) {
                return Err(self.misconfigured(lake_refusal(table, format, "the whole folder")));
            }
        }
        if entries.is_empty() {
            // Retryable: a folder being replaced is empty for a moment.
            return Err(self.unreachable(match &self.pattern {
                Some(pattern) => format!("no file in the folder matches `{pattern}`"),
                None => "there is no file in the folder".to_string(),
            }));
        }
        let keep = match self.pick {
            Pick::Newest => 1,
            Pick::All { last } => last.unwrap_or(usize::MAX),
        };
        if entries.len() > keep {
            entries.sort_by(|a, b| (b.modified, &b.name).cmp(&(a.modified, &a.name)));
            entries.truncate(keep);
            entries.sort_by(|a, b| a.name.cmp(&b.name));
        }
        Ok(entries)
    }

    /// What `entries` are read as, which is one format or a refusal.
    fn one_format(&self, entries: &[Entry]) -> Result<FileFormat, SourceError> {
        let mut one: Option<(FileFormat, &str)> = None;
        for entry in entries {
            let format = self
                .format
                .or_else(|| FileFormat::of_extension(&entry.path))
                .ok_or_else(|| {
                    self.misconfigured(format!(
                        "`{}` has none of the extensions {}; name the source's `format`, or leave \
                         the file out with `match`",
                        entry.name,
                        FileFormat::EXTENSIONS
                    ))
                })?;
            match one {
                None => one = Some((format, &entry.name)),
                Some((first, _)) if first == format => {}
                Some((first, of)) => {
                    return Err(self.unreadable(format!(
                        "`{}` is {format} where `{of}` is {first}; `select = \"all\"` reads files \
                         of one format",
                        entry.name
                    )))
                }
            }
        }
        let (format, _) = one.ok_or_else(|| self.unreadable("no file was selected".to_string()))?;
        if let Some(reason) = format.not_compiled_reason() {
            return Err(self.misconfigured(reason));
        }
        self.read
            .text_read()
            .check(format)
            .map_err(|e| e.of(self.describe()))?;
        Ok(format)
    }

    /// The bytes of every text file, as they are on disk. They are held together, which the limit
    /// allows for: deciding a column over all of them takes every one before the first is kept.
    fn texts(&self, entries: &[Entry], format: FileFormat) -> Result<Vec<Vec<u8>>, SourceError> {
        let (_, most) = self.read.limits_held_to();
        let total = entries
            .iter()
            .fold(0u64, |sum, e| sum.saturating_add(e.len));
        if total > most {
            return Err(self.unreadable(format!(
                "the {} files selected are {total} bytes, over this source's limit of {most} bytes",
                entries.len()
            )));
        }
        // What the listing said may have grown since, so what is read is counted too.
        let mut left = most;
        entries
            .iter()
            .map(|entry| {
                let bytes = self
                    .file(entry, format)
                    .with_max_bytes(left)
                    .bytes()
                    .map_err(|e| self.of_folder(entry, e))?;
                left = left.saturating_sub(bytes.len() as u64);
                Ok(bytes)
            })
            .collect()
    }

    fn parts<'a>(entries: &'a [Entry], texts: &'a [Vec<u8>]) -> Vec<Part<'a>> {
        entries
            .iter()
            .zip(texts)
            .map(|(entry, bytes)| Part {
                file: Some(&entry.name),
                name: Some(&entry.name),
                bytes,
            })
            .collect()
    }

    fn file(&self, entry: &Entry, format: FileFormat) -> FileSource {
        self.read.for_file(&entry.path, format)
    }

    /// `e` of one file, as this source's own.
    fn of_folder(&self, entry: &Entry, e: SourceError) -> SourceError {
        let named = |reason: String| format!("`{}`: {reason}", entry.name);
        match e {
            SourceError::Unreachable { reason, .. } => self.unreachable(named(reason)),
            SourceError::Unreadable { reason, .. } => self.unreadable(named(reason)),
            SourceError::Misconfigured { reason, .. } => self.misconfigured(named(reason)),
            // Of a pushed batch, which no file is.
            refused @ SourceError::Refused { .. } => refused,
        }
    }

    fn failed(&self, path: &Path, e: &std::io::Error) -> SourceError {
        let reason = format!("{}: {e}", path.display());
        match e.kind() {
            // It was there when the source was written, and a retry will not make it a folder.
            std::io::ErrorKind::NotADirectory => self.misconfigured(format!(
                "{reason}: `select` chooses among the files of a folder; leave it out to read the \
                 one file"
            )),
            _ => self.unreachable(reason),
        }
    }

    fn unreachable(&self, reason: String) -> SourceError {
        SourceError::Unreachable {
            source: self.describe(),
            reason,
        }
    }

    fn unreadable(&self, reason: String) -> SourceError {
        SourceError::Unreadable {
            source: self.describe(),
            reason,
        }
    }

    fn misconfigured(&self, reason: String) -> SourceError {
        SourceError::Misconfigured {
            source: self.describe(),
            reason,
        }
    }

    #[cfg(feature = "parquet")]
    fn several<'a>(
        entries: &'a [Entry],
        unreadable: &'a dyn Fn(String) -> SourceError,
    ) -> Several<'a, Entry> {
        Several {
            what: "files",
            items: entries,
            name: |entry| &entry.name,
            unreadable,
        }
    }

    #[cfg(feature = "parquet")]
    fn parquet_schema(&self, entries: &[Entry]) -> Result<Vec<(String, ColumnType)>, SourceError> {
        crate::several::one_schema(
            Self::several(entries, &|why| self.unreadable(why)),
            |entry| {
                self.file(entry, FileFormat::Parquet)
                    .schema()
                    .map_err(|e| self.of_folder(entry, e))
            },
        )
    }

    #[cfg(feature = "parquet")]
    fn parquet_load(
        &self,
        entries: &[Entry],
        into: Box<dyn FrameBuilder>,
    ) -> Result<Arc<dyn Frame>, SourceError> {
        let (rows, bytes) = self.read.limits_held_to();
        crate::several::load_each(
            Self::several(entries, &|why| self.unreadable(why)),
            crate::several::Limits { rows, bytes },
            into,
            |entry, left, part| {
                self.file(entry, FileFormat::Parquet)
                    .with_limits(left.rows, left.bytes)
                    .load(part)
                    .map(|_| ())
                    .map_err(|e| self.of_folder(entry, e))
            },
        )
    }

    /// Never reached: [`FolderSource::one_format`] refused it.
    #[cfg(not(feature = "parquet"))]
    fn parquet_schema(&self, _: &[Entry]) -> Result<Vec<(String, ColumnType)>, SourceError> {
        Err(self.not_compiled())
    }

    #[cfg(not(feature = "parquet"))]
    fn parquet_load(
        &self,
        _: &[Entry],
        _: Box<dyn FrameBuilder>,
    ) -> Result<Arc<dyn Frame>, SourceError> {
        Err(self.not_compiled())
    }

    #[cfg(not(feature = "parquet"))]
    fn not_compiled(&self) -> SourceError {
        self.misconfigured(
            FileFormat::Parquet
                .not_compiled_reason()
                .unwrap_or_default(),
        )
    }
}

impl Source for FolderSource {
    fn describe(&self) -> String {
        format!("folder {}", self.path.display())
    }

    /// The file at `path`, read as one of the folder's.
    fn at_path(&self, path: &Path) -> Option<Arc<dyn Source>> {
        let format = self.format.or_else(|| FileFormat::of_extension(path))?;
        Some(Arc::new(self.read.for_file(path, format)))
    }

    fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
        let entries = self.chosen()?;
        let format = self.one_format(&entries)?;
        if let [entry] = entries.as_slice() {
            return self
                .file(entry, format)
                .schema()
                .map_err(|e| self.of_folder(entry, e));
        }
        if format == FileFormat::Parquet {
            return self.parquet_schema(&entries);
        }
        let texts = self.texts(&entries, format)?;
        self.read
            .text_read()
            .schema(format, &Self::parts(&entries, &texts))
            .map_err(|e| e.of(self.describe()))
    }

    fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
        self.load_labelled(into).map(|loaded| loaded.frame)
    }

    /// The rows, and the label of the file they came from where that is one file.
    fn load_labelled(&self, into: Box<dyn FrameBuilder>) -> Result<Loaded, SourceError> {
        let entries = self.chosen()?;
        let format = self.one_format(&entries)?;
        if let [entry] = entries.as_slice() {
            return self
                .file(entry, format)
                .load_labelled(into)
                .map_err(|e| self.of_folder(entry, e));
        }
        let frame = if format == FileFormat::Parquet {
            self.parquet_load(&entries, into)?
        } else {
            let texts = self.texts(&entries, format)?;
            self.read
                .text_read()
                .load(format, &Self::parts(&entries, &texts), into)
                .map_err(|e| e.of(self.describe()))?
        };
        Ok(Loaded { frame, label: None })
    }

    /// The path, length and modification time of each file read, and nothing of what is in them.
    /// What [`FileSource`]'s version cannot see, this cannot either.
    fn version(&self) -> Result<Version, SourceError> {
        let entries = self.chosen()?;
        let mut parts = vec![VersionPart::Num(entries.len() as u64)];
        for entry in &entries {
            let Some(modified) = entry
                .modified
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            else {
                // A length alone is not a staleness check worth trusting.
                return Ok(Version::unknowable());
            };
            parts.push(VersionPart::Text(&entry.name));
            parts.push(VersionPart::Num(entry.len));
            parts.push(VersionPart::Num(
                modified.as_nanos().min(u64::MAX as u128) as u64
            ));
        }
        Ok(Version::of(b'd', &parts))
    }
}
