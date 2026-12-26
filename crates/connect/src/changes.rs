//! A feed of row changes, read as the rows it leaves.
//!
//! Change-data-capture tools do not write tables, they write what happened to one: a row for
//! every insert, update and delete. [`ChangesSource`] wraps the source that reads such a feed and
//! hands the app the table as it stands — for each key, the row of its latest change, unless that
//! was a delete.
//!
//! ```text
//!   op  source.lsn  before.id  after.id  after.city          id  city
//!   r           10                    1  Oslo                 1  Bergen
//!   c           11                    2  Paris      ──────>
//!   u           12                    1  Bergen
//!   d           13          2
//! ```
//!
//! **A pure function of the rows read.** Nothing is remembered between two reads: the same feed
//! folds to the same rows in any process, and a feed that lost its oldest changes loses the rows
//! only those described. So the feed is the whole of it — its initial snapshot and every change
//! since — and compacting one is its writer's job.
//!
//! # Which change is the latest
//!
//! The one greatest by `order_by`, compared left to right, each column by its type; on a tie, or
//! with no `order_by`, the one read later. Three kinds of text are compared as what they write,
//! because comparing them as text would be quietly wrong — `9` after `10`: a column whose every
//! value is a whole number, one whose every value is a Postgres log position (`16/B374D848`), and
//! one whose every value is a time in UTC (`2026-01-31T09:00:00.5Z`).
//!
//! A **seed** row — the initial snapshot a tool takes before it follows changes — is older than
//! every change whatever its version says, since a tool may stamp the snapshot with the time or
//! the position it was taken at.
//!
//! # What this does not do
//!
//! Merge partial rows. A change must carry the whole row: a column a tool left out, or stood a
//! placeholder in for (Debezium's `__debezium_unavailable_value`, for a large Postgres value an
//! update did not touch), reaches the app as it was written. What a feed costs to read is its own
//! size too, not its result's: a reader's limits on rows and bytes hold the feed.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::hash_map::RandomState;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::hash::{BuildHasher, Hash, Hasher};
use std::path::Path;
use std::sync::Arc;

use dagpane_core::frame::{ColumnHint, Frame, FrameBuilder};
use dagpane_core::{ColumnType, Value};

use crate::error::SourceError;
use crate::text::shown;
use crate::version::Version;
use crate::{Loaded, Source, Upstream};

/// The most of a feed's columns a message lists.
const SHOWN_COLUMNS: usize = 12;

/// How a feed says what happened, as it is written down. [`Changes::fold`] checks it.
///
/// Column names come in two kinds. `key` names columns of the **result**; `order_by`, `op` and
/// `deleted` name columns of the **feed**, as its reader names them — a nested field by its path,
/// `source.lsn`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// A tool whose feeds are known, in place of spelling out the rest: `debezium-postgres`,
    /// `debezium-mysql` or `dms`. Anything set beside it wins over what it says.
    pub preset: Option<String>,
    /// The columns that identify a row. Required.
    pub key: Vec<String>,
    /// The feed's columns that version a change, the most significant first. `None` is not the
    /// same as an empty list beside a preset, whose own order an empty list turns off.
    pub order_by: Option<Vec<String>>,
    /// The feed's column that names the operation.
    pub op: Option<String>,
    /// The operations that insert a row. An insert and an update are folded alike — each is the
    /// row as it now is — and giving either list, an empty one too, makes any operation not named
    /// an error.
    pub insert: Option<Vec<String>>,
    /// The operations that update a row.
    pub update: Option<Vec<String>>,
    /// The operations that delete one.
    pub delete: Option<Vec<String>>,
    /// The operations that are no change to a row, passed over.
    pub skip: Option<Vec<String>>,
    /// The feed's column that marks a row as deleted, instead of `op`.
    pub deleted: Option<String>,
    /// The part of a change that is the row: `after`, for the columns under `after.`.
    pub row: Option<String>,
    /// The part of a change a delete's key is in when `row` has none: `before`. An update with
    /// another key there than in `row` is a change of key, and the row it was is gone.
    pub key_from: Option<String>,
}

/// What a preset fills in.
struct Preset {
    name: &'static str,
    op: &'static str,
    insert: &'static [&'static str],
    update: &'static [&'static str],
    delete: &'static [&'static str],
    skip: &'static [&'static str],
    row: Option<&'static str>,
    key_from: Option<&'static str>,
    /// `None` for a tool whose feed has no such column of its own, so that it must be named.
    order_by: Option<&'static [&'static str]>,
    seed: Seed,
    /// The operation that empties the table.
    truncate: Option<&'static str>,
}

/// How a feed marks the rows of its initial snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seed {
    /// It does not, or not that this knows.
    Unmarked,
    /// With this operation.
    Op(&'static str),
    /// With no operation at all.
    NullOp,
}

const DEBEZIUM_POSTGRES: Preset = Preset {
    name: "debezium-postgres",
    op: "op",
    insert: &["c"],
    update: &["u"],
    delete: &["d"],
    skip: &["m"],
    row: Some("after"),
    key_from: Some("before"),
    order_by: Some(&["source.lsn"]),
    seed: Seed::Op("r"),
    truncate: Some("t"),
};

const PRESETS: [Preset; 3] = [
    DEBEZIUM_POSTGRES,
    Preset {
        name: "debezium-mysql",
        order_by: Some(&["source.file", "source.pos", "source.row"]),
        ..DEBEZIUM_POSTGRES
    },
    Preset {
        name: "dms",
        op: "Op",
        insert: &["I"],
        update: &["U"],
        delete: &["D"],
        skip: &[],
        row: None,
        key_from: None,
        order_by: None,
        seed: Seed::NullOp,
        truncate: None,
    },
];

impl Changes {
    /// The fold this describes.
    ///
    /// # Errors
    ///
    /// A sentence naming the setting, for one that is missing, contradicts another, or would do
    /// nothing.
    pub fn fold(&self) -> Result<Fold, String> {
        let preset = match &self.preset {
            None => None,
            Some(name) => Some(
                PRESETS
                    .iter()
                    .find(|preset| preset.name == name)
                    .ok_or_else(|| {
                        format!(
                            "`preset = {name:?}` is not one dagpane has; it has {}",
                            PRESETS
                                .iter()
                                .map(|p| format!("`{}`", p.name))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    })?,
            ),
        };

        let given = |list: &Option<Vec<String>>| list.clone().unwrap_or_default();
        named("key", &self.key)?;
        named("order_by", &given(&self.order_by))?;
        for (field, name) in [
            ("op", &self.op),
            ("deleted", &self.deleted),
            ("row", &self.row),
            ("key_from", &self.key_from),
        ] {
            if name.as_deref().is_some_and(str::is_empty) {
                return Err(format!("`{field}` is empty; leave it out instead"));
            }
        }
        if self.key.is_empty() {
            return Err(
                "`key` names the columns that identify a row, and there is none: without one \
                 no change can be matched to the row it changes"
                    .to_string(),
            );
        }

        let mark = self.mark(preset)?;
        let order_by = match (&self.order_by, preset) {
            (Some(columns), Some(preset)) if columns.is_empty() && preset.order_by.is_none() => {
                return Err(unordered(preset.name))
            }
            (Some(columns), _) => columns.clone(),
            (None, Some(preset)) => owned(preset.order_by.ok_or_else(|| unordered(preset.name))?),
            (None, None) => Vec::new(),
        };
        let part = |given: &Option<String>, preset: Option<&str>| {
            given.as_deref().or(preset).map(|part| format!("{part}."))
        };
        let row = part(&self.row, preset.and_then(|p| p.row));
        let key_from = part(&self.key_from, preset.and_then(|p| p.key_from));
        if key_from.is_some() && mark == Mark::None {
            return Err(
                "`key_from` is where a delete's key is read, and with neither `op` nor \
                 `deleted` nothing is a delete"
                    .to_string(),
            );
        }
        if key_from.is_some() && key_from == row {
            return Err(
                "`key_from` and `row` are the same part of a change; `key_from` is for a delete \
                 whose key is somewhere else, and is left out when it is not"
                    .to_string(),
            );
        }
        Ok(Fold {
            key: self.key.clone(),
            order_by,
            mark,
            row,
            key_from,
        })
    }

    /// How this feed marks what happened.
    fn mark(&self, preset: Option<&Preset>) -> Result<Mark, String> {
        let lists = [
            ("insert", &self.insert),
            ("update", &self.update),
            ("delete", &self.delete),
            ("skip", &self.skip),
        ];
        if let Some(deleted) = &self.deleted {
            if self.op.is_some() {
                return Err(
                    "`op` and `deleted` are two ways to say what was deleted; name the one the \
                     feed has"
                        .to_string(),
                );
            }
            if let Some(preset) = preset {
                return Err(format!(
                    "`deleted` cannot be set beside `preset = \"{}\"`, whose feed says what was \
                     deleted in `{}`; leave one of them out",
                    preset.name, preset.op
                ));
            }
            if let Some((field, _)) = lists.iter().find(|(_, list)| list.is_some()) {
                return Err(format!(
                    "`{field}` lists values of the `op` column, and this feed is marked by \
                     `deleted`"
                ));
            }
            return Ok(Mark::Deleted(deleted.clone()));
        }
        let Some(column) = self.op.as_deref().or(preset.map(|p| p.op)) else {
            return match lists.iter().find(|(_, list)| list.is_some()) {
                Some((field, _)) => Err(format!(
                    "`{field}` lists values of the `op` column, and no `op` names one"
                )),
                None => Ok(Mark::None),
            };
        };

        let values = |given: &Option<Vec<String>>, preset: Option<&[&str]>| match given {
            Some(values) => values.clone(),
            None => owned(preset.unwrap_or_default()),
        };
        let insert = values(&self.insert, preset.map(|p| p.insert));
        let update = values(&self.update, preset.map(|p| p.update));
        let delete = values(&self.delete, preset.map(|p| p.delete));
        let skip = values(&self.skip, preset.map(|p| p.skip));
        let lists = [
            ("insert", &insert),
            ("update", &update),
            ("delete", &delete),
            ("skip", &skip),
        ];
        if lists.iter().all(|(_, values)| values.is_empty()) {
            return Err(format!(
                "`op` names `{column}`, and nothing says which of its values is a delete; list \
                 them as `delete = [\"…\"]`"
            ));
        }
        for (i, (field, values)) in lists.iter().enumerate() {
            for (at, value) in values.iter().enumerate() {
                if values[..at].contains(value) {
                    return Err(format!("`{field}` lists `{value}` twice"));
                }
                if let Some((other, _)) = lists[..i].iter().find(|(_, had)| had.contains(value)) {
                    return Err(format!(
                        "`{value}` is in both `{other}` and `{field}`, and an operation is one \
                         thing"
                    ));
                }
            }
        }
        // Given, and not only not empty: an empty list beside a preset turns off what the preset
        // says, and an operation it turned off is not then an upsert like any other.
        let closed = self.insert.is_some()
            || self.update.is_some()
            || !insert.is_empty()
            || !update.is_empty();
        Ok(Mark::Op(Ops {
            column: column.to_string(),
            upsert: insert.into_iter().chain(update).collect(),
            closed,
            delete,
            skip,
            seed: preset.map_or(Seed::Unmarked, |p| p.seed),
            truncate: preset.and_then(|p| p.truncate),
        }))
    }
}

fn owned(names: &[&str]) -> Vec<String> {
    names.iter().map(ToString::to_string).collect()
}

/// A list of columns names none of them twice, and none of them nothing.
fn named(field: &str, columns: &[String]) -> Result<(), String> {
    for (i, column) in columns.iter().enumerate() {
        if column.is_empty() {
            return Err(format!("`{field}` names a column with an empty name"));
        }
        if columns[..i].contains(column) {
            return Err(format!("`{field}` names `{column}` twice"));
        }
    }
    Ok(())
}

fn unordered(preset: &str) -> String {
    format!(
        "`preset = \"{preset}\"` needs an `order_by`: the files of its full load are named \
         `LOAD…` and are listed after the files of the changes that followed, so the order they \
         are read in is not the order things happened; name the column that says, such as the one \
         the S3 endpoint's `TimestampColumnName` adds"
    )
}

/// A checked fold: which columns of a feed say what, and what they say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fold {
    key: Vec<String>,
    order_by: Vec<String>,
    mark: Mark,
    /// The part of a change that is the row, with its dot: `after.`.
    row: Option<String>,
    /// The part a delete's key may be in, with its dot.
    key_from: Option<String>,
}

/// How a feed marks what happened to a row.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Mark {
    /// It does not: every row is its key's row as of then.
    None,
    Op(Ops),
    /// In this column, for a delete.
    Deleted(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Ops {
    column: String,
    upsert: Vec<String>,
    /// Whether an operation nobody listed is refused, rather than taken for an upsert.
    closed: bool,
    delete: Vec<String>,
    skip: Vec<String>,
    seed: Seed,
    truncate: Option<&'static str>,
}

impl Ops {
    /// Two operations that a column of this type has one value for, as `01` and `1` are when a
    /// reader made numbers of them: a row that has it says one thing, and nothing says which.
    fn run_together(&self, ty: ColumnType) -> Option<(&str, &str)> {
        let value = |listed: &str| match ty {
            ColumnType::Int => listed.parse().ok().map(|v| Value::Int { v }),
            ColumnType::Float => listed.parse().ok().map(|v| Value::Float { v }),
            ColumnType::Bool => [true, false]
                .map(|v| Value::Bool { v })
                .into_iter()
                .find(|value| writes(listed, value)),
            ColumnType::Text => None,
        };
        let lists = [&self.upsert, &self.delete, &self.skip];
        for (i, list) in lists.iter().enumerate() {
            for one in *list {
                let Some(value) = value(one) else { continue };
                let mut others = lists[i + 1..].iter().copied().flatten();
                if let Some(other) = others.find(|other| writes(other, &value)) {
                    return Some((one, other));
                }
            }
        }
        None
    }
}

/// What one row of a feed is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Seed,
    Upsert,
    Delete,
    Skip,
}

impl Fold {
    /// The columns of the result that identify a row.
    pub fn key(&self) -> &[String] {
        &self.key
    }

    /// The feed's column that says what happened.
    pub fn marker(&self) -> Option<&str> {
        match &self.mark {
            Mark::None => None,
            Mark::Op(ops) => Some(&ops.column),
            Mark::Deleted(column) => Some(column),
        }
    }

    /// The feed's column the result does not have: [`Fold::marker`], when the row is the change
    /// itself rather than a part of it.
    pub fn left_out(&self) -> Option<&str> {
        self.marker().filter(|_| self.row.is_none())
    }

    /// What the feed calls the column the result calls `name`.
    pub fn in_feed(&self, name: &str) -> String {
        format!("{}{name}", self.row.as_deref().unwrap_or_default())
    }

    /// Every column of the feed this fold reads for itself: a reader told which columns to read
    /// must be told these.
    pub fn needs(&self) -> Vec<String> {
        let mut needs: Vec<String> = self
            .marker()
            .map(str::to_string)
            .into_iter()
            .chain(self.order_by.iter().cloned())
            .chain(self.key.iter().map(|name| self.in_feed(name)))
            .collect();
        if let Some(part) = &self.key_from {
            needs.extend(self.key.iter().map(|name| format!("{part}{name}")));
        }
        let mut seen = HashSet::new();
        needs.retain(|name| seen.insert(name.clone()));
        needs
    }

    /// The feed's columns, for a result declared to have these: each under the name the feed
    /// gives it, and then what the fold needs beside them. What a reader is told to read, and to
    /// read as what — a key declared `text` is text on both sides of a change, and the operation
    /// is the text it was written as.
    ///
    /// A column that only orders has no declared type, and is given one no reader treats
    /// specially, so that it is read as whatever it is.
    pub fn feed_columns(&self, declared: &[(String, ColumnType)]) -> Vec<(String, ColumnType)> {
        let mut columns: Vec<(String, ColumnType)> = declared
            .iter()
            .map(|(name, ty)| (self.in_feed(name), *ty))
            .collect();
        for name in self.needs() {
            if columns.iter().any(|(have, _)| *have == name) {
                continue;
            }
            let ty = if self.marker() == Some(&name) {
                ColumnType::Text
            } else {
                self.key_from
                    .as_deref()
                    .and_then(|part| name.strip_prefix(part))
                    .and_then(|key| declared.iter().find(|(have, _)| have == key))
                    .map_or(ColumnType::Int, |(_, ty)| *ty)
            };
            columns.push((name, ty));
        }
        columns
    }
}

/// Where in a feed everything a fold reads is.
struct Places {
    /// The result's columns: where each is in the feed, its name and its type. `None` for a
    /// column the feed does not have, which is only ever so when no row of it stands.
    out: Vec<(Option<usize>, String, ColumnType)>,
    marker: Option<usize>,
    order_by: Vec<Option<usize>>,
    /// Each key column, in the row and in the part a delete's key may be in.
    key: [Vec<Option<usize>>; 2],
}

/// Which part of a change a key was read from: an index into [`Places::key`].
const ROW: usize = 0;
const KEY_FROM: usize = 1;

/// One cell of a key. A whole number is one value whether its column is `int` or `float`, since
/// the two sides of a change are two columns and a reader may type them differently.
#[derive(PartialEq, Eq, Hash)]
enum Cell<'a> {
    Int(i64),
    Float(u64),
    Bool(bool),
    Text(Cow<'a, str>),
}

/// From here on a float is not one whole number but several: 2^53, which 2^53 + 1 is read as.
const RUNS_TOGETHER: f64 = 9_007_199_254_740_992.0;

/// Whether this cell is a float too large to say which number was written. A reader that decides
/// types from the values makes a float of twenty digits, and of the next number the same float:
/// two keys would be one row, and two versions a tie.
fn runs_together(feed: &dyn Frame, ty: ColumnType, row: usize, col: usize) -> bool {
    ty == ColumnType::Float
        && matches!(feed.value_at(row, col), Value::Float { v } if v.is_finite() && v.abs() >= RUNS_TOGETHER)
}

fn cell(feed: &dyn Frame, row: usize, col: usize) -> Option<Cell<'_>> {
    if let Some(text) = feed.text_at(row, col) {
        return Some(Cell::Text(text));
    }
    match feed.value_at(row, col) {
        Value::Int { v } => Some(Cell::Int(v)),
        Value::Bool { v } => Some(Cell::Bool(v)),
        // Every whole float below 2^63 is exactly an `i64`, so no two of them meet in one.
        Value::Float { v } if v.fract() == 0.0 && v.abs() < 9_223_372_036_854_775_808.0 => {
            Some(Cell::Int(v as i64))
        }
        // One NaN, whichever bits spell it.
        Value::Float { v } if v.is_nan() => Some(Cell::Float(f64::NAN.to_bits())),
        Value::Float { v } => Some(Cell::Float(v.to_bits())),
        _ => None,
    }
}

/// How a column that orders changes is compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reading {
    /// By its type; text by its bytes.
    Typed,
    /// Text whose every value is a whole number, as the number.
    Digits,
    /// Text whose every value is a Postgres log position, as the position.
    Position,
    /// Text whose every value is a time in UTC, as the time.
    Instant,
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// `16/B374D848`: two halves of a 64-bit position, in hexadecimal and without leading zeros —
/// so compared as text, `0/9000000` would come after `0/10000000`.
fn position(text: &str) -> Option<u64> {
    let half = |half: &str| {
        let hex = (1..=8).contains(&half.len()) && half.bytes().all(|b| b.is_ascii_hexdigit());
        hex.then(|| u64::from_str_radix(half, 16).ok()).flatten()
    };
    let (high, low) = text.split_once('/')?;
    Some(half(high)? << 32 | half(low)?)
}

/// `2026-01-31T09:00:00.52Z` without what would put it out of order as text. A fraction is
/// written to as many digits as it needs, and none for a whole second, by Java's and Go's own
/// formatting and so by Debezium's; and `Z` comes after every digit and the point, so that `00Z`
/// would be later than `00.5Z`, and `00.5Z` than `00.52Z`.
fn instant(text: &str) -> Option<&str> {
    let time = text.strip_suffix('Z')?;
    let written = |b: u8| b.is_ascii_digit() || matches!(b, b'-' | b':' | b'.' | b'T' | b' ');
    if !time.bytes().all(written) || !time.contains(':') {
        return None;
    }
    Some(match time.contains('.') {
        true => time.trim_end_matches('0').trim_end_matches('.'),
        false => time,
    })
}

impl Reading {
    /// How `col` is compared, by its values in the rows that are: a seed's version and a skipped
    /// row's are compared with nothing, and say nothing of the rest.
    fn of(feed: &dyn Frame, col: usize, kinds: &[Kind]) -> Reading {
        let mut could = vec![Reading::Digits, Reading::Position, Reading::Instant];
        let mut any = false;
        for (row, kind) in kinds.iter().enumerate() {
            if matches!(kind, Kind::Seed | Kind::Skip) {
                continue;
            }
            if let Some(text) = feed.text_at(row, col) {
                any = true;
                could.retain(|reading| match reading {
                    Reading::Typed => true,
                    Reading::Digits => is_digits(&text),
                    Reading::Position => position(&text).is_some(),
                    Reading::Instant => instant(&text).is_some(),
                });
                if could.is_empty() {
                    break;
                }
            }
        }
        could
            .first()
            .copied()
            .filter(|_| any)
            .unwrap_or(Reading::Typed)
    }

    /// Two versions in one column, neither of them null or NaN.
    fn compare(self, feed: &dyn Frame, col: usize, a: usize, b: usize) -> Ordering {
        if let (Some(a), Some(b)) = (feed.text_at(a, col), feed.text_at(b, col)) {
            return match self {
                Reading::Typed => a.as_ref().cmp(b.as_ref()),
                // Of any length: a position in somebody's log may be past what an `i64` holds.
                Reading::Digits => {
                    let (a, b) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
                    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
                }
                Reading::Position => position(&a).cmp(&position(&b)),
                Reading::Instant => instant(&a).cmp(&instant(&b)),
            };
        }
        match (feed.value_at(a, col), feed.value_at(b, col)) {
            (Value::Int { v: a }, Value::Int { v: b }) => a.cmp(&b),
            (Value::Float { v: a }, Value::Float { v: b }) => {
                a.partial_cmp(&b).unwrap_or(Ordering::Equal)
            }
            (Value::Bool { v: a }, Value::Bool { v: b }) => a.cmp(&b),
            _ => Ordering::Equal,
        }
    }
}

/// One key met in a feed.
struct Group {
    /// The row the key was first seen in, and the part of it it was read from: what a later
    /// key is compared with.
    first: (usize, usize),
    /// The row of its latest change so far, and what that change was.
    latest: usize,
    kind: Kind,
    /// The next group whose key has the same hash.
    next: Option<usize>,
}

/// A source that is a feed of row changes, as the rows it leaves. See the [module](self).
#[derive(Clone, Debug)]
pub struct ChangesSource {
    feed: Arc<dyn Source>,
    fold: Fold,
    /// The result's columns, when they are declared: its shape when the feed shows none.
    declared: Vec<(String, ColumnType)>,
    builder: fn() -> Box<dyn FrameBuilder>,
}

impl ChangesSource {
    /// `feed`, folded. `declared` is the columns the result is declared to have, empty when it
    /// declares none; `builder` makes what the feed itself is held in while it is folded.
    pub fn new(
        feed: Arc<dyn Source>,
        fold: Fold,
        declared: Vec<(String, ColumnType)>,
        builder: fn() -> Box<dyn FrameBuilder>,
    ) -> ChangesSource {
        ChangesSource {
            feed,
            fold,
            declared,
            builder,
        }
    }

    /// A feed that is not the one this was set up for: a column it is told to read is not there.
    fn misconfigured(&self, reason: String) -> SourceError {
        SourceError::Misconfigured {
            source: self.describe(),
            reason: format!("its `changes`: {reason}"),
        }
    }

    /// A row that cannot be folded.
    fn unreadable(&self, reason: String) -> SourceError {
        SourceError::Unreadable {
            source: self.describe(),
            reason: format!("its `changes`: {reason}"),
        }
    }

    /// Find every column the fold reads, in a feed of these.
    fn places(&self, schema: &[(String, ColumnType)]) -> Result<Places, SourceError> {
        let fold = &self.fold;
        let find = |name: &str| schema.iter().position(|(have, _)| have == name);
        let has = || columns(schema);

        let marker = fold.marker().and_then(find);
        let part = |part: Option<&str>| -> Vec<Option<usize>> {
            fold.key
                .iter()
                .map(|name| part.and_then(|part| find(&format!("{part}{name}"))))
                .collect()
        };
        if let (Mark::Op(ops), Some(col)) = (&fold.mark, marker) {
            let (name, ty) = &schema[col];
            if let Some((one, other)) = ops.run_together(*ty) {
                return Err(self.misconfigured(format!(
                    "`{one}` and `{other}` are listed as two operations, and `{name}` was read as \
                     {ty}, where they are one value; list one of them, or declare the source's \
                     columns with `[[source.column]]`, and `{name}` is read as it was written"
                )));
            }
        }
        let key = [
            part(Some(fold.row.as_deref().unwrap_or_default())),
            part(fold.key_from.as_deref()),
        ];
        // A feed with no columns has no rows either — an empty file, whose format has no header
        // to say what its columns would have been — and nothing in it to look for.
        if !schema.is_empty() {
            if let (Some(name), None) = (fold.marker(), marker) {
                // DMS writes no `Op` into a full load unless it is told to, and then every row
                // is one. A column that differs only in case is a setting to correct, not that.
                let optional = matches!(&fold.mark, Mark::Op(ops) if ops.seed == Seed::NullOp)
                    && !schema
                        .iter()
                        .any(|(have, _)| have.eq_ignore_ascii_case(name));
                if !optional {
                    return Err(self.misconfigured(format!(
                        "the feed has no column `{name}`, which says what happened to a row; it \
                         has {}",
                        has()
                    )));
                }
            }
            for (i, name) in fold.key.iter().enumerate() {
                if key[ROW][i].is_none() && key[KEY_FROM][i].is_none() {
                    return Err(self.misconfigured(format!(
                        "the feed has no column `{}`, which `key` names; it has {}",
                        fold.in_feed(name),
                        has()
                    )));
                }
            }
        }

        let mut out: Vec<(Option<usize>, String, ColumnType)> = schema
            .iter()
            .enumerate()
            .filter(|(i, _)| fold.left_out().is_none() || Some(*i) != marker)
            .filter_map(|(i, (name, ty))| {
                let name = name.strip_prefix(fold.row.as_deref().unwrap_or_default())?;
                Some((Some(i), name.to_string(), *ty))
            })
            .collect();
        // A feed of deletes alone shows nothing of what a row looks like.
        if out.is_empty() {
            if self.declared.is_empty() {
                return Err(self.unreadable(format!(
                    "no row of the feed says what a row's columns are; declare them with \
                     `[[source.column]]` (the feed has {})",
                    has()
                )));
            }
            out = self
                .declared
                .iter()
                .map(|(name, ty)| (None, name.clone(), *ty))
                .collect();
        }
        Ok(Places {
            out,
            marker,
            order_by: fold.order_by.iter().map(|name| find(name)).collect(),
            key,
        })
    }

    /// What `row` is. `spare` is where a value that is not text is written to be compared.
    fn kind(
        &self,
        feed: &dyn Frame,
        marker: Option<usize>,
        row: usize,
        spare: &mut String,
    ) -> Result<Kind, SourceError> {
        let ops = match &self.fold.mark {
            Mark::None => return Ok(Kind::Upsert),
            Mark::Deleted(_) => {
                let deleted = marker.is_some_and(|col| is_deleted(feed, row, col));
                return Ok(if deleted { Kind::Delete } else { Kind::Upsert });
            }
            Mark::Op(ops) => ops,
        };
        let text = marker.and_then(|col| feed.text_at(row, col));
        let typed = match (&text, marker) {
            (None, Some(col)) => feed.value_at(row, col),
            _ => Value::Null,
        };
        let op = match &text {
            Some(text) => Some(text.as_ref()),
            None => {
                spare.clear();
                // Writing to a `String` cannot fail.
                let _ = match &typed {
                    Value::Int { v } => write!(spare, "{v}"),
                    Value::Bool { v } => write!(spare, "{v}"),
                    Value::Float { v } => write!(spare, "{v}"),
                    _ => Ok(()),
                };
                (!spare.is_empty()).then_some(spare.as_str())
            }
        };
        let Some(op) = op else {
            return match ops {
                Ops {
                    seed: Seed::NullOp, ..
                } => Ok(Kind::Seed),
                Ops { closed: false, .. } => Ok(Kind::Upsert),
                _ => Err(self.unreadable(format!(
                    "row {} has no value in `{}`, so nothing says what happened to it",
                    row + 1,
                    ops.column
                ))),
            };
        };
        // The lists first: one that names a preset's seed or truncate says what it is here.
        let is = |list: &[String]| {
            list.iter()
                .any(|value| value == op || writes(value, &typed))
        };
        if is(&ops.upsert) {
            Ok(Kind::Upsert)
        } else if is(&ops.delete) {
            Ok(Kind::Delete)
        } else if is(&ops.skip) {
            Ok(Kind::Skip)
        } else if matches!(ops.seed, Seed::Op(seed) if seed == op) {
            Ok(Kind::Seed)
        } else if ops.truncate == Some(op) {
            Err(self.unreadable(format!(
                "row {} is a truncate (`{op}` in `{}`), which empties the table and names no row; \
                 a feed is not read past one — have the connector leave them out \
                 (`skipped.operations`) and snapshot the table again after one",
                row + 1,
                ops.column
            )))
        } else if ops.closed {
            Err(self.unreadable(format!(
                "row {} has `{}` in `{}`, which none of `insert`, `update`, `delete` and `skip` \
                 lists",
                row + 1,
                shown(op),
                ops.column
            )))
        } else {
            Ok(Kind::Upsert)
        }
    }

    /// The part of `row` its key is in, with every column of it there.
    fn key_part(
        &self,
        feed: &dyn Frame,
        places: &Places,
        row: usize,
        kind: Kind,
    ) -> Result<usize, SourceError> {
        let whole = |part: usize| {
            places.key[part]
                .iter()
                .all(|col| col.is_some_and(|col| !feed.is_null(row, col)))
        };
        if whole(ROW) {
            return Ok(ROW);
        }
        if kind == Kind::Delete && self.fold.key_from.is_some() && whole(KEY_FROM) {
            return Ok(KEY_FROM);
        }
        let missing = places.key[ROW]
            .iter()
            .position(|col| col.is_none_or(|col| feed.is_null(row, col)))
            .unwrap_or_default();
        let name = &self.fold.key[missing];
        let elsewhere = match &self.fold.key_from {
            Some(part) if kind == Kind::Delete => format!(" and none in `{part}{name}`"),
            _ => String::new(),
        };
        Err(self.unreadable(format!(
            "row {} has no value in `{}`{elsewhere}, and `key` needs one: nothing else says \
             which row it is about",
            row + 1,
            self.fold.in_feed(name)
        )))
    }

    /// `row` can be placed: it has a version, whole.
    fn versioned(
        &self,
        feed: &dyn Frame,
        schema: &[(String, ColumnType)],
        places: &Places,
        row: usize,
    ) -> Result<(), SourceError> {
        for (col, name) in places.order_by.iter().zip(&self.fold.order_by) {
            let Some(col) = *col else {
                return Err(self.misconfigured(format!(
                    "the feed has no column `{name}`, which `order_by` names; it has {}",
                    columns(schema)
                )));
            };
            let nan = schema[col].1 == ColumnType::Float
                && matches!(feed.value_at(row, col), Value::Float { v } if v.is_nan());
            if nan || feed.is_null(row, col) {
                return Err(self.unreadable(format!(
                    "row {} has {} in `{name}`, which `order_by` names, so nothing says whether \
                     it came before or after another change",
                    row + 1,
                    if nan { "NaN" } else { "no value" }
                )));
            }
            if runs_together(feed, schema[col].1, row, col) {
                return Err(self.rounded(row, name, "order_by"));
            }
        }
        Ok(())
    }

    /// Why `row` cannot be folded by a number in the feed's column `name` that was rounded.
    fn rounded(&self, row: usize, name: &str, setting: &str) -> SourceError {
        let part = self.fold.row.as_deref().unwrap_or_default();
        let part = match (&self.fold.key_from, name.strip_prefix(part)) {
            (Some(from), None) => name.strip_prefix(from.as_str()),
            (_, result) => result,
        };
        // Only a column of the result can be declared.
        let instead = match part {
            Some(result) => format!(
                "declare `{result}` as `text` with `[[source.column]]`, which keeps every digit"
            ),
            None => "name another column that says it".to_string(),
        };
        self.unreadable(format!(
            "row {} has a number in `{name}`, which `{setting}` names, that is too long for the \
             float the column is read as: the next number would be the same one; {instead}",
            row + 1
        ))
    }

    /// The rows of `feed` that stand, in the order their keys were first seen.
    fn standing(
        &self,
        feed: &dyn Frame,
        schema: &[(String, ColumnType)],
        places: &Places,
    ) -> Result<Vec<usize>, SourceError> {
        let mut spare = String::new();
        let kinds = (0..feed.rows())
            .map(|row| self.kind(feed, places.marker, row, &mut spare))
            .collect::<Result<Vec<Kind>, SourceError>>()?;
        let readings: Vec<Reading> = places
            .order_by
            .iter()
            .map(|col| match col {
                Some(col) if schema[*col].1 == ColumnType::Text => Reading::of(feed, *col, &kinds),
                _ => Reading::Typed,
            })
            .collect();
        let as_new = |row: usize, latest: usize| {
            let order = places
                .order_by
                .iter()
                .zip(&readings)
                .filter_map(|(col, reading)| Some(reading.compare(feed, (*col)?, row, latest)))
                .find(|order| order.is_ne());
            order != Some(Ordering::Less)
        };
        // What the part a delete's key is in does not say is as the row has it: a tool may write
        // there only the columns an update changed.
        let key_cell = |(row, part): (usize, usize), i: usize| {
            let read = |part: usize| places.key[part][i].and_then(|c| cell(feed, row, c));
            read(part).or_else(|| (part == KEY_FROM).then(|| read(ROW)).flatten())
        };

        // A key is never copied out of the feed: the map holds its hash, and a group the row
        // to compare with.
        let hashing = RandomState::new();
        let mut heads: HashMap<u64, usize> = HashMap::new();
        let mut groups: Vec<Group> = Vec::new();
        // The columns of a key some key was read from.
        let mut used = [ROW, KEY_FROM].map(|part| vec![false; places.key[part].len()]);
        for (row, &kind) in kinds.iter().enumerate() {
            if kind == Kind::Skip {
                continue;
            }
            if kind != Kind::Seed {
                self.versioned(feed, schema, places, row)?;
            }
            let part = self.key_part(feed, places, row, kind)?;
            // An update that changed the key says so by having the old one where a delete has
            // its own: the row it was is gone, as if deleted by the same change.
            let moved = kind == Kind::Upsert
                && (0..self.fold.key.len())
                    .any(|i| key_cell((row, KEY_FROM), i) != key_cell((row, ROW), i));
            let left = moved.then_some((KEY_FROM, Kind::Delete));
            for (part, kind) in left.into_iter().chain([(part, kind)]) {
                for (col, used) in places.key[part].iter().zip(&mut used[part]) {
                    let Some(col) = col.filter(|col| !feed.is_null(row, *col)) else {
                        continue;
                    };
                    if runs_together(feed, schema[col].1, row, col) {
                        return Err(self.rounded(row, &schema[col].0, "key"));
                    }
                    *used = true;
                }
                let at = (row, part);
                let mut hasher = hashing.build_hasher();
                for i in 0..self.fold.key.len() {
                    key_cell(at, i).hash(&mut hasher);
                }
                let head = heads.entry(hasher.finish()).or_insert(groups.len());
                let mut met = (*head < groups.len()).then_some(*head);
                while let Some(i) = met {
                    let same = (0..self.fold.key.len())
                        .all(|k| key_cell(at, k) == key_cell(groups[i].first, k));
                    if same {
                        break;
                    }
                    met = groups[i].next;
                }
                match met {
                    Some(i) => {
                        let group = &mut groups[i];
                        let newer = match (kind, group.kind) {
                            (Kind::Seed, Kind::Seed) => true,
                            (Kind::Seed, _) => false,
                            (_, Kind::Seed) => true,
                            _ => as_new(row, group.latest),
                        };
                        if newer {
                            group.latest = row;
                            group.kind = kind;
                        }
                    }
                    None => {
                        // Put behind the head of its chain; a group that is its own head has
                        // none.
                        let (head, new) = (*head, groups.len());
                        let next = groups.get_mut(head).and_then(|head| head.next.replace(new));
                        groups.push(Group {
                            first: at,
                            latest: row,
                            kind,
                            next,
                        });
                    }
                }
            }
        }

        self.one_type_a_key(schema, places, &used)?;
        Ok(groups
            .iter()
            .filter(|group| group.kind != Kind::Delete)
            .map(|group| group.latest)
            .collect())
    }

    /// A key read from both parts of a change is of one type in both. A reader that decides types
    /// from the values can call one `text` and the other `int`, and then no delete would find
    /// the row it deletes — which shows as rows that should be gone, and as nothing else.
    fn one_type_a_key(
        &self,
        schema: &[(String, ColumnType)],
        places: &Places,
        used: &[Vec<bool>; 2],
    ) -> Result<(), SourceError> {
        let numeric = |ty| matches!(ty, ColumnType::Int | ColumnType::Float);
        for (i, name) in self.fold.key.iter().enumerate() {
            if !(used[ROW][i] && used[KEY_FROM][i]) {
                continue;
            }
            let (Some(row), Some(from)) = (places.key[ROW][i], places.key[KEY_FROM][i]) else {
                continue;
            };
            let (row, from) = (&schema[row], &schema[from]);
            if row.1 != from.1 && !(numeric(row.1) && numeric(from.1)) {
                return Err(self.unreadable(format!(
                    "`{}` is {} and `{}` is {}, so a delete would never match the row it deletes; \
                     declare `{name}` with `[[source.column]]`, which reads both as one type",
                    row.0, row.1, from.0, from.1
                )));
            }
        }
        Ok(())
    }

    /// Fold `feed` into `into`.
    fn folded(
        &self,
        feed: &dyn Frame,
        mut into: Box<dyn FrameBuilder>,
    ) -> Result<Arc<dyn Frame>, SourceError> {
        let schema = feed.schema();
        let places = self.places(&schema)?;
        let standing = self.standing(feed, &schema, &places)?;

        let begun: Vec<usize> = places
            .out
            .iter()
            .map(|(col, name, ty)| {
                let distinct = match col {
                    Some(col) if *ty == ColumnType::Text => distinct(feed, *col, &standing),
                    _ => None,
                };
                let hint = ColumnHint {
                    rows: Some(standing.len()),
                    distinct,
                    bytes: None,
                };
                into.begin_column(name, *ty, hint)
            })
            .collect();
        for ((col, _, ty), to) in places.out.iter().zip(begun) {
            // A column the feed does not have is one of a result with no rows.
            let Some(col) = *col else { continue };
            for &row in &standing {
                match ty {
                    ColumnType::Int => into.push_int(to, feed.value_at(row, col).as_int()),
                    ColumnType::Float => into.push_float(to, feed.value_at(row, col).as_float()),
                    ColumnType::Bool => into.push_bool(to, feed.value_at(row, col).as_bool()),
                    ColumnType::Text => into.push_text(to, feed.text_at(row, col).as_deref()),
                }
            }
        }
        Ok(into.finish())
    }
}

/// Whether `listed`, an operation as a manifest writes it, is a way of writing `value`. A reader
/// that decides types from the values makes numbers of `01` and `03`, and booleans of `True` and
/// `False`: a delete listed as the feed writes it would be taken for an operation nobody listed.
fn writes(listed: &str, value: &Value) -> bool {
    match value {
        Value::Int { v } => listed.parse() == Ok(*v),
        Value::Float { v } => listed.parse() == Ok(*v),
        Value::Bool { v } => listed.eq_ignore_ascii_case(if *v { "true" } else { "false" }),
        _ => false,
    }
}

/// Whether the column that marks a deleted row marks this one: anything but a null and the ways
/// of writing *no*. A flag is written as many things — a Postgres export writes `f`, a warehouse
/// `N` — and reading one of them as *deleted* would empty the table.
fn is_deleted(feed: &dyn Frame, row: usize, col: usize) -> bool {
    if let Some(text) = feed.text_at(row, col) {
        let text = text.trim();
        return !["", "0", "false", "f", "no", "n"]
            .iter()
            .any(|no| text.eq_ignore_ascii_case(no));
    }
    match feed.value_at(row, col) {
        Value::Bool { v } => v,
        Value::Int { v } => v != 0,
        Value::Float { v } => v != 0.0,
        _ => false,
    }
}

/// How many different values `rows` hold in a text column, while that is few enough for a backend
/// to act on.
fn distinct(feed: &dyn Frame, col: usize, rows: &[usize]) -> Option<usize> {
    let mut seen = HashSet::new();
    for &row in rows {
        if let Some(text) = feed.text_at(row, col) {
            seen.insert(text);
            if seen.len() > crate::shape::DISTINCT_CAP {
                return None;
            }
        }
    }
    Some(seen.len())
}

/// The feed's columns, for a message about one it does not have.
fn columns(schema: &[(String, ColumnType)]) -> String {
    if schema.is_empty() {
        return "none".to_string();
    }
    let mut names: Vec<String> = schema
        .iter()
        .take(SHOWN_COLUMNS)
        .map(|(name, _)| format!("`{}`", shown(name)))
        .collect();
    if schema.len() > SHOWN_COLUMNS {
        names.push(format!("and {} more", schema.len() - SHOWN_COLUMNS));
    }
    names.join(", ")
}

impl Source for ChangesSource {
    fn describe(&self) -> String {
        self.feed.describe()
    }

    fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
        let places = self.places(&self.feed.schema()?)?;
        Ok(places
            .out
            .into_iter()
            .map(|(_, name, ty)| (name, ty))
            .collect())
    }

    fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
        Ok(self.load_labelled(into)?.frame)
    }

    fn load_labelled(&self, into: Box<dyn FrameBuilder>) -> Result<Loaded, SourceError> {
        let feed = self.feed.load_labelled((self.builder)())?;
        Ok(Loaded {
            frame: self.folded(&*feed.frame, into)?,
            label: feed.label,
        })
    }

    /// The feed's: the fold is the same function of the same rows, so rows that did not change
    /// fold to rows that did not.
    fn version(&self) -> Result<Version, SourceError> {
        self.feed.version()
    }

    fn at_path(&self, path: &Path) -> Option<Arc<dyn Source>> {
        Some(Arc::new(ChangesSource {
            feed: self.feed.at_path(path)?,
            ..self.clone()
        }))
    }

    fn held_bytes(&self) -> u64 {
        self.feed.held_bytes()
    }

    fn upstream(&self) -> Option<Upstream> {
        self.feed.upstream()
    }

    fn is_copy(&self) -> bool {
        self.feed.is_copy()
    }
}

#[cfg(test)]
mod tests {
    use dagpane_core::frame::TableBuilder;
    use dagpane_core::{Column, Table};

    use super::*;
    use crate::file::FileFormat;
    use crate::{BytesSource, Label};

    fn table() -> Box<dyn FrameBuilder> {
        Box::new(TableBuilder::new())
    }

    fn strings(names: &[&str]) -> Vec<String> {
        owned(names)
    }

    fn listed(names: &[&str]) -> Option<Vec<String>> {
        Some(owned(names))
    }

    fn debezium() -> Changes {
        Changes {
            preset: Some("debezium-postgres".into()),
            key: strings(&["id"]),
            ..Changes::default()
        }
    }

    fn dms() -> Changes {
        Changes {
            preset: Some("dms".into()),
            key: strings(&["id"]),
            order_by: listed(&["ts"]),
            ..Changes::default()
        }
    }

    /// `text`, a CSV feed, folded as `changes` says: the source.
    fn csv(changes: &Changes, text: &str) -> ChangesSource {
        ChangesSource::new(
            Arc::new(BytesSource::new("feed.csv", FileFormat::Csv, text)),
            changes.fold().unwrap(),
            Vec::new(),
            table,
        )
    }

    /// A feed whose columns are these, whatever a reader would have made of them.
    #[derive(Debug)]
    struct Held(Table);

    impl Source for Held {
        fn describe(&self) -> String {
            "a held feed".into()
        }
        fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
            Ok(self.0.schema())
        }
        fn load(&self, _: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
            Ok(Arc::new(self.0.clone()))
        }
        fn load_labelled(&self, into: Box<dyn FrameBuilder>) -> Result<Loaded, SourceError> {
            Ok(Loaded {
                frame: self.load(into)?,
                label: Some(Label {
                    table: Some("orders".into()),
                    ..Label::default()
                }),
            })
        }
        fn version(&self) -> Result<Version, SourceError> {
            Ok(Version::unknowable())
        }
        fn held_bytes(&self) -> u64 {
            7
        }
        fn upstream(&self) -> Option<Upstream> {
            Some(Upstream {
                read_unix_ms: Some(1),
                checked_unix_ms: Some(2),
                failing: None,
            })
        }
        fn is_copy(&self) -> bool {
            true
        }
    }

    #[test]
    fn what_the_feed_keeps_between_reads_is_what_the_fold_of_it_does() {
        let changes = Changes {
            key: vec!["id".into()],
            ..Changes::default()
        };
        let source = held(&changes, vec![Column::int("id", vec![Some(1)])]);
        assert_eq!(source.held_bytes(), 7);
    }

    #[test]
    fn a_feed_that_is_a_copy_folds_to_rows_that_are_one() {
        let changes = Changes {
            key: vec!["id".into()],
            ..Changes::default()
        };
        let source = held(&changes, vec![Column::int("id", vec![Some(1)])]);
        assert!(source.is_copy());
        assert_eq!(source.upstream().unwrap().checked_unix_ms, Some(2));
        let source = csv(&changes, "id\n1\n");
        assert!(!source.is_copy());
        assert_eq!(source.upstream(), None);
    }

    fn held(changes: &Changes, columns: Vec<Column>) -> ChangesSource {
        ChangesSource::new(
            Arc::new(Held(Table::new(columns).unwrap())),
            changes.fold().unwrap(),
            Vec::new(),
            table,
        )
    }

    fn texts(name: &str, values: &[Option<&str>]) -> Column {
        Column::text(name, values.iter().map(|v| v.map(str::to_string)).collect())
    }

    /// The rows of a frame, a line each: `1|Oslo`, a null as `-`.
    fn lines(frame: &dyn Frame) -> Vec<String> {
        (0..frame.rows())
            .map(|row| {
                (0..frame.schema().len())
                    .map(|col| match frame.value_at(row, col) {
                        Value::Null => "-".to_string(),
                        Value::Int { v } => v.to_string(),
                        Value::Float { v } => format!("{v:?}"),
                        Value::Bool { v } => v.to_string(),
                        Value::Text { v } => v,
                        other => panic!("not a cell: {other:?}"),
                    })
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect()
    }

    /// What it folds to — and that `schema` said the same columns `load` then had.
    fn rows(source: &ChangesSource) -> Vec<String> {
        let frame = source.load(table()).unwrap();
        assert_eq!(source.schema().unwrap(), frame.schema());
        lines(&*frame)
    }

    fn refused(source: &ChangesSource) -> String {
        let error = source.load(table()).unwrap_err();
        assert!(!error.is_retryable(), "{error:?}");
        error.to_string()
    }

    #[test]
    fn a_debezium_feed_is_the_table_as_it_stands() {
        let feed = csv(
            &debezium(),
            "op,source.lsn,before.id,before.city,after.id,after.city\n\
             r,10,,,1,Oslo\n\
             r,10,,,2,Rome\n\
             c,11,,,3,Paris\n\
             u,12,1,Oslo,1,Bergen\n\
             d,13,3,Paris,,\n\
             m,14,,,,\n",
        );
        assert_eq!(rows(&feed), ["1|Bergen", "2|Rome"]);
        assert_eq!(
            feed.schema().unwrap(),
            [
                ("id".to_string(), ColumnType::Int),
                ("city".to_string(), ColumnType::Text)
            ]
        );
    }

    #[test]
    fn the_greatest_version_wins_however_the_feed_was_shuffled() {
        let changes = [
            "r,5,,1,a",
            "c,20,,2,b",
            "u,21,,2,c",
            "u,30,,1,d",
            "d,31,2,,",
            "c,40,,2,e",
        ];
        // Every rotation, and every rotation backwards. The order of the result is the feed's,
        // and what is in it is not.
        for turn in 0..changes.len() {
            let mut turned = changes.to_vec();
            turned.rotate_left(turn);
            for backwards in [false, true] {
                if backwards {
                    turned.reverse();
                }
                let text = format!(
                    "op,source.lsn,before.id,after.id,after.v\n{}\n",
                    turned.join("\n")
                );
                let mut got = rows(&csv(&debezium(), &text));
                got.sort();
                assert_eq!(got, ["1|d", "2|e"], "{text}");
            }
        }
    }

    #[test]
    fn a_seed_is_older_than_every_change_and_the_later_of_two_seeds_stands() {
        // The snapshot stamped later than the changes it is older than, and read after them.
        let feed = csv(
            &debezium(),
            "op,source.lsn,before.id,after.id,after.v\n\
             u,20,,1,changed\n\
             d,21,2,,\n\
             r,99,,1,seed\n\
             r,99,,2,seed\n\
             r,99,,3,first\n\
             r,,,3,second\n",
        );
        assert_eq!(rows(&feed), ["1|changed", "3|second"]);
    }

    #[test]
    fn rows_come_out_in_the_order_their_keys_were_first_seen() {
        let feed = csv(
            &debezium(),
            "op,source.lsn,before.id,after.id,after.v\n\
             c,1,,9,a\nm,2,,,\nc,3,,4,b\nd,4,9,,\nc,5,,7,c\nc,6,,9,d\nu,7,,4,e\n",
        );
        assert_eq!(rows(&feed), ["9|d", "4|e", "7|c"]);
    }

    #[test]
    fn a_change_of_key_is_a_delete_of_one_and_an_insert_of_the_other() {
        // One transaction, one version, as Debezium writes it.
        let feed = csv(
            &debezium(),
            "op,source.lsn,before.id,after.id,after.v\nc,1,,1,a\nd,2,1,,\nc,2,,8,a\n",
        );
        assert_eq!(rows(&feed), ["8|a"]);
    }

    /// What an update that changes the key looks like from a tool that writes it as one change,
    /// or from any tool when `key` is not the key the tool knows.
    #[test]
    fn an_update_that_changes_the_key_leaves_no_row_under_the_old_one() {
        let feed = csv(
            &debezium(),
            "op,source.lsn,before.id,after.id,after.v\n\
             u,2,1,9,b\nc,1,,1,a\nu,3,9,9,c\nc,1,,2,z\nu,4,2,1,y\n",
        );
        assert_eq!(rows(&feed), ["1|y", "9|c"], "whatever the order read");
        // Only what changed, of a key of two columns.
        let partial = Changes {
            key: strings(&["a", "b"]),
            ..debezium()
        };
        let feed = csv(
            &partial,
            "op,source.lsn,before.a,before.b,after.a,after.b\n\
             c,1,,,1,x\nc,2,,,2,x\nu,3,1,,5,x\nu,4,,x,2,y\n",
        );
        assert_eq!(rows(&feed), ["5|x", "2|y"]);
        // The one that never changed is empty, so it is `text` beside the row's `int`.
        let feed = csv(
            &partial,
            "op,source.lsn,before.a,before.b,after.a,after.b\nc,1,,,1,7\nu,2,1,,5,7\n",
        );
        assert_eq!(rows(&feed), ["5|7"]);
    }

    #[test]
    fn on_a_tie_the_later_read_change_stands() {
        let feed = csv(
            &debezium(),
            "op,source.lsn,before.id,after.id,after.v\nc,1,,1,a\nu,7,,1,b\nu,7,,1,c\n\
             c,1,,2,a\nu,7,,2,b\nd,7,2,,\n",
        );
        assert_eq!(rows(&feed), ["1|c"]);
    }

    #[test]
    fn versions_are_compared_left_to_right_and_each_by_its_type() {
        let mysql = Changes {
            preset: Some("debezium-mysql".into()),
            ..debezium()
        };
        let feed = csv(
            &mysql,
            "op,source.file,source.pos,source.row,before.id,after.id,after.v\n\
             u,bin.000002,4,0,,1,newest\n\
             u,bin.000001,1000,0,,1,older\n\
             u,bin.000001,900,1,,2,older\n\
             u,bin.000001,1000,0,,2,newer\n\
             u,bin.000001,1000,1,,2,newest\n",
        );
        assert_eq!(rows(&feed), ["1|newest", "2|newest"]);
    }

    #[test]
    fn text_that_writes_a_number_or_a_log_position_is_compared_as_one() {
        let change = Changes {
            key: strings(&["id"]),
            order_by: listed(&["at"]),
            ..Changes::default()
        };
        let newest = |older: &str, newer: &str| {
            for (first, second, stands) in [(older, newer, "b"), (newer, older, "a")] {
                let feed = held(
                    &change,
                    vec![
                        texts("id", &[Some("k"), Some("k")]),
                        texts("at", &[Some(first), Some(second)]),
                        texts("v", &[Some("a"), Some("b")]),
                    ],
                );
                let got = rows(&feed);
                assert!(got[0].ends_with(stands), "{older} then {newer}: {got:?}");
            }
        };
        newest("9", "10");
        newest("0099", "100");
        // Past what an `i64` holds.
        newest("9999999999999999999", "10000000000000000000");
        newest("0/9000000", "0/10000000");
        newest("0/9FFFFFF", "0/A000000");
        newest("F/FFFFFFFF", "10/0");
        newest("2026-12-09", "2026-12-10");
        // One value that is neither makes the column text.
        newest("10", "9x");
        newest("1/zz", "1/zzz");
    }

    /// As Debezium, Go and Java write a time: as many digits of a second as it needs.
    #[test]
    fn a_time_in_utc_is_compared_as_the_time_however_its_fraction_is_written() {
        let latest = Changes {
            key: strings(&["id"]),
            order_by: listed(&["at"]),
            ..Changes::default()
        };
        let at = |time: &str| format!("2026-01-31T09:00:{time}Z");
        for (older, newer) in [
            ("00", "00.5"),
            ("00.5", "00.52"),
            ("00.52", "00.520001"),
            ("00.999999999", "01"),
            ("09.5", "10"),
        ] {
            for (first, second) in [(older, newer), (newer, older)] {
                let feed = format!("id,at\n1,{}\n1,{}\n", at(first), at(second));
                assert_eq!(rows(&csv(&latest, &feed)), [format!("1|{}", at(newer))]);
            }
        }
        // One time written two ways is a tie, which the later read wins.
        let tie = "id,at\n1,2026-01-31T09:00:00.50Z\n1,2026-01-31T09:00:00.5Z\n";
        assert_eq!(rows(&csv(&latest, tie)), ["1|2026-01-31T09:00:00.5Z"]);
        // One value that is no time in UTC, and the column is text.
        let mixed = "id,at\n1,2026-01-31T09:00:00Z\n1,2026-01-31T09:00:00.5Z\n2,Zz\n";
        assert_eq!(
            rows(&csv(&latest, mixed)),
            ["1|2026-01-31T09:00:00Z", "2|Zz"]
        );
    }

    #[test]
    fn how_versions_are_compared_is_decided_by_the_rows_that_are_compared() {
        // `10` is after `9` whatever a seed's version, or a skipped row's, is written as.
        let feed = csv(
            &debezium(),
            "op,source.lsn,before.id,after.id,after.v\n\
             r,none,,1,seed\nu,10,,1,new\nu,9,,1,old\nm,-,,,\n",
        );
        assert_eq!(rows(&feed), ["1|new"]);
    }

    #[test]
    fn a_version_can_be_any_type() {
        let change = Changes {
            key: strings(&["id"]),
            order_by: listed(&["at"]),
            ..Changes::default()
        };
        let ids = || Column::int("id", vec![Some(1), Some(1)]);
        for at in [
            Column::int("at", vec![Some(10), Some(9)]),
            Column::float("at", vec![Some(10.5), Some(-9.0)]),
            Column::bool("at", vec![Some(true), Some(false)]),
            texts("at", &[Some("b"), Some("a")]),
        ] {
            let feed = held(
                &change,
                vec![ids(), at, texts("v", &[Some("stands"), Some("older")])],
            );
            assert!(rows(&feed)[0].ends_with("|stands"));
        }
        let feed = held(
            &change,
            vec![ids(), Column::float("at", vec![Some(1.0), Some(f64::NAN)])],
        );
        let said = refused(&feed);
        assert!(said.contains("row 2 has NaN in `at`"), "{said}");
    }

    #[test]
    fn a_change_without_its_version_is_refused_by_row() {
        let feed = csv(
            &debezium(),
            "op,source.lsn,before.id,after.id,after.v\nr,,,1,a\nu,,,1,b\n",
        );
        let said = refused(&feed);
        assert!(
            said.contains("row 2 has no value in `source.lsn`"),
            "{said}"
        );
        assert!(said.contains("feed.csv"), "names the source: {said}");
    }

    #[test]
    fn a_column_the_version_is_in_is_needed_only_by_a_change() {
        // A full load that has not yet been followed by a change.
        let feed = csv(&dms(), "id,v\n1,a\n2,b\n1,c\n");
        assert_eq!(rows(&feed), ["1|c", "2|b"]);

        let said = refused(&csv(&dms(), "Op,id,v\n,1,a\nI,2,b\n"));
        assert!(said.contains("no column `ts`"), "{said}");
        assert!(said.contains("`Op`, `id`, `v`"), "{said}");
    }

    #[test]
    fn a_dms_feed_reads_its_load_file_after_its_changes_and_still_folds() {
        // As listed: the change files, then `LOAD00000001`.
        let feed = csv(
            &dms(),
            "Op,ts,id,city\n\
             U,2026-12-20 10:00:01,1,Bergen\n\
             D,2026-12-20 10:00:02,2,Rome\n\
             I,2026-12-20 10:00:03,3,Paris\n\
             ,2026-12-21 00:00:00,1,Oslo\n\
             ,2026-12-21 00:00:00,2,Rome\n\
             ,2026-12-21 00:00:00,4,Bern\n",
        );
        assert_eq!(
            rows(&feed),
            [
                "2026-12-20 10:00:01|1|Bergen",
                "2026-12-20 10:00:03|3|Paris",
                "2026-12-21 00:00:00|4|Bern"
            ]
        );
    }

    #[test]
    fn a_marker_that_differs_only_in_case_is_not_taken_for_a_full_load() {
        let said = refused(&csv(&dms(), "op,ts,id\nD,1,1\n"));
        assert!(said.contains("no column `Op`"), "{said}");
        assert!(said.contains("`op`"), "{said}");
    }

    #[test]
    fn keys_are_every_type_and_composite() {
        let two = Changes {
            key: strings(&["a", "b"]),
            ..Changes::default()
        };
        let v = || texts("v", &[Some("1"), Some("2"), Some("3"), Some("4")]);
        let pairs: Vec<(Column, Column, &[&str])> = vec![
            (
                texts("a", &[Some("x"), Some("xy"), Some("x"), Some("x")]),
                // `x`,`yz` and `xy`,`z` are two keys: they are never run together.
                texts("b", &[Some("yz"), Some("z"), Some("yz"), Some("z")]),
                &["x|yz|3", "xy|z|2", "x|z|4"],
            ),
            (
                Column::int("a", vec![Some(1), Some(1), Some(2), Some(1)]),
                Column::bool("b", vec![Some(true), Some(false), Some(true), Some(true)]),
                &["1|true|4", "1|false|2", "2|true|3"],
            ),
            (
                Column::float(
                    "a",
                    vec![Some(0.0), Some(-0.0), Some(f64::NAN), Some(-f64::NAN)],
                ),
                Column::float("b", vec![Some(1.5), Some(1.5), Some(1e-300), Some(1e-300)]),
                &["-0.0|1.5|2", "NaN|1e-300|4"],
            ),
        ];
        for (a, b, stands) in pairs {
            assert_eq!(rows(&held(&two, vec![a, b, v()])), stands);
        }
    }

    #[test]
    fn a_whole_float_finds_the_int_it_was_written_as() {
        // A column with a null in it, from a reader with no nullable integer.
        let feed = held(
            &debezium(),
            vec![
                texts("op", &[Some("c"), Some("c"), Some("d")]),
                Column::int("source.lsn", vec![Some(1), Some(2), Some(3)]),
                Column::int("before.id", vec![None, None, Some(7)]),
                Column::float("after.id", vec![Some(7.0), Some(8.0), None]),
            ],
        );
        assert_eq!(rows(&feed), ["8.0"]);
    }

    #[test]
    fn a_key_read_as_two_types_is_refused_rather_than_never_matched() {
        let feed = csv(
            &debezium(),
            "op,source.lsn,before.id,after.id\nc,1,,A7\nc,2,,12\nd,3,12,\n",
        );
        let said = refused(&feed);
        assert!(
            said.contains("`after.id` is text and `before.id` is int"),
            "{said}"
        );
        assert!(said.contains("declare `id`"), "{said}");
    }

    /// `9007199254740993` and twenty digits are what a CSV reader makes floats of, beside a float
    /// and alone: two numbers read as one would be one row fewer, or the older of two changes.
    #[test]
    fn a_number_a_float_would_round_is_refused_as_a_key_and_as_a_version() {
        let flat = Changes {
            key: strings(&["id"]),
            ..Changes::default()
        };
        for text in [
            "id,v\n12345678901234567890,a\n12345678901234567891,b\n",
            "id,v\n0.5,a\n9007199254740993,b\n9007199254740992,c\n",
        ] {
            let why = refused(&csv(&flat, text));
            assert!(why.contains("in `id`, which `key` names"), "{why}");
            assert!(why.contains("declare `id` as `text`"), "{why}");
        }
        let versioned = "Op,ts,id,v\n\
             U,20240101123456780000000000000000006,1,new\n\
             U,20240101123456780000000000000000005,1,old\n";
        let why = refused(&csv(&dms(), versioned));
        assert!(why.contains("in `ts`, which `order_by` names"), "{why}");
        // Declared as it says, every digit counts.
        let declared = ["ts", "v"].map(|name| (name.to_string(), ColumnType::Text));
        let text: Vec<String> = declared.iter().map(|(name, _)| name.clone()).collect();
        let feed = BytesSource::new("feed.csv", FileFormat::Csv, versioned).with_text_columns(text);
        let source = ChangesSource::new(Arc::new(feed), dms().fold().unwrap(), Vec::new(), table);
        assert_eq!(rows(&source), ["20240101123456780000000000000000006|1|new"]);
        // One that is no column of the result cannot be declared, and is not said to be.
        let why = refused(&csv(
            &debezium(),
            "op,source.lsn,before.id,after.id\nc,99999999999999999999,,1\n",
        ));
        assert!(why.contains("name another column"), "{why}");
        // A delete's key, by the name the rows have it under.
        let why = refused(&csv(
            &debezium(),
            "op,source.lsn,before.id,after.id\nd,1,99999999999999999999,\n",
        ));
        assert!(why.contains("declare `id` as `text`"), "{why}");
        // The largest a float tells apart is told apart.
        let largest = "id,v\n0.5,a\n9007199254740991,b\n9007199254740990,c\n";
        assert_eq!(rows(&csv(&flat, largest)).len(), 3);
    }

    #[test]
    fn a_key_with_a_null_in_it_is_refused_by_row_and_column() {
        let two = Changes {
            key: strings(&["id", "line"]),
            ..debezium()
        };
        let said = refused(&csv(
            &two,
            "op,source.lsn,before.id,before.line,after.id,after.line\n\
             c,1,,,1,1\nc,2,,,1,\n",
        ));
        assert!(
            said.contains("row 2 has no value in `after.line`"),
            "{said}"
        );
        assert!(
            !said.contains("before"),
            "only a delete looks there: {said}"
        );

        let said = refused(&csv(
            &two,
            "op,source.lsn,before.id,before.line,after.id,after.line\nd,1,1,,,\n",
        ));
        assert!(
            said.contains("row 1 has no value in `after.id` and none in `before.id`"),
            "{said}"
        );
    }

    #[test]
    fn a_feed_of_nothing_but_deletes_is_a_table_with_no_rows() {
        let source = csv(
            &debezium(),
            "op,source.lsn,before.id,after.id,after.v\nd,1,1,,\nd,2,2,,\n",
        );
        assert_eq!(rows(&source), [""; 0]);
        assert_eq!(source.schema().unwrap().len(), 2);

        // From a reader of nested records, where every `after` is null: one column of nothing,
        // and none under it.
        let feed = vec![
            texts("op", &[Some("d")]),
            Column::int("source.lsn", vec![Some(1)]),
            Column::int("before.id", vec![Some(1)]),
            texts("after", &[None]),
        ];
        let bare = held(&debezium(), feed.clone());
        for said in [refused(&bare), bare.schema().unwrap_err().to_string()] {
            assert!(said.contains("`[[source.column]]`"), "{said}");
        }
        let declared = vec![
            ("id".to_string(), ColumnType::Int),
            ("v".to_string(), ColumnType::Text),
        ];
        let shaped = ChangesSource {
            declared: declared.clone(),
            ..held(&debezium(), feed)
        };
        assert_eq!(rows(&shaped), [""; 0]);
        assert_eq!(shaped.schema().unwrap(), declared);
    }

    #[test]
    fn a_scalar_beside_the_nested_columns_is_not_part_of_the_row() {
        let feed = held(
            &debezium(),
            vec![
                texts("op", &[Some("c"), Some("d")]),
                Column::int("source.lsn", vec![Some(1), Some(2)]),
                texts("after", &[None, None]),
                Column::int("after.id", vec![Some(1), None]),
                texts("after.at.city", &[Some("Oslo"), None]),
                Column::int("afterwards", vec![Some(5), Some(5)]),
                Column::int("before.id", vec![None, Some(3)]),
            ],
        );
        assert_eq!(rows(&feed), ["1|Oslo"]);
        assert_eq!(feed.schema().unwrap()[1].0, "at.city");
    }

    #[test]
    fn a_row_can_be_any_depth_down() {
        let feed = csv(
            &Changes {
                row: Some("payload.after".into()),
                key_from: Some("payload.before".into()),
                op: Some("payload.op".into()),
                order_by: listed(&["payload.source.lsn"]),
                ..debezium()
            },
            "payload.op,payload.source.lsn,payload.before.id,payload.after.id,payload.after.v\n\
             c,1,,1,a\nc,2,,2,b\nd,3,1,,\n",
        );
        assert_eq!(rows(&feed), ["2|b"]);
    }

    #[test]
    fn a_marked_delete_is_anything_but_a_way_of_writing_no() {
        let changes = Changes {
            key: strings(&["id"]),
            deleted: Some("gone".into()),
            ..Changes::default()
        };
        for (gone, stands) in [
            (texts("gone", &[None]), true),
            (texts("gone", &[Some("false")]), true),
            (texts("gone", &[Some("FALSE")]), true),
            (texts("gone", &[Some("f")]), true),
            (texts("gone", &[Some("N")]), true),
            (texts("gone", &[Some("0")]), true),
            (texts("gone", &[Some("")]), true),
            (Column::bool("gone", vec![Some(false)]), true),
            (Column::int("gone", vec![Some(0)]), true),
            (Column::float("gone", vec![Some(0.0)]), true),
            (texts("gone", &[Some("true")]), false),
            (texts("gone", &[Some("2026-12-22T00:00:00Z")]), false),
            (texts("gone", &[Some("Y")]), false),
            (Column::bool("gone", vec![Some(true)]), false),
            (Column::int("gone", vec![Some(1)]), false),
        ] {
            let shown = format!("{gone:?}");
            let feed = held(&changes, vec![Column::int("id", vec![Some(1)]), gone]);
            assert_eq!(rows(&feed), vec!["1"; usize::from(stands)], "{shown}");
        }
    }

    #[test]
    fn with_neither_a_feed_is_the_latest_row_of_each_key() {
        let latest = Changes {
            key: strings(&["id"]),
            order_by: listed(&["at"]),
            ..Changes::default()
        };
        let text = "id,at,v\n1,5,new\n2,1,only\n1,4,old\n";
        assert_eq!(rows(&csv(&latest, text)), ["1|5|new", "2|1|only"]);
        // With no version either, the order they were read in is.
        let read = Changes {
            order_by: None,
            ..latest
        };
        assert_eq!(rows(&csv(&read, text)), ["1|4|old", "2|1|only"]);
    }

    #[test]
    fn an_operation_nobody_listed_is_an_upsert_until_the_upserts_are_listed() {
        let open = Changes {
            key: strings(&["id"]),
            op: Some("kind".into()),
            delete: listed(&["3"]),
            skip: listed(&["9"]),
            ..Changes::default()
        };
        // Numbers, compared as the text the manifest lists them in.
        let text = "kind,id,v\n1,1,a\n2,1,b\n1,2,c\n3,2,c\n9,4,x\n,5,d\n";
        assert_eq!(rows(&csv(&open, text)), ["1|b", "5|d"]);

        let closed = Changes {
            insert: listed(&["1"]),
            ..open
        };
        let said = refused(&csv(&closed, text));
        assert!(said.contains("row 2 has `2` in `kind`"), "{said}");
        let said = refused(&csv(&closed, "kind,id,v\n1,1,a\n,2,b\n"));
        assert!(said.contains("row 2 has no value in `kind`"), "{said}");
    }

    #[test]
    fn an_operation_a_reader_made_a_number_or_a_boolean_of_is_still_the_one_listed() {
        for (feed, delete) in [
            ("code,id\n01,1\n01,2\n03,1\n", "03"),
            ("code,id\n1.0,1\n1.0,2\n3.0,1\n", "3.0"),
            ("code,id\nFalse,1\nFalse,2\nTrue,1\n", "True"),
        ] {
            let open = Changes {
                key: strings(&["id"]),
                op: Some("code".into()),
                delete: listed(&[delete]),
                ..Changes::default()
            };
            assert_eq!(rows(&csv(&open, feed)), ["2"], "{delete}");
        }
    }

    #[test]
    fn a_list_of_no_operations_is_one_somebody_gave_all_the_same() {
        // A preset's inserts and updates turned off: neither is a row to keep, listed or not.
        let none = Changes {
            insert: listed(&[]),
            update: listed(&[]),
            ..debezium()
        };
        for op in ["c", "u"] {
            let text = format!("op,source.lsn,before.id,after.id\nr,1,,1\n{op},2,,2\n");
            let said = refused(&csv(&none, &text));
            assert!(
                said.contains(&format!("row 2 has `{op}` in `op`")),
                "{said}"
            );
        }
        let text = "op,source.lsn,before.id,after.id\nr,1,,1\nr,1,,2\nd,2,1,\n";
        assert_eq!(rows(&csv(&none, text)), ["2"]);

        // The same with no preset, and with one of the two.
        let changes = Changes {
            key: strings(&["id"]),
            op: Some("kind".into()),
            delete: listed(&["gone"]),
            update: listed(&[]),
            ..Changes::default()
        };
        let said = refused(&csv(&changes, "kind,id\nnew,1\n"));
        assert!(said.contains("row 1 has `new` in `kind`"), "{said}");
    }

    #[test]
    fn two_operations_a_reader_makes_one_value_of_are_refused() {
        for (feed, insert, delete) in [
            ("code,id\n01,1\n01,2\n1,1\n", "01", "1"),
            ("code,id\n1.0,1\n1.0,2\n1,1\n", "1.0", "1"),
            ("code,id\nTrue,1\nTrue,2\ntrue,1\n", "True", "true"),
        ] {
            let changes = Changes {
                key: strings(&["id"]),
                op: Some("code".into()),
                insert: listed(&[insert]),
                delete: listed(&[delete]),
                ..Changes::default()
            };
            let source = csv(&changes, feed);
            let said = refused(&source);
            assert!(
                said.contains(&format!("`{insert}` and `{delete}`"))
                    && said.contains("`[[source.column]]`"),
                "{said}"
            );
            assert_eq!(source.schema().unwrap_err().to_string(), said);
            // Read as they were written, they are two.
            let text = BytesSource::new("feed.csv", FileFormat::Csv, feed)
                .with_text_columns(["code".to_string()]);
            let fold = changes.fold().unwrap();
            let source = ChangesSource::new(Arc::new(text), fold, Vec::new(), table);
            assert_eq!(rows(&source), ["2"], "{insert} and {delete}");
            // And two ways to write one operation are no contradiction.
            let changes = Changes {
                insert: None,
                delete: listed(&[insert, delete]),
                ..changes
            };
            assert!(rows(&csv(&changes, feed)).is_empty(), "{insert}, {delete}");
        }
    }

    #[test]
    fn a_truncate_is_refused_by_name_unless_it_is_listed() {
        let text = "op,source.lsn,before.id,after.id\nc,1,,1\nt,2,,\n";
        let said = refused(&csv(&debezium(), text));
        assert!(said.contains("row 2 is a truncate (`t` in `op`)"), "{said}");

        let passed_over = Changes {
            skip: listed(&["m", "t"]),
            ..debezium()
        };
        assert_eq!(rows(&csv(&passed_over, text)), ["1"]);
    }

    #[test]
    fn what_is_set_beside_a_preset_wins() {
        let feed = "__op,at,before.id,after.id,after.v\nr,3,,1,a\nx,2,,1,b\n";
        let over = Changes {
            op: Some("__op".into()),
            order_by: listed(&["at"]),
            update: listed(&["x"]),
            // An operation the preset has as a seed, and here has as an insert like another.
            insert: listed(&["c", "r"]),
            ..debezium()
        };
        assert_eq!(
            rows(&csv(&over, feed)),
            ["1|a"],
            "version 3 beats version 2"
        );
        let in_order = Changes {
            order_by: listed(&[]),
            ..over
        };
        assert_eq!(rows(&csv(&in_order, feed)), ["1|b"], "the later read");
    }

    #[test]
    fn a_feed_that_lacks_a_column_it_is_read_by_is_refused_with_the_ones_it_has() {
        for (text, missing) in [
            ("source.lsn,before.id,after.id\n1,,1\n", "`op`"),
            ("op,source.lsn,after.no\nc,1,1\n", "`after.id`"),
            ("op,before.id,after.id\nc,,1\n", "`source.lsn`"),
        ] {
            let source = csv(&debezium(), text);
            let error = source.load(table()).unwrap_err();
            assert!(matches!(error, SourceError::Misconfigured { .. }));
            let said = error.to_string();
            assert!(said.contains(&format!("no column {missing}")), "{said}");
            assert!(said.contains("it has `"), "{said}");
        }
        // The first two are known from the columns alone.
        assert!(csv(&debezium(), "source.lsn,before.id,after.id\n1,,1\n")
            .schema()
            .is_err());
    }

    #[test]
    fn a_name_from_the_feed_is_cut_short_in_a_message() {
        let long = "x".repeat(500);
        let said = refused(&csv(
            &debezium(),
            &format!("op,source.lsn,before.id,after.id,after.{long}\n{long},1,,1,1\n"),
        ));
        assert!(said.contains("row 1 has `xxx"), "{said}");
        assert!(said.len() < 300, "{said}");
    }

    #[test]
    fn a_feed_with_no_rows_is_a_table_with_none() {
        let source = csv(&debezium(), "op,source.lsn,before.id,after.id,after.v\n");
        assert_eq!(rows(&source), [""; 0]);

        // An empty file of a format with no header has no columns either.
        let nothing = held(&debezium(), Vec::new());
        assert!(refused(&nothing).contains("`[[source.column]]`"));
        let declared = ChangesSource {
            declared: vec![("id".to_string(), ColumnType::Int)],
            ..nothing
        };
        assert_eq!(rows(&declared), [""; 0]);
    }

    #[test]
    fn the_label_and_the_version_are_the_feeds() {
        let source = held(
            &debezium(),
            vec![
                texts("op", &[Some("c")]),
                Column::int("source.lsn", vec![Some(1)]),
                Column::int("after.id", vec![Some(1)]),
            ],
        );
        let label = source.load_labelled(table()).unwrap().label.unwrap();
        assert_eq!(label.table.as_deref(), Some("orders"));
        assert_eq!(source.describe(), "a held feed");

        let text = "op,source.lsn,after.id\nc,1,1\n";
        assert_eq!(
            csv(&debezium(), text).version().unwrap(),
            BytesSource::new("feed.csv", FileFormat::Csv, text)
                .version()
                .unwrap()
        );
    }

    #[test]
    fn a_feed_read_from_another_file_is_folded_too() {
        let dir = tempfile::tempdir().unwrap();
        let (one, two) = (dir.path().join("one.csv"), dir.path().join("two.csv"));
        std::fs::write(&one, "op,source.lsn,before.id,after.id\nc,1,,1\n").unwrap();
        std::fs::write(
            &two,
            "op,source.lsn,before.id,after.id\nc,1,,2\nc,2,,3\nd,3,2,\n",
        )
        .unwrap();
        let source = ChangesSource::new(
            Arc::new(crate::FileSource::new(&one, FileFormat::Csv)),
            debezium().fold().unwrap(),
            Vec::new(),
            table,
        );
        let there = source.at_path(&two).unwrap();
        assert_eq!(lines(&*source.load(table()).unwrap()), ["1"]);
        assert_eq!(lines(&*there.load(table()).unwrap()), ["3"]);
        assert!(csv(&debezium(), "op\n").at_path(&two).is_none());
    }

    #[test]
    fn what_a_reader_is_told_covers_the_fold_and_the_declaration() {
        let declared = vec![
            ("id".to_string(), ColumnType::Text),
            ("v".to_string(), ColumnType::Float),
        ];
        let fold = debezium().fold().unwrap();
        assert_eq!(
            fold.needs(),
            ["op", "source.lsn", "after.id", "before.id"].map(String::from)
        );
        assert_eq!(
            fold.feed_columns(&declared),
            [
                ("after.id", ColumnType::Text),
                ("after.v", ColumnType::Float),
                ("op", ColumnType::Text),
                ("source.lsn", ColumnType::Int),
                ("before.id", ColumnType::Text),
            ]
            .map(|(name, ty)| (name.to_string(), ty))
        );
        // A version that is a column of the result too is the one column, as declared.
        let flat = Changes {
            key: strings(&["id"]),
            order_by: listed(&["v"]),
            ..Changes::default()
        };
        assert_eq!(flat.fold().unwrap().feed_columns(&declared), declared);
    }

    #[test]
    fn a_setting_that_contradicts_another_or_does_nothing_is_refused_by_name() {
        let id = || strings(&["id"]);
        let keyed = || Changes {
            key: id(),
            ..Changes::default()
        };
        for (changes, says) in [
            (Changes::default(), "`key` names the columns"),
            (
                Changes {
                    key: strings(&["id", "id"]),
                    ..Changes::default()
                },
                "`key` names `id` twice",
            ),
            (
                Changes {
                    key: strings(&[""]),
                    ..Changes::default()
                },
                "empty name",
            ),
            (
                Changes {
                    order_by: listed(&["a", "a"]),
                    ..keyed()
                },
                "`order_by` names `a` twice",
            ),
            (
                Changes {
                    op: Some("op".into()),
                    deleted: Some("gone".into()),
                    ..keyed()
                },
                "`op` and `deleted`",
            ),
            (
                Changes {
                    deleted: Some("gone".into()),
                    ..debezium()
                },
                "beside `preset = \"debezium-postgres\"`",
            ),
            (
                Changes {
                    deleted: Some("gone".into()),
                    skip: listed(&["m"]),
                    ..keyed()
                },
                "`skip` lists values of the `op` column",
            ),
            (
                Changes {
                    delete: listed(&["d"]),
                    ..keyed()
                },
                "no `op` names one",
            ),
            (
                Changes {
                    op: Some("op".into()),
                    ..keyed()
                },
                "`delete = [\"…\"]`",
            ),
            (
                Changes {
                    op: Some("op".into()),
                    insert: listed(&["c"]),
                    delete: listed(&["d", "c"]),
                    ..keyed()
                },
                "`c` is in both `insert` and `delete`",
            ),
            (
                Changes {
                    delete: listed(&["c"]),
                    ..debezium()
                },
                "`c` is in both `insert` and `delete`",
            ),
            (
                Changes {
                    op: Some("op".into()),
                    delete: listed(&["d", "d"]),
                    ..keyed()
                },
                "`delete` lists `d` twice",
            ),
            (
                Changes {
                    preset: Some("debezium".into()),
                    ..keyed()
                },
                "`debezium-postgres`, `debezium-mysql`, `dms`",
            ),
            (
                Changes {
                    order_by: None,
                    ..dms()
                },
                "needs an `order_by`",
            ),
            (
                Changes {
                    order_by: listed(&[]),
                    ..dms()
                },
                "needs an `order_by`",
            ),
            (
                Changes {
                    row: Some(String::new()),
                    ..debezium()
                },
                "`row` is empty",
            ),
            (
                Changes {
                    key_from: Some("before".into()),
                    ..keyed()
                },
                "nothing is a delete",
            ),
            (
                Changes {
                    key_from: Some("after".into()),
                    ..debezium()
                },
                "the same part",
            ),
        ] {
            let said = changes.fold().unwrap_err();
            assert!(said.contains(says), "{changes:?}: {said}");
        }
    }
}
