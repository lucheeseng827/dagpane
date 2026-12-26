//! JSON as rows: one reader for every way rows are written as JSON.
//!
//! - an array of objects, each a row;
//! - an object a line (NDJSON, JSON Lines), or objects back to back with nothing between them,
//!   which is what a Firehose delivery holds: each a row;
//! - one object: one row;
//! - and with `records`, documents that hold their rows somewhere inside: `records =
//!   "data.items"` reads the objects of the array `items` in the object `data` of each document.
//!
//! They need no option to tell them apart. A document that is `null` is skipped: it is what a
//! Kafka topic's tombstone becomes in a sink's files. Anything else that is not an object where a
//! row is expected is refused.
//!
//! # Columns
//!
//! An object inside a row becomes its fields' columns, named with a dot: `user.country`. An
//! array is kept as its JSON text, as written. A key a row does not have is null there, and so
//! are all of an object's columns where the object is null. Columns come in the order their keys
//! are first met.
//!
//! What cannot be a table is refused by name rather than guessed at: a name that is an object in
//! one row and a value in another, a name reached two ways (`{"a.b": 1}` and `{"a": {"b": 1}}`),
//! a key given twice in one object, and an object whose keys are data, which would be more
//! columns than [`MAX_COLUMNS`]. A manifest that declares the column `text` keeps an object, or
//! anything else, as the JSON text it was written as, which is the way out of the first and the
//! last.
//!
//! # Types
//!
//! As a CSV's, over every row, and from the text of each number rather than from a parsed one:
//! integers are an integer column, integers and other numbers a float column, `true` and `false`
//! a boolean one. Everything else is text, with numbers and booleans in it as they were written.
//! An integer that does not fit 64 bits makes its column text: an identifier of twenty digits
//! rounded to a float is another identifier. So does a number no float holds, `1e400`. A string
//! is always text, whatever it looks like, and `""` is a string, not a null. JSON has no dates:
//! one is the string it was written as.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::fmt;

use dagpane_core::frame::FrameBuilder;
use dagpane_core::ColumnType;
use serde_json::value::RawValue;

use crate::shape::{self, ColumnProbe, Planned, Reads};
use crate::text::{capped, shown, SHOWN_MESSAGE};

/// The most columns the objects of one source may have between them. A table a person reads has
/// tens; past a thousand the keys are data — a user's id, a date — and the table wanted is one
/// with those in a column.
pub const MAX_COLUMNS: usize = 1_000;

/// The longest a column's name may be, the names of the objects it is in included.
const MAX_NAME: usize = 1_024;

/// How deep objects may nest in a row: as deep as `serde_json` itself reads.
const MAX_DEPTH: usize = 128;

/// What a JSON value is, told by its first byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Null,
    Boolean,
    Number,
    Text,
    Array,
    Object,
}

impl Kind {
    fn of(value: &str) -> Kind {
        match value.as_bytes().first() {
            Some(b'{') => Kind::Object,
            Some(b'[') => Kind::Array,
            Some(b'"') => Kind::Text,
            Some(b't' | b'f') => Kind::Boolean,
            Some(b'n') => Kind::Null,
            _ => Kind::Number,
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Kind::Null => "null",
            Kind::Boolean => "a boolean",
            Kind::Number => "a number",
            Kind::Text => "a string",
            Kind::Array => "an array",
            Kind::Object => "an object",
        })
    }
}

// ---------------------------------------------------------------------------
// Walking a document
// ---------------------------------------------------------------------------

/// A place in a document `serde_json` has already found to be well formed.
///
/// `serde_json` decides what is JSON, and hands each document over as its text. This walks that
/// text once, an object's fields as they come, and hands each value on as it was written. Asking
/// `serde_json` for the fields of every object in turn would read a value again for each object
/// it is in, which a document of nothing but nesting makes a hundred times its own length.
///
/// Because the text is well formed there is no error to report here: where one could be, a
/// method stops at the end of the text.
struct Walk<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Walk<'a> {
    /// At the start of `value`, one JSON value with nothing before it.
    fn of(value: &'a str) -> Walk<'a> {
        Walk { text: value, at: 0 }
    }

    /// The next byte, or 0 at the end.
    fn next(&self) -> u8 {
        self.text.as_bytes().get(self.at).copied().unwrap_or(0)
    }

    fn space(&mut self) {
        while matches!(self.next(), b' ' | b'\n' | b'\r' | b'\t') {
            self.at += 1;
        }
    }

    /// What the value here is.
    fn kind(&self) -> Kind {
        Kind::of(&self.text[self.at..])
    }

    /// Past the string here, and it as written, quotes and all.
    fn string(&mut self) -> &'a str {
        let start = self.at;
        self.at += 1;
        loop {
            match self.next() {
                b'"' => {
                    self.at += 1;
                    break;
                }
                // Whatever is escaped, a quote included, is one byte or begins with one.
                b'\\' => self.at += 2,
                0 if self.at >= self.text.len() => break,
                _ => self.at += 1,
            }
        }
        self.text.get(start..self.at).unwrap_or_default()
    }

    /// Past the value here, whatever is in it, and it as written.
    fn value(&mut self) -> &'a str {
        let start = self.at;
        let mut open = 0usize;
        loop {
            match self.next() {
                b'"' => {
                    self.string();
                }
                b'{' | b'[' => {
                    open += 1;
                    self.at += 1;
                }
                b'}' | b']' => {
                    open = open.saturating_sub(1);
                    self.at += 1;
                }
                0 => break,
                _ if open > 0 => self.at += 1,
                // A number, `true`, `false` or `null` runs to whatever ends a value.
                _ => {
                    let rest = &self.text[self.at..];
                    let ends = [',', '}', ']', ' ', '\n', '\r', '\t'];
                    self.at += rest.find(ends).unwrap_or(rest.len());
                }
            }
            if open == 0 {
                break;
            }
        }
        self.text.get(start..self.at).unwrap_or_default()
    }

    /// Past the object here, stopping at each of its fields in the order written: `each` is
    /// given the key, with the walk at its value, and leaves the walk past it.
    fn object(
        &mut self,
        mut each: impl FnMut(&mut Walk<'a>, Cow<'a, str>) -> Result<(), String>,
    ) -> Result<(), String> {
        self.at += 1;
        loop {
            self.space();
            match self.next() {
                b',' => self.at += 1,
                b'"' => {
                    let key =
                        unescaped(self.string()).map_err(|why| format!("a key of it {why}"))?;
                    self.space();
                    self.at += 1; // the `:`
                    self.space();
                    each(self, key)?;
                }
                _ => {
                    self.at += 1; // the `}`
                    return Ok(());
                }
            }
        }
    }

    /// Past the array here, stopping at each of its elements, numbered from 1, as
    /// [`Walk::object`] does at fields.
    fn array(
        &mut self,
        mut each: impl FnMut(&mut Walk<'a>, u64) -> Result<(), String>,
    ) -> Result<(), String> {
        self.at += 1;
        let mut nth = 0;
        loop {
            self.space();
            match self.next() {
                b',' => self.at += 1,
                b']' | 0 => {
                    self.at += 1;
                    return Ok(());
                }
                _ => {
                    nth += 1;
                    each(self, nth)?;
                }
            }
        }
    }
}

/// The string `written` is, borrowed when it holds no escapes — or why it is not one: half a
/// surrogate pair, all that can be wrong with it once its document has parsed.
fn unescaped(written: &str) -> Result<Cow<'_, str>, String> {
    if !written.contains('\\') {
        let inside = written.get(1..written.len().saturating_sub(1));
        return Ok(Cow::Borrowed(inside.unwrap_or_default()));
    }
    serde_json::from_str::<String>(written)
        .map(Cow::Owned)
        .map_err(|e| {
            // Without `serde_json`'s position, which is one in the string.
            let why = e.to_string();
            let why = why.split(" at line ").next().unwrap_or_default();
            format!("is not Unicode text: {why}")
        })
}

// ---------------------------------------------------------------------------
// Where the rows are
// ---------------------------------------------------------------------------

/// Check a `records` path: names with dots between them.
pub(crate) fn check_records(path: &str) -> Result<(), String> {
    if path.split('.').any(|name| name.trim().is_empty()) {
        return Err(format!(
            "`records = {path:?}` is not a path to the rows; it is the names of the fields that \
             lead to them, with a dot between: `records = \"data.items\"`"
        ));
    }
    Ok(())
}

/// The value at `path` in `document`; `None` where a null ends the path early or is what it
/// leads to.
///
/// A field's own name may hold a dot, so at each step the path's next name is whichever field
/// the rest of the path begins with; two that would do are refused.
fn at<'a>(document: &'a str, path: &str) -> Result<Option<&'a str>, String> {
    find(document, "records", path)?.map_err(|missing| missing.said("records", path))
}

/// Where a path stopped: at an object with no field the rest of it begins with.
struct Missing<'a> {
    /// The path as far as it led.
    passed: String,
    /// Some of the fields there are.
    names: Vec<Cow<'a, str>>,
}

impl Missing<'_> {
    fn said(&self, key: &str, path: &str) -> String {
        let place = match self.passed.is_empty() {
            true => "a document".to_string(),
            false => format!("`{}`", self.passed),
        };
        format!(
            "`{key} = {path:?}` names no field of {place}, which has {}",
            listed(&self.names)
        )
    }
}

/// [`at`], for a path the manifest gives as `key`, and with a field that is not there told apart
/// from a path that cannot be followed.
#[allow(clippy::type_complexity)]
fn find<'a>(
    document: &'a str,
    key: &str,
    path: &str,
) -> Result<Result<Option<&'a str>, Missing<'a>>, String> {
    let mut here = document;
    let mut rest = path;
    loop {
        let passed = path[..path.len() - rest.len()].trim_end_matches('.');
        match Kind::of(here) {
            Kind::Null => return Ok(Ok(None)),
            Kind::Object => {}
            other => {
                return Err(format!(
                    "`{key} = {path:?}` goes through `{passed}`, which is {other}, not an object"
                ))
            }
        }
        let mut found: Option<(&'a str, usize)> = None;
        let mut names = Vec::new();
        let mut many = false;
        Walk::of(here).object(|walk, name| {
            let value = walk.value();
            let leads = rest
                .strip_prefix(&*name)
                .is_some_and(|after| after.is_empty() || after.starts_with('.'));
            if leads {
                many |= found.is_some();
                found = Some((value, name.len()));
            } else if names.len() <= SHOWN_FIELDS {
                names.push(name);
            }
            Ok(())
        })?;
        if many {
            return Err(format!("`{key} = {path:?}` leads two ways in one document"));
        }
        let Some((value, taken)) = found else {
            return Ok(Err(Missing {
                passed: passed.to_string(),
                names,
            }));
        };
        here = value;
        if taken == rest.len() {
            return Ok(Ok((Kind::of(here) != Kind::Null).then_some(here)));
        }
        rest = &rest[taken + 1..];
    }
}

/// What a page of an API says of the next one, in the field at `path`: an address or a token.
/// `None` when it is null, empty, `false` or not there, each of which is how some API says that
/// this is the last.
///
/// An API that leaves the field out of its last page and a manifest that misspells it look the
/// same, and the second would be a dashboard of one page's rows. So in the `first` page a field
/// that is this one but for how it is written, `nextPage` for `next_page`, is said to be.
#[cfg(feature = "http")]
pub(crate) fn told(
    text: &str,
    key: &str,
    path: &str,
    first: bool,
) -> Result<Option<String>, String> {
    let document: &RawValue = serde_json::from_str(text).map_err(|e| not_json(text, &e))?;
    let plain = |name: &str| -> String {
        let letters = name.chars().filter(|c| c.is_alphanumeric());
        letters.flat_map(char::to_lowercase).collect()
    };
    let found = match find(document.get(), key, path)? {
        Ok(found) => found,
        Err(missing) => {
            let rest = path[missing.passed.len()..].trim_start_matches('.');
            let like = |name: &Cow<'_, str>| {
                let next = rest.split('.').next().unwrap_or_default();
                plain(name) == plain(rest) || plain(name) == plain(next)
            };
            if first && missing.names.iter().any(like) {
                return Err(missing.said(key, path));
            }
            None
        }
    };
    let Some(found) = found else {
        return Ok(None);
    };
    match Kind::of(found) {
        Kind::Text => Ok(Some(unescaped(found)?.into_owned()).filter(|text| !text.is_empty())),
        Kind::Number => Ok(Some(found.to_string())),
        Kind::Boolean if found == "false" => Ok(None),
        other => Err(format!(
            "`{key} = {path:?}` leads to {other}, where an address or a token is a string"
        )),
    }
}

/// How many rows there are in one text.
#[cfg(feature = "http")]
pub(crate) fn count(text: &str, records: Option<&str>) -> Result<u64, String> {
    let mut rows = 0;
    rows_of(text, records, |row| {
        rows += 1;
        row.value();
        Ok(())
    })?;
    Ok(rows)
}

/// How many fields an error lists.
const SHOWN_FIELDS: usize = 8;

fn listed(names: &[Cow<'_, str>]) -> String {
    if names.is_empty() {
        return "none".to_string();
    }
    let mut out: Vec<String> = names
        .iter()
        .take(SHOWN_FIELDS)
        .map(|n| format!("`{}`", shown(n)))
        .collect();
    if names.len() > SHOWN_FIELDS {
        out.push("others".to_string());
    }
    out.join(", ")
}

/// What [`rows_of`] met besides rows.
#[derive(Clone, Copy, Debug, Default)]
struct Met {
    /// Documents that were not null.
    documents: u64,
    /// Whether the last of those was an object, rather than an array.
    object: bool,
}

/// Every row in `text`, in order: `row` is given a walk at the object it is, and leaves it past
/// that object.
fn rows_of<'a>(
    text: &'a str,
    records: Option<&str>,
    mut row: impl FnMut(&mut Walk<'a>) -> Result<(), String>,
) -> Result<Met, String> {
    let mut document = |walk: &mut Walk<'a>| -> Result<(), String> {
        let Some(path) = records else {
            return row(walk);
        };
        let Some(found) = at(walk.value(), path)? else {
            return Ok(());
        };
        match Kind::of(found) {
            Kind::Object => row(&mut Walk::of(found)),
            Kind::Array => Walk::of(found).array(|walk, nth| match walk.kind() {
                Kind::Object => row(walk),
                other => Err(format!(
                    "element {nth} of the array at `records = {path:?}` is {other}, where each \
                     row is an object"
                )),
            }),
            other => Err(format!(
                "`records = {path:?}` leads to {other}, not to an array of objects or an object"
            )),
        }
    };

    let mut met = Met::default();
    let mut empty = true;
    for value in serde_json::Deserializer::from_str(text).into_iter::<&RawValue>() {
        empty = false;
        let mut walk = Walk::of(value.map_err(|e| not_json(text, &e))?.get());
        let kind = walk.kind();
        if kind == Kind::Null {
            continue;
        }
        met.documents += 1;
        met.object = kind == Kind::Object;
        match kind {
            Kind::Object => document(&mut walk)?,
            Kind::Array => walk.array(|walk, nth| match walk.kind() {
                Kind::Object => document(walk),
                other => Err(format!(
                    "element {nth} of its array is {other}, where each row is an object"
                )),
            })?,
            other => {
                return Err(format!(
                    "document {} is {other}, where a row is an object",
                    met.documents
                ))
            }
        }
    }
    if empty {
        return Err("it is empty: there is no JSON in it".to_string());
    }
    Ok(met)
}

/// What `serde_json` says is wrong, and where; and for the one mistake a program makes rather
/// than a person — Python's `json` writes a missing float as `NaN` — what to write instead.
fn not_json(text: &str, e: &serde_json::Error) -> String {
    let near = text
        .split('\n')
        .nth(e.line().saturating_sub(1))
        .map(|line| {
            let from = e.column().saturating_sub(2).min(line.len());
            &line.as_bytes()[from..line.len().min(from + 10)]
        })
        .unwrap_or_default();
    let holds = |word: &[u8]| near.windows(word.len()).any(|w| w == word);
    let hint = if holds(b"NaN") || holds(b"Infinity") {
        "; JSON has no `NaN` or `Infinity`, and a missing number is written `null`"
    } else {
        ""
    };
    format!("it is not JSON: {e}{hint}")
}

// ---------------------------------------------------------------------------
// Pass one: what the columns are
// ---------------------------------------------------------------------------

/// What a name has been in the rows so far.
#[derive(Clone, Copy, Debug)]
enum Held {
    /// Only null.
    Null,
    /// A value, first in this row.
    Value(Kind, u64),
    /// An object, first in this row.
    Object(u64),
    /// Declared `text`: whatever it holds is kept as written.
    Text,
}

/// A name in the rows: a column, or an object that holds some.
#[derive(Debug)]
struct Node {
    parent: usize,
    key: String,
    children: HashMap<String, usize>,
    held: Held,
    probe: ColumnProbe,
    /// The last row that had it, which one row does not do twice.
    row: u64,
}

/// The node every row is.
const ROOT: usize = 0;

/// Pass one, over one text or over several in turn: what each name holds, keeping no values.
#[derive(Debug)]
pub(crate) struct Probe<'o> {
    /// The columns read as text whatever they hold.
    text: &'o BTreeSet<String>,
    records: Option<&'o str>,
    nodes: Vec<Node>,
    /// Nodes with nothing under them: the columns there are, or would be.
    leaves: usize,
    /// Which column has a name, as [`Probe::name`] gives it, to find one reached two ways.
    columns: HashMap<String, usize>,
    rows: u64,
    /// Rows in the texts before this one: an error counts from the start of the text it is in.
    before: u64,
    met: Met,
    /// The first name of the first row to hold an array of objects.
    nested: Option<usize>,
}

impl<'o> Probe<'o> {
    pub(crate) fn new(text: &'o BTreeSet<String>, records: Option<&'o str>) -> Probe<'o> {
        Probe {
            text,
            records,
            nodes: vec![Node {
                parent: ROOT,
                key: String::new(),
                children: HashMap::new(),
                held: Held::Object(1),
                probe: ColumnProbe::new(),
                row: 0,
            }],
            leaves: 0,
            columns: HashMap::new(),
            rows: 0,
            before: 0,
            met: Met::default(),
            nested: None,
        }
    }

    /// Rows seen.
    pub(crate) fn rows(&self) -> u64 {
        self.rows
    }

    /// Fold one text in. Stops once there are more than `most` rows in all, which
    /// [`Probe::rows`] then says and the caller refuses.
    pub(crate) fn see(&mut self, text: &str, most: Option<u64>) -> Result<(), String> {
        self.before = self.rows;
        let read = rows_of(text, self.records, |row| {
            self.rows += 1;
            if most.is_some_and(|most| self.rows > most) {
                return Err(String::new());
            }
            self.object(ROOT, row, 1)
        });
        match read {
            Ok(met) => {
                // A text of nothing but nulls has no document, and says nothing of the last one.
                if met.documents > 0 {
                    self.met.documents += met.documents;
                    self.met.object = met.object;
                }
                Ok(())
            }
            Err(_) if most.is_some_and(|most| self.rows > most) => Ok(()),
            Err(why) => Err(why),
        }
    }

    fn object(&mut self, node: usize, walk: &mut Walk<'_>, depth: usize) -> Result<(), String> {
        if depth > MAX_DEPTH {
            return Err(format!(
                "row {} nests objects more than {MAX_DEPTH} deep",
                self.row()
            ));
        }
        walk.object(|walk, key| self.field(node, &key, walk, depth))
    }

    fn field(
        &mut self,
        parent: usize,
        key: &str,
        walk: &mut Walk<'_>,
        depth: usize,
    ) -> Result<(), String> {
        let kind = walk.kind();
        let id = match self.nodes[parent].children.get(key) {
            Some(&id) => id,
            None => self.add(parent, key, kind)?,
        };
        let row = self.rows;
        if self.nodes[id].row == row {
            return Err(format!(
                "row {} has `{}` twice",
                self.row(),
                shown(&self.name(id))
            ));
        }
        self.nodes[id].row = row;
        if kind == Kind::Null {
            walk.value();
            return Ok(());
        }
        match (self.nodes[id].held, kind) {
            (Held::Text, _) => {}
            (Held::Object(_), Kind::Object) => return self.object(id, walk, depth + 1),
            (Held::Null, Kind::Object) => {
                // It was a column of nulls, and is now an object that was null in those rows.
                let name = self.name(id);
                self.columns.remove(&name);
                self.nodes[id].held = Held::Object(row);
                return self.object(id, walk, depth + 1);
            }
            (Held::Object(first), _) => return Err(self.both(id, Kind::Object, first, kind)),
            (Held::Value(was, first), Kind::Object) => return Err(self.both(id, was, first, kind)),
            (Held::Null, _) => self.nodes[id].held = Held::Value(kind, row),
            (Held::Value(..), _) => {}
        }
        let value = walk.value();
        let first_nested = row == 1 && self.nested.is_none() && kind == Kind::Array;
        if first_nested && !matches!(self.nodes[id].held, Held::Text) && holds_objects(value) {
            self.nested = Some(id);
        }
        let probe = &mut self.nodes[id].probe;
        match kind {
            Kind::Text => match unescaped(value) {
                Ok(text) => probe.see(&text, Reads::TEXT),
                Err(why) => {
                    return Err(format!(
                        "in row {}, `{}` {why}",
                        self.row(),
                        shown(&self.name(id))
                    ))
                }
            },
            Kind::Boolean => probe.see(value, Reads::BOOL),
            Kind::Number => probe.see(value, number(value)),
            _ => probe.see(value, Reads::TEXT),
        }
        Ok(())
    }

    /// A name not met before, which holds a `kind` now.
    fn add(&mut self, parent: usize, key: &str, kind: Kind) -> Result<usize, String> {
        let id = self.nodes.len();
        if parent == ROOT || !self.nodes[parent].children.is_empty() {
            self.leaves += 1;
        }
        self.nodes.push(Node {
            parent,
            key: key.to_string(),
            children: HashMap::new(),
            held: Held::Null,
            probe: ColumnProbe::new(),
            row: 0,
        });
        self.nodes[parent].children.insert(key.to_string(), id);
        if self.leaves > MAX_COLUMNS {
            return Err(self.fans_out());
        }
        let name = self.name(id);
        if name.len() > MAX_NAME {
            return Err(format!(
                "row {} has a key that makes a column name of {} bytes, `{}`; one over \
                 {MAX_NAME} is data, not a name",
                self.row(),
                name.len(),
                shown(&name)
            ));
        }
        if self.text.contains(&name) {
            self.nodes[id].held = Held::Text;
        } else if kind == Kind::Object {
            self.nodes[id].held = Held::Object(self.rows);
            return Ok(id);
        }
        if self.columns.contains_key(&name) {
            return Err(format!(
                "two columns would be named `{0}`: one is a key with a dot in it, the other a \
                 key of an object; row {1} has the second",
                shown(&name),
                self.row()
            ));
        }
        self.columns.insert(name, id);
        Ok(id)
    }

    /// The column a node is: its key, after those of the objects it is in.
    fn name(&self, id: usize) -> String {
        let mut keys = vec![self.nodes[id].key.as_str()];
        let mut at = self.nodes[id].parent;
        while at != ROOT {
            keys.push(&self.nodes[at].key);
            at = self.nodes[at].parent;
        }
        keys.reverse();
        keys.join(".")
    }

    fn both(&self, id: usize, was: Kind, first: u64, is: Kind) -> String {
        let name = self.name(id);
        let name = shown(&name);
        let first = match first.checked_sub(self.before) {
            Some(row) if row > 0 => format!("in row {row}"),
            _ => "in an object read before it".to_string(),
        };
        format!(
            "`{name}` is {is} in row {} and {was} {first}; declare `{name}` as `text` to keep \
             both as they are written",
            self.row()
        )
    }

    /// The row being read, counted from the start of its text.
    fn row(&self) -> u64 {
        self.rows - self.before
    }

    fn fans_out(&self) -> String {
        // The first of those with the most, so that one input always names the same object.
        let (widest, count) = self
            .nodes
            .iter()
            .enumerate()
            .map(|(id, node)| (id, node.children.len()))
            .rev()
            .max_by_key(|(_, count)| *count)
            .unwrap_or((ROOT, 0));
        if widest == ROOT {
            format!(
                "its rows have more than {MAX_COLUMNS} columns between them, {count} of them \
                 keys of the rows themselves; keys that differ from row to row are data, not \
                 columns"
            )
        } else {
            let name = self.name(widest);
            let name = shown(&name);
            format!(
                "its rows have more than {MAX_COLUMNS} columns between them, {count} of them \
                 keys of `{name}`; declare `{name}` as `text` to keep it as one column"
            )
        }
    }

    /// The columns, and what [`fill`] finds them by.
    pub(crate) fn settle(self) -> Result<(Vec<Planned>, Tree), String> {
        if let (1, true, None, Some(id)) = (
            self.met.documents,
            self.met.object,
            self.records,
            self.nested,
        ) {
            let name = self.name(id);
            let name = capped(&name, SHOWN_MESSAGE);
            return Err(format!(
                "it is one object, and its `{name}` holds an array of objects; `records = \
                 \"{name}\"` reads those as the rows, and declaring `{name}` as `text` reads the \
                 one object as one row"
            ));
        }
        let mut columns = Vec::new();
        let mut tree = Vec::with_capacity(self.nodes.len());
        for id in 0..self.nodes.len() {
            tree.push(match self.nodes[id].held {
                Held::Object(_) => None,
                Held::Null | Held::Value(..) | Held::Text => {
                    let as_text = matches!(self.nodes[id].held, Held::Text);
                    columns.push(self.nodes[id].probe.planned(self.name(id), as_text));
                    Some(columns.len() - 1)
                }
            });
        }
        if columns.is_empty() && self.rows > 0 {
            return Err("its rows are objects with no fields".to_string());
        }
        let nodes = self.nodes.into_iter().map(|node| node.children);
        Ok((columns, Tree(tree.into_iter().zip(nodes).collect())))
    }
}

/// Whether `text`, or its first line, is JSON objects or arrays, one or several of them one after
/// another as [`rows_of`] reads them: what no CSV is. Any other JSON value could be one, a header
/// of one column.
pub(crate) fn opens_with_a_document(text: &str) -> bool {
    let text = text.trim_start();
    if !text.starts_with(['{', '[']) {
        return false;
    }
    let is_json = |text: &str| {
        serde_json::Deserializer::from_str(text)
            .into_iter::<&RawValue>()
            .all(|value| value.is_ok_and(|value| value.get().starts_with(['{', '['])))
    };
    text.lines().next().is_some_and(is_json) || is_json(text)
}

/// Whether an array's first element is an object.
fn holds_objects(array: &str) -> bool {
    array[1..].trim_start().starts_with('{')
}

/// What a number could be read as.
fn number(text: &str) -> Reads {
    if text.contains(['.', 'e', 'E']) {
        // A number past what a float holds parses as infinity, which is not the number written.
        if text.parse::<f64>().is_ok_and(f64::is_finite) {
            Reads::FLOAT
        } else {
            Reads::TEXT
        }
    } else if text.parse::<i64>().is_ok() {
        Reads::INT
    } else {
        Reads::TEXT
    }
}

// ---------------------------------------------------------------------------
// Pass two: the values
// ---------------------------------------------------------------------------

/// The names in the rows: for each, the column it is when it is one, and what is under it.
#[derive(Debug, Default)]
pub(crate) struct Tree(Vec<(Option<usize>, HashMap<String, usize>)>);

/// Pass two: every row of `text` into a builder begun with `columns`.
///
/// The text is the one the first pass read, so there is nothing left here to refuse; what would
/// not fit is a null, never a panic.
pub(crate) fn fill(
    text: &str,
    records: Option<&str>,
    columns: &[Planned],
    tree: &Tree,
    builder: &mut dyn FrameBuilder,
) -> Result<(), String> {
    let mut filled = vec![0u64; columns.len()];
    let mut row = 0;
    rows_of(text, records, |walk| {
        row += 1;
        let mut values = Values {
            columns,
            tree,
            builder: &mut *builder,
            filled: &mut filled,
            row,
        };
        values.object(ROOT, walk)?;
        for (col, column) in columns.iter().enumerate() {
            if filled[col] != row {
                shape::push_null(builder, col, column.ty);
            }
        }
        Ok(())
    })?;
    Ok(())
}

/// One row on its way into a builder.
struct Values<'r> {
    columns: &'r [Planned],
    tree: &'r Tree,
    builder: &'r mut dyn FrameBuilder,
    /// The last row each column was given a value in.
    filled: &'r mut [u64],
    row: u64,
}

impl Values<'_> {
    fn object(&mut self, node: usize, walk: &mut Walk<'_>) -> Result<(), String> {
        let tree = self.tree;
        walk.object(|walk, key| {
            let place = tree.0[node].1.get(&*key).map(|&id| (id, tree.0[id].0));
            match (place, walk.kind()) {
                (Some((id, None)), Kind::Object) => return self.object(id, walk),
                (Some((_, Some(col))), kind) if kind != Kind::Null => {
                    self.value(col, kind, walk.value());
                }
                _ => {
                    walk.value();
                }
            }
            Ok(())
        })
    }

    fn value(&mut self, col: usize, kind: Kind, written: &str) {
        if std::mem::replace(&mut self.filled[col], self.row) == self.row {
            return;
        }
        match self.columns[col].ty {
            ColumnType::Int => self.builder.push_int(col, written.parse().ok()),
            ColumnType::Float => self.builder.push_float(col, written.parse().ok()),
            ColumnType::Bool => self.builder.push_bool(col, written.parse().ok()),
            ColumnType::Text if kind == Kind::Text => self
                .builder
                .push_text(col, unescaped(written).ok().as_deref()),
            ColumnType::Text => self.builder.push_text(col, Some(written)),
        }
    }
}
