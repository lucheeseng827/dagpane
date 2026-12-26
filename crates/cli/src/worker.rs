//! `dagpane worker`: the flags, the start-up lines and the exit code. What a worker does is
//! `dagpane_serve::worker`.

use crate::args::WorkerArgs;

/// Built without a store to publish to.
#[cfg(not(feature = "snapshots"))]
pub fn run(_: WorkerArgs) -> Result<(), String> {
    Err("worker needs the `snapshots` feature, which this dagpane was built without".to_string())
}

/// Pull until told to stop, or once.
#[cfg(feature = "snapshots")]
pub fn run(args: WorkerArgs) -> Result<(), String> {
    use std::sync::Arc;
    use std::time::Duration;

    use dagpane_app::snapshot::open_store;
    use dagpane_serve::lifecycle::stop_signal;
    use dagpane_serve::metrics::Role;
    use dagpane_serve::worker::{Options, Worker};

    let WorkerArgs {
        apps,
        snapshots,
        once,
        parallel,
        admin_port,
        admin_bind,
        drain_seconds,
    } = args;
    let admin_addr = crate::address(&admin_bind, admin_port)?;

    let store = open_store(&snapshots).map_err(|e| format!("--snapshots: {e}"))?;
    let place = store.describe();
    let options = Options::new(apps, store, env!("CARGO_PKG_VERSION"))
        .parallel(usize::from(parallel))
        .metrics(Arc::new(crate::metrics(Role::Worker)));
    let worker = Worker::open(if once { options.once() } else { options })?;
    let plan = worker.plan();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;

    let (sources, from) = (plan.sources, plan.apps);
    match once {
        true => println!("dagpane: once      {sources} source(s) of {from} app(s), into {place}"),
        false => println!(
            "dagpane: worker    {} — {sources} source(s) of {from} app(s), at most {parallel} read \
             at once",
            worker.id()
        ),
    }
    for app in &plan.idle {
        println!(
            "dagpane: {app} has no http, sql or bucket source, so there is nothing to pull for \
             it: whoever serves it reads its files"
        );
    }

    if once {
        return crate::serve_to_the_end(runtime, async move {
            let done = worker.once(stop_signal()).await;
            let failed = done.failed.len();
            if done.interrupted {
                return Err(format!(
                    "stopped with {failed} of {sources} source(s) not read: {}",
                    done.failed.join(", ")
                ));
            }
            match (failed, plan.refused) {
                (0, 0) => {
                    dagpane_serve::print_line(&format!(
                        "dagpane: done      {sources} source(s) read, and in {place}"
                    ));
                    Ok(())
                }
                (0, refused) => Err(format!(
                    "{sources} source(s) read, and {refused} manifest(s) that could not be, for \
                     the reasons above"
                )),
                (_, _) => Err(format!(
                    "{failed} of {sources} source(s) could not be read and published: {}",
                    done.failed.join(", ")
                )),
            }
        });
    }

    println!(
        "dagpane: snapshots {place} — shared with every worker that has these sources and this \
         store"
    );
    println!(
        "dagpane: drain     {drain_seconds}s for the reads under way; SIGTERM and SIGINT both \
         take that path"
    );
    crate::serve_to_the_end(runtime, async move {
        let admin = tokio::net::TcpListener::bind(admin_addr)
            .await
            .map_err(|e| format!("{admin_addr}: {e}"))?;
        let admin_bound = admin.local_addr().map_err(|e| e.to_string())?;
        println!(
            "dagpane: probes    http://{admin_bound}/healthz, /readyz, /metrics — do not publish \
             this port"
        );
        worker
            .run(admin, Duration::from_secs(drain_seconds), stop_signal())
            .await;
        // As `done` above. Not `println!`, which panics when nobody can read stdout any more and
        // waits when nobody does: it did stop, and what it exits with has to say so.
        dagpane_serve::print_line("dagpane: stopped");
        Ok(())
    })
}
