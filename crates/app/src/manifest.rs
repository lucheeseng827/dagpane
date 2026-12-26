//! The declarative app: TOML in, a checked [`crate::App`] out.
//!
//! This is the authoring path that does not need a compiler, and for v0.1.0 it is the
//! *only* complete one — the Rust API underneath it is public and usable, but a data
//! scientist is not the person it is for. A manifest wires inputs to transforms to panes;
//! the reactive graph falls out of the wiring, because a step that reads an input names it
//! and that name is an edge.
//!
//! # What it is not
//!
//! There is no expression language and no SQL. A `filter` compares one column against one
//! literal or one input, and that is the whole vocabulary. The reason is narrow and worth
//! stating: the manifest's job is to produce **edges**, and an edge inferred wrongly is a
//! wrong app — a cell that recomputes when it should not is a cost, but a cell that does not
//! recompute when it should is a stale number on a page that looks correct. Extracting
//! dependencies from SQL text without a SQL parser is a regular expression that will
//! eventually be wrong, so this version does not try. `input =` and `param =` are written
//! out, and every edge in a compiled app is one somebody typed.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::reads::Provenance;
use dagpane_connect::file::FileFormat;
use dagpane_connect::{
    csv::CsvDialect, folder::Pick, BytesSource, Changes, ChangesSource, FileSource, FolderSource,
    PushWindow, Source, SourceError, Version,
};
use dagpane_core::expr::{Expr, Scope, Ty};
use dagpane_core::frame::Frame;
use dagpane_core::graph::Inputs;
use dagpane_core::transform::{self, Agg, AggSpec, Comparison, Filter, GroupBy, How, Join};
use dagpane_core::{CellError, ColumnType, Compute, Cut, Graph, Placement, Value};
use serde::{Deserialize, Serialize};

use crate::chart::Holds;
use crate::declared::Declared;
use crate::source::{starts_without_rows, Held, ReadError, SourceReader};
use crate::view::{Pane, PaneKind};
use crate::widget::{OptionsFrom, Widget, WidgetKind};
use crate::{App, BoundSource};

// ── the file ───────────────────────────────────────────────────────────────────────────

/// A parsed manifest file, before any of it has been checked.
///
/// `deny_unknown_fields` throughout: a misspelt key in an authoring format is a silently
/// ignored instruction, and the app that results looks like a bug in dagpane rather than a
/// typo in the file.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// The `[app]` table. The only required section.
    pub app: AppMeta,
    /// `[[source]]` entries: data loaded when the app compiles — and again on a schedule, for a
    /// source that names `refresh_secs` — and shared by every session.
    #[serde(default)]
    pub source: Vec<SourceSpec>,
    /// `[[input]]` entries: the controls, and the source cells they set.
    #[serde(default)]
    pub input: Vec<InputSpec>,
    /// `[[cell]]` entries: the computed cells. A `from` may name a cell declared later in
    /// the file — the graph resolves every name at once — but a filter's `param` may not, so
    /// in practice a manifest reads top to bottom.
    #[serde(default)]
    pub cell: Vec<CellSpec>,
    /// `[[pane]]` entries: what the page shows, in display order.
    #[serde(default)]
    pub pane: Vec<PaneSpec>,
    /// `[[section]]` entries: named groups of panes, drawn stacked or as tabs. Omitted when
    /// re-emitted if there are none, so an app that never had sections keeps its bytes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub section: Vec<crate::look::SectionSpec>,
    /// `[[view]]` entries: named sets of control values, offered above the panes. Omitted
    /// when re-emitted if there are none, like `section`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub view: Vec<crate::preset::PresetSpec>,
}

/// The `[app]` table.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AppMeta {
    /// The app's title.
    pub title: String,
    /// An optional line under it.
    #[serde(default)]
    pub subtitle: Option<String>,
    /// `renderers = ["charts.js"]` — scripts the client loads before its first paint, each
    /// of which registers one or more drawings a `custom` pane can name.
    ///
    /// Paths relative to the manifest, resolved the same way a `[[source]]`'s `csv` is, and
    /// **served by whoever is serving the app**: this crate reads no files here, it only
    /// carries the list. That separation is why the same manifest works in a browser with no
    /// server at all, where the scripts sit beside the page.
    ///
    /// The security posture is the app author's own directory, exactly as it is for a CSV
    /// source — a manifest that can read your data can already read your data. What it is
    /// *not* is a plugin registry: nothing is fetched from a network, and a path that climbs
    /// out of the app's directory is refused.
    #[serde(default)]
    pub renderers: Vec<PathBuf>,
    /// `download = true` or `false`: whether the page offers the rows of a pane as a CSV file.
    /// Left out, it does on its own pages and does not when it is embedded in another site.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download: Option<bool>,
    /// `[app.theme]` — the scheme, density and accent the page opens with. A viewer can
    /// change any of it for themselves in the page; this is only where they start.
    ///
    /// Omitted when re-emitted if absent, so a manifest that never had one keeps its bytes —
    /// and a manifest's bytes are the identity the browser half of a split app compiles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<crate::look::Theme>,
    /// `[app.layout]` — `sections = "stacked"` or `"tabs"`. Only meaningful with a
    /// `[[section]]`; asking for tabs without one is refused rather than ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<crate::look::PageLayout>,
}

/// Data loaded when the app compiles, re-read on `refresh_secs` if it names one, and shared by
/// every session.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceSpec {
    /// The cell name this data is bound to. What a `[[cell]]`'s `from` refers to.
    pub name: String,
    /// `csv = "sales.csv"` — the short form, and the only one there used to be.
    ///
    /// Kept because it reads well and because every example in this repository uses it; it
    /// is exactly `file = { path = "sales.csv", format = "csv" }`. Relative to the
    /// manifest's own directory, never to the process's working directory — an app must
    /// behave the same whichever directory it is started from.
    #[serde(default)]
    pub csv: Option<PathBuf>,
    /// `file = { path = "…", format = "csv" }`, or `"json"` or `"parquet"`. `format` defaults to
    /// the extension's.
    #[serde(default)]
    pub file: Option<FileSpec>,
    /// `http = { url = "https://…" }`. Needs the `http` feature at build time; a manifest
    /// using it against a binary built without one is an error that says so.
    #[serde(default)]
    pub http: Option<HttpSpec>,
    /// `sql = { dsn_env = "DATABASE_URL", query = "select …", watch = "updated_at" }`. Needs the
    /// `sql` feature, same as above.
    #[serde(default)]
    pub sql: Option<SqlSpec>,
    /// `bucket = { uri = "s3://lake/marts/orders/", match = "*.parquet", ready = "_SUCCESS" }`:
    /// the objects under a prefix of an S3-compatible store. Needs the `bucket` feature.
    #[serde(default)]
    pub bucket: Option<BucketSpec>,
    /// `push = { window = "24h", max_rows = 100000, coalesce = "5s" }`: rows an application
    /// sends in batches, held in a bounded window — see [`dagpane_connect::push`]. Declares its
    /// columns, since there is no file to read them from.
    #[serde(default)]
    pub push: Option<PushSpec>,
    /// How often a scheduled refresh should re-read this source, in seconds.
    ///
    /// Acted on by `dagpane-serve`, which owns the process's clock: while anybody is viewing the
    /// app, the source's version is checked this often and its rows re-read when it moved.
    /// Nothing in this crate has a clock. `0` is taken as one second, the finest a schedule
    /// runs. `dagpane refresh` ignores it and re-reads everything, which is what a person
    /// running a command by hand means.
    #[serde(default)]
    pub refresh_secs: Option<u64>,
    /// `[[source.column]]` entries: the columns this source's rows must have, by name and type.
    ///
    /// With any, they are the source's schema — see [`crate::declared`]. The app is compiled
    /// against the declared columns, in the declared order; a read missing one, or holding one
    /// as another type, is refused by name — `dagpane check` fails, and a refresh keeps the
    /// rows the app had — and a column the read has that is not declared is dropped and
    /// reported. With none, the source is read as it is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub column: Vec<DeclaredColumn>,
    /// `order_by = ["order_id"]`: sort every read of this source by these columns, ascending
    /// and stably, before anything weighs its rows — so the same rows exported in another
    /// order are the same data to the app, and nothing reruns. See [`crate::order`]. Opt-in,
    /// since it is a sort per read; a pushed source keeps the order its batches arrive in and
    /// cannot name one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order_by: Vec<String>,
    /// `changes = { preset = "debezium-postgres", key = ["id"] }`: what the source reads is a
    /// feed of row changes, and what the app sees is the rows they leave — see
    /// [`dagpane_connect::changes`]. Everything else said about the source is about those rows:
    /// its declared columns and its `order_by`. A pushed source cannot be one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<ChangesSpec>,
}

/// `changes = { preset = "dms", key = ["id"], order_by = ["ts"] }`: how a feed of row changes is
/// folded to rows.
///
/// `key` names columns of the rows; `order_by`, `op` and `deleted` name columns of the feed, a
/// nested one by its path (`source.lsn`). [`dagpane_connect::Changes`] says what each does and
/// checks them against each other.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChangesSpec {
    /// `debezium-postgres`, `debezium-mysql` or `dms`: the rest of this table for that tool's
    /// feeds, but for `key` — and, for `dms`, `order_by`. A setting beside it wins over its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// The columns that identify a row. Required.
    #[serde(default)]
    pub key: Vec<String>,
    /// The feed's columns that version a change, the most significant first; the greatest wins.
    /// Without any, the change read last does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_by: Option<Vec<String>>,
    /// The feed's column that names the operation, its values sorted into the four lists below.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
    /// Values of `op` that insert a row. With this or `update`, a value in no list is refused;
    /// with neither, it is taken for one of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub insert: Option<Vec<String>>,
    /// Values of `op` that update a row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<Vec<String>>,
    /// Values of `op` that delete a row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete: Option<Vec<String>>,
    /// Values of `op` that change no row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip: Option<Vec<String>>,
    /// The feed's column that marks a deleted row, for a feed with no `op`: true, a time, a `Y`
    /// — anything but a null, false, 0, `f`, `n` or `no`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted: Option<String>,
    /// The part of a change that is the row: `after`, for the columns named `after.…`, which
    /// lose the prefix. Without it, the row is every column but the one that marks what happened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row: Option<String>,
    /// The part of a change a delete's key is read from when `row` has none: `before`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_from: Option<String>,
}

/// `[[source.column]]`: one declared column.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeclaredColumn {
    /// The column's name, as the source's rows name it.
    pub name: String,
    /// `int`, `float`, `text` or `bool`.
    #[serde(rename = "type")]
    pub ty: ColumnType,
}

/// `file = { path = "…", format = "csv" }`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileSpec {
    /// Relative to the manifest's own directory.
    pub path: PathBuf,
    /// Which reader: `csv`, `json` (`ndjson` and `jsonl` are other names for it) or `parquet`.
    /// Omitted means the path's extension decides, and an extension this build does not read is
    /// an error rather than a guess. A CSV or JSON file may be gzip or zstd: its first bytes say
    /// so, and there is nothing to set.
    #[serde(default)]
    pub format: Option<String>,
    /// The most rows the file may hold. Omitted means `dagpane_connect::DEFAULT_MAX_ROWS` —
    /// except for a CSV that is not compressed, which is read however long it is.
    #[serde(default)]
    pub max_rows: Option<u64>,
    /// The most bytes the file may take. For Parquet, what is read of it — the whole file, or
    /// with `columns` its footer and those columns' chunks — and what reading it holds. For JSON
    /// and for text that is compressed, its text once decompressed, and what its rows hold. For
    /// a CSV that is not compressed, its text. Omitted means
    /// `dagpane_connect::DEFAULT_MAX_BYTES`, except again for that CSV, which has no limit then.
    #[serde(default)]
    pub max_bytes: Option<u64>,
    /// The columns of a Parquet file to read, by the names the file gives them, in the order
    /// the source's table should hold them. Omitted means every column. The others are never
    /// read off disk, never decoded, never counted against `max_bytes`, and never a reason to
    /// refuse the file. Parquet only: a text file is parsed whole.
    #[serde(default)]
    pub columns: Option<Vec<String>>,
    /// Where the rows are inside each JSON document: `records = "data.items"` reads the objects
    /// of the array `items` in the object `data`. Omitted, each document is a row, or an array of
    /// them. JSON only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records: Option<String>,
    /// What stands between the fields of a CSV: one character, such as `;` or `|`, or `tab`.
    /// Omitted means a comma, and tabs for a file named `.tsv`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub separator: Option<String>,
    /// What a CSV writes before the fraction of a number: `,` where `12,5` is twelve and a half.
    /// Omitted means a point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decimal: Option<String>,
    /// Read `path` as a folder of files of one format: `all` for every one as one table, `newest`
    /// for the one written last. Omitted means `path` is one file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select: Option<String>,
    /// Of a folder, read only the files whose name matches: `*` any run of characters, `?` any
    /// one. Omitted means every name that does not start with `_` or `.`.
    #[serde(default, rename = "match", skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// Of the files `select = "all"` would read, only this many of the newest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<usize>,
}

/// `http = { url = "https://…", bearer_env = "DATA_TOKEN" }`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HttpSpec {
    /// The URL. `http` or `https`; a local path is a `file` source.
    pub url: String,
    /// What the body is: `csv` (the default), `json` or `parquet`. Named, never guessed from the
    /// URL — one export endpoint answers all of them at one path. A CSV or JSON body may be gzip
    /// or zstd, as a file may.
    #[serde(default)]
    pub format: Option<String>,
    /// Seconds to wait for the whole exchange. Omitted means the source's own default.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// The **name** of an environment variable holding a bearer token, sent as
    /// `Authorization: Bearer …` with every request. The token itself never goes in the
    /// manifest or the URL. A process keeps the environment it was started with, so one whose
    /// token was rotated has to be restarted. Refused over plain `http://` to anything but this
    /// machine.
    #[serde(default)]
    pub bearer_env: Option<String>,
    /// A header whose value is read from an environment variable at each request, for a server
    /// that takes its key in one: `{ name = "X-Api-Key", env = "API_KEY" }`. Held to the rules
    /// of `bearer_env`, and sent beside it unless the header is `Authorization` itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_env: Option<HeaderEnv>,
    /// Fetch the bearer token from an OAuth 2.0 endpoint, with a client's id and secret, and fetch
    /// another before it expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<OauthSpec>,
    /// Ask with a `POST` of this as JSON, for an API that takes its query in a body:
    /// `{ metric = "orders", days = 30 }`, or text that is JSON itself. It is sent at every
    /// refresh, so it must ask for a read and change nothing. With `pages`, the parameter of
    /// `cursor`, `number` or `offset` is a field of it, with dots between names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<toml::Value>,
    /// The most rows the body may hold, as for a file: without it, a CSV body that is not
    /// compressed is bounded by its bytes alone.
    #[serde(default)]
    pub max_rows: Option<u64>,
    /// The most bytes of body accepted — and of the text it decompresses to, and of memory its
    /// rows may hold, as for a file. Omitted means `dagpane_connect::DEFAULT_MAX_BYTES`.
    #[serde(default)]
    pub max_bytes: Option<u64>,
    /// The columns of a Parquet body to read, as a file's. The body is still fetched whole.
    #[serde(default)]
    pub columns: Option<Vec<String>>,
    /// Where the rows are inside a JSON body, as for a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records: Option<String>,
    /// `pages = { next = "links.next" }`: the API answers a page at a time, and all of them are
    /// read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<PagesSpec>,
    /// What stands between the fields of a CSV: one character, such as `;` or `|`, or `tab`.
    /// Omitted means a comma.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub separator: Option<String>,
    /// What a CSV writes before the fraction of a number: `,` where `12,5` is twelve and a half.
    /// Omitted means a point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decimal: Option<String>,
}

/// How to find the pages of a JSON API after the first. One of `link`, `next`, `cursor`, `number`
/// and `offset`, which is how the API's own documentation says it.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PagesSpec {
    /// `link = true`: the `Link` header has the next page's address, as `rel="next"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<bool>,
    /// `next = "links.next"`: this field of the body has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    /// `cursor = "meta.next_cursor"`: this field of the body has a token, to be sent back in the
    /// parameter `param` names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// The parameter a `cursor` is sent back in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub param: Option<String>,
    /// `number = "page"`: pages are numbered in this parameter, until one has no rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<String>,
    /// The first page's number, where it is not 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    /// `offset = "offset"`: this parameter says how many rows to skip, until a page has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<String>,
    /// The most pages there may be: a read stops past them and is refused, rather than showing
    /// some of the rows. Omitted means 100.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
}

/// `oauth = { token_url = "…", client_id = "…", client_secret_env = "API_CLIENT_SECRET" }`: OAuth
/// 2.0's client credentials, for an API that gives a program a token rather than a key.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OauthSpec {
    /// The endpoint that gives tokens. `https://`, or `http://` on this machine.
    pub token_url: String,
    /// Which client this is. It is not a secret.
    pub client_id: String,
    /// The **name** of the environment variable holding the client's secret, which never goes in
    /// the manifest.
    pub client_secret_env: String,
    /// What the token is for, in the API's own words: `reports.read`. Several have spaces between.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Which API the token is for, where one endpoint gives them for several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<String>,
    /// How the id and the secret are sent to `token_url`: `basic`, in a header, or `body`, in the
    /// form. Omitted means `basic`, which every server is to take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send: Option<String>,
}

/// `header_env = { name = "X-Api-Key", env = "API_KEY" }`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HeaderEnv {
    /// The header.
    pub name: String,
    /// The **name** of the environment variable holding its value, which never goes in the
    /// manifest.
    pub env: String,
}

/// `push = { window = "24h", max_rows = 100000, coalesce = "5s" }`: a pushed source's bounds.
///
/// `window` and `max_rows` are both required. A live source with no bound is a page that gets
/// slower every hour until somebody files a ticket, so neither has a default to forget.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PushSpec {
    /// How long a batch stays, by when it arrived: `"90s"`, `"15m"`, `"24h"`, `"7d"` — and
    /// never longer than seven days: a window is what a live page shows, not a history.
    pub window: String,
    /// The most rows the window holds. A batch that would go over is refused, naming the
    /// source.
    #[serde(deserialize_with = "crate::view::rows")]
    pub max_rows: usize,
    /// How often viewers are brought up to date with what has landed, while anybody is
    /// viewing: `"5s"` when not given. Batches that land while nobody is viewing wait, and the
    /// first viewer back opens on them.
    #[serde(default)]
    pub coalesce: Option<String>,
}

/// A span written as a whole number and a unit: `s`, `m`, `h` or `d`.
fn span(text: &str) -> Result<std::time::Duration, String> {
    let text = text.trim();
    let not_a_span = || {
        format!(
            "{text:?} is not a span: a whole number above zero and one of s, m, h or d, like \"24h\""
        )
    };
    // By suffix, never by byte offset: an author's `"24時"` ends in a character three bytes
    // long, and is refused here rather than split inside it.
    let (number, seconds) = [("s", 1u64), ("m", 60), ("h", 60 * 60), ("d", 24 * 60 * 60)]
        .into_iter()
        .find_map(|(unit, seconds)| text.strip_suffix(unit).map(|n| (n, seconds)))
        .ok_or_else(not_a_span)?;
    match number.parse::<u64>() {
        Ok(n) if n > 0 => n
            .checked_mul(seconds)
            .map(std::time::Duration::from_secs)
            .ok_or_else(|| format!("{text:?} is longer than a span can be")),
        _ => Err(not_a_span()),
    }
}

/// The longest `coalesce` a pushed source may have. A source brought up to date less often than
/// daily is not live, and the bound keeps every schedule's next deadline one the clock can name.
const LONGEST_COALESCE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// The longest `window` a pushed source may have. A window is what a live page shows; keeping
/// events longer is keeping their history, and history belongs in a table a lake keeps — land
/// the events with a writer such as shapeshift and read the table — not in a page's memory.
const LONGEST_WINDOW: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 60 * 60);

/// The window a `push` source is, from its spec: declared columns, and both bounds.
fn push_window(
    spec: &SourceSpec,
    push: &PushSpec,
    declaration: Option<&Declared>,
) -> Result<(Arc<PushWindow>, u64), ManifestError> {
    let refused = |reason: String| ManifestError::Source {
        name: spec.name.clone(),
        reason,
    };
    exactly_one(
        &format!("source {}", spec.name),
        &[
            ("csv", spec.csv.is_some()),
            ("file", spec.file.is_some()),
            ("http", spec.http.is_some()),
            ("sql", spec.sql.is_some()),
            ("bucket", spec.bucket.is_some()),
            ("push", true),
        ],
        "csv, file, http, sql, bucket, push",
    )?;
    if spec.changes.is_some() {
        return Err(refused(
            "a pushed source cannot have `changes`: its window drops the oldest batches, and with \
             them the rows nothing has changed since; send the rows themselves, or land the feed \
             in files and read those"
                .to_string(),
        ));
    }
    let Some(declared) = declaration else {
        return Err(refused(
            "a pushed source declares its columns with `[[source.column]]`: there is no file to \
             read them from, and every batch is held to them"
                .to_string(),
        ));
    };
    if spec.refresh_secs.is_some() {
        return Err(refused(
            "a pushed source is brought up to date every `coalesce`; `refresh_secs` does not \
             apply to it"
                .to_string(),
        ));
    }
    if push.max_rows == 0 {
        return Err(refused(
            "`max_rows` is 0, so no batch could ever land".to_string(),
        ));
    }
    let window = span(&push.window).map_err(|e| refused(format!("`window`: {e}")))?;
    if window > LONGEST_WINDOW {
        return Err(refused(format!(
            "`window` is {:?}, and a pushed source holds at most seven days (\"7d\"): a window is \
             what a live page shows, and a longer history belongs in a table, landed by a writer \
             and read as a file source",
            push.window
        )));
    }
    let coalesce = match &push.coalesce {
        Some(text) => span(text).map_err(|e| refused(format!("`coalesce`: {e}")))?,
        None => std::time::Duration::from_secs(5),
    };
    if coalesce > LONGEST_COALESCE {
        return Err(refused(format!(
            "`coalesce` is {:?}, and a pushed source is brought up to date at least daily; one \
             read less often than that is a pulled source with a `refresh_secs`",
            push.coalesce.as_deref().unwrap_or_default()
        )));
    }
    Ok((
        Arc::new(PushWindow::new(
            spec.name.clone(),
            declared.columns().to_vec(),
            push.max_rows,
            window,
        )),
        coalesce.as_secs().max(1),
    ))
}

/// `bucket = { uri = "s3://…/prefix/", select = "newest", match = "*.parquet" }`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BucketSpec {
    /// `s3://bucket/prefix/` — or, with `select = "key"`, `s3://bucket/the/one/key`. Google Cloud
    /// Storage is `gs://bucket/prefix/`, and an Azure container
    /// `abfss://container@account.dfs.core.windows.net/prefix/` or the URL the portal shows.
    pub uri: String,
    /// `newest` (the default): the newest object matching `match`. `all`: every one, in key
    /// order, of one format — Parquet objects of one shape, and text objects of whatever columns
    /// they have between them. `key`: the one object the URI names.
    #[serde(default)]
    pub select: Option<String>,
    /// With `select = "all"`, only the newest this many of the objects that match, still read
    /// in key order: a window over a prefix that only grows. Omitted, every one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<usize>,
    /// Which objects, by the last part of their key: `*.parquet`, `part-?????.csv` — and by
    /// nothing else, so one that matches is read in any directory of data. Omitted,
    /// every object whose name does not start with `_` or `.`. With it or without, an object is
    /// left alone in a directory beneath the prefix that starts with one, such as the
    /// `_temporary/` of a write under way. (`_day=1/` is a partition, and is read.)
    #[serde(default, rename = "match")]
    pub pattern: Option<String>,
    /// A marker under the prefix — `_SUCCESS` — that must be present and no older than what is
    /// read, or the listing is not yet a version: a poll mid-publish waits for the next one.
    #[serde(default)]
    pub ready: Option<String>,
    /// `csv`, `json` or `parquet`. Omitted, each object's extension decides. A text object may be
    /// gzip or zstd, as a file may.
    #[serde(default)]
    pub format: Option<String>,
    /// The store's region, for signing. `us-east-1` by default. S3's, and no other cloud's.
    #[serde(default)]
    pub region: Option<String>,
    /// A store other than AWS's — MinIO, R2 — as an origin: `https://host:port`.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// Seconds one request may take. Omitted means the source's own default.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// `ambient`: sign with the credentials of wherever dagpane runs — the environment's
    /// `AWS_ACCESS_KEY_ID`, a Kubernetes service account's role, the container's or the
    /// instance's, and what Google's and Azure's own tools would use for theirs. In place of the three names below; with neither, requests go unsigned, for
    /// a public bucket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials: Option<String>,
    /// The **name** of the environment variable holding the access key ID. Named with
    /// `secret_key_env`, or neither.
    #[serde(default)]
    pub access_key_env: Option<String>,
    /// The **name** of the environment variable holding the secret access key — or, on its own, an
    /// Azure storage account's key.
    #[serde(default)]
    pub secret_key_env: Option<String>,
    /// The **name** of the environment variable holding a session token, for temporary
    /// credentials.
    #[serde(default)]
    pub session_token_env: Option<String>,
    /// The most rows the objects read may hold between them, as for a file.
    #[serde(default)]
    pub max_rows: Option<u64>,
    /// The most bytes read of the objects selected, once decompressed, and held once they are.
    #[serde(default)]
    pub max_bytes: Option<u64>,
    /// The columns of a Parquet object to read, as for a file: each object's footer and those
    /// columns' chunks are what is fetched.
    #[serde(default)]
    pub columns: Option<Vec<String>>,
    /// Where the rows are inside each JSON document of the objects, as for a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records: Option<String>,
    /// `["dt", "region"]`: the `key=value` directories of `…/dt=2026-12-21/region=eu/part-0.parquet`
    /// that are columns too, after the objects' own and in this order. Never guessed: the ones
    /// not named here are not read, and an object that has not got one that is named is refused.
    ///
    /// A value is the directory's, its `%XX` escapes undone, and `__HIVE_DEFAULT_PARTITION__` is
    /// a null. A column's type is decided over every object that matches, chosen or not, as a CSV
    /// column's is over its rows, but stays `text` where a value would not print back as it was
    /// written: `01`. So an `hour` that is text because of `hour=09` becomes an integer once a
    /// retention rule has deleted that directory and only `hour=10` is left, which a refresh
    /// refuses: declare such a column with `[[source.column]]`, whose type is the one it is read
    /// as.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partitions: Option<Vec<String>>,
    /// What stands between the fields of a CSV: one character, such as `;` or `|`, or `tab`.
    /// Omitted means a comma, and tabs for an object named `.tsv`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub separator: Option<String>,
    /// What a CSV writes before the fraction of a number: `,` where `12,5` is twelve and a half.
    /// Omitted means a point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decimal: Option<String>,
}

/// `sql = { dsn_env = "DATABASE_URL", query = "select …" }`.
///
/// Exactly one of `dsn_env` and `dsn`. A manifest is a file people commit, so the one to use is
/// `dsn_env`: the manifest names a variable, and the password is where the deployment keeps its
/// passwords. Either way the query runs in a read-only transaction, and the boundary that holds is
/// the role: connect as one with `select` and nothing else.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SqlSpec {
    /// A connection string, for a database whose password is no secret: `postgres://…`,
    /// `mysql://…` or `mariadb://…`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dsn: Option<String>,
    /// The **name** of an environment variable holding the connection string. A process keeps the
    /// environment it was started with, so one whose password was rotated has to be restarted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dsn_env: Option<String>,
    /// One `select`. No pushdown and no cursor: a source produces a whole value.
    pub query: String,
    /// A column whose maximum a staleness check should watch, alongside the row count.
    /// Without one, an `UPDATE` that changes no row count looks like no change at all.
    #[serde(default)]
    pub watch: Option<String>,
    /// A PEM file of certificate authorities to trust beside the public ones, relative to the
    /// manifest's own directory: a managed Postgres's certificate is signed by its provider's.
    /// For a connection string with `sslmode=require`, `verify-ca` or `verify-full`, which all
    /// verify; naming it for a plaintext connection is an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_file: Option<PathBuf>,
    /// Seconds the database may work on the query before it stops it. Omitted means 30.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// The most rows the query may return: a read stops at the first past them and is refused.
    /// Omitted means no limit but the memory they take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rows: Option<u64>,
}

/// A control, and the source cell it sets.
///
/// One optional field per control kind rather than a tagged enum: TOML's inline tables make
/// `slider = { min = 0, max = 500, step = 10, default = 100 }` the obvious thing to write,
/// and serde's internally-tagged enums do not survive a round trip through `toml` reliably
/// enough to build an authoring surface on.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InputSpec {
    /// The source cell this control sets, and the name a filter's `param` refers to.
    pub name: String,
    /// `place = "client"` — this control and its value live in the page.
    ///
    /// The interesting one. A control placed here whose whole downstream closure is also in
    /// the page is answered **without touching the network at all** — that is the thing
    /// per-cell placement is for, and `dagpane check` prints which controls have it.
    ///
    /// A client-placed control may not feed a server-side cell; see `CellSpec::place`.
    #[serde(default)]
    pub place: Option<Placement>,
    /// What the client shows beside the control. Defaults to `name`.
    #[serde(default)]
    pub label: Option<String>,
    /// `slider = { min = …, max = …, default = … }`.
    #[serde(default)]
    pub slider: Option<SliderSpec>,
    /// `number = { default = … }`, optionally bounded.
    #[serde(default)]
    pub number: Option<NumberSpec>,
    /// `select = { options = [...], default = "…" }`, or with `options_from`.
    #[serde(default)]
    pub select: Option<SelectSpec>,
    /// `multi_select = { options = [...], default = [] }`, or with `options_from`.
    #[serde(default)]
    pub multi_select: Option<MultiSelectSpec>,
    /// `date_range = { from = "2026-01-01", to = "2026-01-31" }`, either or both left out.
    #[serde(default)]
    pub date_range: Option<DateRangeSpec>,
    /// `checkbox = { default = true }`.
    #[serde(default)]
    pub checkbox: Option<CheckboxSpec>,
    /// `text = { default = "…" }`.
    #[serde(default)]
    pub text: Option<TextSpec>,
}

/// A bounded numeric control. Sets a float cell.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SliderSpec {
    /// Lowest value the server will accept.
    pub min: f64,
    /// Highest value the server will accept.
    pub max: f64,
    /// The client's increment. Defaults to 1, and is not enforced on the server — see
    /// [`WidgetKind::Slider`].
    #[serde(default = "one")]
    pub step: f64,
    /// Where the control starts, and therefore the cell's value before any client connects.
    /// Not range-checked at compile time: a default outside `min..=max` is an authoring
    /// mistake the client will show as an out-of-range handle rather than hide.
    pub default: f64,
}

fn one() -> f64 {
    1.0
}

/// A free numeric entry, optionally bounded. Sets a float cell.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NumberSpec {
    /// Lowest accepted value; omit for unbounded below.
    #[serde(default)]
    pub min: Option<f64>,
    /// Highest accepted value; omit for unbounded above.
    #[serde(default)]
    pub max: Option<f64>,
    /// The cell's starting value.
    pub default: f64,
}

/// A choice from a fixed list. Sets a text cell.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SelectSpec {
    /// The permitted values, in the order the client offers them. Anything else is refused at
    /// the socket, so a `skip_when` can rely on one of these being the current value.
    ///
    /// With `options_from`, the ones offered before the data's, and usually just the one that
    /// means everything.
    #[serde(default)]
    pub options: Vec<String>,
    /// Read the choices from a column of a source, and again whenever its rows are.
    #[serde(default)]
    pub options_from: Option<OptionsFromSpec>,
    /// The starting choice. Not checked against `options` at compile time.
    pub default: String,
}

/// Any number of choices from a list. Sets a list cell, which the `in` filter reads.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MultiSelectSpec {
    /// The permitted values, as [`SelectSpec::options`].
    #[serde(default)]
    pub options: Vec<String>,
    /// Where to read them, as [`SelectSpec::options_from`].
    #[serde(default)]
    pub options_from: Option<OptionsFromSpec>,
    /// The values picked to begin with. None when left out.
    #[serde(default)]
    pub default: Vec<String>,
}

/// `options_from = { source = "sales", column = "region" }`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OptionsFromSpec {
    /// A `[[source]]`. Not a computed cell: its rows are one viewer's, and the choices are
    /// everybody's.
    pub source: String,
    /// Its column, which must be text.
    pub column: String,
}

/// Two days, either of which may be open. Sets a list cell, which the `between` filter reads.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DateRangeSpec {
    /// The first day, `YYYY-MM-DD`. Open when left out.
    #[serde(default)]
    pub from: String,
    /// The last day, all of it included. Open when left out.
    #[serde(default)]
    pub to: String,
}

/// A boolean toggle. Sets a bool cell.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CheckboxSpec {
    /// Whether it starts checked.
    pub default: bool,
}

/// Free text entry. Sets a text cell.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TextSpec {
    /// The starting text. Empty when omitted.
    #[serde(default)]
    pub default: String,
    /// Shown by the client while the field is empty. Never a value.
    #[serde(default)]
    pub placeholder: String,
}

/// A computed cell: a starting value and a list of steps applied to it in order.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CellSpec {
    /// The cell's name. Its identity everywhere: in `from`, in a pane's `cell`, on the wire,
    /// and in a trace.
    pub name: String,
    /// The cell this one reads: a source, or another cell. Exactly one of `from` and `sql`.
    #[serde(default)]
    pub from: Option<String>,
    /// The steps, applied in order to `from`'s table. Empty is legal and makes this cell an
    /// alias of `from` — and one that costs nothing, since a pipeline that rewrites nothing
    /// never copies the table.
    #[serde(default)]
    pub step: Vec<StepSpec>,
    /// A `select` statement instead of a `from` and a list of steps.
    ///
    /// The whole cell: it names the tables it reads, so it needs no `from`, and it lowers to
    /// steps, so it takes no `step`. [`crate::sql`] is the dialect and ADR-0005 is why there
    /// is one.
    ///
    /// Not to be confused with `[[source]]`'s `sql`, which is a database connection. This one
    /// reads cells and runs in-process; that one reads rows over a network.
    #[serde(default)]
    pub sql: Option<String>,
    /// `place = "client"` — evaluate this cell in the page rather than on the server.
    ///
    /// A deployment decision, not a rewrite: the cell's `from`, its steps and its output are
    /// identical either way, and moving it is one word. What changes is where the work
    /// happens and therefore what an interaction costs.
    ///
    /// **Placement is monotone.** Once a value is in the page it stays there, so a
    /// server-side cell may not read a client-side one. `dagpane check` names the offending
    /// edge and both ways to fix it; `dagpane_core::placement` is the argument for why the
    /// rule is a rule rather than a warning.
    #[serde(default)]
    pub place: Option<Placement>,
}

/// One step. Exactly one field may be set; the compiler says so by name when more or fewer
/// are.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StepSpec {
    /// Keep the rows matching a comparison, or a condition written as an expression. Carries an
    /// edge via its `param`, or one per `$name`.
    #[serde(default)]
    pub filter: Option<FilterStep>,
    /// Add a column computed from each row. Carries an edge per `$name` in its expression.
    #[serde(default)]
    pub derive: Option<DeriveSpec>,
    /// Match this table against another cell's on equal keys. Its `with` is an edge.
    #[serde(default)]
    pub join: Option<JoinSpec>,
    /// Keep only these columns, in this order.
    #[serde(default)]
    pub select: Option<Vec<String>>,
    /// Reorder the rows.
    #[serde(default)]
    pub sort: Option<SortSpec>,
    /// Keep the first n rows. Applied where it is written, so `limit` before `sort` and
    /// `sort` before `limit` mean different things — as they should.
    #[serde(default, deserialize_with = "crate::view::some_rows")]
    pub limit: Option<usize>,
    /// Group and aggregate.
    #[serde(default)]
    pub group_by: Option<GroupBySpec>,
    /// Pull one cell out of the table: `scalar = { column = "total", row = 0 }`. Ends the
    /// pipeline — what follows it would have no table to work on.
    #[serde(default)]
    pub scalar: Option<ScalarSpec>,
    /// The row count as a number. Also ends the pipeline.
    #[serde(default)]
    pub count: Option<bool>,
}

/// What a `filter` tests: one column against one value, or a condition.
#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
pub enum FilterStep {
    /// `filter = { column = "amount", op = "ge", param = "floor" }`.
    Compare(FilterSpec),
    /// `filter = "amount >= $floor or region == 'eu'"`: any expression that is true or false, in
    /// the language of a [`DeriveSpec`]. A `$name` is an edge there and here.
    Where(String),
}

/// Text is a condition, and a table is a comparison whose own errors are kept: an untagged enum
/// says only that nothing matched.
impl<'de> Deserialize<'de> for FilterStep {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Either;
        impl<'de> serde::de::Visitor<'de> for Either {
            type Value = FilterStep;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(
                    "a comparison, `{ column = \"…\", op = \"…\", … }`, or a condition in quotes",
                )
            }
            fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<FilterStep, E> {
                Ok(FilterStep::Where(text.to_string()))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<FilterStep, A::Error> {
                FilterSpec::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    .map(FilterStep::Compare)
            }
        }
        deserializer.deserialize_any(Either)
    }
}

/// Keep the rows where `column op (value | param)` holds.
///
/// Exactly one of `value` and `param` must be set. `param` is the only place in the manifest
/// where an edge is written, so it is also the only field here whose misspelling is a compile
/// error rather than an empty table.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilterSpec {
    /// The column to test. Checked against the data at run time, not here — a column name is
    /// only as real as the table that arrives.
    pub column: String,
    /// The comparison: `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `contains`, `in` or `between`.
    pub op: Comparison,
    /// A fixed value to compare against — a list of them for `in`, the two ends for `between`.
    #[serde(default)]
    pub value: Option<toml::Value>,
    /// Or the name of an input cell to read the value from — this is what makes the filter
    /// reactive, and it is the edge. Must already be declared at this point in the file.
    #[serde(default)]
    pub param: Option<String>,
    /// When the parameter currently equals this, skip the step entirely. How an "all"
    /// option on a dropdown is written without a conditional. For an `in`, the empty list and
    /// nothing else: `skip_when = []` says that nothing picked means no filter.
    #[serde(default)]
    pub skip_when: Option<toml::Value>,
}

/// Add a column computed from each row: `derive = { name = "margin", expr = "revenue - cost" }`.
///
/// The eighth verb, and the only place a manifest computes a value rather than choosing one.
/// [`dagpane_core::expr`] is the language; two things about it belong here, because they are
/// what make it safe to have at all.
///
/// **A bare name in `expr` is a column. An edge is spelled `$`.** `revenue - cost` reads two
/// columns and depends on nothing new; `amount * (1 - $discount)` reads one column and one
/// cell, and `discount` is an edge in the compiled graph. The edges a derived column declares
/// are exactly the `$` tokens in its text — found by the lexer, not inferred from context —
/// so a reader can see them by reading and the compiler never has to guess. That is
/// ADR-0001's rule applied to an expression: an edge that was inferred wrongly is a stale
/// number on a page that looks correct.
///
/// **Everything else is checked before the app runs.** `dagpane check` binds the expression
/// against the schema the pipeline actually has at this step and names a column that is not
/// there, an operator applied to the wrong type, or a `$name` that resolves to a table.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeriveSpec {
    /// The new column's name. It goes on the end, and it may not be a column the table
    /// already has — two columns of one name would leave every later step that names it
    /// finding the original.
    pub name: String,
    /// The expression, evaluated once per row.
    pub expr: String,
}

/// One column name, or several: `on = "id"` and `on = ["day", "region"]` both work.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Names {
    /// A single name.
    One(String),
    /// Several, in order.
    Many(Vec<String>),
}

impl Names {
    /// The names, as a list.
    pub fn list(&self) -> Vec<String> {
        match self {
            Names::One(n) => vec![n.clone()],
            Names::Many(n) => n.clone(),
        }
    }
}

/// Match this table against another cell's on equal keys:
/// `join = { with = "accounts", left_on = "account_id", right_on = "account", how = "left" }`.
///
/// The ninth verb, and the second one that carries an edge. `with` names a cell, exactly the
/// way a filter's `param` does and with the same rule — it must already be declared, and a
/// name that resolves to nothing is a compile error rather than an edge that quietly does not
/// exist. Nothing here is inferred; the graph gets two cells in and one out because both were
/// typed.
///
/// The edge was never the hard part of a join. Everything that *is* hard is about what
/// happens when the data does not fit the join the author had in mind, and each of those has
/// an answer that fails loudly:
///
/// * **a duplicated key on the right** silently multiplies rows and doubles a total. Refused
///   unless `multiple = true` says it was meant.
/// * **a key that is `int` on one side and `text` on the other** would quietly match nothing.
///   Refused, by `dagpane check` where the schemas are known and at run time otherwise.
/// * **a column name on both sides** would leave every later step finding the first one.
///   Refused unless `suffix` distinguishes them.
/// * **a null key** matches nothing, including another null. SQL's rule.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct JoinSpec {
    /// The cell holding the right-hand table. **This is the edge.** Must already be declared.
    pub with: String,
    /// The key column, or columns, when both sides call it the same thing. Exactly one of
    /// `on` and the `left_on`/`right_on` pair.
    #[serde(default)]
    pub on: Option<Names>,
    /// The key columns on this table, when the two sides name them differently.
    #[serde(default)]
    pub left_on: Option<Names>,
    /// The key columns on `with`, positionally paired with `left_on`. They never appear in
    /// the output: they equal the left's by construction.
    #[serde(default)]
    pub right_on: Option<Names>,
    /// `inner`, `left`, `semi` or `anti`. **Required, with no default** — `inner` is SQL's
    /// and choosing it silently is how a page loses rows nobody asked it to lose.
    pub how: How,
    /// Appended to every non-key column carried over from `with`. Only for `inner` and
    /// `left`, which are the two that carry columns at all.
    #[serde(default)]
    pub suffix: String,
    /// Whether one row here may match several rows of `with`, making the table longer.
    /// Only for `inner` and `left`.
    #[serde(default)]
    pub multiple: bool,
}

/// Reorder rows by one column. Nulls sort last in both directions.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SortSpec {
    /// The column to sort on.
    pub column: String,
    /// Descending instead of ascending. Ascending when omitted.
    #[serde(default)]
    pub descending: bool,
}

/// Group rows and aggregate them.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GroupBySpec {
    /// The grouping columns, in order — which is also the output's column and row order.
    /// Omit for a single group covering the whole table, which is how a summary metric is
    /// written.
    #[serde(default)]
    pub by: Vec<String>,
    /// What to compute per group. At least one.
    pub agg: Vec<AggItem>,
}

/// One aggregated output column.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AggItem {
    /// The column to aggregate. Omitted for `count`, which counts rows and reads no column.
    #[serde(default)]
    pub column: Option<String>,
    /// Which aggregate: `count`, `sum`, `mean`, `min` or `max`.
    pub agg: Agg,
    /// The output column's name, written `as = "…"` in TOML.
    #[serde(rename = "as")]
    pub as_name: String,
}

/// Take one cell out of the table, ending the pipeline with a scalar.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScalarSpec {
    /// The column to read.
    pub column: String,
    /// Which row, 0-based. A row past the end yields null rather than an error: an empty
    /// result is a normal state for a filtered app, and a metric reading "—" beats a page of
    /// red.
    #[serde(default, deserialize_with = "crate::view::rows")]
    pub row: usize,
}

/// A pane. Exactly one presentation field may be set.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PaneSpec {
    /// The cell to show. Must name a declared cell; this is checked at compile time.
    pub cell: String,
    /// The pane's identity on the wire. Defaults to `cell`, which is why showing one cell in
    /// two panes needs an explicit `id` on at least one of them.
    #[serde(default)]
    pub id: Option<String>,
    /// A heading above the pane.
    #[serde(default)]
    pub title: Option<String>,
    /// `text = true` — the value, formatted. The odd one out: a bool rather than a table,
    /// because it has nothing to configure.
    #[serde(default)]
    pub text: Option<bool>,
    /// A headline number.
    #[serde(default)]
    pub metric: Option<MetricSpec>,
    /// A table.
    #[serde(default)]
    pub table: Option<TableSpec>,
    /// A bar chart.
    #[serde(default)]
    pub bar: Option<BarSpec>,
    /// A line chart.
    #[serde(default)]
    pub line: Option<LineSpec>,
    /// A drawing this crate does not know about, done by a script the client loaded.
    #[serde(default)]
    pub custom: Option<CustomSpec>,
    /// `chart = { kind = "line", x = "week", y = "revenue" }`: a chart the page draws itself. See
    /// [`crate::chart`] for the kinds and their keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chart: Option<crate::chart::Chart>,
    /// `on_click = "region"`: the input that clicking a bar, a slice or a point sets, on a `bar`
    /// pane or a `chart` whose marks stand for one value of `x`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_click: Option<String>,
    /// `layout = { columns = 6, height = 320, accent = "#a4432b" }` — where the pane sits.
    /// Every field optional; see [`crate::look::PaneLayout`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<crate::look::PaneLayout>,
}

/// A headline number with a caption.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MetricSpec {
    /// The caption under the number.
    pub label: String,
    /// Decimal places for a float. Omit to print the number as it is.
    #[serde(default)]
    pub decimals: Option<usize>,
    /// Written before the number — a currency symbol, typically.
    #[serde(default)]
    pub prefix: String,
    /// Written after it — a unit or a `%`.
    #[serde(default)]
    pub suffix: String,
    /// `grouped` (the default: `15,418,974`), `plain` (`15418974`) or `compact` (`15.4M`).
    #[serde(default)]
    pub format: crate::view::NumberFormat,
    /// Show how the number moved since the viewer last looked. On unless set to `false`.
    #[serde(default)]
    pub change: Option<bool>,
    /// `"up"` or `"down"`: which way is good news, to colour a change. Neutral if unset.
    #[serde(default)]
    pub better: Option<crate::view::Better>,
    /// A number to measure the metric against: the page shows how far it is toward it.
    #[serde(default)]
    pub target: Option<f64>,
}

/// A table pane.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TableSpec {
    /// How many rows to send, 50 by default. A cap on the wire only: the true height travels
    /// with the view, so a truncated table says so rather than looking complete.
    #[serde(default = "fifty", deserialize_with = "crate::view::rows")]
    pub max_rows: usize,
    /// Let a viewer sort by a column, search, and turn pages of `max_rows`. Off by default: with
    /// it, every row the cell holds can be reached, and not the first `max_rows` alone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub browse: bool,
    /// How a column is drawn: `[pane.table.columns]`, one line for each that is more than text.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub columns: BTreeMap<String, crate::table::ColumnLook>,
}

fn fifty() -> usize {
    50
}

fn five_hundred() -> usize {
    500
}

/// A pane drawn by a client-side renderer.
///
/// The extension point, and the whole of it. The kinds of [`crate::chart`] are a closed list, and
/// one more of them is an edit in two crates and a new server binary. A drawing that is not on the
/// list is `renderers = ["seats.js"]` and one `custom = { renderer = "seats", … }`.
///
/// ```toml
/// [[pane]]
/// cell = "bookings"
/// title = "Who sits where"
/// custom = { renderer = "seats", columns = ["row", "seat", "guest"], options = { rows = 12 } }
/// ```
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CustomSpec {
    /// The name the script registered. Not checked here — this process has no way to know
    /// what a browser has loaded, and refusing to start over it would be checking the wrong
    /// thing in the wrong place. A client that meets a name it does not know says so in that
    /// pane and leaves the rest of the page working.
    pub renderer: String,
    /// Which columns to send, in this order. Omit to send every column.
    ///
    /// Worth setting on anything wide: this is what keeps a two-series chart over a
    /// hundred-column frame from putting a hundred columns on the wire every time it moves.
    #[serde(default)]
    pub columns: Option<Vec<String>>,
    /// How many rows to send, 500 by default — higher than a table's 50 because a chart's
    /// whole point is the shape of many rows. The true height travels with the view either
    /// way, so a truncated chart can say so.
    #[serde(default = "five_hundred", deserialize_with = "crate::view::rows")]
    pub max_rows: usize,
    /// Whatever the renderer wants: a colour scale, a unit, a threshold. Written as ordinary
    /// TOML and carried through to the client as ordinary JSON, with nothing in between
    /// giving it a meaning.
    ///
    /// This is the field that makes the extension point real. Typing it would mean each new
    /// option a drawing wants is a change to this crate — and the point of a `custom` pane is
    /// that a new drawing is not a change to this crate.
    #[serde(default)]
    pub options: std::collections::BTreeMap<String, serde_json::Value>,
}

/// A bar chart, one bar per row.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BarSpec {
    /// The column holding each bar's label.
    pub label_column: String,
    /// The column holding each bar's height. Must be numeric at run time.
    pub value_column: String,
}

/// A line chart, one point per row in row order — so the `sort` step is what decides the
/// line's direction.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LineSpec {
    /// The column holding each point's x. Numeric, or text holding ISO-8601 dates or
    /// timestamps (`2026-11-09`, `2026-11`, `2026-11-09T12:00:00Z`), which are spaced by time.
    pub x_column: String,
    /// The column holding each point's y. Must be numeric at run time.
    pub y_column: String,
}

// ── errors ─────────────────────────────────────────────────────────────────────────────

/// Everything that can be wrong with a manifest. All of it is found by [`compile`], before
/// any session exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestError {
    /// The file is not readable, or is not valid TOML for this schema. Carries the message
    /// from `toml`, which points at a line.
    Parse(String),
    /// A `[[source]]` could not be loaded — a missing file, or a CSV that will not parse.
    Source {
        /// The source's name.
        name: String,
        /// What went wrong, from [`crate::csv::CsvError`] or the filesystem.
        reason: String,
    },
    /// An `[app] renderers` entry that could not be a path inside the app's own directory.
    Renderer {
        /// The path as written.
        path: String,
        /// Why it was refused.
        reason: String,
    },
    /// A `[[input]]`, `[[cell.step]]` or `[[pane]]` that set no presentation, or more than
    /// one. Reported with the names of what was set, because "exactly one" is useless advice
    /// without knowing which ones the reader used.
    NotExactlyOne {
        /// Where in the manifest, in a form a reader can find — the input's or cell's name.
        at: String,
        /// The field names that were set. Empty when none was.
        found: Vec<String>,
        /// The fields that were permitted there, as a written-out list.
        allowed: &'static str,
    },
    /// A placement that would need a value to come back across the cut.
    ///
    /// Separate from [`ManifestError::Graph`] because it is not a structural error in the
    /// app — the graph is fine, and the same manifest with no `place` anywhere compiles and
    /// runs. What is wrong is the deployment, and the message says so in those terms.
    Placement(String),
    /// A control that cannot be what it says: choices from a source that is not there or a
    /// column that is no list, a default it could never be set to.
    Input {
        /// The input's name.
        input: String,
        /// What is wrong with it.
        reason: String,
    },
    /// A filter that gave neither a `value` nor a `param`, or both.
    FilterOperand {
        /// The cell the filter is in.
        cell: String,
        /// The column it filters on.
        column: String,
    },
    /// A filter's `param` names nothing declared *above it* — sources and inputs, and cells
    /// earlier in the file. This is the error that makes a misspelt edge impossible: an edge
    /// that cannot be resolved is not quietly dropped, which would leave a cell that never
    /// recomputes.
    UnknownParam {
        /// The cell holding the filter.
        cell: String,
        /// The name it asked for.
        param: String,
    },
    /// A step that cannot work on the table it will be handed: a column that is not there,
    /// an aggregate over a type it has no meaning for, or an expression that does not
    /// type-check.
    ///
    /// Raised only where the schema at that point in the pipeline is knowable before the app
    /// runs — which, because sources are loaded by [`compile`], is every step of every cell
    /// whose `from` chain reaches a source. Where it is not knowable the step is left to the
    /// run time rather than guessed at, so this error never rejects an app that would have
    /// worked.
    Step {
        /// The cell the step is in.
        cell: String,
        /// Which verb: `filter`, `derive`, `select`, `sort`, `group_by` or `scalar`.
        step: &'static str,
        /// What is wrong, from the transform or the expression checker — the same sentence
        /// the run time would have produced.
        reason: String,
    },
    /// A cell whose `from` names a control rather than a table. A pipeline's first input is
    /// the table it reshapes, and a slider is not one.
    NotATable {
        /// The cell.
        cell: String,
        /// What its `from` named.
        from: String,
        /// What that turned out to be.
        found: String,
    },
    /// A SQL cell that does not parse, is outside the dialect, or does not mean anything.
    Sql {
        /// The cell.
        cell: String,
        /// What is wrong, from [`crate::sql::SqlError`].
        reason: String,
        /// The offending line of the statement with a caret under it — the only useful shape
        /// for an error about a multi-line string.
        point: String,
    },
    /// A pane shows a cell that was never declared.
    UnknownPaneCell {
        /// The pane's id.
        pane: String,
        /// The cell name it named.
        cell: String,
    },
    /// A pane whose `chart` cannot be drawn as written: a key its kind has no use for, a column its
    /// cell does not have, a number no axis can end at.
    Pane {
        /// The pane's id.
        pane: String,
        /// What is wrong, in the sentence the page would show.
        reason: String,
    },
    /// Two panes resolved to the same id. Ids address panes on the wire, so a duplicate would
    /// send one pane's view to the other. Carries the id.
    DuplicatePane(String),
    /// A `[[section]]`, or `[app.layout]`, that cannot be drawn as written: see
    /// [`crate::look::arrange`] for every case.
    Section {
        /// Which section, as the manifest names it.
        at: String,
        /// What is wrong with it.
        reason: String,
    },
    /// A `[[view]]` that sets something its controls would refuse: see
    /// [`crate::preset::compile`].
    View {
        /// Which view, as the manifest names it.
        at: String,
        /// What is wrong with it.
        reason: String,
    },
    /// A step that follows a `scalar` or `count`.
    StepAfterScalar {
        /// The cell whose pipeline continues past a scalar.
        cell: String,
    },
    /// A filter's `value` or `skip_when` is a TOML array or table. A filter compares against
    /// one thing; flattening a list into one would be inventing a semantics.
    UnsupportedLiteral {
        /// Where, by cell and column.
        at: String,
        /// What kind of TOML value was found.
        found: String,
    },
    /// The wiring is well-formed but the graph it describes is not — a duplicate cell name,
    /// or a cycle. Carries the rendered [`dagpane_core::BuildError`].
    Graph(String),
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ManifestError::Parse(e) => write!(f, "{e}"),
            ManifestError::Source { name, reason } => {
                write!(f, "source `{name}`: {reason}")
            }
            ManifestError::Renderer { path, reason } => {
                write!(f, "renderer `{path}` {reason}")
            }
            ManifestError::NotExactlyOne { at, found, allowed } => {
                if found.is_empty() {
                    write!(f, "{at}: set exactly one of {allowed}; none was set")
                } else {
                    write!(
                        f,
                        "{at}: set exactly one of {allowed}; found {}",
                        found.join(", ")
                    )
                }
            }
            ManifestError::Input { input, reason } => write!(f, "input `{input}`: {reason}"),
            ManifestError::FilterOperand { cell, column } => write!(
                f,
                "cell `{cell}`: the filter on `{column}` needs exactly one of `value` (a fixed \
                 comparison) or `param` (an input to read it from)"
            ),
            ManifestError::UnknownParam { cell, param } => {
                write!(
                    f,
                    "cell `{cell}` reads `{param}`, which is not an input or a cell"
                )
            }
            ManifestError::UnknownPaneCell { pane, cell } => {
                write!(f, "pane `{pane}` shows `{cell}`, which is not a cell")
            }
            ManifestError::Pane { pane, reason } => write!(f, "pane `{pane}`: {reason}"),
            ManifestError::Sql {
                cell,
                reason,
                point,
            } => write!(f, "cell `{cell}`: {reason}\n{point}"),
            ManifestError::Step { cell, step, reason } => {
                write!(f, "cell `{cell}`, step `{step}`: {reason}")
            }
            ManifestError::NotATable { cell, from, found } => write!(
                f,
                "cell `{cell}` reads `{from}`, which is {found} and not a table; a cell's \
                 `from` is the table its steps reshape"
            ),
            ManifestError::DuplicatePane(id) => write!(f, "two panes are named `{id}`"),
            ManifestError::Section { at, reason } => write!(f, "{at}: {reason}"),
            ManifestError::View { at, reason } => write!(f, "{at}: {reason}"),
            ManifestError::StepAfterScalar { cell } => write!(
                f,
                "cell `{cell}`: `scalar` and `count` produce a number, so nothing can follow them"
            ),
            ManifestError::UnsupportedLiteral { at, found } => {
                write!(
                    f,
                    "{at}: {found} is not a value a filter can compare against"
                )
            }
            ManifestError::Graph(e) => f.write_str(e),
            ManifestError::Placement(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for ManifestError {}

// ── the compiled pipeline ──────────────────────────────────────────────────────────────

/// Where a filter's right-hand side comes from.
#[derive(Clone, Debug)]
enum Operand {
    Literal(Value),
    /// An index into the cell's inputs. Index 0 is always the `from` table, so a parameter
    /// is always 1 or greater.
    Param(usize),
}

#[derive(Clone, Debug)]
enum StepOp {
    Filter {
        column: String,
        op: Comparison,
        operand: Operand,
        skip_when: Option<Value>,
    },
    Where {
        expr: Expr,
        /// As a derived column's.
        params: Vec<(String, usize)>,
    },
    Derive {
        name: String,
        expr: Expr,
        /// The `$name`s the expression reads, paired with their index into the cell's inputs.
        /// Built from `Expr::params` and from nothing else, which is what makes a derived
        /// column's edges exactly the ones somebody typed.
        params: Vec<(String, usize)>,
    },
    Join {
        /// The index into the cell's inputs holding the right-hand table. Built from `with`,
        /// through the same `bind_param` a filter's `param` uses.
        at: usize,
        spec: Join,
    },
    Select(Vec<String>),
    Sort {
        column: String,
        descending: bool,
    },
    Limit(usize),
    Group(GroupBy),
    Scalar {
        column: String,
        row: usize,
    },
    Count,
}

/// Somewhere for the reader to put a source, in whichever representation this build wants.
///
/// The two arms are observably identical — same values, same schema, same digest, so the
/// same cells recompute and the same panes go on the wire. What differs is resident memory:
/// the Arrow arm stores columns contiguously and dictionary-encodes the low-cardinality text
/// ones. `crates/frame-arrow/tests/oracle.rs` is what holds the two arms to being identical.
///
/// Public because a refresh has to load **through this one**: [`crate::refresh::read`] takes a
/// builder, and new rows in a different representation from the ones the app compiled with
/// would digest the same and weigh differently — the budget would move on a refresh that
/// changed nothing. Asking this function, rather than re-deciding from a feature of one's own,
/// is the only way a caller cannot disagree with the compile.
#[cfg(feature = "arrow-sources")]
pub fn source_builder() -> Box<dyn dagpane_core::frame::FrameBuilder> {
    Box::new(dagpane_frame_arrow::ArrowFrameBuilder::new())
}

/// See the `arrow-sources` arm above, which is the same function for the other representation.
#[cfg(not(feature = "arrow-sources"))]
pub fn source_builder() -> Box<dyn dagpane_core::frame::FrameBuilder> {
    Box::new(dagpane_core::frame::TableBuilder::new())
}

/// What an expression's parameters hold now, by name.
fn values_of(params: &[(String, usize)], inputs: &Inputs<'_>) -> Vec<(String, Value)> {
    params
        .iter()
        .map(|(name, at)| (name.clone(), inputs.get(*at).clone()))
        .collect()
}

/// A compiled cell. One `Compute` shared by every session over the app.
#[derive(Debug)]
struct Pipeline {
    steps: Vec<StepOp>,
}

impl Compute for Pipeline {
    fn eval(&self, inputs: Inputs<'_>) -> Result<Value, CellError> {
        if self.steps.is_empty() {
            // A cell with no steps is an alias of what it reads — including when what it
            // reads is a control rather than a table. Demanding a frame here would make the
            // documented "empty is legal and makes this cell an alias" true only for tables,
            // and a cell whose whole job is to depend on a slider is a reasonable cell.
            //
            // Nothing is recorded, so the alias is compared whole. That is right: it *is*
            // the whole value.
            return Ok(inputs.get(0).clone());
        }

        // An `Arc` bump, not a copy — which is what `Cow` was buying before the seam
        // existed, and it now holds for every step rather than only the skipped ones: each
        // verb returns a new handle and the frames share their columns underneath.
        let mut current: Arc<dyn Frame> = inputs.frame_arc(0)?;

        // Which columns of which inputs this cell's output will turn out to depend on. Built
        // beside the pipeline rather than declared ahead of it, so it describes what the
        // verbs actually did to the frame in hand — see `crate::reads`.
        let mut seen = Provenance::of_input(0, current.width());
        // Every input this pipeline treats as a frame. Input 0 always; a `join`'s right-hand
        // side as it is met. Parameters are not here: a slider has no columns.
        let mut frames: Vec<u16> = vec![0];

        for step in &self.steps {
            match step {
                StepOp::Filter {
                    column,
                    op,
                    operand,
                    skip_when,
                } => {
                    let value = match operand {
                        Operand::Literal(v) => v.clone(),
                        Operand::Param(i) => inputs.get(*i).clone(),
                    };
                    if skip_when.as_ref().is_some_and(|s| *s == value) {
                        // The step did not run, so it read nothing. A filter that is off
                        // genuinely does not make the cell depend on its column, and saying
                        // otherwise would cost a recompute every time that column moved
                        // while the filter was disabled. It also leaves the rows untouched,
                        // so a later predicate can still be recorded as a constraint.
                        seen.filter_skipped();
                        continue;
                    }
                    let spec = Filter {
                        column: column.clone(),
                        op: *op,
                        value,
                    };
                    // The rows the predicate picks, taken once and used twice: to build the
                    // filtered frame, and to record what the cell actually depended on.
                    let keep = transform::selection(&*current, &spec)?;
                    if let Some(c) = current.column_index(column) {
                        seen.filtered_by(c, &spec, &keep);
                    }
                    current = current.take_rows(&keep);
                }
                StepOp::Where { expr, params } => {
                    let read: Vec<usize> = expr
                        .columns()
                        .iter()
                        .filter_map(|c| current.column_index(c))
                        .collect();
                    let keep = transform::matching(&*current, expr, &values_of(params, &inputs))?;
                    current = current.take_rows(&keep);
                    seen.kept_by(&read);
                }
                StepOp::Derive { name, expr, params } => {
                    let values = values_of(params, &inputs);
                    // The columns the expression names, resolved against the frame it is
                    // about to run over. `Expr::columns` is the same list `derive` itself
                    // will look up, so the two cannot disagree about what was read.
                    let read: Vec<usize> = expr
                        .columns()
                        .iter()
                        .filter_map(|c| current.column_index(c))
                        .collect();
                    current = transform::derive(&current, name, expr, &values)?;
                    seen.derived_from(&read);
                }
                StepOp::Join { at, spec } => {
                    let right = inputs.frame_arc(*at)?;
                    let at = *at as u16;
                    if !frames.contains(&at) {
                        frames.push(at);
                    }
                    match crate::reads::join_columns(&*current, &*right, spec) {
                        Some((left_keys, right_keys)) => {
                            let right_width = right.width();
                            // `semi` and `anti` keep only left rows; the other two widen.
                            let widens = matches!(spec.how, How::Inner | How::Left);
                            current = transform::join(&*current, &*right, spec)?;
                            seen.joined(at, &left_keys, &right_keys, right_width, widens);
                        }
                        None => {
                            // A key column that does not resolve. `join` is about to fail on
                            // the same name; if it somehow does not, this cell is compared
                            // whole rather than on a column set built from a guess.
                            seen.give_up(0);
                            seen.give_up(at);
                            current = transform::join(&*current, &*right, spec)?;
                        }
                    }
                }
                StepOp::Select(columns) => {
                    let cols: Vec<usize> = columns
                        .iter()
                        .filter_map(|c| current.column_index(c))
                        .collect();
                    current = transform::select(&*current, columns)?;
                    seen.selected(&cols);
                }
                StepOp::Sort { column, descending } => {
                    // The order the sort puts the rows in, taken once and used twice: to
                    // build the sorted frame, and to record what the cell depended on. A
                    // downstream cell that never shows the sort column depends on the order
                    // and not on the values that produced it.
                    let order = transform::ordering(&*current, column, *descending)?;
                    if let Some(c) = current.column_index(column) {
                        seen.sorted_by(c, column, *descending, &order);
                    }
                    current = current.take_rows(&order);
                }
                StepOp::Limit(n) => {
                    // Which rows survive a `limit` is decided by the order they are already
                    // in, and whatever decided that order is in the row set already.
                    current = transform::limit(&*current, *n);
                    seen.limited();
                }
                StepOp::Group(spec) => match crate::reads::group_columns(&*current, spec) {
                    Some((keys, aggs)) => {
                        current = transform::group_by(&*current, spec)?;
                        seen.grouped(&keys, &aggs);
                    }
                    None => {
                        seen.give_up(0);
                        current = transform::group_by(&*current, spec)?;
                    }
                },
                StepOp::Scalar { column, row } => {
                    let c = current.column_index(column).ok_or_else(|| {
                        CellError::failed(format!("no column `{column}` to read"))
                    })?;
                    seen.report_scalar(&inputs, &frames, c);
                    // A scalar off the end of a short table is `null`, not an error: an
                    // empty result is a normal state for a filtered app, and a metric
                    // reading "—" is better than a page of red.
                    return Ok(if *row < current.rows() {
                        current.value_at(*row, c)
                    } else {
                        Value::Null
                    });
                }
                StepOp::Count => {
                    // The one verb that reads no data at all. Its answer moves when the rows
                    // move and never when a value does, which over a wide frame is the whole
                    // point of this analysis.
                    seen.report_count(&inputs, &frames);
                    return Ok(Value::int(current.rows() as i64));
                }
            }

            // The analysis and the frame must agree about how many columns exist. If they do
            // not, a rule above is wrong, and the answer is to stop claiming rather than to
            // claim something unchecked — see `crate::reads`.
            if !seen.agrees_with(&*current) {
                debug_assert!(
                    false,
                    "cell pipeline: the read analysis lost track of the frame's width"
                );
                for at in &frames {
                    seen.give_up(*at);
                }
            }
        }

        seen.report_frame(&inputs, &frames);
        Ok(Value::frame(current))
    }
}

// ── compiling ──────────────────────────────────────────────────────────────────────────

/// Parse manifest TOML without compiling it. Checks the file's shape, nothing about the app.
///
/// # Errors
///
/// [`ManifestError::Parse`] for malformed TOML, an unknown key, or a missing required one.
pub fn parse(text: &str) -> Result<Manifest, ManifestError> {
    toml::from_str(text).map_err(|e| ManifestError::Parse(without_credentials(&e, text)))
}

/// What is wrong with a manifest's TOML, without a credential it holds.
///
/// The parser quotes the line it stopped at, and its message may quote the value — which for a
/// misspelt key beside a `dsn`, or a connection string where a table belongs, is a password on
/// its way to a terminal and a build log. So no line of a `[[source]]` is quoted: that is where a
/// credential would be written, and the key somebody wrongly gave one is a key nobody here has
/// heard of, so there is no telling such a line by what it says. Anywhere else, a line is
/// numbered instead of quoted when it looks like it holds one, for a source's keys written under
/// the wrong header.
fn without_credentials(error: &toml::de::Error, text: &str) -> String {
    let address = |said: &str| said.contains("://") && said.contains(['@', '?']);
    let whole = error.to_string();
    let named = whole.to_ascii_lowercase();
    let looks_like_one = address(&whole)
        || ["password", "secret", "token", "credential"]
            .iter()
            .any(|word| named.contains(word));
    let before = error.span().and_then(|span| text.get(..span.start));
    let in_a_source = before.is_some_and(|before| {
        let header = before
            .lines()
            .rev()
            .map(str::trim_start)
            .find(|line| line.starts_with('['));
        header.is_some_and(|header| {
            let name = header.trim_start_matches('[').trim_start();
            name.starts_with("source")
        })
    });
    if !in_a_source && !looks_like_one {
        return whole;
    }
    let line = before.map_or(1, |before| before.matches('\n').count() + 1);
    // A message names a key in backticks, and quotes a value it could not use.
    let message = match error.message() {
        message if address(message) || message.contains(": string \"") => {
            "a value of the wrong type"
        }
        message => message,
    };
    format!(
        "TOML parse error at line {line}, which is not shown because it may hold a credential: \
         {message}"
    )
}

/// What `dagpane check` warns about in a manifest that compiles: a setting that works, and can be
/// wrong in the direction nobody sees.
///
/// A `sql` source on a schedule with no `watch`. Its version is the query's row count alone, so an
/// `UPDATE` that changes values and not the count is never read, and the page goes on showing the
/// old numbers as if they were current — the stale direction a version may not be wrong in (see
/// `dagpane_connect::Version`).
///
/// And an `in` over a `multi_select` that begins with nothing picked and says nothing of it: the
/// page opens on no rows, which reads as no data. One sentence each, naming it.
pub fn cautions(manifest: &Manifest) -> Vec<String> {
    let unwatched = manifest
        .source
        .iter()
        .filter(|spec| {
            spec.refresh_secs.is_some() && spec.sql.as_ref().is_some_and(|sql| sql.watch.is_none())
        })
        .map(|spec| {
            format!(
                "source `{}` is re-read on its schedule only when its row count moves: an UPDATE \
                 that changes values and not the count is never seen, and the page goes on \
                 showing the old numbers. Name a column every change moves in its `sql`, as \
                 `watch = \"updated_at\"`.",
                spec.name
            )
        });
    let begins_with_none = |name: &str| {
        manifest.input.iter().any(|input| {
            let picks = input.multi_select.as_ref();
            input.name == name && picks.is_some_and(|picks| picks.default.is_empty())
        })
    };
    let empty = manifest.cell.iter().flat_map(|cell| {
        cell.step
            .iter()
            .filter_map(|step| match &step.filter {
                Some(FilterStep::Compare(f)) => Some(f),
                _ => None,
            })
            .filter(|f| f.op == Comparison::In && f.skip_when.is_none())
            .filter_map(|f| f.param.as_deref())
            .filter(|param| begins_with_none(param))
            .map(|param| {
                format!(
                    "cell `{}` keeps no rows while nothing is picked in `{param}`, which is how \
                     the page opens. Write `skip_when = []` beside its `param` to keep them all \
                     until something is.",
                    cell.name
                )
            })
    });
    unwatched.chain(empty).collect()
}

/// Read and compile a manifest from disk. Paths inside it resolve against its own directory.
///
/// # Errors
///
/// Any [`ManifestError`]: the file may not read, not parse, or not compile.
pub fn load(path: &Path) -> Result<App, ManifestError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| ManifestError::Parse(format!("{}: {e}", path.display())))?;
    let manifest = parse(&text)?;
    let base = path.parent().unwrap_or(Path::new("."));
    compile(&manifest, base)
}

/// Where a `[[source]]`'s rows come from — the caller's decision, not the filesystem's.
///
/// One manifest, compiled against whichever of these the host can offer. `dagpane run` has a
/// directory; a browser has bytes the page fetched and no filesystem at all. Neither is a
/// special case of the other, and the manifest does not know which it got. A process that serves
/// what a worker reads has the directory and a store.
///
/// This is the seam `ROADMAP.md` §4 asks for, in the smallest form that is honest: *where*
/// an app's data is read is a deployment decision rather than a rewrite. It is not yet the
/// larger claim in that section — the placement of each **cell** is still fixed — and this
/// type is not pretending to be it.
#[derive(Clone, Copy, Debug)]
pub enum Sources<'a> {
    /// Resolve every `[[source]]` against this directory, which is the manifest's own.
    Directory(&'a Path),
    /// Everything the host supplies in place of a filesystem.
    ///
    /// A `[[source]]` not in `sources` is an error naming it, never a silent fall-back to a
    /// path: a host that meant to supply the data and mis-keyed the name would otherwise get
    /// a reach for a file it has no business reaching for, or — in a browser — a confusing
    /// failure a long way from the mistake.
    Bound {
        /// Rows, by `[[source]]` name. The rows the app sees: a host that has the text of a
        /// source with `changes` makes this with [`read_source`], which folds it.
        sources: &'a BTreeMap<String, Arc<dyn Source>>,
        /// Renderer scripts, by the path `[app] renderers` declared. A declared script that
        /// is missing here is the same error a missing file is, for the same reason: a
        /// `custom` pane with no renderer is a blank card, and a blank card is the failure
        /// mode this project exists to not have.
        renderers: &'a BTreeMap<String, String>,
    },
    /// The manifest's directory, but for the sources a worker reads (`http`, `sql`, `bucket` — see
    /// [`is_pulled`](crate::source::is_pulled)): each of those is read from where the worker
    /// published it, and its origin is never asked. Files and pushed sources are as under
    /// [`Sources::Directory`].
    #[cfg(feature = "snapshots")]
    Published {
        /// What files are resolved against.
        base_dir: &'a Path,
        /// The store the rest were published to.
        published: &'a dagpane_connect::snapshot::Published,
    },
}

/// Turn a parsed manifest into a checked app, reading its sources from a directory.
///
/// Everything that can be wrong with an app is found here, before a single session exists.
/// That is the point of a declared graph: a misspelt column is still a run-time error (the
/// data decides), but a misspelt *cell* is not.
///
/// `base_dir` is what a `[[source]]`'s `csv` path resolves against — the manifest's own
/// directory, never the process's working directory, so an app behaves the same whichever
/// directory it is started from.
///
/// # Errors
///
/// Any [`ManifestError`] but [`ManifestError::Parse`], which [`parse`] has already ruled out.
pub fn compile(manifest: &Manifest, base_dir: &Path) -> Result<App, ManifestError> {
    compile_with(manifest, Sources::Directory(base_dir))
}

/// [`compile`], with the caller saying where the data comes from.
///
/// # Errors
///
/// Any [`ManifestError`] but [`ManifestError::Parse`].
pub fn compile_with(manifest: &Manifest, sources: Sources<'_>) -> Result<App, ManifestError> {
    let mut builder = Graph::builder();
    let mut widgets: Vec<Widget> = Vec::new();
    let mut declared: BTreeSet<String> = BTreeSet::new();
    // What each declared cell produces, threaded through the file in order so that a step
    // can be checked against the table it will actually be handed. Sources are loaded right
    // here, which is the only reason any of this is knowable before the app runs.
    let mut produces: BTreeMap<String, Produces> = BTreeMap::new();

    let mut bound: Vec<BoundSource> = Vec::with_capacity(manifest.source.len());
    for spec in &manifest.source {
        // Checked before anything is read: a declaration that names a column twice is the
        // manifest's mistake, whatever the data holds.
        let declaration = declaration(spec)?;
        order_by_holds(spec, declaration.as_ref())?;
        // A pushed source is the same window wherever the app is compiled: it is written to,
        // not read from anywhere a host could supply.
        let pushed = match &spec.push {
            Some(push) => Some(push_window(spec, push, declaration.as_ref())?),
            None => None,
        };
        let source = match (&pushed, sources) {
            (Some((window, _)), _) => Arc::clone(window) as Arc<dyn Source>,
            (None, Sources::Directory(base_dir)) => build_source(spec, base_dir)?,
            #[cfg(feature = "snapshots")]
            (
                None,
                Sources::Published {
                    base_dir,
                    published,
                },
            ) => {
                if crate::source::is_pulled(spec) {
                    Arc::new(crate::source::published_source(spec, published)?)
                } else {
                    build_source(spec, base_dir)?
                }
            }
            (None, Sources::Bound { sources, .. }) => {
                Arc::clone(sources.get(&spec.name).ok_or_else(|| {
                    ManifestError::Source {
                        name: spec.name.clone(),
                        reason: "no rows were supplied for it, and this host has no filesystem \
                             to read them from"
                            .to_string(),
                    }
                })?)
            }
        };
        // The one way a source is read, which whoever reads one on an app's behalf uses too.
        let read = SourceReader::over(spec, Arc::clone(&source))?.read();
        let refused = |reason: String| ManifestError::Source {
            name: spec.name.clone(),
            reason,
        };
        let Held {
            version,
            frame,
            label,
            undeclared,
        } = match read {
            Ok(held) => held,
            // A first read that failed, of a source that can do without it: compiled with no
            // rows, against its declaration, for its schedule to read. See
            // `BoundSource::unread` for which sources, and why only those.
            Err(ReadError::Unread(error)) => match &declaration {
                Some(declaring)
                    if starts_without_rows(spec)
                        && !matches!(error, SourceError::Misconfigured { .. }) =>
                {
                    produces.insert(
                        spec.name.clone(),
                        Produces::Frame(declaring.columns().to_vec()),
                    );
                    builder.source(&spec.name, Value::Null);
                    declared.insert(spec.name.clone());
                    bound.push(BoundSource {
                        cell: spec.name.clone(),
                        source,
                        // Equal to no version a source reports, so its first scheduled check
                        // always reads it.
                        loaded_version: Version::unknowable(),
                        loaded_label: None,
                        refresh_secs: spec.refresh_secs,
                        declared: declaration,
                        undeclared: Vec::new(),
                        order_by: spec.order_by.clone(),
                        unread: Some(error),
                        push: None,
                    });
                    continue;
                }
                _ => return Err(refused(error.to_string())),
            },
            // What is wrong is in the manifest, so its source need not be described.
            Err(ReadError::NotHeld(error)) => return Err(refused(error.reason().to_string())),
            Err(ReadError::NoVersion(error)) => return Err(refused(error.to_string())),
        };
        produces.insert(spec.name.clone(), Produces::Frame(frame.schema()));
        builder.source(&spec.name, Value::frame(frame));
        declared.insert(spec.name.clone());
        bound.push(BoundSource {
            cell: spec.name.clone(),
            source,
            loaded_version: version,
            loaded_label: label,
            // A pushed source is checked every `coalesce`, while anybody is viewing.
            refresh_secs: pushed
                .as_ref()
                .map(|(_, every)| *every)
                .or(spec.refresh_secs),
            declared: declaration,
            undeclared,
            order_by: spec.order_by.clone(),
            unread: None,
            push: pushed.map(|(window, _)| window),
        });
    }

    for input in &manifest.input {
        let widget = compile_input(input)?;
        if let Some(from) = widget.options_from() {
            if !manifest.source.iter().any(|s| s.name == from.source) {
                return Err(ManifestError::Input {
                    input: input.name.clone(),
                    reason: format!(
                        "`options_from` reads `{}`, which is not a `[[source]]`",
                        from.source
                    ),
                });
            }
        }
        produces.insert(
            input.name.clone(),
            match &widget.kind {
                WidgetKind::MultiSelect { .. } => Produces::Picks,
                WidgetKind::DateRange => Produces::Range,
                _ => Ty::of_value(&widget.default)
                    .map(Produces::Scalar)
                    .unwrap_or(Produces::Unknown),
            },
        );
        builder.source(&input.name, widget.default.clone());
        declared.insert(input.name.clone());
        widgets.push(widget);
    }

    let mut flow = crate::embed::Flow::compiled();
    for cell in &manifest.cell {
        let (from, steps) = plan(cell, &produces)?;
        flow.record(&cell.name, &from, &steps);
        let (pipeline, inputs, output) =
            compile_cell(&cell.name, &from, &steps, &declared, &produces)?;
        builder.cell_with(&cell.name, inputs, std::sync::Arc::new(pipeline));
        declared.insert(cell.name.clone());
        produces.insert(cell.name.clone(), output);
    }

    let graph = builder
        .build()
        .map_err(|e| ManifestError::Graph(e.to_string()))?;

    // Placement is checked here rather than at serve time, so `dagpane check` fails on a cut
    // that cannot work. A backflow edge is a deployment mistake that would otherwise surface
    // as a page missing a pane, which is the worst place to learn about it.
    let placed: Vec<&str> = manifest
        .input
        .iter()
        .filter(|i| i.place == Some(Placement::Client))
        .map(|i| i.name.as_str())
        .chain(
            manifest
                .cell
                .iter()
                .filter(|c| c.place == Some(Placement::Client))
                .map(|c| c.name.as_str()),
        )
        .collect();
    let cut =
        Cut::of_client(&graph, &placed).map_err(|e| ManifestError::Placement(e.to_string()))?;

    // The choices the data gives, now that the rows are in the graph. A source compiled without
    // rows gives none until it is read.
    for widget in &mut widgets {
        let Some(from) = widget.options_from() else {
            continue;
        };
        let rows = graph
            .id(&from.source)
            .and_then(|id| graph.initial(id))
            .and_then(|held| held.value()?.as_frame());
        if let Some(rows) = rows {
            let options = from.over(rows).map_err(|reason| ManifestError::Input {
                input: widget.cell.clone(),
                reason,
            })?;
            *widget = widget.with_options(options);
        }
    }

    let mut panes: Vec<Pane> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for spec in &manifest.pane {
        let pane = compile_pane(spec)?;
        if let Some(input) = &pane.on_click {
            clickable(&pane, input, &widgets).map_err(|reason| ManifestError::Pane {
                pane: pane.id.clone(),
                reason,
            })?;
        }
        if graph.id(&pane.cell).is_none() {
            return Err(ManifestError::UnknownPaneCell {
                pane: pane.id.clone(),
                cell: pane.cell.clone(),
            });
        }
        if let PaneKind::Chart { chart } = &pane.kind {
            let ty;
            let empty = |column: &str| read_as_text(manifest, &graph, &pane.cell, column);
            let holds = match produces.get(&pane.cell) {
                Some(Produces::Frame(schema)) => Holds::Table(schema, &empty),
                Some(Produces::Scalar(one)) => {
                    ty = one.to_string();
                    Holds::One(&ty)
                }
                Some(list @ (Produces::Picks | Produces::Range)) => {
                    ty = list.words();
                    Holds::One(&ty)
                }
                Some(Produces::Unknown) | None => Holds::Unknown,
            };
            chart
                .check(&pane.cell, holds)
                .map_err(|reason| ManifestError::Pane {
                    pane: pane.id.clone(),
                    reason,
                })?;
        }
        if let PaneKind::Table { columns, .. } = &pane.kind {
            let schema = match produces.get(&pane.cell) {
                Some(Produces::Frame(schema)) => Some(schema.as_slice()),
                _ => None,
            };
            crate::table::check(columns, schema).map_err(|reason| ManifestError::Pane {
                pane: pane.id.clone(),
                reason,
            })?;
        }
        if !seen.insert(pane.id.clone()) {
            return Err(ManifestError::DuplicatePane(pane.id));
        }
        panes.push(pane);
    }
    let arrangement = crate::look::arrange(
        &manifest.section,
        manifest.app.layout.as_ref(),
        &panes.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
    )
    .map_err(|(at, reason)| ManifestError::Section { at, reason })?;
    let presets = crate::preset::compile(&manifest.view, &widgets)
        .map_err(|(at, reason)| ManifestError::View { at, reason })?;
    // Which sources each pane reads, from the graph's own edges: every cell a source's rows
    // reach is in that source's closure. Data sources only — a control is a source of the
    // graph too, but its value has no age to label.
    for spec in &manifest.source {
        let Some(id) = graph.id(&spec.name) else {
            continue;
        };
        let reached: BTreeSet<&str> = graph
            .closure(&[id])
            .into_iter()
            .map(|cell| graph.name(cell))
            .collect();
        for pane in panes
            .iter_mut()
            .filter(|p| reached.contains(p.cell.as_str()))
        {
            pane.sources.push(spec.name.clone());
        }
    }

    // Once, here — never per session. See `App::split`.
    let split = cut.is_split().then(|| Arc::new(graph.split(&cut)));

    // And what a page would need to compile the other half, for the same reason: the schemas
    // below come from frames this process has already loaded, so deriving them per viewer
    // would be paying again for an answer that cannot change.
    // Read once, here, and used twice: the app serves them and — for a split app — the page's
    // boot block carries them, because a page compiling the re-emitted manifest needs the
    // bytes and not the paths. Compiling them before `client_half` rather than in the struct
    // literal below is what lets that happen without reading them a second time.
    let renderers = compile_renderers(&manifest.app.renderers, sources)?;
    let client_half = if cut.is_split() {
        Some(client_half(manifest, &produces, &renderers)?)
    } else {
        None
    };

    Ok(App {
        title: manifest.app.title.clone(),
        subtitle: manifest.app.subtitle.clone(),
        graph,
        widgets,
        panes,
        sources: bound,
        renderers,
        split,
        client_half,
        cut,
        flow: Arc::new(flow),
        theme: manifest.app.theme.clone().filter(|t| !t.is_default()),
        arrangement,
        presets,
        download: manifest.app.download,
    })
}

/// Whether `column` of `cell` is text only because there is no value in it to say otherwise. Every
/// source that may have given the cell its column has to say so, since one of them may hold words.
fn read_as_text(manifest: &Manifest, graph: &Graph, cell: &str, column: &str) -> bool {
    let mut found = false;
    for spec in &manifest.source {
        let Some(id) = graph.id(&spec.name) else {
            continue;
        };
        let below = graph.closure(&[id]);
        if !below.into_iter().any(|id| graph.name(id) == cell) {
            continue;
        }
        let rows = graph.initial(id).and_then(|held| held.value()?.as_frame());
        let Some((frame, c)) = rows.and_then(|f| Some((f, f.column_index(column)?))) else {
            continue;
        };
        let empty = || (0..frame.rows()).all(|r| frame.is_null(r, c));
        if !spec.column.is_empty() || !infers(spec) || !empty() {
            return false;
        }
        found = true;
    }
    found
}

/// Whether a source's columns are typed by the values in them, as far as the manifest says: CSV and
/// JSON have no types of their own.
fn infers(spec: &SourceSpec) -> bool {
    let format = if let Some(file) = &spec.file {
        match &file.format {
            Some(name) => FileFormat::of_name(name),
            None => FileFormat::of_extension(&file.path),
        }
    } else if let Some(http) = &spec.http {
        FileFormat::of_name(http.format.as_deref().unwrap_or("csv"))
    } else if let Some(bucket) = &spec.bucket {
        bucket.format.as_deref().and_then(FileFormat::of_name)
    } else {
        spec.csv.as_ref().map(|_| FileFormat::Csv)
    };
    format.is_some_and(FileFormat::is_text)
}

/// What a page needs to compile this app's other half.
///
/// The manifest is **re-emitted from what was parsed** rather than re-read from disk: the
/// page then compiles exactly what this process compiled, and not a file somebody edited
/// since. A manifest's bytes are its identity here, so two halves built from different bytes
/// are two different apps wearing one name.
///
/// The schemas come from the **frames already loaded into the graph**, which costs nothing —
/// asking each `Source` again would re-read every CSV once per compile, and a source's
/// `schema()` is explicitly not promised to be cheap.
///
/// **Without where a source's rows come from.** The page is sent rows and never reads a source, and
/// anybody viewing it could read what it was sent: a `dsn`, a URL with a token in its query, the
/// text of a query, the names of a bucket and of the variables its keys are in.
fn client_half(
    manifest: &Manifest,
    produces: &BTreeMap<String, Produces>,
    renderers: &[Renderer],
) -> Result<crate::wire::ClientHalf, ManifestError> {
    let mut shown = manifest.clone();
    for source in &mut shown.source {
        // Every field is named, so that a new one has to be decided about here too.
        *source = SourceSpec {
            name: std::mem::take(&mut source.name),
            csv: None,
            file: None,
            http: None,
            sql: None,
            bucket: None,
            changes: None,
            push: source.push.take(),
            refresh_secs: source.refresh_secs,
            column: std::mem::take(&mut source.column),
            order_by: std::mem::take(&mut source.order_by),
        };
    }
    let text = toml::to_string(&shown).map_err(|e| {
        // Unreachable for a `Manifest` that parsed, since every field round-trips; reported
        // rather than unwrapped because the alternative is a panic in a compile path.
        ManifestError::Parse(format!(
            "this manifest cannot be re-emitted for the page: {e}"
        ))
    })?;

    // From `produces`, which this compiler filled in as it went: every `[[source]]` was
    // recorded as `Produces::Frame(frame.schema())` the moment it loaded. Asking each
    // `Source` again instead would re-read every CSV — `Source::schema` is explicitly not
    // promised to be cheap, and for a file it is a full parse.
    let mut sources = BTreeMap::new();
    for spec in &manifest.source {
        let Some(Produces::Frame(columns)) = produces.get(&spec.name) else {
            return Err(ManifestError::Source {
                name: spec.name.clone(),
                reason: "did not load as a table, so it has no shape to send to a page".to_string(),
            });
        };
        sources.insert(
            spec.name.clone(),
            columns
                .iter()
                .map(|(name, ty)| crate::wire::ColumnSpec {
                    name: name.clone(),
                    ty: *ty,
                })
                .collect(),
        );
    }
    Ok(crate::wire::ClientHalf {
        manifest: text,
        sources,
        // The bytes this compile already read, not a second read of the same files. A page
        // that got paths here could not compile its half at all — see `ClientHalf::renderers`.
        renderers: renderers
            .iter()
            .map(|r| (r.path.clone(), r.source.clone()))
            .collect(),
    })
}

/// The renderer scripts an app declares, read at compile time and carried in the app.
///
/// **Read here rather than at request time**, which is the same decision `dagpane-serve`
/// makes about its own client: the process holds the bytes, so serving one is a map lookup
/// and never an `open(2)` on a path a request influenced. It also means `dagpane check` fails
/// on a `custom` pane whose script is missing, instead of a page that loads and has a blank
/// card in it.
///
/// Two checks, both of which are about the path rather than the code. The path must be
/// relative and must not climb out of the app's own directory — a
/// `renderers = ["../../etc/shadow"]` would otherwise be a file read with a manifest for a
/// cover — and after that it must actually be there.
///
/// What this cannot check is that the script registers the renderer a pane names. That is a
/// fact about a page which has not loaded yet, and the client reports it in the pane that
/// wanted it.
fn compile_renderers(
    paths: &[PathBuf],
    sources: Sources<'_>,
) -> Result<Vec<Renderer>, ManifestError> {
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let bad = |reason: String| ManifestError::Renderer {
            path: path.display().to_string(),
            reason,
        };
        if path.is_absolute() {
            return Err(bad("must be relative to the manifest".into()));
        }
        if path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(bad("must not climb out of the app's own directory".into()));
        }
        let Some(name) = path.to_str() else {
            return Err(bad("is not valid UTF-8".into()));
        };
        // `https://evil.example/x.js` is not an absolute PATH — `is_absolute` is false for it
        // on Unix and it contains no `..` — but the client resolves this string with
        // `new URL(path, document.baseURI)`, where it is absolutely a URL. On a server the
        // file read below would fail and catch it; in a browser, whose host supplies the
        // scripts by name, nothing would. A scheme-relative `//host/x.js` is the same hole
        // with a shorter spelling.
        if name.contains(':') || name.starts_with("//") {
            return Err(bad(
                "must be a path inside the app, not a URL — a renderer is served with the app \
                 and never fetched from somewhere else"
                    .into(),
            ));
        }
        let source = match sources {
            Sources::Directory(base_dir) => read_renderer(base_dir, path).map_err(bad)?,
            #[cfg(feature = "snapshots")]
            Sources::Published { base_dir, .. } => read_renderer(base_dir, path).map_err(bad)?,
            Sources::Bound { renderers, .. } => renderers
                .get(name)
                .cloned()
                .ok_or_else(|| bad("was not supplied to this host".into()))?,
        };
        out.push(Renderer {
            path: name.to_string(),
            source,
        });
    }
    Ok(out)
}

fn read_renderer(base_dir: &Path, path: &Path) -> Result<String, String> {
    std::fs::read_to_string(base_dir.join(path)).map_err(|e| format!("could not be read: {e}"))
}

/// One `[app] renderers` script: where it is served from, and what it says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Renderer {
    /// The path the manifest declared, which is also the URL the client imports and the
    /// filename a static export writes.
    pub path: String,
    /// The script itself, read when the app was compiled.
    pub source: String,
}

/// A `[[source]]`'s `[[source.column]]` entries, if it has any.
pub(crate) fn declaration(spec: &SourceSpec) -> Result<Option<Declared>, ManifestError> {
    if spec.column.is_empty() {
        return Ok(None);
    }
    Declared::new(declared_columns(&spec.column))
        .map(Some)
        .map_err(|reason| ManifestError::Source {
            name: spec.name.clone(),
            reason,
        })
}

/// A `[[source]]` as the app sees it: what `read` makes of it, folded when its rows are a feed of
/// `changes`.
///
/// `read` is handed the source **as the feed has it**. A declared column is a column of the rows,
/// and a reader has to be told of the feed's: `id` under the name `after.id`, the key's other
/// copy under `before.id` as the same type, and the columns only the fold reads — or a CSV would
/// make a number of a key declared `text`, and a Parquet file would leave the operation unread.
///
/// # Errors
///
/// [`ManifestError::Source`] for a `changes` that is wrong in itself or against the rest of the
/// source, and whatever `read` refuses.
pub fn read_source(
    spec: &SourceSpec,
    read: impl FnOnce(&SourceSpec) -> Result<Arc<dyn Source>, ManifestError>,
) -> Result<Arc<dyn Source>, ManifestError> {
    let Some(changes) = &spec.changes else {
        return read(spec);
    };
    let refused = |reason: String| ManifestError::Source {
        name: spec.name.clone(),
        reason: format!("`changes`: {reason}"),
    };
    let fold = Changes {
        preset: changes.preset.clone(),
        key: changes.key.clone(),
        order_by: changes.order_by.clone(),
        op: changes.op.clone(),
        insert: changes.insert.clone(),
        update: changes.update.clone(),
        delete: changes.delete.clone(),
        skip: changes.skip.clone(),
        deleted: changes.deleted.clone(),
        row: changes.row.clone(),
        key_from: changes.key_from.clone(),
    }
    .fold()
    .map_err(refused)?;

    let declared: Vec<(String, ColumnType)> = spec
        .column
        .iter()
        .map(|column| (column.name.clone(), column.ty))
        .collect();
    if !declared.is_empty() {
        let is_declared = |name: &str| declared.iter().any(|(have, _)| have == name);
        if let Some(key) = fold.key().iter().find(|key| !is_declared(key)) {
            return Err(refused(format!(
                "`key` names `{key}`, which is not one of the source's declared columns"
            )));
        }
        if let Some(marker) = fold.left_out().filter(|name| is_declared(name)) {
            return Err(refused(format!(
                "`{marker}` is declared, and the rows do not have it: it says what happened to a \
                 row, and is left out of what stands"
            )));
        }
    }
    let columns = [
        spec.file.as_ref().and_then(|file| file.columns.as_ref()),
        spec.http.as_ref().and_then(|http| http.columns.as_ref()),
        spec.bucket
            .as_ref()
            .and_then(|bucket| bucket.columns.as_ref()),
    ];
    // What a key says of an object is there whatever is read of the object.
    let partitions = spec.bucket.as_ref().and_then(|b| b.partitions.as_deref());
    let is_partition = |name: &String| partitions.is_some_and(|names| names.contains(name));
    for columns in columns.into_iter().flatten() {
        let unread = |name: &&String| !columns.contains(name) && !is_partition(name);
        if let Some(needed) = fold.needs().iter().find(unread) {
            return Err(refused(format!(
                "it reads the feed's `{needed}`, and `columns` leaves it out; name it there too"
            )));
        }
    }

    let feed = if declared.is_empty() {
        read(spec)?
    } else {
        read(&SourceSpec {
            column: fold
                .feed_columns(&declared)
                .into_iter()
                .map(|(name, ty)| DeclaredColumn { name, ty })
                .collect(),
            ..spec.clone()
        })?
    };
    Ok(Arc::new(ChangesSource::new(
        feed,
        fold,
        declared,
        source_builder,
    )))
}

/// The source `spec` describes, reading its origin and folding a feed of `changes`: what a
/// [`Sources::Directory`] compile reads, and a worker. Its paths are resolved against `base_dir`.
///
/// # Errors
///
/// [`ManifestError`] for a setting that cannot work and a kind of source this build was made
/// without.
pub(crate) fn build_source(
    spec: &SourceSpec,
    base_dir: &Path,
) -> Result<Arc<dyn Source>, ManifestError> {
    read_source(spec, |spec| compile_source(spec, base_dir))
}

/// That a source to be read says one place its rows come from. Checked by the same
/// [`exactly_one`] that checks a control's kind and a pane's — one mechanism, one error, one
/// message a reader has already seen elsewhere in the file.
pub(crate) fn one_origin(spec: &SourceSpec) -> Result<(), ManifestError> {
    let at = format!("source {}", spec.name);
    let origins = [
        ("csv", spec.csv.is_some()),
        ("file", spec.file.is_some()),
        ("http", spec.http.is_some()),
        ("sql", spec.sql.is_some()),
        ("bucket", spec.bucket.is_some()),
    ];
    // A compile refuses this before it comes here. A worker compiles nothing, and would publish
    // the rows of an app that nobody can start.
    if spec.push.is_some() && origins.iter().any(|(_, set)| *set) {
        let both = [&origins[..], &[("push", true)]].concat();
        return exactly_one(&at, &both, "csv, file, http, sql, bucket, push");
    }
    exactly_one(&at, &origins, "csv, file, http, sql, bucket")
}

/// One `[[source]]` entry into the thing that reads it.
fn compile_source(spec: &SourceSpec, base_dir: &Path) -> Result<Arc<dyn Source>, ManifestError> {
    one_origin(spec)?;

    let misconfigured = |reason: String| ManifestError::Source {
        name: spec.name.clone(),
        reason,
    };

    if let Some(folder) = folder_source(spec, base_dir)? {
        return Ok(Arc::new(folder));
    }
    if let Some(file) = file_source(spec, base_dir)? {
        return Ok(Arc::new(file));
    }

    if let Some(http) = &spec.http {
        return build_http_source(spec, http).map_err(misconfigured);
    }

    if let Some(sql) = &spec.sql {
        return build_sql_source(sql, base_dir).map_err(misconfigured);
    }

    if let Some(bucket) = &spec.bucket {
        // The default reads one object of a feed that is all of them, and what it left out would
        // be missing from the page with nothing to say so.
        if spec.changes.is_some() && bucket.select.is_none() {
            return Err(misconfigured(
                "a feed of `changes` in a bucket is every object of it, and without `select` only \
                 the newest is read; write `select = \"all\"`, or `select = \"newest\"` if each \
                 object holds the whole feed"
                    .to_string(),
            ));
        }
        return build_bucket_source(bucket, &spec.column).map_err(misconfigured);
    }

    unreachable!("exactly_one accepted a source with no kind set")
}

/// The folder a `[[source]]` reads — a `file` with a `select`, its path resolved against
/// `base_dir` — or `None` for a source that is not one.
///
/// # Errors
///
/// [`ManifestError::Source`] for a selection that is not one, and as [`file_source`].
pub fn folder_source(
    spec: &SourceSpec,
    base_dir: &Path,
) -> Result<Option<FolderSource>, ManifestError> {
    let misconfigured = |reason: String| ManifestError::Source {
        name: spec.name.clone(),
        reason,
    };
    let Some(file) = &spec.file else {
        return Ok(None);
    };
    let pick = match (file.select.as_deref(), file.last) {
        (None, None) if file.pattern.is_none() => return Ok(None),
        (None, _) => {
            return Err(misconfigured(
                "`match` and `last` choose among the files of a folder; say which of them are \
                 read with `select = \"all\"` or `select = \"newest\"`"
                    .to_string(),
            ))
        }
        (Some("newest"), None) => Pick::Newest,
        (Some("newest"), Some(_)) => {
            return Err(misconfigured(
                "`last` keeps the newest of the files `select = \"all\"` reads, and `newest` \
                 reads one; set `select = \"all\"`, or leave `last` out"
                    .to_string(),
            ))
        }
        (Some("all"), Some(0)) => {
            return Err(misconfigured(
                "`last = 0` would read nothing; leave it out to read every file".to_string(),
            ))
        }
        (Some("all"), last) => Pick::All { last },
        (Some(name), _) => {
            return Err(misconfigured(format!(
                "`select = {name:?}` is not a selection; of a folder it is `newest` or `all`"
            )))
        }
    };
    let mut format = match file.format.as_deref() {
        None => None,
        Some(name) => Some(format_named(name).map_err(misconfigured)?),
    };
    // Only a Parquet file is read by its columns, so naming them says what the files are.
    if file.columns.is_some() {
        format = format.or(Some(FileFormat::Parquet));
    }
    if let Some(reason) = format.and_then(FileFormat::not_compiled_reason) {
        return Err(misconfigured(reason));
    }
    // What a file is, is only known once the folder is listed. Until then it is what these settings
    // are for, so that one no such file could have is refused here.
    let as_read = format.unwrap_or(match file {
        FileSpec {
            records: Some(_), ..
        } => FileFormat::Json,
        FileSpec {
            separator: None,
            decimal: None,
            ..
        } => FileFormat::Parquet,
        _ => FileFormat::Csv,
    });
    let path = base_dir.join(&file.path);
    let read = read_file(spec, file, FileSource::new(&path, as_read)).map_err(misconfigured)?;
    let mut folder = FolderSource::new(path, pick, format, read);
    if let Some(pattern) = &file.pattern {
        folder = folder.with_match(pattern);
    }
    Ok(Some(folder))
}

/// The file a `[[source]]` reads — `csv` or `file`, its path resolved against `base_dir` — or
/// `None` for a source that is not one. What [`compile`] reads it with; `dagpane export` asks for
/// it too, for the text to write into a page.
///
/// # Errors
///
/// [`ManifestError::Source`] for a format this build does not read and a setting the format
/// would ignore.
pub fn file_source(
    spec: &SourceSpec,
    base_dir: &Path,
) -> Result<Option<FileSource>, ManifestError> {
    let misconfigured = |reason: String| ManifestError::Source {
        name: spec.name.clone(),
        reason,
    };

    if let Some(path) = &spec.csv {
        return Ok(Some(
            FileSource::new(base_dir.join(path), FileFormat::Csv)
                .with_text_columns(declared_text(&spec.column)),
        ));
    }

    let Some(file) = &spec.file else {
        return Ok(None);
    };
    if file.select.is_some() {
        return Err(misconfigured(
            "it reads a folder, and this takes one file".to_string(),
        ));
    }
    let path = base_dir.join(&file.path);
    if path.is_dir() {
        return Err(misconfigured(format!(
            "{} is a folder; add `select = \"all\"` to read every file in it as one table, or \
             `select = \"newest\"` for the one written last",
            path.display()
        )));
    }
    let source = match file.format.as_deref() {
        None => FileSource::of_path(path).map_err(|e| misconfigured(e.to_string()))?,
        Some(name) => FileSource::new(path, format_named(name).map_err(misconfigured)?),
    };
    // Refused here, when the app is compiled, rather than at the first refresh — the person
    // reading the message is usually holding a binary somebody else built.
    if let Some(reason) = source.format().not_compiled_reason() {
        return Err(misconfigured(reason));
    }
    read_file(spec, file, source)
        .map(Some)
        .map_err(misconfigured)
}

/// `source`, told what `file` says of how to read it.
fn read_file(
    spec: &SourceSpec,
    file: &FileSpec,
    mut source: FileSource,
) -> Result<FileSource, String> {
    if let Some(rows) = max_rows(file.max_rows)? {
        source = source.with_max_rows(rows);
    }
    if let Some(bytes) = max_bytes(file.max_bytes)? {
        source = source.with_max_bytes(bytes);
    }
    if let Some(path) = &file.records {
        source = source.with_records(path).map_err(|e| e.to_string())?;
    }
    source = source
        .with_dialect(CsvDialect::named(
            file.separator.as_deref(),
            file.decimal.as_deref(),
        )?)
        .map_err(|e| e.to_string())?;
    if let Some(names) = read_columns(
        file.columns.as_deref(),
        &spec.column,
        source.format(),
        "file",
    )? {
        source = source.with_columns(names);
    }
    Ok(source
        .with_text_columns(declared_text(&spec.column))
        .with_declared_columns(declared_columns(&spec.column)))
}

#[cfg(feature = "http")]
fn build_http_source(spec: &SourceSpec, http: &HttpSpec) -> Result<Arc<dyn Source>, String> {
    let mut source = dagpane_connect::HttpSource::new(&http.url).map_err(|e| e.to_string())?;
    if let Some(name) = &http.format {
        source = source
            .with_format(format_named(name)?)
            .map_err(|e| e.to_string())?;
    }
    if let Some(secs) = positive(
        "timeout_secs",
        http.timeout_secs,
        dagpane_connect::http::DEFAULT_TIMEOUT.as_secs(),
    )? {
        source = source.with_timeout(std::time::Duration::from_secs(secs));
    }
    if let Some(var) = &http.bearer_env {
        source = source.with_bearer_env(var).map_err(|e| e.to_string())?;
    }
    if let Some(oauth) = &http.oauth {
        source = source
            .with_oauth(client_credentials(oauth)?)
            .map_err(|e| e.to_string())?;
    }
    if let Some(body) = &http.body {
        source = source.with_body(json_body(body)?);
    }
    if let Some(HeaderEnv { name, env }) = &http.header_env {
        source = source
            .with_header_env(name, env)
            .map_err(|e| e.to_string())?;
    }
    if let Some(rows) = max_rows(http.max_rows)? {
        source = source.with_max_rows(rows);
    }
    if let Some(bytes) = max_bytes(http.max_bytes)? {
        source = source.with_max_bytes(bytes);
    }
    if let Some(path) = &http.records {
        source = source.with_records(path).map_err(|e| e.to_string())?;
    }
    source = source
        .with_dialect(CsvDialect::named(
            http.separator.as_deref(),
            http.decimal.as_deref(),
        )?)
        .map_err(|e| e.to_string())?;
    if let Some(pages) = &http.pages {
        source = source
            .with_pages(
                follow(pages)?,
                pages
                    .max
                    .unwrap_or(dagpane_connect::http::pages::DEFAULT_MAX_PAGES),
            )
            .map_err(|e| e.to_string())?;
    }
    if let Some(names) = read_columns(
        http.columns.as_deref(),
        &spec.column,
        source.format(),
        "body",
    )? {
        source = source.with_columns(names);
    }
    Ok(Arc::new(
        source
            .with_text_columns(declared_text(&spec.column))
            .with_declared_columns(declared_columns(&spec.column)),
    ))
}

#[cfg(feature = "http")]
fn client_credentials(
    spec: &OauthSpec,
) -> Result<dagpane_connect::http::oauth::ClientCredentials, String> {
    use dagpane_connect::http::oauth::{ClientCredentials, SignIn};

    Ok(ClientCredentials {
        token_url: spec.token_url.clone(),
        client_id: spec.client_id.clone(),
        client_secret_env: spec.client_secret_env.clone(),
        scope: spec.scope.clone(),
        audience: spec.audience.clone(),
        sign_in: match spec.send.as_deref() {
            None | Some("basic") => SignIn::Basic,
            Some("body") => SignIn::Body,
            // Not repeated: what is most likely here in place of the word is the secret.
            Some(_) => {
                return Err(
                    "`oauth.send` is how the id and secret are sent, `basic` or `body`".to_string(),
                )
            }
        },
    })
}

/// A `body` as the JSON it is sent as.
#[cfg(feature = "http")]
fn json_body(body: &toml::Value) -> Result<serde_json::Value, String> {
    use serde_json::Value;

    // Written as text it is JSON already, as somebody pasted it.
    if let toml::Value::String(text) = body {
        return serde_json::from_str(text).map_err(|e| format!("`body` is text and not JSON: {e}"));
    }
    fn json(value: &toml::Value) -> Result<Value, String> {
        Ok(match value {
            toml::Value::String(text) => Value::from(text.as_str()),
            toml::Value::Integer(n) => Value::from(*n),
            toml::Value::Float(n) => serde_json::Number::from_f64(*n)
                .map(Value::Number)
                .ok_or("`body` holds a number that JSON does not have")?,
            toml::Value::Boolean(b) => Value::from(*b),
            toml::Value::Datetime(at) => Value::from(at.to_string()),
            toml::Value::Array(values) => {
                Value::Array(values.iter().map(json).collect::<Result<_, _>>()?)
            }
            toml::Value::Table(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(name, value)| Ok((name.clone(), json(value)?)))
                    .collect::<Result<_, String>>()?,
            ),
        })
    }
    json(body)
}

#[cfg(feature = "http")]
fn follow(pages: &PagesSpec) -> Result<dagpane_connect::http::pages::Follow, String> {
    use dagpane_connect::http::pages::Follow;

    let mut ways = Vec::new();
    if pages.link == Some(true) {
        ways.push(Follow::Link);
    }
    if let Some(field) = &pages.next {
        ways.push(Follow::Next(field.clone()));
    }
    if let Some(field) = &pages.cursor {
        let param = pages.param.clone().ok_or(
            "`pages.cursor` is a token to send back, and `param` is the parameter to send it in: \
             `pages = { cursor = \"meta.next_cursor\", param = \"cursor\" }`",
        )?;
        ways.push(Follow::Cursor {
            field: field.clone(),
            param,
        });
    }
    if let Some(param) = &pages.number {
        ways.push(Follow::Number {
            param: param.clone(),
            from: pages.from.unwrap_or(1),
        });
    }
    if let Some(param) = &pages.offset {
        ways.push(Follow::Offset {
            param: param.clone(),
        });
    }
    if pages.param.is_some() && pages.cursor.is_none() {
        return Err("`pages.param` goes with `cursor`, and there is none".to_string());
    }
    if pages.from.is_some() && pages.number.is_none() {
        return Err("`pages.from` goes with `number`, and there is none".to_string());
    }
    match <[Follow; 1]>::try_from(ways) {
        Ok([way]) => Ok(way),
        Err(_) => Err(
            "`pages` is one of `link = true`, `next`, `cursor`, `number` and `offset`: how the \
             API says where its next page is"
                .to_string(),
        ),
    }
}

#[cfg(feature = "bucket")]
fn build_bucket_source(
    spec: &BucketSpec,
    declared: &[DeclaredColumn],
) -> Result<Arc<dyn Source>, String> {
    use dagpane_connect::bucket::{BucketSource, CredentialsEnv, Select};

    let mut source = BucketSource::new(&spec.uri).map_err(|e| e.to_string())?;
    let select = match spec.select.as_deref() {
        None => Select::Newest,
        Some(name) => Select::of_name(name).ok_or_else(|| {
            format!("`select = {name:?}` is not a selection; it is `newest`, `all` or `key`")
        })?,
    };
    if select == Select::Key && (spec.pattern.is_some() || spec.ready.is_some()) {
        return Err(
            "`match` and `ready` choose among a prefix's objects, and `select = \"key\"` \
                    reads the one object its URI names"
                .to_string(),
        );
    }
    source = source.with_select(select).map_err(|e| e.to_string())?;
    if let Some(last) = spec.last {
        source = source.with_last(last).map_err(|e| e.to_string())?;
    }
    if let Some(pattern) = &spec.pattern {
        source = source.with_match(pattern);
    }
    if let Some(marker) = &spec.ready {
        source = source.with_ready(marker);
    }
    let format = match spec.format.as_deref() {
        None => None,
        Some(name) => {
            let format = format_named(name)?;
            if let Some(reason) = format.not_compiled_reason() {
                return Err(reason);
            }
            source = source.with_format(format);
            Some(format)
        }
    };
    if let Some(region) = &spec.region {
        if !source.is_s3() {
            return Err(
                "`region` is where an S3 bucket is; Google's and Azure's are found \
                        without one, so leave it out"
                    .to_string(),
            );
        }
        source = source.with_region(region);
    }
    if let Some(endpoint) = &spec.endpoint {
        source = source.with_endpoint(endpoint).map_err(|e| e.to_string())?;
    }
    if let Some(secs) = spec.timeout_secs {
        source = source.with_timeout(std::time::Duration::from_secs(secs));
    }
    let names_variables = spec.access_key_env.is_some()
        || spec.secret_key_env.is_some()
        || spec.session_token_env.is_some();
    match spec.credentials.as_deref() {
        None => {}
        Some("ambient") if names_variables => {
            return Err(
                "`credentials = \"ambient\"` finds the credentials of where dagpane runs, and \
                 `access_key_env`, `secret_key_env` and `session_token_env` name others; leave \
                 one or the other out"
                    .to_string(),
            )
        }
        Some("ambient") => {
            source = source
                .with_ambient_credentials()
                .map_err(|e| e.to_string())?;
        }
        // Not repeated: what is most likely here in place of the word is a key.
        Some(_) => {
            return Err(
                "`credentials` is not a way dagpane finds credentials; it is `ambient`, or left \
                 out with `access_key_env` and `secret_key_env` naming the variables that hold \
                 a key"
                    .to_string(),
            )
        }
    }
    match (&spec.access_key_env, &spec.secret_key_env) {
        (Some(access_key), Some(secret_key)) => {
            source = source
                .with_credentials_env(CredentialsEnv {
                    access_key: access_key.clone(),
                    secret_key: secret_key.clone(),
                    session_token: spec.session_token_env.clone(),
                })
                .map_err(|e| e.to_string())?;
        }
        (None, None) if spec.session_token_env.is_none() => {}
        // An Azure account has the one key.
        (None, Some(key)) if spec.session_token_env.is_none() && source.is_azure() => {
            source = source
                .with_account_key_env(key)
                .map_err(|e| e.to_string())?;
        }
        _ => {
            return Err(
                "`access_key_env` and `secret_key_env` are named together, or neither \
                        is named and requests go unsigned"
                    .to_string(),
            )
        }
    }
    if let Some(rows) = max_rows(spec.max_rows)? {
        source = source.with_max_rows(rows);
    }
    if let Some(bytes) = max_bytes(spec.max_bytes)? {
        source = source.with_max_bytes(bytes);
    }
    if let Some(path) = &spec.records {
        source = source.with_records(path).map_err(|e| e.to_string())?;
    }
    source = source
        .with_dialect(CsvDialect::named(
            spec.separator.as_deref(),
            spec.decimal.as_deref(),
        )?)
        .map_err(|e| e.to_string())?;
    let partitions = spec.partitions.as_deref().unwrap_or_default();
    if spec.partitions.is_some() && partitions.is_empty() {
        return Err(
            "`partitions = []` names no directory to make a column of; name them, as \
             `partitions = [\"dt\"]`, or leave it out"
                .to_string(),
        );
    }
    source = source
        .with_partitions(partitions.to_vec())
        .map_err(|e| e.to_string())?;
    // Checked as Parquet's unless the source says its objects are text: an object's extension
    // is only known once it is listed.
    let as_read = format.unwrap_or(FileFormat::Parquet);
    // A declared partition is not a column of any object, for `columns` to have left out.
    let of_objects: Vec<DeclaredColumn> = declared
        .iter()
        .filter(|column| !partitions.contains(&column.name))
        .cloned()
        .collect();
    // Columns named are a promise about every object; columns declared only choose what a
    // Parquet object reads, so a text object under the same prefix is still read whole.
    match read_columns(spec.columns.as_deref(), &of_objects, as_read, "object")? {
        Some(names) if spec.columns.is_some() => source = source.with_columns(names),
        Some(names) => source = source.with_parquet_columns(names),
        // All that is declared are partitions, and a Parquet object is asked for none of its own.
        None if !declared.is_empty() && of_objects.is_empty() => {
            source = source.with_parquet_columns(Vec::new());
        }
        None => {}
    }
    Ok(Arc::new(
        source
            .with_text_columns(declared_text(declared))
            .with_declared_columns(declared_columns(declared)),
    ))
}

/// A bucket source against a binary built without the feature: refused when the app compiles,
/// naming the feature, as `http` is.
#[cfg(not(feature = "bucket"))]
fn build_bucket_source(
    spec: &BucketSpec,
    _declared: &[DeclaredColumn],
) -> Result<Arc<dyn Source>, String> {
    Err(format!(
        "this build cannot read {}: it was compiled without the `bucket` feature \
         (`cargo build --features bucket`)",
        spec.uri
    ))
}

/// The columns a Parquet source names, checked for what can be checked without the file: that
/// it is Parquet, that the list names something, and that it names nothing twice. A name the
/// file does not have is refused when the file is read — which, for an app, is when it compiles.
fn checked_columns(
    names: Option<&[String]>,
    format: FileFormat,
    what: &str,
) -> Result<Option<Vec<String>>, String> {
    let Some(names) = names else {
        return Ok(None);
    };
    if format != FileFormat::Parquet {
        return Err(format!(
            "`columns` names what a Parquet {what} reads; a {} {what} is parsed whole, so \
             naming them here would promise a narrowing nothing does",
            format.to_string().to_uppercase()
        ));
    }
    if names.is_empty() {
        return Err("`columns = []` would read nothing; leave it out to read every column".into());
    }
    let mut seen = BTreeSet::new();
    for name in names {
        if !seen.insert(name.as_str()) {
            return Err(format!("`columns` names `{name}` twice"));
        }
    }
    Ok(Some(names.to_vec()))
}

/// The format a manifest names, or what is wrong with the name.
fn format_named(name: &str) -> Result<FileFormat, String> {
    FileFormat::of_name(name).ok_or_else(|| {
        format!(
            "`format = {name:?}` is not a format dagpane reads; it reads {}",
            FileFormat::NAMES
        )
    })
}

/// A source over text its host already holds, reading it as the source `spec` describes would
/// read the file or the body it names: the same format, `records`, limits and declared columns.
/// It is what a browser page reads its data with, so that it accepts and refuses what the server
/// it was exported from did.
///
/// Where the manifest names no format, a file's extension says it, and anything else is CSV — or,
/// when it is an `http` or a `bucket` source's and is JSON, refused.
///
/// # Errors
///
/// [`ManifestError::Source`] for a format that is not text, and for a setting the source itself
/// would refuse.
pub fn text_source(spec: &SourceSpec, text: &str) -> Result<BytesSource, ManifestError> {
    let refused = |reason: String| ManifestError::Source {
        name: spec.name.clone(),
        reason,
    };
    if spec.bucket.as_ref().is_some_and(|b| b.partitions.is_some()) {
        return Err(refused(
            "`partitions` makes columns of an object's key, and text handed to this host has no \
             key; put them in the text, and leave `partitions` out"
                .to_string(),
        ));
    }
    let path = spec.csv.as_ref().or(spec.file.as_ref().map(|f| &f.path));
    // Named for the path the manifest gave it, so text that will not parse names the same file a
    // server would have named.
    let name = path.map_or_else(|| spec.name.clone(), |p| p.display().to_string());
    let (format, records, rows, bytes) = match (&spec.file, &spec.http, &spec.bucket) {
        (Some(s), ..) => (&s.format, &s.records, s.max_rows, s.max_bytes),
        (_, Some(s), _) => (&s.format, &s.records, s.max_rows, s.max_bytes),
        (.., Some(s)) => (&s.format, &s.records, s.max_rows, s.max_bytes),
        _ => (&None, &None, None, None),
    };
    let mut source = match format {
        Some(format) => BytesSource::new(name, format_named(format).map_err(refused)?, text),
        // Nothing says what the text of a folder is: its path has no extension.
        None if spec.file.as_ref().is_some_and(|f| f.select.is_none()) => {
            BytesSource::of_name(name, text).map_err(|e| refused(e.to_string()))?
        }
        None if spec.file.is_some() || spec.http.is_some() || spec.bucket.is_some() => {
            BytesSource::of_unnamed_format(name, text)
        }
        None => BytesSource::new(name, FileFormat::Csv, text),
    };
    if let Some(rows) = max_rows(rows).map_err(refused)? {
        source = source.with_max_rows(rows);
    }
    if let Some(bytes) = max_bytes(bytes).map_err(refused)? {
        source = source.with_max_bytes(bytes);
    }
    if let Some(path) = records {
        source = source
            .with_records(path)
            .map_err(|e| refused(e.to_string()))?;
    }
    let (separator, decimal) = match (&spec.file, &spec.http, &spec.bucket) {
        (Some(s), ..) => (&s.separator, &s.decimal),
        (_, Some(s), _) => (&s.separator, &s.decimal),
        (.., Some(s)) => (&s.separator, &s.decimal),
        _ => (&None, &None),
    };
    let dialect = CsvDialect::named(separator.as_deref(), decimal.as_deref()).map_err(refused)?;
    source = source
        .with_dialect(dialect)
        .map_err(|e| refused(e.to_string()))?;
    Ok(source
        .with_text_columns(declared_text(&spec.column))
        .with_declared_columns(declared_columns(&spec.column)))
}

/// Every column declared, by name and type.
fn declared_columns(declared: &[DeclaredColumn]) -> Vec<(String, ColumnType)> {
    declared.iter().map(|c| (c.name.clone(), c.ty)).collect()
}

/// The columns declared `text`, which a CSV reads as written rather than inferring a number
/// from — `01234` stays `01234` — and a JSON source keeps as the JSON they were written as when
/// they hold more than a value.
pub fn declared_text(declared: &[DeclaredColumn]) -> Vec<String> {
    declared
        .iter()
        .filter(|c| c.ty == ColumnType::Text)
        .map(|c| c.name.clone())
        .collect()
}

/// What a Parquet source reads: the columns it names, or — when it names none and declares some
/// — the ones it declares, so a column it does not declare is never read off disk and never a
/// reason to refuse the file. Named columns must include every declared one: a declared column
/// left unread would be refused as missing from every read.
fn read_columns(
    names: Option<&[String]>,
    declared: &[DeclaredColumn],
    format: FileFormat,
    what: &str,
) -> Result<Option<Vec<String>>, String> {
    if let Some(names) = checked_columns(names, format, what)? {
        if let Some(left) = declared.iter().find(|d| !names.contains(&d.name)) {
            return Err(format!(
                "`{}` is declared, and `columns` leaves it out; name every declared column in \
                 `columns`, or leave `columns` out to read the declared ones",
                left.name
            ));
        }
        return Ok(Some(names));
    }
    if format == FileFormat::Parquet && !declared.is_empty() {
        return Ok(Some(declared.iter().map(|d| d.name.clone()).collect()));
    }
    Ok(None)
}

/// `max_rows`, when the manifest names it.
fn max_rows(named: Option<u64>) -> Result<Option<u64>, String> {
    positive("max_rows", named, dagpane_connect::DEFAULT_MAX_ROWS)
}

/// `max_bytes`, when the manifest names it.
fn max_bytes(named: Option<u64>) -> Result<Option<u64>, String> {
    positive("max_bytes", named, dagpane_connect::DEFAULT_MAX_BYTES)
}

/// A limit the manifest names. Zero is refused: a source that may hold nothing is a typo, not a
/// setting.
fn positive(field: &str, named: Option<u64>, default: u64) -> Result<Option<u64>, String> {
    if named == Some(0) {
        return Err(format!(
            "`{field} = 0` would refuse every load; leave it out for the default of {default}"
        ));
    }
    Ok(named)
}

/// The same manifest against a binary built without the feature.
///
/// An error at **compile time of the app**, naming the feature, rather than at the first
/// refresh — and never a source that silently loads nothing. The message says what to
/// rebuild because the person reading it is usually holding a binary somebody else built.
#[cfg(not(feature = "http"))]
fn build_http_source(_spec: &SourceSpec, _http: &HttpSpec) -> Result<Arc<dyn Source>, String> {
    // Not the URL, which may be signed: what takes a secret out of one is in the other build.
    Err(
        "this build cannot read a URL: it was compiled without the `http` feature \
         (`cargo build --features http`)"
            .to_string(),
    )
}

#[cfg(feature = "sql")]
fn build_sql_source(sql: &SqlSpec, base_dir: &Path) -> Result<Arc<dyn Source>, String> {
    /// The most a Postgres `statement_timeout` holds: an `int4` of milliseconds.
    const LONGEST_TIMEOUT: u64 = i32::MAX as u64 / 1000;

    let source =
        match (&sql.dsn_env, &sql.dsn) {
            (Some(var), None) => dagpane_connect::SqlSource::from_env(var, &sql.query),
            (None, Some(dsn)) => dagpane_connect::SqlSource::new(dsn, &sql.query),
            (Some(_), Some(_)) => {
                return Err(
                    "`sql` has both `dsn` and `dsn_env`, and one of them would be ignored; keep \
                 `dsn_env`, and the connection string out of the manifest"
                        .to_string(),
                )
            }
            (None, None) => return Err(
                "`sql` says nothing of which database: name the environment variable that holds \
                 its connection string, as `dsn_env = \"DATABASE_URL\"`"
                    .to_string(),
            ),
        };
    let mut source = source.map_err(|e| e.to_string())?;
    if let Some(column) = &sql.watch {
        source = source.watching(column);
    }
    if let Some(path) = &sql.ca_file {
        source = source
            .with_ca_file(base_dir.join(path))
            .map_err(|e| e.to_string())?;
    }
    if let Some(timeout) = positive(
        "timeout_secs",
        sql.timeout_secs,
        dagpane_connect::sql::DEFAULT_TIMEOUT.as_secs(),
    )? {
        if timeout > LONGEST_TIMEOUT {
            return Err(format!(
                "`timeout_secs = {timeout}` is longer than a database can time a statement; the \
                 most is {LONGEST_TIMEOUT}"
            ));
        }
        source = source.with_timeout(std::time::Duration::from_secs(timeout));
    }
    match sql.max_rows {
        None => {}
        Some(0) => {
            return Err(
                "`max_rows = 0` would refuse every load; leave it out for no limit".to_string(),
            )
        }
        Some(max_rows) => source = source.with_max_rows(max_rows),
    }
    Ok(Arc::new(source))
}

#[cfg(not(feature = "sql"))]
fn build_sql_source(_sql: &SqlSpec, _base_dir: &Path) -> Result<Arc<dyn Source>, String> {
    Err(
        "this build cannot read a database: it was compiled without the `sql` feature \
         (`cargo build --features sql`)"
            .to_string(),
    )
}

/// An `order_by` the source can keep: not on a pushed window, whose order is its batches',
/// no column twice, and, for a source that declares its columns, only declared ones — the
/// columns every read of it is held to, so the key is in every frame it will ever hand over.
pub(crate) fn order_by_holds(
    spec: &SourceSpec,
    declaration: Option<&Declared>,
) -> Result<(), ManifestError> {
    let refused = |reason: String| {
        Err(ManifestError::Source {
            name: spec.name.clone(),
            reason,
        })
    };
    if spec.order_by.is_empty() {
        return Ok(());
    }
    if spec.push.is_some() {
        return refused(
            "a pushed source cannot name `order_by`: its rows are a window of batches in the \
             order they arrived; sort in a cell instead"
                .to_string(),
        );
    }
    let mut seen = BTreeSet::new();
    for name in &spec.order_by {
        if !seen.insert(name.as_str()) {
            return refused(format!("`order_by` names `{name}` twice"));
        }
        if let Some(declared) = declaration {
            if !declared.columns().iter().any(|(column, _)| column == name) {
                return refused(format!(
                    "`order_by` names `{name}`, which is not one of its declared columns"
                ));
            }
        }
    }
    Ok(())
}

fn exactly_one(at: &str, set: &[(&str, bool)], allowed: &'static str) -> Result<(), ManifestError> {
    let found: Vec<String> = set
        .iter()
        .filter(|(_, present)| *present)
        .map(|(n, _)| format!("`{n}`"))
        .collect();
    if found.len() == 1 {
        Ok(())
    } else {
        Err(ManifestError::NotExactlyOne {
            at: at.to_string(),
            found,
            allowed,
        })
    }
}

fn compile_input(spec: &InputSpec) -> Result<Widget, ManifestError> {
    exactly_one(
        &format!("input `{}`", spec.name),
        &[
            ("slider", spec.slider.is_some()),
            ("number", spec.number.is_some()),
            ("select", spec.select.is_some()),
            ("multi_select", spec.multi_select.is_some()),
            ("date_range", spec.date_range.is_some()),
            ("checkbox", spec.checkbox.is_some()),
            ("text", spec.text.is_some()),
        ],
        "`slider`, `number`, `select`, `multi_select`, `date_range`, `checkbox`, `text`",
    )?;
    let from = |spec: &Option<OptionsFromSpec>, written: &[String]| {
        spec.as_ref().map(|from| OptionsFrom {
            source: from.source.clone(),
            column: from.column.clone(),
            written: written.to_vec(),
        })
    };

    let label = spec.label.clone().unwrap_or_else(|| spec.name.clone());
    let (kind, default) = if let Some(s) = &spec.slider {
        (
            WidgetKind::Slider {
                min: s.min,
                max: s.max,
                step: s.step,
            },
            Value::float(s.default),
        )
    } else if let Some(n) = &spec.number {
        (
            WidgetKind::Number {
                min: n.min,
                max: n.max,
            },
            Value::float(n.default),
        )
    } else if let Some(s) = &spec.select {
        (
            WidgetKind::Select {
                options: s.options.clone(),
                from: from(&s.options_from, &s.options),
            },
            Value::text(s.default.clone()),
        )
    } else if let Some(m) = &spec.multi_select {
        (
            WidgetKind::MultiSelect {
                options: m.options.clone(),
                from: from(&m.options_from, &m.options),
            },
            Value::List {
                v: m.default.iter().map(Value::text).collect(),
            },
        )
    } else if let Some(d) = &spec.date_range {
        (
            WidgetKind::DateRange,
            Value::List {
                v: vec![Value::text(&d.from), Value::text(&d.to)],
            },
        )
    } else if let Some(c) = &spec.checkbox {
        (WidgetKind::Checkbox, Value::bool(c.default))
    } else {
        let t = spec.text.as_ref().expect("exactly_one checked this");
        (
            WidgetKind::Text {
                placeholder: t.placeholder.clone(),
            },
            Value::text(t.default.clone()),
        )
    };

    let widget = Widget {
        cell: spec.name.clone(),
        label,
        default,
        kind,
    };
    // The list controls are new, so a default they could never be set to is refused. The others
    // have always taken one — see `SelectSpec::default` — and an app may lean on it.
    if matches!(
        widget.kind,
        WidgetKind::MultiSelect { .. } | WidgetKind::DateRange
    ) {
        widget
            .accepts(&widget.default)
            .map_err(|reason| ManifestError::Input {
                input: spec.name.clone(),
                reason: format!("its default: {reason}"),
            })?;
    }
    Ok(widget)
}

/// What a cell produces, as far as compile time can tell.
///
/// `Unknown` is the conservative arm and it is load-bearing. A cell's `from` may name a cell
/// declared *later* in the file — the graph resolves every name at once — and that cell's
/// schema is not known while this one compiles. A checker that guessed there would reject
/// apps that work. So nothing downstream of an `Unknown` is checked before the app runs, and
/// all of it is still checked while it does, by the same code.
#[derive(Clone, Debug)]
enum Produces {
    /// A table whose columns are known here.
    Frame(Vec<(String, ColumnType)>),
    /// One value, of a known type — an input's default, or a pipeline ending in `scalar` or
    /// `count`.
    Scalar(Ty),
    /// The values picked in a `multi_select`: a list of text, which only `in` reads.
    Picks,
    /// The two days of a `date_range`, which only `between` reads.
    Range,
    /// Not knowable before the app runs.
    Unknown,
}

impl Produces {
    /// What it is, as a sentence about a cell ends: "`regions` holds …".
    fn words(&self) -> String {
        match self {
            Produces::Frame(_) => "a table".into(),
            Produces::Scalar(ty) => format!("a {ty}"),
            Produces::Picks => "a list of picked values".into(),
            Produces::Range => "a range of days".into(),
            Produces::Unknown => "a value".into(),
        }
    }
}

/// Whether `op` can read what `param` holds, for a filter on `column`, whose type is known when
/// the table's columns are.
///
/// Refused here because the run time would not say: a list equals nothing and a day equals no
/// number, so the wrong pairing is a table that is empty for no reason the page can give.
fn list_operand(
    cell: &str,
    column: &str,
    of: Option<ColumnType>,
    op: Comparison,
    param: &str,
    holds: Option<&Produces>,
) -> Result<(), ManifestError> {
    let refuse = |reason: String| Err(step_error(cell, "filter", reason));
    let Some(holds) = holds else { return Ok(()) };
    let reads = match (op, holds) {
        (_, Produces::Unknown) => return Ok(()),
        (Comparison::In, Produces::Picks) | (Comparison::Between, Produces::Range) => of,
        (_, Produces::Picks) => {
            return refuse(format!(
                "`{param}` holds a list of picked values, which `op = \"in\"` reads and no other \
                 comparison does; for a SQL cell, filter in a `[[cell]]` with steps and read that"
            ))
        }
        (_, Produces::Range) => {
            return refuse(format!(
                "`{param}` holds a range of days, which `op = \"between\"` reads and no other \
                 comparison does; for a SQL cell, filter in a `[[cell]]` with steps and read that"
            ))
        }
        (Comparison::In, other) => {
            return refuse(format!(
                "`in` reads a `multi_select`, and `{param}` holds {}",
                other.words()
            ))
        }
        (Comparison::Between, other) => {
            return refuse(format!(
                "`between` reads a `date_range`, and `{param}` holds {}",
                other.words()
            ))
        }
        _ => return Ok(()),
    };
    match reads {
        None | Some(ColumnType::Text) => Ok(()),
        Some(other) => refuse(format!(
            "`{param}` holds text, and `{column}` is {other}, so no row would ever match"
        )),
    }
}

fn step_error(cell: &str, step: &'static str, reason: impl Into<String>) -> ManifestError {
    ManifestError::Step {
        cell: cell.to_string(),
        step,
        reason: reason.into(),
    }
}

/// The type of a column that must be there, or the error that names it.
///
/// The same sentence [`dagpane_core::transform`] produces at run time, down to the "did you
/// mean" — through the same [`dagpane_core::expr::nearest`], because a misspelt column is a
/// misspelt column whenever it is caught, and two spellings of that message is how the two
/// drift apart.
fn must_have(
    cell: &str,
    step: &'static str,
    schema: &[(String, ColumnType)],
    name: &str,
) -> Result<ColumnType, ManifestError> {
    if let Some((_, ty)) = schema.iter().find(|(c, _)| c == name) {
        return Ok(*ty);
    }
    let hint = dagpane_core::expr::nearest(name, schema.iter().map(|(c, _)| c.as_str()))
        .map(|n| format!(" — did you mean `{n}`?"))
        .unwrap_or_default();
    Err(step_error(
        cell,
        step,
        format!(
            "no column `{name}`{hint}; the table here has {}",
            if schema.is_empty() {
                "no columns".to_string()
            } else {
                schema
                    .iter()
                    .map(|(c, _)| format!("`{c}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        ),
    ))
}

/// One step, normalised: exactly one verb, TOML literals turned into [`Value`]s, expressions
/// parsed, and every check that does not need a schema already made.
///
/// **This is the type a SQL cell lowers to.** A SQL front end that produced its own kind of
/// step would be a second implementation of every rule below it — the edge binding, the column
/// checks, the schema propagation — and two implementations of those is how they come to
/// disagree. Lowering to the same `Step` a `[[cell.step]]` becomes means a SQL cell is a
/// pipeline somebody did not have to write, and nothing downstream can tell which it was.
#[derive(Clone, Debug)]
pub(crate) enum Step {
    Filter {
        column: String,
        op: Comparison,
        operand: Rhs,
        skip_when: Option<Value>,
    },
    /// A filter whose test is an expression.
    Where(Expr),
    Derive {
        name: String,
        expr: Expr,
    },
    Join {
        with: String,
        spec: Join,
    },
    Select(Vec<String>),
    Sort {
        column: String,
        descending: bool,
    },
    Limit(usize),
    Group(GroupBy),
    Scalar {
        column: String,
        row: usize,
    },
    Count,
}

/// A filter's right-hand side, before input indices exist: a constant, or the name of a cell.
#[derive(Clone, Debug)]
pub(crate) enum Rhs {
    Literal(Value),
    Param(String),
}

/// What a cell's pipeline is: the cell it reads and the steps it runs.
///
/// Two spellings, one result. A `from` with `[[cell.step]]`s is the pipeline written out; a
/// `sql` statement is the same pipeline, lowered. Nothing below this function can tell which
/// was written, which is the property ADR-0005 exists to keep.
fn plan(
    spec: &CellSpec,
    produces: &BTreeMap<String, Produces>,
) -> Result<(String, Vec<Step>), ManifestError> {
    exactly_one(
        &format!("cell `{}`", spec.name),
        &[("from", spec.from.is_some()), ("sql", spec.sql.is_some())],
        "`from`, `sql`",
    )?;

    if let Some(from) = &spec.from {
        let steps = spec
            .step
            .iter()
            .map(|s| normalise(s, &spec.name))
            .collect::<Result<Vec<_>, _>>()?;
        return Ok((from.clone(), steps));
    }

    let sql = spec.sql.as_ref().expect("exactly_one accepted one of them");
    if !spec.step.is_empty() {
        return Err(ManifestError::Sql {
            cell: spec.name.clone(),
            reason: "a SQL cell is the whole pipeline, so it takes no `[[cell.step]]`".to_string(),
            point: String::new(),
        });
    }
    // The schema is consulted for one thing — expanding `select *` — and through the same
    // map every other check reads, so a `*` can never see a schema the checker cannot.
    let schema_of = |name: &str| match produces.get(name) {
        Some(Produces::Frame(s)) => Some(s.clone()),
        _ => None,
    };
    let lowered = crate::sql::lower(sql, &schema_of).map_err(|e| ManifestError::Sql {
        cell: spec.name.clone(),
        reason: e.to_string(),
        point: crate::sql::point_at(sql, e.at()),
    })?;
    Ok((lowered.from, lowered.steps))
}

/// One `[[cell.step]]` as a [`Step`]. Everything here is decided by the step alone — no
/// schema, no other cell — which is why a SQL cell can produce the same thing without it.
fn normalise(spec: &StepSpec, cell: &str) -> Result<Step, ManifestError> {
    // `count` and `text` are flags, so only `= true` selects them. Testing `is_some()` meant
    // `count = false` compiled to a counting step — the manifest said one thing and the app
    // did the other, silently.
    exactly_one(
        &format!("a step of cell `{cell}`"),
        &[
            ("filter", spec.filter.is_some()),
            ("derive", spec.derive.is_some()),
            ("join", spec.join.is_some()),
            ("select", spec.select.is_some()),
            ("sort", spec.sort.is_some()),
            ("limit", spec.limit.is_some()),
            ("group_by", spec.group_by.is_some()),
            ("scalar", spec.scalar.is_some()),
            ("count", spec.count == Some(true)),
        ],
        "`filter`, `derive`, `join`, `select`, `sort`, `limit`, `group_by`, `scalar`, \
         `count = true`",
    )?;

    if let Some(FilterStep::Where(text)) = &spec.filter {
        return Expr::parse(text)
            .map(Step::Where)
            .map_err(|e| step_error(cell, "filter", format!("`{text}`: {e}")));
    }

    if let Some(FilterStep::Compare(f)) = &spec.filter {
        let operand = match (&f.value, &f.param) {
            (Some(v), None) => {
                let at = format!("cell `{cell}`, filter on `{}`", f.column);
                Rhs::Literal(match (v, f.op.takes_a_list()) {
                    (toml::Value::Array(items), true) => {
                        if f.op == Comparison::Between && items.len() != 2 {
                            return Err(step_error(
                                cell,
                                "filter",
                                "`between` takes the two ends of a range: `value = [1, 10]`",
                            ));
                        }
                        Value::List {
                            v: items
                                .iter()
                                .map(|item| literal(item, &at))
                                .collect::<Result<_, _>>()?,
                        }
                    }
                    (_, true) => {
                        return Err(step_error(
                            cell,
                            "filter",
                            "`in` and `between` take a list: `value = [\"north\", \"south\"]`",
                        ))
                    }
                    (one, false) => literal(one, &at)?,
                })
            }
            (None, Some(p)) => Rhs::Param(p.clone()),
            _ => {
                return Err(ManifestError::FilterOperand {
                    cell: cell.to_string(),
                    column: f.column.clone(),
                })
            }
        };
        let skip_when =
            match &f.skip_when {
                Some(toml::Value::Array(none)) if f.op == Comparison::In && none.is_empty() => {
                    Some(Value::List { v: Vec::new() })
                }
                Some(_) if f.op == Comparison::In => {
                    return Err(step_error(
                        cell,
                        "filter",
                        "an `in` is skipped when nothing is picked and at no other value: \
                     `skip_when = []`",
                    ))
                }
                Some(_) if f.op == Comparison::Between => return Err(step_error(
                    cell,
                    "filter",
                    "a `between` takes no `skip_when`: a range open at both ends already keeps \
                     every row",
                )),
                Some(v) => Some(literal(
                    v,
                    &format!("cell `{cell}`, `skip_when` on `{}`", f.column),
                )?),
                None => None,
            };
        return Ok(Step::Filter {
            column: f.column.clone(),
            op: f.op,
            operand,
            skip_when,
        });
    }

    if let Some(d) = &spec.derive {
        let expr = Expr::parse(&d.expr)
            .map_err(|e| step_error(cell, "derive", format!("`{} = {}`: {e}", d.name, d.expr)))?;
        return Ok(Step::Derive {
            name: d.name.clone(),
            expr,
        });
    }

    if let Some(j) = &spec.join {
        let (left_on, right_on) = match (&j.on, &j.left_on, &j.right_on) {
            (Some(on), None, None) => (on.list(), on.list()),
            (None, Some(l), Some(r)) => (l.list(), r.list()),
            _ => {
                return Err(step_error(
                    cell,
                    "join",
                    "a join names its keys with `on` when both sides agree, or with \
                     `left_on` and `right_on` together when they do not",
                ))
            }
        };
        // `semi` and `anti` carry no columns across, so the two fields that describe what is
        // carried have nothing to say there. Ignoring them would let a manifest state
        // something the app does not do.
        if matches!(j.how, How::Semi | How::Anti) {
            for (field, set) in [("multiple", j.multiple), ("suffix", !j.suffix.is_empty())] {
                if set {
                    return Err(step_error(
                        cell,
                        "join",
                        format!(
                            "`{}` adds no columns and no rows, so `{field}` has nothing to \
                             say about it",
                            j.how
                        ),
                    ));
                }
            }
        }
        return Ok(Step::Join {
            with: j.with.clone(),
            spec: Join {
                left_on,
                right_on,
                how: j.how,
                suffix: j.suffix.clone(),
                multiple: j.multiple,
            },
        });
    }

    if let Some(columns) = &spec.select {
        return Ok(Step::Select(columns.clone()));
    }
    if let Some(sort) = &spec.sort {
        return Ok(Step::Sort {
            column: sort.column.clone(),
            descending: sort.descending,
        });
    }
    if let Some(n) = spec.limit {
        return Ok(Step::Limit(n));
    }
    if let Some(g) = &spec.group_by {
        let mut aggs = Vec::with_capacity(g.agg.len());
        for a in &g.agg {
            // Not a schema question: `count` reads no column and everything else reads one,
            // whatever the table turns out to hold.
            let column = match (&a.column, a.agg) {
                (_, Agg::Count) => String::new(),
                (Some(c), _) => c.clone(),
                (None, agg) => {
                    return Err(step_error(
                        cell,
                        "group_by",
                        format!("`{agg}` needs a column to aggregate; only `count` reads none"),
                    ))
                }
            };
            aggs.push(AggSpec {
                column,
                agg: a.agg,
                as_name: a.as_name.clone(),
            });
        }
        return Ok(Step::Group(GroupBy {
            by: g.by.clone(),
            aggs,
        }));
    }
    if let Some(sc) = &spec.scalar {
        return Ok(Step::Scalar {
            column: sc.column.clone(),
            row: sc.row,
        });
    }
    Ok(Step::Count)
}

fn compile_cell(
    cell: &str,
    from: &str,
    plan: &[Step],
    declared: &BTreeSet<String>,
    produces: &BTreeMap<String, Produces>,
) -> Result<(Pipeline, Vec<String>, Produces), ManifestError> {
    // Input 0 is the table this cell reads. Parameters follow, in first-use order, so a
    // compiled index is stable and a reader of `dagpane graph` sees them in the order the
    // steps mention them.
    let mut inputs: Vec<String> = vec![from.to_string()];
    let mut steps: Vec<StepOp> = Vec::with_capacity(plan.len());
    let mut terminated = false;

    // The schema as it stands at the step about to be compiled. Every check below is
    // conditional on this being `Frame`, which is what keeps a checker that cannot see far
    // enough from inventing an error.
    let mut here = produces.get(from).cloned().unwrap_or(Produces::Unknown);

    // An expression's edges, and the types they have. The `$` tokens the lexer found are the only
    // place they come from, resolved exactly the way a filter's `param` is, so a misspelt edge is
    // the same error wherever it is written.
    //
    // The types are `None` when one of them is not knowable here: such a parameter would bind as
    // "no such parameter", which is a false error about a correct app, so the whole expression
    // waits for the run time.
    type Edges = (Vec<(String, usize)>, Option<Vec<Ty>>);
    let edges = |inputs: &mut Vec<String>,
                 step: &'static str,
                 quoted: &str,
                 expr: &Expr|
     -> Result<Edges, ManifestError> {
        let mut params = Vec::new();
        let mut types: Vec<Option<Ty>> = Vec::new();
        for param in expr.params() {
            let at = bind_param(inputs, declared, cell, &param)?;
            types.push(match produces.get(&param) {
                Some(Produces::Scalar(ty)) => Some(*ty),
                Some(Produces::Frame(_)) => {
                    return Err(step_error(
                        cell,
                        step,
                        format!(
                            "{quoted}: `${param}` is a table, and an expression reads one row's \
                             values at a time"
                        ),
                    ))
                }
                Some(list @ (Produces::Picks | Produces::Range)) => {
                    return Err(step_error(
                        cell,
                        step,
                        format!(
                            "{quoted}: `${param}` holds {}, which a comparison reads \
                             (`filter = {{ column = \"…\", op = \"{}\", param = \"{param}\" }}`) and \
                             an expression does not",
                            list.words(),
                            if matches!(list, Produces::Picks) {
                                "in"
                            } else {
                                "between"
                            },
                        ),
                    ))
                }
                _ => None,
            });
            params.push((param, at));
        }
        Ok((params, types.into_iter().collect()))
    };

    for step in plan {
        if terminated {
            return Err(ManifestError::StepAfterScalar {
                cell: cell.to_string(),
            });
        }
        // Only a *step* needs a table. A cell with none is an alias and may alias anything;
        // one with a step is reshaping something, and a slider is not something to reshape.
        // `terminated` above is what makes this reachable only from `from`: the two steps
        // that turn a pipeline into a scalar also end it.
        if let Produces::Scalar(_) | Produces::Picks | Produces::Range = &here {
            return Err(ManifestError::NotATable {
                cell: cell.to_string(),
                from: from.to_string(),
                found: here.words(),
            });
        }

        // The schema at this step, when there is one.
        let schema: Option<Vec<(String, ColumnType)>> = match &here {
            Produces::Frame(s) => Some(s.clone()),
            _ => None,
        };

        match step {
            Step::Filter {
                column,
                op,
                operand,
                skip_when,
            } => {
                // The control before the column: a name nothing declares is an edge to nowhere.
                let value = match operand {
                    Rhs::Literal(v) => Operand::Literal(v.clone()),
                    Rhs::Param(p) => Operand::Param(bind_param(&mut inputs, declared, cell, p)?),
                };
                let of = match &schema {
                    Some(schema) => Some(must_have(cell, "filter", schema, column)?),
                    None => None,
                };
                if let Rhs::Param(p) = operand {
                    list_operand(cell, column, of, *op, p, produces.get(p))?;
                }
                steps.push(StepOp::Filter {
                    column: column.clone(),
                    op: *op,
                    operand: value,
                    skip_when: skip_when.clone(),
                });
            }
            Step::Where(expr) => {
                let quoted = format!("`{}`", expr.text());
                let (params, types) = edges(&mut inputs, "filter", &quoted, expr)?;
                if let Some((schema, types)) = schema.as_ref().zip(types) {
                    let ty = typed(cell, "filter", &quoted, expr, schema, &params, &types)?;
                    if let Some(why) = transform::not_a_condition(ty) {
                        return Err(step_error(cell, "filter", format!("{quoted} {why}")));
                    }
                }
                steps.push(StepOp::Where {
                    expr: expr.clone(),
                    params,
                });
            }
            Step::Derive { name, expr } => {
                let quoted = format!("`{name} = {}`", expr.text());

                let (params, types) = edges(&mut inputs, "derive", &quoted, expr)?;
                let known = schema.as_ref().zip(types);
                let output = match known {
                    Some((schema, types)) => {
                        if schema.iter().any(|(c, _)| c == name) {
                            return Err(step_error(
                                cell,
                                "derive",
                                format!(
                                    "this table already has a column `{name}`; a derived \
                                     column needs a name of its own, because every step after \
                                     this one that names `{name}` would still find the original"
                                ),
                            ));
                        }
                        Some(typed(
                            cell, "derive", &quoted, expr, schema, &params, &types,
                        )?)
                    }
                    None => None,
                };

                here = match (schema, output) {
                    (Some(mut schema), Some(ty)) => {
                        schema.push((name.clone(), ty));
                        Produces::Frame(schema)
                    }
                    _ => Produces::Unknown,
                };
                steps.push(StepOp::Derive {
                    name: name.clone(),
                    expr: expr.clone(),
                    params,
                });
            }
            Step::Join { with, spec } => {
                let at = bind_param(&mut inputs, declared, cell, with)?;
                let right_schema = match produces.get(with) {
                    Some(Produces::Frame(s)) => Some(s.clone()),
                    Some(Produces::Scalar(ty)) => {
                        return Err(step_error(
                            cell,
                            "join",
                            format!("`{with}` is {ty}; a join matches two tables"),
                        ))
                    }
                    Some(list @ (Produces::Picks | Produces::Range)) => {
                        return Err(step_error(
                            cell,
                            "join",
                            format!("`{with}` is {}; a join matches two tables", list.words()),
                        ))
                    }
                    _ => None,
                };
                here = match (&schema, &right_schema) {
                    // The same `join_schema` the transform calls, so a join `dagpane check`
                    // passes is one the run time will accept, and the schema threaded on from
                    // here is the one it will actually produce.
                    (Some(left), Some(right)) => {
                        Produces::Frame(transform::join_schema(left, right, spec).map_err(|e| {
                            step_error(cell, "join", format!("joining with `{with}`: {e}"))
                        })?)
                    }
                    // A filter's output schema is its input's, whatever is on the other side —
                    // so an unseeable right-hand table costs the key check and nothing else.
                    (Some(left), None) if matches!(spec.how, How::Semi | How::Anti) => {
                        Produces::Frame(left.clone())
                    }
                    _ => Produces::Unknown,
                };
                steps.push(StepOp::Join {
                    at,
                    spec: spec.clone(),
                });
            }
            Step::Select(columns) => {
                if let Some(schema) = &schema {
                    let mut picked = Vec::with_capacity(columns.len());
                    for name in columns {
                        picked.push((name.clone(), must_have(cell, "select", schema, name)?));
                    }
                    here = Produces::Frame(picked);
                }
                steps.push(StepOp::Select(columns.clone()));
            }
            Step::Sort { column, descending } => {
                if let Some(schema) = &schema {
                    must_have(cell, "sort", schema, column)?;
                }
                steps.push(StepOp::Sort {
                    column: column.clone(),
                    descending: *descending,
                });
            }
            Step::Limit(n) => steps.push(StepOp::Limit(*n)),
            Step::Group(group) => {
                if let Some(schema) = &schema {
                    let mut out = Vec::with_capacity(group.by.len() + group.aggs.len());
                    for name in &group.by {
                        out.push((name.clone(), must_have(cell, "group_by", schema, name)?));
                    }
                    for agg in &group.aggs {
                        if agg.agg == Agg::Count {
                            out.push((agg.as_name.clone(), ColumnType::Int));
                            continue;
                        }
                        let input = must_have(cell, "group_by", schema, &agg.column)?;
                        let ty = transform::agg_output_type(input, agg.agg).ok_or_else(|| {
                            step_error(
                                cell,
                                "group_by",
                                format!(
                                    "cannot compute `{}` over a {input} column (`{}`)",
                                    agg.agg, agg.column
                                ),
                            )
                        })?;
                        out.push((agg.as_name.clone(), ty));
                    }
                    here = Produces::Frame(out);
                }
                steps.push(StepOp::Group(group.clone()));
            }
            Step::Scalar { column, row } => {
                here = match &schema {
                    Some(schema) => {
                        Produces::Scalar(Ty::of_column(must_have(cell, "scalar", schema, column)?))
                    }
                    None => Produces::Unknown,
                };
                steps.push(StepOp::Scalar {
                    column: column.clone(),
                    row: *row,
                });
                terminated = true;
            }
            Step::Count => {
                here = Produces::Scalar(Ty::Int);
                steps.push(StepOp::Count);
                terminated = true;
            }
        }
    }

    Ok((Pipeline { steps }, inputs, here))
}

/// The type of `expr` over these columns, or the error `dagpane check` prints for it.
fn typed(
    cell: &str,
    step: &'static str,
    quoted: &str,
    expr: &Expr,
    schema: &[(String, ColumnType)],
    params: &[(String, usize)],
    types: &[Ty],
) -> Result<ColumnType, ManifestError> {
    let mut scope = Scope::new().with_columns(schema.to_vec());
    for ((param, _), ty) in params.iter().zip(types) {
        scope = scope.with_param(param, *ty);
    }
    expr.bind(&scope)
        .map(|program| program.output_type())
        .map_err(|e| step_error(cell, step, format!("{quoted}: {e}")))
}

/// Resolve one `param` — a filter's, or a `$name` inside an expression — to an input index,
/// appending it to the cell's inputs the first time it is seen.
///
/// The one place an edge is made. A name that is not declared *above this cell* is an error
/// rather than an edge that quietly does not exist, which is what makes a misspelt edge
/// impossible instead of merely unlikely: a cell wired to nothing never recomputes, and a
/// cell that never recomputes shows a stale number on a page that looks correct.
fn bind_param(
    inputs: &mut Vec<String>,
    declared: &BTreeSet<String>,
    cell: &str,
    param: &str,
) -> Result<usize, ManifestError> {
    if !declared.contains(param) {
        return Err(ManifestError::UnknownParam {
            cell: cell.to_string(),
            param: param.to_string(),
        });
    }
    Ok(inputs.iter().position(|i| i == param).unwrap_or_else(|| {
        inputs.push(param.to_string());
        inputs.len() - 1
    }))
}

/// A TOML scalar as a dagpane value. Arrays and tables are refused rather than flattened:
/// a filter compares against one thing.
fn literal(v: &toml::Value, at: &str) -> Result<Value, ManifestError> {
    Ok(match v {
        toml::Value::Integer(i) => Value::int(*i),
        toml::Value::Float(f) => Value::float(*f),
        toml::Value::String(s) => Value::text(s.clone()),
        toml::Value::Boolean(b) => Value::bool(*b),
        other => {
            return Err(ManifestError::UnsupportedLiteral {
                at: at.to_string(),
                found: format!("a {}", other.type_str()),
            })
        }
    })
}

/// Whether a click on `pane` can set `input`: the pane has marks that each stand for one value,
/// and the control holds a value a mark can be.
fn clickable(pane: &Pane, input: &str, widgets: &[Widget]) -> Result<(), String> {
    match &pane.kind {
        PaneKind::Bar { .. } => {}
        PaneKind::Chart { chart } if chart.kind.marks_stand_for_x() => {}
        PaneKind::Chart { chart } => {
            return Err(format!(
                "`on_click` needs marks that each stand for one value of `x`, and those of a `{}` \
                 do not",
                chart.kind.word()
            ))
        }
        _ => return Err("`on_click` is for a `bar` or a `chart` pane".into()),
    }
    let Some(widget) = widgets.iter().find(|w| w.cell == input) else {
        let near = dagpane_core::expr::nearest(input, widgets.iter().map(|w| w.cell.as_str()))
            .map(|n| format!(" — did you mean `{n}`?"))
            .unwrap_or_default();
        return Err(format!(
            "`on_click` sets `{input}`, which is not an input{near}"
        ));
    };
    match widget.kind {
        WidgetKind::Select { .. }
        | WidgetKind::MultiSelect { .. }
        | WidgetKind::DateRange
        | WidgetKind::Text { .. } => Ok(()),
        WidgetKind::Slider { .. } | WidgetKind::Number { .. } | WidgetKind::Checkbox => {
            Err(format!(
                "`on_click` sets `{input}`, and a click gives a name or a day: that takes a \
                 `select`, a `multi_select`, a `date_range` or a `text`"
            ))
        }
    }
}

fn compile_pane(spec: &PaneSpec) -> Result<Pane, ManifestError> {
    let id = spec.id.clone().unwrap_or_else(|| spec.cell.clone());
    exactly_one(
        &format!("pane `{id}`"),
        &[
            ("text", spec.text == Some(true)),
            ("metric", spec.metric.is_some()),
            ("table", spec.table.is_some()),
            ("bar", spec.bar.is_some()),
            ("line", spec.line.is_some()),
            ("chart", spec.chart.is_some()),
            ("custom", spec.custom.is_some()),
        ],
        "`text = true`, `metric`, `table`, `bar`, `line`, `chart`, `custom`",
    )?;

    let kind = if let Some(m) = &spec.metric {
        // TOML has `nan` and `inf`; a target is something a number can reach.
        if m.target.is_some_and(|t| !t.is_finite()) {
            return Err(ManifestError::Parse(format!(
                "pane over `{}`: a metric's `target` must be a finite number",
                spec.cell
            )));
        }
        PaneKind::Metric {
            label: m.label.clone(),
            decimals: m.decimals,
            prefix: m.prefix.clone(),
            suffix: m.suffix.clone(),
            format: m.format,
            change: m.change.unwrap_or(true),
            better: m.better,
            target: m.target,
        }
    } else if let Some(t) = &spec.table {
        if t.browse && t.max_rows == 0 {
            return Err(ManifestError::Pane {
                pane: id,
                reason: "`browse` turns pages of `max_rows`, and a page of none is no page".into(),
            });
        }
        PaneKind::Table {
            max_rows: t.max_rows,
            browse: t.browse,
            columns: t.columns.clone(),
        }
    } else if let Some(b) = &spec.bar {
        PaneKind::Bar {
            label_column: b.label_column.clone(),
            value_column: b.value_column.clone(),
        }
    } else if let Some(l) = &spec.line {
        PaneKind::Line {
            x_column: l.x_column.clone(),
            y_column: l.y_column.clone(),
        }
    } else if let Some(c) = &spec.custom {
        PaneKind::Custom {
            renderer: c.renderer.clone(),
            columns: c.columns.clone(),
            max_rows: c.max_rows,
            options: c.options.clone(),
        }
    } else if let Some(chart) = &spec.chart {
        PaneKind::Chart {
            chart: Box::new(chart.clone()),
        }
    } else {
        PaneKind::Text
    };

    Ok(Pane {
        id,
        cell: spec.cell.clone(),
        title: spec.title.clone(),
        // Filled in once the graph exists: see `compile_with`.
        sources: Vec::new(),
        // An empty `layout = {}` is no layout, so the frame stays byte-identical.
        layout: spec.layout.clone().filter(|l| !l.is_empty()),
        on_click: spec.on_click.clone(),
        kind,
    })
}
