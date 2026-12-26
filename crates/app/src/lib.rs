//! `dagpane-app` — the app model on top of the engine.
//!
//! [`dagpane_core`] knows about cells and values. This crate knows what a slider is, what a
//! pane shows, and what goes on the wire — and it knows nothing about sockets, runtimes or
//! files beyond the CSV it reads. `cargo test -p dagpane-app` runs the whole patch protocol
//! with no server in the process, which is the property that makes the protocol testable at
//! all.
//!
//! # The invariant this crate carries alone
//!
//! **A pane is not a cell.** Two panes can show one cell, a cell can drive no pane, and a
//! cell whose *value* changed can leave its pane's *view* identical — a table pane sending
//! its first fifty rows does not change when row nine thousand does. So a patch is computed
//! from rendered views, not from the trace: the trace says which cells to re-render, and the
//! rendered view's own digest decides whether it goes on the wire. Skipping that second step
//! would put the engine's honesty at the mercy of the renderer.

#![forbid(unsafe_code)]
#![deny(missing_debug_implementations)]
#![deny(missing_docs)]

pub mod chart;
pub mod declared;
pub mod embed;
pub mod look;
pub mod manifest;
pub mod order;
pub mod preset;
pub mod refresh;
pub mod resume;
pub mod source;
pub mod sql;
pub mod table;
pub mod view;
pub mod widget;
pub mod wire;

mod reads;
mod session;

/// The CSV reader, which now lives in `dagpane-connect` beside the other sources.
///
/// Re-exported at the path it used to occupy: it is the same reader, and a caller who had
/// `dagpane_app::csv::parse` should not have to care that the file moved.
pub use dagpane_connect::csv;

/// A store of snapshots, re-exported for the same reason.
#[cfg(feature = "snapshots")]
pub use dagpane_connect::snapshot;
/// The source vocabulary, re-exported so a caller of this crate needs one dependency and not
/// two. `dagpane-connect` is where these are defined and where a new source is added.
pub use dagpane_connect::{
    file::FileFormat, Appended, BytesSource, FileSource, FolderSource, Label, Loaded, PushRefused,
    PushWindow, SchemaSource, Source, SourceError, Upstream, UpstreamFailure, Version,
};

pub use chart::{Chart, ChartKind, ChartView};
pub use look::{
    Arrangement, Color, Columns, Density, Height, PageLayout, Palette, PaneLayout, Scheme, Section,
    SectionMode, Theme,
};
pub use manifest::{
    compile, compile_with, load, source_builder, Manifest, ManifestError, Renderer, Sources,
};
pub use refresh::{Reading, Refresh, RefreshOutcome, SourceRefresh};
pub use resume::{Dropped, ResumeError};
pub use session::AppSession;
pub use source::{Held, ReadError, SourceReader};
pub use table::{Browse, ColumnLook};
pub use view::{render, Better, CustomData, NumberFormat, Pane, PaneKind, TargetView, View};
pub use widget::{OptionsFrom, Widget, WidgetKind, MAX_OPTIONS, MAX_PICKS};
pub use wire::{
    BoundaryValue, ClientHalf, ClientMessage, ColumnSpec, FailureReason, PaneUpdate, PassStats,
    ServerMessage, SourceFreshness, SourceLabel, SourceState,
};

use std::sync::Arc;

use dagpane_core::{Cut, Graph, Split};

/// A compiled app: the graph, the controls, and the panes. Immutable, and shared by every
/// session — one `Arc<App>` however many viewers there are.
#[derive(Debug)]
pub struct App {
    /// The app's title, shown by the client and used as the page title.
    pub title: String,
    /// An optional line under the title.
    pub subtitle: Option<String>,
    /// The reactive graph. Shared with every [`AppSession`] and with any other `App` compiled
    /// from the same manifest — a session holds this `Arc`, never a copy.
    pub graph: Arc<Graph>,
    /// The controls, each bound to a source cell. [`compile`] guarantees every one names a
    /// source that exists; a hand-built `App` does not, since these fields are public.
    pub widgets: Vec<Widget>,
    /// The panes, in display order. Not a one-to-one map onto cells in either direction —
    /// see the invariant in this module's own docs.
    pub panes: Vec<Pane>,
    /// Where each `[[source]]` cell's data came from, kept so it can be read **again**.
    ///
    /// The graph holds the rows; this holds the thing that produced them. Without it a
    /// compiled app is a photograph — every session over it sees whatever was on disk when
    /// the process started, forever — and `dagpane refresh`, a schedule and a control plane
    /// all become impossible for the same reason. Empty for an app built by hand.
    pub sources: Vec<BoundSource>,
    /// Scripts a client loads before its first paint, each registering one or more drawings
    /// that a `custom` pane can name. Paths relative to the manifest, already checked to stay
    /// inside the app's own directory.
    ///
    /// Read when the app was compiled, so serving one is a map lookup and never a file read
    /// a request influenced — the same decision `dagpane-serve` makes about its own client.
    pub renderers: Vec<Renderer>,
    /// Where each cell runs, checked when the app compiled.
    ///
    /// [`Cut::whole`] for an app that named no placement, which is every app this project
    /// had before placement existed and still most of them. A caller decides what to do with
    /// a real cut by asking [`Cut::is_split`] — see `dagpane_core::placement` for the
    /// protocol obligation it takes on when the answer is yes.
    pub cut: Cut,
    /// The theme the page opens with, from `[app.theme]` — `None` for an app that wrote none,
    /// or wrote one that changes nothing. Presentation only: see [`look`] for why nothing
    /// here can change what a session computes or sends.
    pub theme: Option<Theme>,
    /// The page's sections, from `[[section]]` and `[app.layout]` — `None` for an app that
    /// declares none. Presentation only, like [`App::theme`].
    pub arrangement: Option<Arrangement>,
    /// The views the page offers, from `[[view]]`, each checked against the controls it sets —
    /// see [`preset`]. Empty for an app that declares none.
    pub presets: Vec<preset::Preset>,
    /// `[app] download`: whether the page offers a pane's rows as a CSV file, where the app says.
    pub download: Option<bool>,
    /// The two halves, built once when the app compiled — `None` unless [`App::cut`] splits.
    ///
    /// Built here rather than per session, and that is the whole reason this field exists on
    /// an immutable shared `App`: [`Graph::split`] rebuilds graphs, and a viewer that built
    /// its own would hold its own copy of every loaded source. One `Arc<Split>` behind every
    /// session keeps the sharing the `Kind::Source` docs promise.
    ///
    /// `None` for an unsplit app rather than a `Split` with an empty client half, so the
    /// common case allocates nothing and a caller cannot accidentally open a side that has
    /// no cells in it.
    pub split: Option<Arc<Split>>,
    /// What a page needs to compile this app's other half — `None` unless [`App::cut`] splits.
    ///
    /// Built once, here, for the same reason [`App::split`] is: every connection would
    /// otherwise re-emit the manifest and re-derive the schemas, and the schemas in
    /// particular come from frames this process already holds, so deriving them per viewer
    /// would be paying repeatedly for an answer that cannot change.
    pub client_half: Option<ClientHalf>,
    /// What each cell reads, and which reads an equality filter on a parameter restricts — what
    /// [`embed::check`] needs to say whether a locked input protects every pane. Recorded once,
    /// when the app compiled; empty for an app built by hand, which the check refuses.
    pub flow: Arc<embed::Flow>,
}

/// One `[[source]]` cell and the thing that fills it.
#[derive(Clone, Debug)]
pub struct BoundSource {
    /// The source cell's name, as the graph knows it.
    pub cell: String,
    /// Where its rows come from.
    pub source: Arc<dyn dagpane_connect::Source>,
    /// The version that was current when the app was compiled. What a refresh compares
    /// against on its first tick.
    pub loaded_version: dagpane_connect::Version,
    /// What the rows this app holds said about themselves, in the read that brought them —
    /// which table, which version, made when. `None` for a source whose rows say nothing of
    /// themselves, and for one compiled without rows.
    pub loaded_label: Option<dagpane_connect::Label>,
    /// How often a scheduled refresh should re-read it, from the manifest. Nothing in this
    /// crate owns a clock, so nothing in this crate acts on it — `dagpane-serve` does.
    pub refresh_secs: Option<u64>,
    /// Its `[[source.column]]` declaration, which every read of it is held to. `None` for a
    /// source that declares nothing.
    pub declared: Option<declared::Declared>,
    /// The columns the rows this app holds had beyond the declaration, and dropped. Empty for a
    /// source that declares nothing.
    pub undeclared: Vec<String>,
    /// Its `order_by`: the columns every read of it is sorted by before anything weighs it —
    /// see [`order`]. Empty for a source read in the order its rows arrive.
    pub order_by: Vec<String>,
    /// Why the app holds **no rows** for this source: its first read failed, and it was
    /// compiled without them, to be read on its schedule. `None` for a source whose rows the
    /// app holds, which is every source but one compiled this way.
    ///
    /// Only a source that declares its columns and has a `refresh_secs` is compiled like this.
    /// The declaration is what the app is checked against in place of rows that never came,
    /// and the schedule is what will read it again; without both, a first read that fails
    /// fails the compile, as it always has. Its cell holds null until then, so nothing below
    /// it shows a value — and its panes say why, rather than showing a zero.
    pub unread: Option<SourceError>,
    /// The window a `push` source is — what whoever ingests appends batches to. `None` for a
    /// source that is read rather than written to. Shared by every app over new rows of this
    /// one, so a batch appended through any of them lands in the same window.
    pub push: Option<Arc<dagpane_connect::PushWindow>>,
}

impl App {
    /// The control bound to this source cell, if there is one. A cell may have no widget:
    /// a source loaded from a CSV is set by the host, not by a user.
    pub fn widget(&self, cell: &str) -> Option<&Widget> {
        self.widgets.iter().find(|w| w.cell == cell)
    }

    /// The window `source` is, when it is a `push` source: what an ingest path appends batches
    /// to. The schedule that keeps the app current reads it like any other source.
    pub fn push(&self, source: &str) -> Option<&Arc<dagpane_connect::PushWindow>> {
        self.sources
            .iter()
            .find(|b| b.cell == source)
            .and_then(|b| b.push.as_ref())
    }

    /// Panes showing a given cell. More than one is legal — the same number as a metric and
    /// inside a table, say — which is exactly why panes have their own identity.
    pub fn panes_for<'a>(&'a self, cell: &'a str) -> impl Iterator<Item = &'a Pane> + 'a {
        self.panes.iter().filter(move |p| p.cell == cell)
    }

    /// This app over refreshed data: the same manifest, cells, controls and panes, with what
    /// [`refresh::read`] brought back as the sources' rows.
    ///
    /// The graph is [`Graph::with_sources`], so every computation and every source that was
    /// not re-read is shared with this app rather than rebuilt, the new rows are weighed once,
    /// and a session over this app can move onto the new one with [`AppSession::rebase`] —
    /// which a session over an app compiled again from the same manifest cannot, because
    /// nothing can show that two compiles built the same computations. A split app's halves
    /// are rebuilt from the new graph, sharing it the same way.
    ///
    /// `None` when every value is the data its source already holds: a file rewritten with
    /// its old bytes is read, and then nothing is built and no viewer is touched.
    ///
    /// # Errors
    ///
    /// The [`dagpane_core::SessionError`] a session would give for setting one of the values,
    /// and no app is built. Unreachable for a [`refresh::Reading`] of this app.
    pub fn with_sources(
        &self,
        reading: &refresh::Reading,
    ) -> Result<Option<App>, dagpane_core::SessionError> {
        let values = reading
            .values
            .iter()
            .map(|(cell, value)| (cell.as_str(), value.clone()));
        let Some(graph) = self.graph.with_sources(values)? else {
            return Ok(None);
        };
        let graph = Arc::new(graph);
        Ok(Some(App {
            // The look is the manifest's, not the data's: new rows keep it.
            theme: self.theme.clone(),
            // The sections are the manifest's too: new rows keep them.
            arrangement: self.arrangement.clone(),
            // The views are the manifest's too.
            presets: self.presets.clone(),
            download: self.download,
            title: self.title.clone(),
            subtitle: self.subtitle.clone(),
            split: self
                .split
                .as_ref()
                .map(|_| Arc::new(graph.split(&self.cut))),
            graph,
            // The controls are the manifest's, and the choices one reads are the rows'.
            widgets: self
                .widgets
                .iter()
                .map(|w| match reading.options.get(&w.cell) {
                    Some(options) => w.with_options(options.clone()),
                    None => w.clone(),
                })
                .collect(),
            panes: self.panes.clone(),
            sources: self
                .sources
                .iter()
                .map(|bound| BoundSource {
                    // The version of the rows this app holds, so that a schedule starting
                    // from it compares against them rather than against the compile's.
                    loaded_version: reading
                        .versions
                        .get(&bound.cell)
                        .copied()
                        .unwrap_or(bound.loaded_version),
                    // And what they said about themselves, beside it.
                    loaded_label: reading
                        .sources
                        .iter()
                        .find_map(|(cell, outcome)| match outcome {
                            refresh::SourceRefresh::Reloaded { label, .. }
                                if *cell == bound.cell =>
                            {
                                Some(label.clone())
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| bound.loaded_label.clone()),
                    // And what those rows dropped, if they are new.
                    undeclared: reading
                        .sources
                        .iter()
                        .find_map(|(cell, outcome)| match outcome {
                            refresh::SourceRefresh::Reloaded { undeclared, .. }
                                if *cell == bound.cell =>
                            {
                                Some(undeclared.clone())
                            }
                            _ => None,
                        })
                        .unwrap_or_else(|| bound.undeclared.clone()),
                    // Rows read for a source that had none mean it has them now.
                    unread: if reading
                        .sources
                        .iter()
                        .any(|(cell, outcome)| *cell == bound.cell && outcome.reloaded())
                    {
                        None
                    } else {
                        bound.unread.clone()
                    },
                    ..bound.clone()
                })
                .collect(),
            renderers: self.renderers.clone(),
            cut: self.cut.clone(),
            // The page's boot block describes the sources' columns, which a refresh is not
            // allowed to change — see `refresh::read` — so it is the same block.
            client_half: self.client_half.clone(),
            // New rows, the same edges.
            flow: Arc::clone(&self.flow),
        }))
    }
}
