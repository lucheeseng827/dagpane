//! A host whose apps read what a worker published: which sources it changes, and what an app that
//! has nothing to read yet is.

#![cfg(feature = "snapshots")]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use dagpane_app::manifest::{parse, text_source, Manifest};
use dagpane_app::snapshot::{
    write_snapshot, write_status, DirStore, Expect, Published, Status, Store,
};
use dagpane_app::source::source_key;
use dagpane_app::SourceReader;
use dagpane_core::frame::frame_digest;
use dagpane_host::{AppId, Budget, Compiles, Host, HostError, MemAppSource};

const SOURCES: &str = r#"
[app]
title = "Orders"

[[source]]
name = "orders"
http = { url = "https://api.example/orders" }

[[source]]
name = "regions"
csv = "regions.csv"

[[cell]]
name = "n"
from = "orders"
[[cell.step]]
count = true

[[pane]]
cell = "n"
metric = { label = "Orders" }
"#;

/// What a worker leaves in `store` once it has read the first source of `manifest`.
fn publish(store: &dyn Store, manifest: &Manifest, text: &str) {
    let spec = &manifest.source[0];
    let key = source_key(spec).unwrap();
    let reader = SourceReader::over(spec, Arc::new(text_source(spec, text).unwrap())).unwrap();
    let frame = reader.read().unwrap().frame;
    let snapshot = write_snapshot(store, &key, &*frame, frame_digest(&*frame), None, 7).unwrap();
    let status = Status {
        snapshot: Some(snapshot),
        ..Status::parse(br#"{"source":"orders"}"#).unwrap()
    };
    write_status(store, &key, &status, Expect::Any).unwrap();
}

fn rows(app: &dagpane_app::App, cell: &str) -> usize {
    let id = app.graph.id(cell).unwrap();
    let outcome = app.graph.initial(id).unwrap();
    outcome.value().unwrap().as_frame().unwrap().rows()
}

fn hosting(dir: &Path, store: Option<Arc<dyn Store>>) -> Host {
    std::fs::write(dir.join("regions.csv"), "id\n1\n2\n").unwrap();
    let source = Arc::new(MemAppSource::new());
    let id = AppId::parse("orders").unwrap();
    source.publish("orders.example.com", &id, SOURCES, dir);
    let host = Host::new(source, Budget::new(64 << 20, Duration::from_secs(3600)));
    match store {
        Some(store) => host.with_snapshots(Published::new(store)),
        None => host,
    }
}

#[test]
fn an_app_waits_for_its_worker_as_an_error_that_mends_itself() {
    let (dir, snapshots) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let store: Arc<dyn Store> = Arc::new(DirStore::open(snapshots.path()).unwrap());
    let host = hosting(dir.path(), Some(Arc::clone(&store)));

    let error = host.open("orders.example.com").unwrap_err();
    match &error {
        HostError::Unpublished { source, reason, .. } => {
            assert_eq!(source, "orders");
            assert!(reason.contains("dagpane worker"), "{reason}");
        }
        other => panic!("{other:?}"),
    }
    assert!(error.to_string().contains("cannot be served yet"));
    // Counted apart from the ones somebody has to mend, and nothing of it is resident.
    assert_eq!(host.compiles(), Compiles { ok: 0, failed: 0 });
    assert_eq!(host.unpublished(), Some(1));
    assert!(host.resident().is_empty());

    publish(&*store, &parse(SOURCES).unwrap(), "id\n1\n2\n3\n");
    let app = host.open("orders.example.com").unwrap();
    // The one from the store, and the other from the file it always was.
    assert_eq!((rows(&app, "orders"), rows(&app, "regions")), (3, 2));
    assert_eq!(host.compiles(), Compiles { ok: 1, failed: 0 });
}

#[test]
fn a_file_that_is_not_there_is_no_source_to_wait_for() {
    let (dir, snapshots) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let store: Arc<dyn Store> = Arc::new(DirStore::open(snapshots.path()).unwrap());
    publish(&*store, &parse(SOURCES).unwrap(), "id\n1\n");
    let host = hosting(dir.path(), Some(store));
    std::fs::remove_file(dir.path().join("regions.csv")).unwrap();
    let error = host.open("orders.example.com").unwrap_err();
    assert!(matches!(error, HostError::Manifest { .. }), "{error:?}");
    assert_eq!(host.compiles(), Compiles { ok: 0, failed: 1 });
    assert_eq!(host.unpublished(), Some(0));
}

#[test]
fn a_host_without_a_store_has_no_count_of_what_it_waits_for() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(hosting(dir.path(), None).unpublished(), None);
}
