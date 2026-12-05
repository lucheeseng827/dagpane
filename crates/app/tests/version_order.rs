//! A version is asked for before the rows it will be stored beside — at compile, and on a
//! forced refresh as on any other.
//!
//! Asked after, a source that moved during the load would be stored with a version newer than
//! its rows, and every refresh after would find nothing changed: the pane would keep the old
//! rows until the source happened to move again. Asked before, it is stored with one older than
//! its rows, which costs the next refresh one read it did not need. Only the second is
//! harmless, so it is the order.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use dagpane_app::refresh::{read, RefreshOutcome};
use dagpane_app::{
    compile_with, manifest, App, BytesSource, FileFormat, Source, SourceError, Sources, Version,
};
use dagpane_core::frame::{Frame, FrameBuilder, TableBuilder};
use dagpane_core::ColumnType;

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

/// A source written to while it is being read: every load reads the rows as they were, and a
/// write lands before the load returns.
#[derive(Debug)]
struct Moving {
    writes: AtomicU64,
}

impl Moving {
    fn at(n: u64) -> BytesSource {
        BytesSource::new("moving.csv", FileFormat::Csv, format!("n\n{n}\n"))
    }
}

impl Source for Moving {
    fn describe(&self) -> String {
        "moving.csv".to_string()
    }
    fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
        Ok(vec![("n".to_string(), ColumnType::Int)])
    }
    fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
        let n = self.writes.fetch_add(1, Ordering::SeqCst);
        Moving::at(n).load(into)
    }
    fn version(&self) -> Result<Version, SourceError> {
        Moving::at(self.writes.load(Ordering::SeqCst)).version()
    }
}

fn compiled(source: &Arc<Moving>) -> App {
    let sources: BTreeMap<String, Arc<dyn Source>> =
        BTreeMap::from([("moving".to_string(), Arc::clone(source) as Arc<dyn Source>)]);
    compile_with(
        &manifest::parse(
            "[app]\ntitle = \"Moving\"\n\n[[source]]\nname = \"moving\"\ncsv = \"moving.csv\"\n\
             refresh_secs = 60\n",
        )
        .unwrap(),
        Sources::Bound {
            sources: &sources,
            renderers: &BTreeMap::new(),
        },
    )
    .unwrap()
}

fn versions(app: &App) -> BTreeMap<String, Version> {
    app.sources
        .iter()
        .map(|b| (b.cell.clone(), b.loaded_version))
        .collect()
}

#[test]
fn a_source_that_moved_during_its_first_load_is_read_again() {
    let source = Arc::new(Moving {
        writes: AtomicU64::new(0),
    });
    let app = compiled(&source);
    let reading = read(
        &app,
        &versions(&app),
        RefreshOutcome::IfChanged,
        |_| true,
        builder,
    );
    assert!(
        reading.sources[0].1.reloaded(),
        "the write that landed during the compile's load was taken as read: {:?}",
        reading.sources
    );
}

#[test]
fn a_source_that_moved_during_a_forced_read_is_read_again() {
    let source = Arc::new(Moving {
        writes: AtomicU64::new(0),
    });
    let app = compiled(&source);
    let forced = read(
        &app,
        &versions(&app),
        RefreshOutcome::Force,
        |_| true,
        builder,
    );
    assert!(forced.sources[0].1.reloaded(), "{:?}", forced.sources);
    let next = read(
        &app,
        &forced.versions,
        RefreshOutcome::IfChanged,
        |_| true,
        builder,
    );
    assert!(
        next.sources[0].1.reloaded(),
        "the write that landed during the forced load was taken as read: {:?}",
        next.sources
    );
}
