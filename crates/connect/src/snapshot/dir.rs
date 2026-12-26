//! A store in a directory: one machine's disk, or a volume several of them mount.

use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher as _};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use dagpane_core::digest::Hasher;

use super::path::{StoreDir, StorePath};
use super::store::{Expect, Got, Listed, Put, Store, StoreError};

/// What a file being written is called until it is whole. A dot first: no path a store is given
/// has one, and no listing shows one.
const TEMPORARY: &str = ".tmp-";

/// How long after its last write a temporary file belongs to nobody, by the filesystem's clock.
const ABANDONED_MS: u64 = 60 * 60 * 1000;

/// The most bytes of an object given an ETag. A status is under it and a snapshot, which nobody
/// writes twice, need not be digested to be read.
const TAGGED: usize = 1024 * 1024;

/// One write at a time in this process, whichever [`DirStore`] it is through, so that what a write
/// expects is still so when it lands.
static WRITING: Mutex<()> = Mutex::new(());

/// A store of files under one directory.
///
/// A write goes to a temporary file beside its target, is flushed to the disk and takes the
/// target's name, so a reader finds the whole of the old file or the whole of the new one, and a
/// machine that stops half way leaves a file that no listing shows. The next write to that
/// directory deletes one that has not been written for an hour.
///
/// # What an expectation means here
///
/// An object's ETag is a digest of its bytes, so a write that expects one lands if the file still
/// holds those bytes. Within a process that is exact. Between two, [`Expect::Absent`] is exact
/// wherever the filesystem has hard links, and [`Expect::Tag`] is not: the file is read, then
/// replaced, and of two processes that do both in the same moment each is told that it wrote and
/// the last one's bytes stay. What is written here is made to survive that.
///
/// # Times
///
/// A file's modified time is the filesystem's — on a network volume, its server's.
#[derive(Debug)]
pub struct DirStore {
    root: PathBuf,
}

impl DirStore {
    /// The store in `root`, which has to be there: a volume that did not mount leaves a path that
    /// could be created and written to, on a disk that no other process sees.
    ///
    /// # Errors
    ///
    /// [`StoreError::Unusable`] when it is not a directory, or not one this process may look at.
    pub fn open(root: &Path) -> Result<DirStore, StoreError> {
        // Its parts and not its text, so that a slash at the end does not make another store of
        // it in a message.
        let store = DirStore {
            root: root.components().collect(),
        };
        let unusable = |reason: String| {
            Err(StoreError::Unusable {
                store: store.describe(),
                reason,
            })
        };
        match fs::metadata(&store.root) {
            Ok(found) if found.is_dir() => Ok(store),
            Ok(_) => unusable("it is a file, and a store is a directory".to_string()),
            Err(e) if e.kind() == ErrorKind::NotFound => unusable(
                "there is no such directory; create it, or check that the volume is mounted"
                    .to_string(),
            ),
            Err(e) => unusable(e.to_string()),
        }
    }

    fn at(&self, path: &str) -> PathBuf {
        // By parts, so that a path is one on a system whose separator is another. None is `..`
        // or absolute: see `StorePath`.
        let mut at = self.root.clone();
        at.extend(path.split('/').filter(|part| !part.is_empty()));
        at
    }

    fn failed(&self, what: &str, e: &io::Error) -> StoreError {
        let (store, reason) = (self.describe(), format!("{what}: {e}"));
        match e.kind() {
            ErrorKind::PermissionDenied => StoreError::Denied { store, reason },
            // A full disk, a volume that went away, a handle a file server has forgotten.
            _ => StoreError::Unreachable { store, reason },
        }
    }

    /// `Ok` while the directory itself is there. Without this, a volume that went away is a store
    /// in which nothing has been published, and a worker's answer to that is to publish again.
    fn still_there(&self) -> Result<(), StoreError> {
        match fs::metadata(&self.root) {
            Ok(_) => Ok(()),
            Err(e) => Err(self.failed("the directory itself", &e)),
        }
    }

    /// A file's bytes, or `None` when there is none.
    fn read(&self, path: &StorePath, limit: u64) -> Result<Option<Vec<u8>>, StoreError> {
        let mut file = match File::open(self.at(path.as_str())) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                self.still_there()?;
                return Ok(None);
            }
            Err(e) => return Err(self.failed(&format!("`{path}`"), &e)),
        };
        let mut bytes = Vec::new();
        (&mut file)
            .take(limit.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|e| self.failed(&format!("`{path}`"), &e))?;
        if bytes.len() as u64 > limit {
            return Err(StoreError::TooLarge {
                store: self.describe(),
                reason: format!("`{path}` is over the {limit} bytes it may hold"),
            });
        }
        Ok(Some(bytes))
    }

    /// `bytes` in a new temporary file in `dir`.
    fn write_beside(&self, dir: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
        loop {
            // Random, and not the process's ID: on a shared volume, the workers of every pod are
            // process 1.
            let name = std::collections::hash_map::RandomState::new()
                .build_hasher()
                .finish();
            let temporary = dir.join(format!("{TEMPORARY}{name:016x}"));
            let mut file = match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
            {
                Ok(file) => file,
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            };
            let written = file.write_all(bytes).and_then(|()| match file.sync_all() {
                // Some network filesystems have no such thing to ask for.
                Err(e) if matches!(e.kind(), ErrorKind::Unsupported | ErrorKind::InvalidInput) => {
                    Ok(())
                }
                synced => synced,
            });
            return match written {
                Ok(()) => Ok(temporary),
                Err(e) => {
                    let _ = fs::remove_file(&temporary);
                    Err(e)
                }
            };
        }
    }

    /// Give `temporary` its name, or say that the file there is not what was expected.
    fn put_in_place(
        &self,
        temporary: &Path,
        path: &StorePath,
        expect: Expect<'_>,
    ) -> Result<bool, StoreError> {
        let target = self.at(path.as_str());
        let failed = |e: io::Error| self.failed(&format!("writing `{path}`"), &e);
        match expect {
            Expect::Absent => match fs::hard_link(temporary, &target) {
                Ok(()) => {
                    let _ = fs::remove_file(temporary);
                    return Ok(true);
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => return Ok(false),
                // No hard links here. Looking first is the best there is.
                Err(_) if target.exists() => return Ok(false),
                Err(_) => {}
            },
            Expect::Tag(etag) if !etag.is_empty() => {
                // One that has grown past what is tagged is not the one that had this tag.
                let held = match self.read(path, TAGGED as u64) {
                    Ok(held) => held,
                    Err(StoreError::TooLarge { .. }) => None,
                    Err(e) => return Err(e),
                };
                if held.as_deref().map(tag).as_deref() != Some(etag) {
                    return Ok(false);
                }
            }
            Expect::Any | Expect::Tag(_) => {}
        }
        fs::rename(temporary, &target).map_err(failed)?;
        Ok(true)
    }

    /// Delete the temporary files in `dir` that were abandoned: an hour older than what was just
    /// written there, by the clock that dated both.
    fn sweep(&self, dir: &Path, written: &Path) {
        let Some(now) = fs::metadata(written).ok().and_then(|m| modified(&m)) else {
            return;
        };
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let temporary = entry.file_name().to_string_lossy().starts_with(TEMPORARY);
            let at = || entry.metadata().ok().and_then(|m| modified(&m));
            if temporary && at().is_some_and(|at| at.saturating_add(ABANDONED_MS) < now) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }

    /// Everything under `dir`, each named after `prefix`.
    fn walk(&self, dir: &Path, prefix: &str, out: &mut Vec<Listed>) -> io::Result<()> {
        // Gone since it was named: deleted under a listing, as any object may be.
        let gone = |e: &io::Error| e.kind() == ErrorKind::NotFound;
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if gone(&e) => return Ok(()),
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            // One that is not text is nothing dagpane wrote, and one with a dot first is a file
            // being written, or the filesystem's own.
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            // Not followed: a link to a directory above would never end.
            let found = match entry.metadata() {
                Ok(found) => found,
                Err(e) if gone(&e) => continue,
                Err(e) => return Err(e),
            };
            let name = format!("{prefix}{name}");
            if found.is_dir() {
                self.walk(&entry.path(), &format!("{name}/"), out)?;
            } else if found.is_file() {
                out.push(Listed {
                    name,
                    bytes: found.len(),
                    modified_unix_ms: modified(&found).ok_or_else(|| {
                        io::Error::new(
                            ErrorKind::Unsupported,
                            "the filesystem keeps no modified times, and a store needs them",
                        )
                    })?,
                    etag: String::new(),
                });
            }
        }
        Ok(())
    }
}

impl Store for DirStore {
    fn describe(&self) -> String {
        format!("directory {}", self.root.display())
    }

    fn get(&self, path: &StorePath, limit: u64) -> Result<Option<Got>, StoreError> {
        Ok(self.read(path, limit)?.map(|bytes| Got {
            etag: tag(&bytes),
            bytes,
        }))
    }

    fn size(&self, path: &StorePath) -> Result<Option<u64>, StoreError> {
        match fs::metadata(self.at(path.as_str())) {
            Ok(found) => Ok(Some(found.len())),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                self.still_there()?;
                Ok(None)
            }
            Err(e) => Err(self.failed(&format!("`{path}`"), &e)),
        }
    }

    fn put(&self, path: &StorePath, bytes: &[u8], expect: Expect<'_>) -> Result<Put, StoreError> {
        let failed = |e: io::Error| self.failed(&format!("writing `{path}`"), &e);
        // Never the store's own directory: see `DirStore::open`.
        self.still_there()?;
        let target = self.at(path.as_str());
        let dir = target.parent().unwrap_or(&self.root);
        fs::create_dir_all(dir).map_err(failed)?;
        let temporary = self.write_beside(dir, bytes).map_err(failed)?;
        let landed = {
            let _alone = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
            self.put_in_place(&temporary, path, expect)
        };
        if !matches!(landed, Ok(true)) {
            let _ = fs::remove_file(&temporary);
        }
        if !landed? {
            return Ok(Put::Lost);
        }
        self.sweep(dir, &target);
        Ok(Put::Stored { etag: tag(bytes) })
    }

    fn delete(&self, path: &StorePath) -> Result<(), StoreError> {
        match fs::remove_file(self.at(path.as_str())) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => self.still_there(),
            Err(e) => Err(self.failed(&format!("deleting `{path}`"), &e)),
        }
    }

    fn list(&self, dir: &StoreDir) -> Result<Vec<Listed>, StoreError> {
        let mut out = Vec::new();
        self.walk(&self.at(dir.as_str()), "", &mut out)
            .map_err(|e| self.failed(&format!("listing `{dir}`"), &e))?;
        if out.is_empty() {
            self.still_there()?;
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }
}

/// An object's ETag, or empty for one too long to have one.
fn tag(bytes: &[u8]) -> String {
    if bytes.len() > TAGGED {
        return String::new();
    }
    let mut h = Hasher::new();
    h.bytes(bytes);
    h.finish().to_hex()
}

/// When a file was last written, in milliseconds since the Unix epoch.
fn modified(file: &fs::Metadata) -> Option<u64> {
    let at: SystemTime = file.modified().ok()?;
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    u64::try_from(since.as_millis()).ok()
}
