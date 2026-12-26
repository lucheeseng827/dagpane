//! The two messages that cross the socket.
//!
//! The shape of this module *is* the product claim. A rerun runtime sends a page; this one
//! sends [`ServerMessage::Patch`], whose `panes` array holds only the panes whose cell
//! produced a different value — and a [`PassStats`] block saying how much of the app ran to
//! produce them. Anyone can open a browser's network tab and check.
//!
//! # An interaction, end to end
//!
//! ```json
//! → {"type":"set","seq":7,"values":{"min_amount":{"kind":"float","v":250.0}}}
//! ← {"type":"patch","seq":7,"epoch":8,
//!    "panes":[{"id":"by_region","view":{"view":"table","head":[…],"rows":[…],"total_rows":2}}],
//!    "stats":{"epoch":8,"total_cells":9,"visited":4,"evaluated":3,"reused":0,
//!             "changed":2,"untouched":5,"micros":412}}
//! ```
//!
//! Five of the app's nine cells were never looked at, and the pane whose value did not move
//! is not in the array.
//!
//! `seq` is the client's own counter, echoed back. It is not used for ordering — a WebSocket
//! delivers in order and the server answers one message at a time — it exists so a client
//! can tell which of its own interactions a patch answers, which is what makes a "still
//! computing" indicator possible without guessing.

use dagpane_core::{Outcome, Trace};
use serde::{Deserialize, Serialize};

use crate::view::{Pane, View};
use crate::widget::Widget;

/// What a client sends.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    /// Set one or more inputs and recompute once.
    ///
    /// Several values in one message is the normal case, not an optimisation: a client that
    /// sent them one at a time would cause one pass each, and the shared subgraph would run
    /// once per input with a mixture of old and new values in between.
    Set {
        /// The client's own counter, echoed on the reply so it can tell which interaction
        /// was answered. See this module's docs for why it is not an ordering mechanism.
        seq: u64,
        /// Cell name to new value. A `BTreeMap` so the encoding is stable and a recorded
        /// message compares byte for byte against a replay of it. Every entry is validated
        /// before any is applied — a partly-applied batch would leave the client's idea of
        /// the state and the session's disagreeing.
        values: std::collections::BTreeMap<String, dagpane_core::Value>,
    },
    /// Show me one table pane this way: in this order, these words searched for, from this row.
    ///
    /// Answered with a [`ServerMessage::Patch`] holding that pane, and nothing runs for it: the
    /// rows are the ones its cell already holds. It is the whole of what the viewer is looking at
    /// and not a change to it, so sending it twice is sending it once.
    ///
    /// Kept with the connection like everything a viewer has set. A page says it again after it
    /// reconnects.
    Browse {
        /// The client's counter, as in a `Set`.
        seq: u64,
        /// The pane's id.
        pane: String,
        /// How to look at it.
        #[serde(flatten)]
        how: crate::table::Browse,
    },
    /// Send me the current state of everything. Costs a graph walk and no recomputation,
    /// because every cell reuses.
    ///
    /// **This is not what a reconnect does, and the bundled client never sends it.** That
    /// sentence used to say it was, and it was wrong for a structural reason: a session *is*
    /// a connection here, so a reconnect is a new session, and a new session's opening frame
    /// is an [`ServerMessage::Init`] carrying the viewer's own values back off the query
    /// string. There is nothing left over to refresh.
    ///
    /// What it is for is a client that keeps a socket across losing its own state — not a
    /// page, which loses its socket when it loses its state. The server answers it, the wasm
    /// engine answers it, and nothing in this repository asks.
    Refresh {
        /// The client's counter, echoed on the [`ServerMessage::Refreshed`] that answers.
        seq: u64,
    },
}

/// What the server sends.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// The app itself, once per connection: enough to build the page.
    Init {
        /// The app's title.
        title: String,
        /// The subtitle, omitted from the encoding when there is none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
        /// Every control, with its bounds. Sent once: only the choices a control reads from the
        /// data move afterwards, and a [`ServerMessage::Reloaded`] carries those.
        widgets: Vec<Widget>,
        /// Every pane's definition, in display order. Also sent once, for the same reason —
        /// which is what lets a [`ServerMessage::Patch`] carry views alone.
        panes: Vec<Pane>,
        /// Every pane's current view, so the page is complete on arrival.
        views: Vec<PaneUpdate>,
        /// Scripts the client loads before its first paint, each registering renderers a
        /// `custom` pane can name. Paths relative to wherever the client is being served
        /// from; see [`crate::PaneKind::Custom`] for why this is a list of names and not of
        /// code.
        ///
        /// Omitted from the encoding when empty, so an app with no custom panes — which is
        /// every app that existed before they did — sends the byte-identical opening frame it
        /// sent before.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        renderers: Vec<String>,
        /// The theme the page opens with. Omitted when the app set none, for the same
        /// byte-identical-frame reason as `renderers`. Sent once, here, and never in a patch:
        /// how a page looks cannot move when a cell does. Boxed, like `arrangement`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        theme: Option<Box<crate::look::Theme>>,
        /// The page's sections and how they are drawn. Omitted for an app with none — the
        /// byte-identical-frame rule again — and, like the theme, never in a patch.
        /// Boxed, like `client_half`: an `Init` is sent once and every other message is far
        /// smaller, so the enum is not made to carry this inline for all of them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        arrangement: Option<Box<crate::look::Arrangement>>,
        /// The views the page offers above its panes. Omitted for an app with none — the
        /// byte-identical-frame rule — and, like the theme, never in a patch. Boxed, like
        /// `arrangement`, so the message the hot path moves is not widened to carry it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        presets: Option<Box<Vec<crate::preset::Preset>>>,
        /// Whether the page offers a pane's rows as a CSV file: `true` everywhere, `false`
        /// nowhere, and absent for the page's own rule, which is on its own pages and not when
        /// it is embedded in somebody else's. A button and not a permission: the rows are the
        /// ones the page was already sent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        download: Option<bool>,
        /// What the page needs to compile and run its own half — absent unless this app
        /// declared a placement, so an app that named none sends what it always sent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        //
        // **Boxed**, and that is about `Patch` rather than about this. `ServerMessage` is one
        // enum, so every variant is as large as the largest — and `Init` goes once per
        // connection while `Patch` goes on every interaction. Carrying the boot block inline
        // would widen the message the hot path moves, to hold a field the hot path never has.
        // Serde sees straight through a `Box`, so the wire format is the same bytes either way.
        client_half: Option<Box<ClientHalf>>,
        /// Every boundary cell of a split app, so the half running in the page can compute
        /// from real values on its first pass rather than from the nulls its sources start at.
        ///
        /// The **full** frontier and not a delta — see
        /// `dagpane_core::placement::Split::full_frontier` for the bug that distinction
        /// exists to prevent. Omitted from the encoding for an app that declared no
        /// placement, which is every app that existed before `place` did, so their opening
        /// frame is byte-identical to the one they sent before.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        frontier: Vec<BoundaryValue>,
        /// What the session's first pass cost.
        stats: PassStats,
        /// Inputs a resume asked for and did not get — see [`crate::resume`].
        ///
        /// Omitted from the encoding when empty, which is every connection that did not
        /// carry a saved state, so the ordinary opening frame is byte-identical to the one
        /// before this field existed.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        dropped: Vec<crate::resume::Dropped>,
        /// The inputs this view was opened with their values fixed — an embed's locks — and
        /// the values. The page shows each at its value and offers no way to change it; the
        /// server refuses a `Set` on one all the same, because the page is not trusted.
        ///
        /// Omitted from the encoding when empty, which is every session but an embed's, so the
        /// ordinary opening frame is byte-identical to the one before this field existed.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        locked: std::collections::BTreeMap<String, dagpane_core::Value>,
        /// Where each source of the app stands as the connection opens: the version being
        /// served, when it was read, and whether the last attempt to read it worked.
        ///
        /// **The floor under [`ServerMessage::SourceStatus`].** That message is sent on a
        /// change only, so a viewer who connects while a source is already failing has no
        /// change left to receive; without this they would be shown the last good value with
        /// no word that it is no longer being kept current. The opening frame says what the
        /// last `SourceStatus` said, for every source.
        ///
        /// Filled in by whoever keeps the sources current — `dagpane-serve`, which owns the
        /// clock — and omitted from the encoding when empty. It is empty for a page computing
        /// alone, and for an app none of whose sources has a `refresh_secs`: nothing keeps such
        /// an app current, so there is nothing to say. An app with one scheduled source lists
        /// all of them, its unscheduled ones as read once.
        ///
        /// Named as [`ServerMessage::Reloaded`]'s field is, because it is the same thing: there
        /// `sources` already names the cells a refresh started from.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        freshness: Vec<SourceFreshness>,
    },
    /// The panes whose value changed, and what it cost.
    Patch {
        /// The `seq` of the [`ClientMessage::Set`] this answers.
        seq: u64,
        /// Only the panes whose rendered view changed. A cell that recomputed to the same
        /// value, and a pane whose view is unchanged despite a changed cell, are both absent
        /// — this array is the product claim, in bytes a network tab can count.
        panes: Vec<PaneUpdate>,
        /// The boundary cells that moved, for the half running in the page.
        ///
        /// Empty on an unsplit app, and empty on a split one whenever the pass moved nothing
        /// on the frontier — which is the common case and the whole economy of a cut. A
        /// client applies the whole of this and then commits **once**; see
        /// [`crate::AppSession::deliver`].
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        frontier: Vec<BoundaryValue>,
        /// What the pass cost.
        stats: PassStats,
    },
    /// The data under the page moved: a scheduled refresh re-read a source, and the pass it
    /// caused in this viewer's session changed what they see.
    ///
    /// Sent **unasked**, which is the whole difference from `Patch`. It answers no message, so
    /// it carries no `seq` — and a client with a `Set` in flight must go on waiting for the
    /// `Patch` that does answer it, rather than take this for the reply. It is only ever sent
    /// with at least one pane in it, or new `options`: a refresh that moved nothing this viewer can see puts
    /// nothing on their wire, so a nightly export that produced yesterday's numbers again
    /// repaints nothing and does not even reset the stats line.
    Reloaded {
        /// The sources whose new rows started the pass, by cell name — the roots of the trace.
        sources: Vec<String>,
        /// Only the panes whose rendered view changed, as in a `Patch`.
        panes: Vec<PaneUpdate>,
        /// The boundary cells that moved, as in a `Patch`. Empty on an unsplit app.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        frontier: Vec<BoundaryValue>,
        /// What the pass cost, in this viewer's session.
        stats: PassStats,
        /// Where each of `sources` now stands — the version of the new rows and when they were
        /// read — so the panes this frame repaints are labelled with the age of what they now
        /// show. A viewer whose panes the new rows did not move is sent no `reloaded`; their
        /// view rests on the new rows all the same, and a [`ServerMessage::SourceStatus`] says
        /// so.
        ///
        /// Filled in by whoever keeps the sources current, and omitted from the encoding when
        /// empty.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        freshness: Vec<SourceFreshness>,
        /// The choices of each control that reads them from the data and whose choices moved, by
        /// input: all of them, not a difference. What the control is set to stays as it is, even
        /// when it is no longer among them. Omitted from the encoding when empty.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        options: std::collections::BTreeMap<String, Vec<String>>,
    },
    /// Every pane's current view, in answer to a `Refresh`.
    ///
    /// Distinct from `Patch` because a refresh **runs no pass**: it re-renders state the
    /// session already holds. Sending it as a `Patch` meant the stats block reported zero
    /// visited and zero evaluated beside a full set of panes, which reads as though the
    /// engine produced seven panes from no work. The counts are genuinely zero; the message
    /// kind is what says why.
    Refreshed {
        /// The `seq` of the [`ClientMessage::Refresh`] this answers.
        seq: u64,
        /// Every pane, not just changed ones — the client is assumed to have lost its state.
        panes: Vec<PaneUpdate>,
        /// Zero visited, evaluated and changed, because no pass ran — only `epoch` and
        /// `total_cells` are filled in. The message kind is what explains that; see above.
        stats: PassStats,
    },
    /// The client asked for something the app will not do — an unknown input, a value of the
    /// wrong type. Distinct from a cell error, which is data and belongs in a pane.
    Rejected {
        /// The `seq` of the message being refused.
        seq: u64,
        /// Why, in words meant for the person at the browser. Nothing was applied.
        message: String,
    },
    /// A source's standing changed: it started failing, failed for a different reason, or
    /// recovered — or the view moved onto new rows of it that changed none of its panes.
    ///
    /// Sent **on a change only** — a source failing for an hour costs two of these, one when it
    /// starts and one when it stops — and unasked, so it carries no `seq`. It carries no panes
    /// and starts no pass: nothing recomputes, and the page only relabels. A failed read
    /// produces no new rows, so without this a page would go on showing the last good value
    /// with nothing to say it is no longer being kept current.
    ///
    /// The age is **the view's**: when the rows it rests on were read. New rows that repaint
    /// panes carry their age on the [`ServerMessage::Reloaded`] that repaints them; new rows that
    /// repaint nothing still move the view onto them, and this says how old they are, so every
    /// viewer of an app is labelled with the same age.
    SourceStatus(SourceFreshness),
}

impl ServerMessage {
    /// Remove every exact number a metric carries beyond what it shows, for a page that is
    /// shown no change line and so has no use for them — an embed: each view's raw
    /// [`View::Metric::number`], and, in the opening frame, each metric pane's configured
    /// `target`, whose drawn form arrives in the view as
    /// [`crate::view::TargetView`]. What such a page is sent of a number is then exactly what
    /// it shows: a metric written `15.4M` is not also sent as `15418974.0`, nor its target as
    /// the value a percent would turn back into it. Returns whether anything was removed.
    pub fn strip_metric_numbers(&mut self) -> bool {
        let mut removed = false;
        if let ServerMessage::Init { panes, .. } = self {
            for pane in panes.iter_mut() {
                if let crate::view::PaneKind::Metric { target, .. } = &mut pane.kind {
                    removed |= target.take().is_some();
                }
            }
        }
        let views: &mut [PaneUpdate] = match self {
            ServerMessage::Init { views, .. } => views,
            ServerMessage::Patch { panes, .. }
            | ServerMessage::Reloaded { panes, .. }
            | ServerMessage::Refreshed { panes, .. } => panes,
            _ => return removed,
        };
        for update in views {
            if let View::Metric { number, .. } = &mut update.view {
                removed |= number.take().is_some();
            }
        }
        removed
    }
}

/// Where one source stands: the version being served, when it was read, and whether the last
/// attempt to read it again worked.
///
/// What [`ServerMessage::SourceStatus`] carries, and what the opening frame carries for every
/// source. A pane downstream of a source takes its label from this — [`crate::Pane::sources`]
/// says which — and a pane downstream of two takes the older.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceFreshness {
    /// The source cell's name.
    pub source: String,
    /// The version of the rows being served, as text: an opaque token, compared for equality
    /// and nothing else. `None` when the source has never been read, which is the one case
    /// with no value to show — its panes say why they are empty rather than showing a zero.
    pub version: Option<String>,
    /// When this process read the rows being served, in milliseconds since the Unix epoch
    /// (below 2^53, so a page's `JSON.parse` keeps it exact). `None` when it has never read
    /// them, or did not record when it did.
    ///
    /// The read that **first** returned them. A later read that returns the same rows does not
    /// move it — such a read changes nothing a viewer sees and is not announced — so this is
    /// how old the numbers on the page are, not how recently somebody checked them.
    pub as_of_unix_ms: Option<u64>,
    /// How often the source is read again, from the manifest's `refresh_secs`. `None` for a
    /// source read once.
    pub every_secs: Option<u64>,
    /// Whether the last attempt to read it worked.
    pub state: SourceState,
    /// What the rows being served say about themselves — which table, which version, made
    /// when — when the source carries that: a Lakeleto export's headers, or the footer of a
    /// Parquet file Lakeleto wrote. Read in the same read as the rows, so it is always theirs.
    ///
    /// Absent for a source whose rows say nothing of themselves, and from what an embedded page
    /// is sent: a table's name is the dashboard's author's to show on somebody else's page, not
    /// this server's. A client must not require it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<SourceLabel>,
}

/// What a source's rows say about themselves, as a page is shown it. See
/// [`SourceFreshness::label`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLabel {
    /// The table, as its writer named it: `marts/revenue`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    /// Its version, when it is versioned: a mart's `v20261130T040000Z`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Whether that version was withdrawn, and is read by its name all the same.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withdrawn: bool,
    /// When the table was made, in milliseconds since the Unix epoch — not when it was read,
    /// which is [`SourceFreshness::as_of_unix_ms`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made_unix_ms: Option<u64>,
}

impl From<&dagpane_connect::Label> for SourceLabel {
    fn from(label: &dagpane_connect::Label) -> SourceLabel {
        SourceLabel {
            table: label.table.clone(),
            version: label.version.clone(),
            withdrawn: label.withdrawn,
            made_unix_ms: label.made_unix_ms,
        }
    }
}

/// Whether the last attempt to read a source worked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceState {
    /// It did, or nothing has tried since the rows being served were read.
    Ok,
    /// It did not, and has not since `since_unix_ms`. The rows being served are the last
    /// good ones, kept: a failing read never takes a value away.
    Failing {
        /// When the first failure of this run of failures happened, in milliseconds since
        /// the Unix epoch.
        since_unix_ms: u64,
        /// Why, as a code.
        reason: FailureReason,
    },
}

/// Why a source could not be read, **as a code and nothing else.**
///
/// A closed set on purpose. The full error names a URL, a host, a path, a query or a
/// database's own words, and a read of a pulled source never passes through anything that
/// redacts them — so a reason formatted from that error would put them on the wire, and for an
/// embedded dashboard onto somebody else's page. A code has no field to put them in. The whole
/// error goes where the operator reads it; only the code reaches a browser.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    /// It could not be reached: refused, reset, timed out, not resolved, not there.
    Unreachable,
    /// It answered, and the answer could not be read as the rows it declares.
    Unreadable,
    /// It is configured in a way that cannot work, or that it may not be read from. Retrying
    /// will not fix it.
    Misconfigured,
    /// It was read, and its rows were refused: a column the app reads is gone, or is another
    /// type. Fixed by a redeploy, or by the source putting the column back.
    Refused,
    /// It was read, and its rows would not fit in the memory this host gives an app.
    OverBudget,
    /// Reading it failed inside this process, not at the source.
    Internal,
}

impl FailureReason {
    /// The code for a source's own error.
    pub fn of(error: &dagpane_connect::SourceError) -> FailureReason {
        match error {
            dagpane_connect::SourceError::Unreachable { .. } => FailureReason::Unreachable,
            dagpane_connect::SourceError::Unreadable { .. } => FailureReason::Unreadable,
            dagpane_connect::SourceError::Misconfigured { .. } => FailureReason::Misconfigured,
            dagpane_connect::SourceError::Refused { .. } => FailureReason::Refused,
        }
    }
}

/// One boundary cell crossing the cut, on the wire.
///
/// `dagpane_core::placement::Frontier` is the in-process shape and holds `Arc<Outcome>`, so
/// moving a frontier inside one process costs a refcount bump. This is the shape that has to
/// be serialised, which is why it is a separate type rather than serde on that one: the
/// distinction between "shared" and "copied" is exactly what a transport pays for, and a
/// single type with a `Serialize` impl would have hidden it.
///
/// An **[`Outcome`]** and not a `Value`. A boundary cell is computed on the far side, and a
/// cell in this engine holds either a value or the error standing in place of one — so a
/// failure upstream of the cut arrives as a failure. Sending null instead would draw a broken
/// pane as a legitimately empty one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BoundaryValue {
    /// The cell's name, the same on both sides.
    pub cell: String,
    /// What it holds: `{"state":"value","value":…}` or `{"state":"error","error":…}`.
    pub outcome: Outcome,
}

impl BoundaryValue {
    /// The wire form of an in-process frontier.
    ///
    /// This is where a split stops being free: every boundary value is cloned out of its
    /// `Arc` because it is about to become bytes. `dagpane check` prints the frontier width
    /// so an author can see what they signed up for before a viewer pays for it.
    pub fn of(frontier: &dagpane_core::placement::Frontier) -> Vec<BoundaryValue> {
        frontier
            .cells
            .iter()
            .map(|(cell, outcome)| BoundaryValue {
                cell: cell.clone(),
                outcome: (**outcome).clone(),
            })
            .collect()
    }

    /// Back to the in-process form, for a receiver that is about to deliver it.
    pub fn into_frontier(cells: &[BoundaryValue], epoch: u64) -> dagpane_core::placement::Frontier {
        dagpane_core::placement::Frontier {
            epoch,
            cells: cells
                .iter()
                .map(|b| (b.cell.clone(), std::sync::Arc::new(b.outcome.clone())))
                .collect(),
        }
    }
}

/// Everything the page needs to compile and run its own half of a split app.
///
/// Sent once, in the opening frame, and only for an app that declared a placement.
///
/// # Why a manifest and not a graph
///
/// A graph holds closures and cannot be serialised; shipping one would mean a second
/// representation of an app to keep in step with the first, which is how two descriptions of
/// a dashboard drift apart. So the page compiles the same manifest the server compiled,
/// through the same `compile_with`, and derives the same cut from it — ADR-0007 made that
/// choice for the whole-graph case and this is the same choice for half of one.
///
/// # Why schemas and not rows
///
/// `compile_with` loads every `[[source]]` because a CSV's column types are decided by
/// reading it — and the point of cutting below the data is that the page does not get the
/// data. The compiler wants **types**, which are a name and a `ColumnType` each, so that is
/// what crosses. The rows follow as the frontier.
/// `a_half_compiled_from_shapes_is_the_same_half` is the property this rests on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClientHalf {
    /// The manifest, as text.
    ///
    /// **Re-emitted from what the server parsed**, not read from disk again. What the page
    /// compiles is then exactly what the server compiled, rather than a file that may have
    /// been edited since the process started — and a manifest's bytes are its identity here,
    /// so two halves compiled from different bytes are two different apps.
    pub manifest: String,
    /// One entry per `[[source]]`: its columns, in order, with no rows behind them.
    ///
    /// Taken from the frames the server already loaded, so producing this costs no re-read.
    pub sources: std::collections::BTreeMap<String, Vec<ColumnSpec>>,
    /// Each `[app] renderers` script, by the path the manifest declared.
    ///
    /// **The page cannot compile its half without these.** `compile_with` demands a declared
    /// script's bytes by name — a missing one is the same `ManifestError::Renderer` a missing
    /// file is, because a `custom` pane with no renderer is a blank card. The manifest here is
    /// re-emitted whole, so it declares every renderer the app declares, and the page's
    /// compile would fail on the first of them with "was not supplied to this host".
    ///
    /// Every one of them, not only the ones the page's own panes draw: the page compiles the
    /// whole re-emitted manifest, and `[app] renderers` is one list rather than a list per
    /// side. Filtering it would mean re-emitting a *different* manifest, which is exactly the
    /// thing [`ClientHalf::manifest`] exists not to do.
    ///
    /// A served page ends up holding these bytes twice — once here, to compile with, and once
    /// as the module it imports from `GET /<renderer>`, because a browser's module loader
    /// takes a URL and not a string. That is the honest cost of the boot block being
    /// self-contained, and renderer scripts are small next to the frontier beside them.
    ///
    /// Omitted from the encoding when empty, which is every app that declares no renderer.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub renderers: std::collections::BTreeMap<String, String>,
}

/// One column of a source's shape.
///
/// A struct rather than a tuple because it goes on a wire and is read by a person debugging
/// a page: `{"name":"amount","type":"float"}` says what it is and `["amount","float"]` does
/// not.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColumnSpec {
    /// The column's name, as the source reports it.
    pub name: String,
    /// Its element type.
    #[serde(rename = "type")]
    pub ty: dagpane_core::ColumnType,
}

/// One pane's new view, addressed by the pane's stable id.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaneUpdate {
    /// The pane's id, as sent in [`ServerMessage::Init`]. Not the cell name: two panes can
    /// show one cell and each needs its own update.
    pub id: String,
    /// What the pane now shows.
    pub view: View,
}

/// What one pass cost. Derived from a [`Trace`], plus the one number the engine deliberately
/// cannot measure.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassStats {
    /// The pass number, monotonic per session.
    pub epoch: u64,
    /// Cells in the app. The denominator of every ratio below.
    pub total_cells: usize,
    /// Cells the pass touched at all — the size of the dirty closure.
    pub visited: usize,
    /// Cells whose compute actually ran.
    pub evaluated: usize,
    /// Cells that served a cached value because no input of theirs had moved.
    pub reused: usize,
    /// Cells that ran and produced a different value. These, and only these, can put a pane
    /// on the wire.
    pub changed: usize,
    /// Cells the pass never looked at: `total_cells - visited`. The headline number, and zero
    /// in every rerun-the-script runtime.
    pub untouched: usize,
    /// Wall-clock microseconds for the pass. `None` from anywhere that has no clock —
    /// `dagpane-core` is clockless by design, so this is filled in by whoever ran the pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub micros: Option<u64>,
}

impl PassStats {
    /// The counts from a trace, with `micros` left unset — `dagpane-core` has no clock, so
    /// only a caller that timed the pass can fill it in with [`PassStats::with_micros`].
    pub fn from_trace(trace: &Trace) -> PassStats {
        PassStats {
            epoch: trace.epoch,
            total_cells: trace.total_cells,
            visited: trace.visited(),
            evaluated: trace.evaluated(),
            reused: trace.reused(),
            changed: trace.changed(),
            untouched: trace.untouched(),
            micros: None,
        }
    }

    /// What an answer that ran no pass carries: where the session stands, and no counts, since
    /// nothing was counted.
    pub fn idle(session: &dagpane_core::Session) -> PassStats {
        PassStats {
            epoch: session.epoch(),
            total_cells: session.graph().len(),
            ..PassStats::default()
        }
    }

    /// Attaches the wall-clock time the caller measured around the pass.
    pub fn with_micros(mut self, micros: u64) -> PassStats {
        self.micros = Some(micros);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dagpane_core::Value;

    #[test]
    fn a_set_message_round_trips() {
        let mut values = std::collections::BTreeMap::new();
        values.insert("min_amount".to_string(), Value::float(250.0));
        let m = ClientMessage::Set { seq: 7, values };
        let json = serde_json::to_string(&m).unwrap();
        assert!(json.contains("\"type\":\"set\""), "{json}");
        assert_eq!(serde_json::from_str::<ClientMessage>(&json).unwrap(), m);
    }

    #[test]
    fn stats_are_absent_rather_than_null_when_there_is_no_clock() {
        let s = PassStats::default();
        assert!(!serde_json::to_string(&s).unwrap().contains("micros"));
        assert!(serde_json::to_string(&s.with_micros(5))
            .unwrap()
            .contains("\"micros\":5"));
    }

    #[test]
    fn an_unknown_message_type_is_rejected_rather_than_guessed() {
        assert!(serde_json::from_str::<ClientMessage>(r#"{"type":"nudge"}"#).is_err());
    }

    /// A status is its source, its version, its age and a code — and the code is all a
    /// failure puts on the wire. The error it came from names a host, a path and a password;
    /// none of them reaches the frame, because nothing in the frame could hold them.
    #[test]
    fn a_failing_source_is_a_code_on_the_wire_and_never_its_error() {
        let error = dagpane_connect::SourceError::Unreachable {
            source: "https://reports.internal.example/export.csv?token=hunter2".to_string(),
            reason: "connection refused by 10.0.0.7:443 for user admin:hunter2".to_string(),
        };
        let status = ServerMessage::SourceStatus(SourceFreshness {
            source: "orders".to_string(),
            version: Some("00000000000000aa".to_string()),
            as_of_unix_ms: Some(1_763_400_000_000),
            every_secs: Some(300),
            state: SourceState::Failing {
                since_unix_ms: 1_763_400_300_000,
                reason: FailureReason::of(&error),
            },
            label: None,
        });
        let json = serde_json::to_string(&status).unwrap();
        assert_eq!(
            json,
            r#"{"type":"source_status","source":"orders","version":"00000000000000aa","as_of_unix_ms":1763400000000,"every_secs":300,"state":{"kind":"failing","since_unix_ms":1763400300000,"reason":"unreachable"}}"#
        );
        for leak in ["reports.internal", "hunter2", "10.0.0.7", "admin"] {
            assert!(!json.contains(leak), "{leak} reached the wire: {json}");
        }
        assert_eq!(
            serde_json::from_str::<ServerMessage>(&json).unwrap(),
            status
        );

        // Never read: no version and no age, said as nulls rather than left out.
        let never = serde_json::to_string(&SourceFreshness {
            source: "orders".to_string(),
            version: None,
            as_of_unix_ms: None,
            every_secs: Some(300),
            state: SourceState::Ok,
            label: None,
        })
        .unwrap();
        assert_eq!(
            never,
            r#"{"source":"orders","version":null,"as_of_unix_ms":null,"every_secs":300,"state":{"kind":"ok"}}"#
        );
    }

    /// A label is left out when there is none — so a source whose rows say nothing of
    /// themselves sends the bytes it always sent — and a page that predates labels reads a
    /// frame with one as it read every frame before.
    #[test]
    fn a_label_rides_beside_the_freshness_and_is_left_out_when_there_is_none() {
        let label = dagpane_connect::Label {
            table: Some("marts/revenue".to_string()),
            version: Some("v20261130T040000Z".to_string()),
            withdrawn: true,
            made_unix_ms: Some(1_764_475_200_000),
        };
        let labelled = SourceFreshness {
            source: "revenue".to_string(),
            version: Some("00000000000000aa".to_string()),
            as_of_unix_ms: Some(1_764_475_260_000),
            every_secs: Some(300),
            state: SourceState::Ok,
            label: Some(SourceLabel::from(&label)),
        };
        let json = serde_json::to_string(&labelled).unwrap();
        assert!(
            json.ends_with(
                r#""label":{"table":"marts/revenue","version":"v20261130T040000Z","withdrawn":true,"made_unix_ms":1764475200000}}"#
            ),
            "{json}"
        );
        assert_eq!(
            serde_json::from_str::<SourceFreshness>(&json).unwrap(),
            labelled
        );

        // What is unknown is left out of the label too, and `withdrawn` only when it is so.
        let table_only = SourceLabel::from(&dagpane_connect::Label {
            table: Some("orders".to_string()),
            ..dagpane_connect::Label::default()
        });
        assert_eq!(
            serde_json::to_string(&table_only).unwrap(),
            r#"{"table":"orders"}"#
        );

        // A frame from before labels, read by this build: no label, not an error.
        let older = r#"{"source":"orders","version":null,"as_of_unix_ms":null,"every_secs":300,"state":{"kind":"ok"}}"#;
        assert_eq!(
            serde_json::from_str::<SourceFreshness>(older)
                .unwrap()
                .label,
            None
        );
    }
}
