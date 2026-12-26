//! `--snapshots`: serving what a worker published in place of what the origins hold.
//!
//! `serve` starts differently with it. Its app cannot be compiled until every source of it is
//! somewhere to be read, and at the first deployment that is after the replica has started — so the
//! probes come up first, then the wait, then the app. `host` compiles each app when somebody opens
//! it, and starts as it always has.

use std::sync::Arc;

use crate::args::SnapshotsArgs;

#[cfg(not(feature = "snapshots"))]
pub use without::*;

#[cfg(feature = "snapshots")]
pub use with::*;

/// One replica of an app, as `serve`'s flags have it, but for the app.
#[cfg_attr(not(feature = "snapshots"), allow(dead_code))] // Handed over, and refused.
pub struct Replica {
    /// Which manifest, for an error to name.
    pub path: std::path::PathBuf,
    /// Its bytes, and what they say.
    pub text: String,
    pub manifest: dagpane_app::Manifest,
    pub app_name: String,
    pub addr: std::net::SocketAddr,
    pub admin_addr: std::net::SocketAddr,
    pub origins: Vec<String>,
    pub door: Option<Arc<dagpane_serve::Auth>>,
    pub liveness: dagpane_serve::Liveness,
    pub drain: std::time::Duration,
    /// How long to wait for its sources.
    pub wait: std::time::Duration,
}

/// Built without the reader of a store.
#[cfg(not(feature = "snapshots"))]
mod without {
    use super::*;

    const WITHOUT: &str =
        "--snapshots needs the `snapshots` feature, which this dagpane was built \
                           without";

    pub fn hosting(
        host: dagpane_host::Host,
        args: &SnapshotsArgs,
        _: &dagpane_host::DirAppSource,
    ) -> Result<dagpane_host::Host, String> {
        match args.snapshots {
            Some(_) => Err(WITHOUT.to_string()),
            None => Ok(host),
        }
    }

    pub fn serve(_: &str, _: Replica) -> Result<(), String> {
        Err(WITHOUT.to_string())
    }
}

#[cfg(feature = "snapshots")]
mod with {
    use std::net::SocketAddr;

    use dagpane_app::manifest::{compile_with, Manifest, Sources};
    use dagpane_app::snapshot::{open_store, Published, PublishedSource};
    use dagpane_app::source::{is_pulled, published_source};
    use dagpane_app::{Source, SourceError};
    use dagpane_host::{AppSource, DirAppSource, Host};
    use dagpane_serve::metrics::Role;
    use dagpane_serve::{Identity, Lifecycle};
    use tokio::net::{TcpListener, TcpSocket};

    use super::*;

    /// How long `host` gives its store to say that it cannot be used.
    const LOOK: std::time::Duration = std::time::Duration::from_secs(5);

    /// What is published in the store `text` names.
    fn open(text: &str) -> Result<Published, String> {
        let store = open_store(text).map_err(|e| format!("--snapshots: {e}"))?;
        Ok(Published::new(store))
    }

    /// The names of the sources of `manifest` that are read from a store and not from their origin.
    fn pulled(manifest: &Manifest) -> Vec<&str> {
        let sources = manifest.source.iter().filter(|spec| is_pulled(spec));
        sources.map(|spec| spec.name.as_str()).collect()
    }

    /// Whether the store can be used at all, found out by looking for one source: a bucket that
    /// does not exist, or a key it does not know, would otherwise be an error to every viewer of
    /// every app and none to the person who started this. Whether that source is published is
    /// nothing to wait for here, and neither is a store that takes long to answer.
    fn usable(source: PublishedSource) -> Result<(), String> {
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || tell.send(source.version()));
        match told.recv_timeout(LOOK) {
            Ok(Err(e @ SourceError::Misconfigured { .. })) => Err(format!("--snapshots: {e}")),
            _ => Ok(()),
        }
    }

    /// `host`, reading what is published where `args` says, if they say.
    pub fn hosting(
        host: Host,
        args: &SnapshotsArgs,
        source: &DirAppSource,
    ) -> Result<Host, String> {
        let Some(text) = &args.snapshots else {
            return Ok(host);
        };
        let published = open(text)?;
        // Of the manifests as they are now: one added later is read from the store all the same,
        // and one that does not parse says so to whoever opens it.
        let one = source.apps().iter().find_map(|app| {
            let key = source.resolve(&format!("{app}.localhost")).ok()?;
            let manifest = dagpane_app::manifest::parse(&source.fetch(&key).ok()?.text).ok()?;
            let spec = manifest.source.iter().find(|spec| is_pulled(spec))?;
            published_source(spec, &published).ok()
        });
        let store = published.store().describe();
        match one {
            Some(one) => {
                usable(one)?;
                println!(
                    "dagpane: snapshots {store} — every http, sql and bucket source is read from \
                     it, never from its origin"
                );
            }
            None => println!(
                "dagpane: snapshots {store} — no app here has an http, sql or bucket source, so \
                 nothing is read from it"
            ),
        }
        Ok(host.with_snapshots(published))
    }

    /// Serve `replica` over what is published in the store `text` names.
    pub fn serve(text: &str, replica: Replica) -> Result<(), String> {
        let published = open(text)?;
        let title = &replica.manifest.app.title;
        println!("dagpane: {title} — starting");
        let digest = dagpane_host::manifest_digest(&replica.text).to_string();
        crate::describe_replica(
            &digest,
            replica.drain,
            &replica.liveness,
            &replica.origins,
            replica.addr,
        );
        let store = published.store().describe();
        match pulled(&replica.manifest)[..] {
            [] => println!(
                "dagpane: snapshots {store} — this app has no http, sql or bucket source, so \
                 nothing is read from it"
            ),
            ref names => println!(
                "dagpane: snapshots {store} — {} read from it, never from the origin",
                names.join(", ")
            ),
        }

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        crate::serve_to_the_end(runtime, start(published, replica))
    }

    async fn start(published: Published, replica: Replica) -> Result<(), String> {
        let Replica {
            path,
            text,
            manifest,
            app_name,
            addr,
            admin_addr,
            origins,
            door,
            liveness,
            drain,
            wait,
        } = replica;
        let (port, admin) = reserve_both(addr, admin_addr).await?;
        let bound = port.local_addr().map_err(|e| e.to_string())?;
        let admin_bound = admin.local_addr().map_err(|e| e.to_string())?;
        crate::warn_of_reach(bound, door.as_deref(), &origins);
        crate::describe_probes(admin_bound);

        let lifecycle = Arc::new(
            Lifecycle::starting(&app_name, &text, drain).with_metrics(crate::metrics(Role::Serve)),
        );
        let waiting = Arc::clone(&lifecycle);
        let options = crate::serving(app_name.clone(), door, origins, liveness);
        let app = async move {
            let named = |e: String| format!("{}: {e}", path.display());
            dagpane_serve::until_published(&manifest, &published, wait, &waiting)
                .await
                .map_err(named)?;
            let base_dir = path
                .parent()
                .unwrap_or(std::path::Path::new("."))
                .to_owned();
            // Off the async workers, which have the probes to answer.
            let compiled = tokio::task::spawn_blocking(move || {
                let sources = Sources::Published {
                    base_dir: &base_dir,
                    published: &published,
                };
                compile_with(&manifest, sources).map_err(|e| e.to_string())
            })
            .await
            .map_err(|e| named(format!("the compile stopped unexpectedly: {e}")))?
            .map_err(named)?;
            let identity = Identity::of(app_name, &text, &compiled);
            dagpane_serve::print_line(&format!(
                "dagpane: {} — {} cells, {} panes",
                compiled.title, identity.cells, identity.panes
            ));
            Ok((Arc::new(compiled), identity))
        };
        dagpane_serve::serve_replica_when(app, port, admin, options, lifecycle, |bound| {
            dagpane_serve::print_line(&format!("dagpane: app       http://{bound}"));
        })
        .await
    }

    /// The app's address, taken and not listening, and the probes' listener: or the one that could
    /// not be. A fixed port first, for the reason `bind_both` gives.
    async fn reserve_both(
        addr: SocketAddr,
        admin_addr: SocketAddr,
    ) -> Result<(TcpSocket, TcpListener), String> {
        fn reserve(at: SocketAddr) -> Result<TcpSocket, String> {
            let taken = || {
                let socket = if at.is_ipv4() {
                    TcpSocket::new_v4()?
                } else {
                    TcpSocket::new_v6()?
                };
                // As a listener bound by address has it: a replica that is restarted finds its
                // port in the hands of connections its predecessor closed.
                #[cfg(not(windows))]
                socket.set_reuseaddr(true)?;
                socket.bind(at)?;
                Ok(socket)
            };
            taken().map_err(|e: std::io::Error| format!("{at}: {e}"))
        }
        async fn probes(at: SocketAddr) -> Result<TcpListener, String> {
            let bound = TcpListener::bind(at).await;
            bound.map_err(|e| format!("{at}: {e}"))
        }
        if admin_addr.port() == 0 && addr.port() != 0 {
            let port = reserve(addr)?;
            Ok((port, probes(admin_addr).await?))
        } else {
            let admin = probes(admin_addr).await?;
            Ok((reserve(addr)?, admin))
        }
    }
}
