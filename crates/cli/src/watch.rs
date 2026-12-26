//! `dagpane run --watch`: save the manifest, and every open page shows the new version.
//!
//! The loop a person building a dashboard runs dozens of times an hour used to be: edit the
//! TOML, stop the server, start it, reload the browser, set the filters again — and a typo in
//! the edit took the server down with it. Here a save is the whole loop.
//!
//! **How a new version reaches an open page, and why it is done this way.** Nothing in the
//! engine or the server learns that a manifest can change. On a save that compiles, the running
//! server is stopped the way a signal stops it — every page is told it is *going away* — and a
//! new server starts with the new app on the same socket. A page told that reconnects within
//! half a second without backing off, keeps its filters (they are in its URL) and its viewer's
//! layout (in its browser), and draws whatever the new server sends. That is the reconnect path
//! every deployment already depends on, so the watch adds a loop and no new protocol.
//!
//! The listening socket is bound once and duplicated for each server, so the port never closes
//! between versions: a page reconnecting mid-swap waits in the accept queue rather than being
//! refused.
//!
//! **A save that does not compile changes nothing a viewer sees.** The error is printed, the
//! last version that compiled keeps serving, and the next save tries again. A half-written
//! manifest is the normal state of one being edited, and it must never be the one that stops
//! the server.
//!
//! **A save never takes away rows an open page has.** A source that declares its columns and
//! has a schedule compiles without rows when its first read fails — right for a server starting
//! up, wrong for a reload, where it would swap a working pane for an empty one because a
//! database blinked during the save. A version that cannot read a source the running one holds
//! rows for is not served; the reason is printed and the next save tries again.
//!
//! **Renderer scripts reach open pages too.** A page imports its renderers again each time it
//! connects, under a fresh URL so the browser's module cache does not hand back the old one.
//!
//! What is watched: the manifest, the renderer scripts it names, and the local files its
//! sources read (`csv`, and `file.path`). Polled four times a second rather than subscribed to
//! — no platform-specific watcher dependency for a development loop — and a change is acted on
//! once it has stayed the same for one more poll, so an editor that writes a file in several
//! steps is compiled once, after the last.

// All of it is said while the app is served.
#![deny(clippy::print_stdout, clippy::print_stderr)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use dagpane_app::App;
use dagpane_serve::{print_line, warn_line};

/// How often the watched files are looked at.
const POLL: Duration = Duration::from_millis(250);

/// What a file looked like: its modification time and length, or `None` when it is not there.
/// A deleted data file is a change too, and compiling after it says what is missing.
type Stamp = Option<(SystemTime, u64)>;

/// Every watched file and how it looked.
type Fingerprint = Vec<(PathBuf, Stamp)>;

/// The files a save of which should reload the app: the manifest, the renderers it loads and
/// the local files its sources read, each resolved the way the compiler resolves it — relative
/// to the manifest's directory. A manifest that does not parse is just itself: there is nothing
/// to follow until it does, and watching it is what notices when it does.
pub fn watched_files(manifest: &Path) -> Vec<PathBuf> {
    let mut files = vec![manifest.to_path_buf()];
    let Ok(text) = std::fs::read_to_string(manifest) else {
        return files;
    };
    let Ok(parsed) = dagpane_app::manifest::parse(&text) else {
        return files;
    };
    let base = manifest.parent().unwrap_or(Path::new("."));
    files.extend(parsed.app.renderers.iter().map(|r| base.join(r)));
    for source in &parsed.source {
        if let Some(csv) = &source.csv {
            files.push(base.join(csv));
        }
        if let Some(file) = &source.file {
            files.push(base.join(&file.path));
            // A folder looks the same when a file in it is written over. One that cannot be listed
            // is watched for when it can.
            if let Ok(Some(folder)) = dagpane_app::manifest::folder_source(source, base) {
                files.extend(folder.files().unwrap_or_default());
            }
        }
        if let Some(ca_file) = source.sql.as_ref().and_then(|sql| sql.ca_file.as_ref()) {
            files.push(base.join(ca_file));
        }
    }
    files.sort();
    files.dedup();
    files
}

/// A source `current` holds rows for that `next` compiled without, and why it could not read
/// it — the reason a reload to `next` would empty a pane that is showing something now.
fn would_lose_rows(current: &App, next: &App) -> Option<(String, String)> {
    next.sources.iter().find_map(|bound| {
        let error = bound.unread.as_ref()?;
        let held = current
            .sources
            .iter()
            .any(|c| c.cell == bound.cell && c.unread.is_none());
        held.then(|| (bound.cell.clone(), error.to_string()))
    })
}

fn fingerprint(files: &[PathBuf]) -> Fingerprint {
    files
        .iter()
        .map(|f| {
            let stamp = std::fs::metadata(f)
                .ok()
                .and_then(|m| Some((m.modified().ok()?, m.len())));
            (f.clone(), stamp)
        })
        .collect()
}

/// How the watched files looked when the first version was compiled — taken *before* that
/// compile, so a save landing during it is seen as a change and reloaded rather than taken
/// for the version being served.
pub struct Before(Fingerprint);

/// Take the [`Before`] for `manifest`: call it, then compile.
pub fn before(manifest: &Path) -> Before {
    Before(fingerprint(&watched_files(manifest)))
}

/// Why a server generation stopped.
enum Stopped {
    /// Ctrl-C or `SIGTERM`: the person is done.
    Signal,
    /// A save compiled: serve this next.
    Reload(Arc<App>, Fingerprint),
}

/// Wait for the watched files to change and compile, then return the app they compile to.
///
/// A change that does not compile is printed and waited past: the caller's server keeps
/// serving the version it has. `seen` is the fingerprint the current app was compiled from, so
/// a save made while the previous server was being replaced is not missed. `current` is the
/// version being served, which a new one must not take rows away from.
async fn next_version(
    manifest: PathBuf,
    current: Arc<App>,
    mut seen: Fingerprint,
) -> (Arc<App>, Fingerprint) {
    let mut settling: Option<Fingerprint> = None;
    loop {
        tokio::time::sleep(POLL).await;
        let now = fingerprint(&watched_files(&manifest));
        if now == seen {
            settling = None;
            continue;
        }
        // Acted on once it has held still for a poll: one compile per save, not one per write.
        if settling.as_ref() != Some(&now) {
            settling = Some(now);
            continue;
        }
        settling = None;
        seen = now;
        let path = manifest.clone();
        match tokio::task::spawn_blocking(move || crate::load(&path, warn_line)).await {
            Ok(Ok(app)) => {
                if let Some((source, why)) = would_lose_rows(&current, &app) {
                    warn_line(&format!(
                        "dagpane: not reloaded — source {source} could not be read ({why}), \
                         and the open pages are showing its rows"
                    ));
                    warn_line(
                        "dagpane: still serving the last version that read it; save again to retry",
                    );
                    continue;
                }
                return (Arc::new(app), seen);
            }
            Ok(Err(e)) => {
                warn_line(&format!("dagpane: not reloaded — {e}"));
                warn_line(
                    "dagpane: still serving the last version that compiled; save again to retry",
                );
            }
            // The compile panicked. Said, and the server keeps the version it has.
            Err(e) => warn_line(&format!("dagpane: not reloaded — the compile failed: {e}")),
        }
    }
}

/// Serve `first`, and on every save that compiles, serve the new version in its place, until
/// the process is signalled to stop.
pub async fn serve_watching(
    manifest: PathBuf,
    first: Arc<App>,
    before: Before,
    listener: tokio::net::TcpListener,
    options: impl Fn() -> dagpane_serve::Options,
) -> Result<(), String> {
    // Bound once; each server generation serves a duplicate of it. See the module docs.
    let socket = listener.into_std().map_err(|e| e.to_string())?;
    // One listener for the life of the process, not one per server generation: a Ctrl-C that
    // lands while one generation is handing over to the next would otherwise find nobody
    // listening, and be lost.
    let (stop, stopping) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        dagpane_serve::lifecycle::stop_signal().await;
        let _ = stop.send(true);
    });
    let mut app = first;
    let mut seen = before.0;
    print_line(&format!(
        "dagpane: watching {} file(s) — save one and open pages show the new version",
        seen.len()
    ));
    loop {
        if *stopping.borrow() {
            return Ok(());
        }
        let stopped: Arc<Mutex<Option<Stopped>>> = Arc::new(Mutex::new(None));
        let tell = Arc::clone(&stopped);
        let next = tokio::spawn(next_version(
            manifest.clone(),
            Arc::clone(&app),
            seen.clone(),
        ));
        let abort = next.abort_handle();
        let mut stopping = stopping.clone();
        let until = async move {
            let why = tokio::select! {
                // `wait_for` sees a signal sent before it was called, so none is missed.
                _ = stopping.wait_for(|stop| *stop) => {
                    abort.abort();
                    Stopped::Signal
                }
                found = next => match found {
                    Ok((app, seen)) => Stopped::Reload(app, seen),
                    // The watcher itself died: stop rather than serve a version nobody can
                    // replace, which would look like a watch that silently stopped working.
                    Err(_) => Stopped::Signal,
                },
            };
            *tell.lock().expect("one writer") = Some(why);
        };
        let listener = socket
            .try_clone()
            .and_then(tokio::net::TcpListener::from_std)
            .map_err(|e| e.to_string())?;
        dagpane_serve::serve_on_until(Arc::clone(&app), listener, options(), until)
            .await
            .map_err(|e| e.to_string())?;
        let why = stopped.lock().expect("one writer").take();
        match why {
            Some(Stopped::Reload(next, now)) => {
                print_line(&format!(
                    "dagpane: reloaded {} — {} cells, {} panes",
                    next.title,
                    next.graph.len(),
                    next.panes.len()
                ));
                app = next;
                seen = now;
            }
            // A signal, or a server that stopped on its own: either way, done.
            Some(Stopped::Signal) | None => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_is_watched_with_the_files_it_reads() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("app.toml");
        std::fs::write(
            &manifest,
            "[app]\ntitle = \"t\"\nrenderers = [\"draw.js\"]\n\n\
             [[source]]\nname = \"a\"\ncsv = \"data/a.csv\"\n\n\
             [[source]]\nname = \"b\"\ncsv = \"data/a.csv\"\n\n\
             [[source]]\nname = \"c\"\n\
             sql = { dsn_env = \"DB\", query = \"select 1\", ca_file = \"ca.pem\" }\n",
        )
        .unwrap();
        assert_eq!(
            watched_files(&manifest),
            vec![
                manifest.clone(),
                dir.path().join("ca.pem"),
                dir.path().join("data/a.csv"),
                dir.path().join("draw.js"),
            ],
            "resolved against the manifest's directory, sorted, and each file once"
        );
    }

    #[test]
    fn a_folder_is_watched_with_every_file_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("app.toml");
        std::fs::write(
            &manifest,
            "[app]\ntitle = \"t\"\n\n[[source]]\nname = \"a\"\n\
             file = { path = \"data\", select = \"all\" }\n",
        )
        .unwrap();
        let data = dir.path().join("data");
        assert_eq!(watched_files(&manifest), [manifest.clone(), data.clone()]);
        std::fs::create_dir(&data).unwrap();
        std::fs::write(data.join("1.csv"), "a\n1\n").unwrap();
        assert_eq!(
            watched_files(&manifest),
            [manifest.clone(), data.clone(), data.join("1.csv")]
        );
    }

    #[test]
    fn a_manifest_that_does_not_parse_is_still_watched() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("app.toml");
        std::fs::write(&manifest, "[app\n").unwrap();
        assert_eq!(watched_files(&manifest), vec![manifest.clone()]);
    }

    #[test]
    fn a_deleted_file_is_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("x.csv");
        std::fs::write(&f, "a\n1\n").unwrap();
        let before = fingerprint(std::slice::from_ref(&f));
        std::fs::remove_file(&f).unwrap();
        assert_ne!(before, fingerprint(std::slice::from_ref(&f)));
    }

    #[test]
    fn a_reload_that_cannot_read_a_source_the_page_shows_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("app.toml");
        std::fs::write(
            &manifest,
            "[app]\ntitle = \"t\"\n\n[[source]]\nname = \"sales\"\ncsv = \"s.csv\"\n\
             refresh_secs = 60\n\n[[source.column]]\nname = \"region\"\ntype = \"text\"\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("s.csv"), "region\nnorth\n").unwrap();
        let read = crate::load(&manifest, warn_line).unwrap();
        std::fs::remove_file(dir.path().join("s.csv")).unwrap();
        let unread = crate::load(&manifest, warn_line).unwrap();
        assert!(unread.sources[0].unread.is_some(), "compiled without rows");
        let (source, _) = would_lose_rows(&read, &unread).expect("refused");
        assert_eq!(source, "sales");
        // Never read in either: nothing to lose, so nothing to refuse.
        assert_eq!(would_lose_rows(&unread, &unread), None);
        assert_eq!(would_lose_rows(&unread, &read), None);
    }
}
