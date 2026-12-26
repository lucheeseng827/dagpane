//! The one path from a text source's bytes to rows, whichever source they came from: a file, an
//! HTTP body, a bucket's objects or a string a host was handed.
//!
//! ```text
//!   bytes ─ decompress, check ─→ text ─ probe ─→ columns ─ fill ─→ frame
//!                                  └──────── again ─────────↑
//! ```
//!
//! Several texts read as one source are each probed before any is kept, so a column's type is
//! decided over all of them, and a column one of them lacks is null there. Each is decompressed
//! once for each pass rather than all of them held at once: what is held is what was fetched.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::Arc;

use dagpane_core::frame::{Frame, FrameBuilder};
use dagpane_core::ColumnType;

use crate::decode::{decode, Codec, TextError};
use crate::file::FileFormat;
use crate::shape::{self, Planned};
use crate::{csv, json};

/// What a source is told about its text beyond the text itself, and what it may read of it.
#[derive(Clone, Debug, Default)]
pub(crate) struct TextRead {
    /// Columns read as text whatever their values look like.
    pub(crate) text: BTreeSet<String>,
    /// The columns the manifest declares: the shape of a JSON source with no rows, which has no
    /// header to give one.
    pub(crate) declared: Vec<(String, ColumnType)>,
    /// Where the rows are in each JSON document.
    pub(crate) records: Option<String>,
    /// Whether nobody said what the text is, and that it is CSV is only the default. A text that
    /// is JSON is refused then: as CSV its first line is a header like any other, so an API's
    /// answer on one line would be a table of no rows and not a mistake.
    pub(crate) unnamed: bool,
    /// How a CSV is written, where somebody said.
    pub(crate) dialect: csv::CsvDialect,
    /// The limits somebody named. A plain CSV is held to these and to nothing else; JSON and
    /// compressed text are held to the defaults where these are absent.
    pub(crate) max_rows: Option<u64>,
    pub(crate) max_bytes: Option<u64>,
}

/// One text of a source, as it was fetched.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Part<'a> {
    /// What it is called where it is kept, whose extension may say how it is written.
    pub(crate) file: Option<&'a str>,
    /// What an error calls it, when the source is several.
    pub(crate) name: Option<&'a str>,
    pub(crate) bytes: &'a [u8],
}

impl<'a> Part<'a> {
    /// The only text of a source, from a file of this name.
    pub(crate) fn only(file: &'a str, bytes: &'a [u8]) -> [Part<'a>; 1] {
        [Part {
            file: Some(file),
            name: None,
            bytes,
        }]
    }

    fn named(&self, e: TextError) -> TextError {
        match self.name {
            Some(name) => e.within(name),
            None => e,
        }
    }
}

/// What a read is held to; `None` is no limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bounds {
    rows: Option<u64>,
    /// Bytes of text, once decompressed.
    text: Option<u64>,
    /// Bytes the frame holds.
    held: Option<u64>,
}

/// Either reader's first pass.
enum Probe<'o> {
    Csv(csv::Probe),
    Json(json::Probe<'o>),
}

/// What the first pass decided, and what it kept for the second.
struct Plan<'a> {
    columns: Vec<Planned>,
    rows: u64,
    names: Names,
    bounds: Bounds,
    /// The text, when there is only one: decompressed once rather than twice.
    text: Option<Cow<'a, str>>,
}

enum Names {
    Csv(csv::Names),
    Json(json::Tree),
}

impl TextRead {
    /// The rows a source may hold and the bytes it may read and hold, for a format that is held
    /// to a limit whether or not one was named.
    pub(crate) fn limits(&self) -> (u64, u64) {
        (
            self.max_rows.unwrap_or(crate::DEFAULT_MAX_ROWS),
            self.max_bytes.unwrap_or(crate::DEFAULT_MAX_BYTES),
        )
    }

    /// The most of `format` to read off a file or a socket whose text begins with `start`, or
    /// `None` for a plain CSV nobody bounded.
    pub(crate) fn most(&self, format: FileFormat, start: &[u8]) -> Option<u64> {
        self.bounds(format, Codec::of(start).is_some(), false).text
    }

    fn bounds(&self, format: FileFormat, compressed: bool, several: bool) -> Bounds {
        let (rows, bytes) = self.limits();
        if format != FileFormat::Csv || compressed {
            return Bounds {
                rows: Some(rows),
                text: Some(bytes),
                held: Some(bytes),
            };
        }
        Bounds {
            rows: self.max_rows,
            text: if several { Some(bytes) } else { self.max_bytes },
            held: several.then_some(bytes),
        }
    }

    /// Read the rows at `path` in each JSON document.
    pub(crate) fn set_records(&mut self, path: String) -> Result<(), TextError> {
        json::check_records(&path).map_err(TextError::Misconfigured)?;
        self.records = Some(path);
        Ok(())
    }

    /// Refuse a setting `format` would ignore.
    pub(crate) fn check(&self, format: FileFormat) -> Result<(), TextError> {
        match &self.records {
            Some(path) if format != FileFormat::Json => Err(TextError::Misconfigured(format!(
                "`records = {path:?}` says where the rows are in a JSON document, and this is \
                 {format}"
            ))),
            _ if format != FileFormat::Csv && !self.dialect.is_default() => {
                Err(TextError::Misconfigured(format!(
                    "`separator` and `decimal` say how a CSV is written, and this is {format}"
                )))
            }
            _ => Ok(()),
        }
    }

    /// The columns `parts` hold together, and their types: the first of the two passes.
    pub(crate) fn schema(
        &self,
        format: FileFormat,
        parts: &[Part<'_>],
    ) -> Result<Vec<(String, ColumnType)>, TextError> {
        let plan = self.plan(format, parts)?;
        Ok(plan.columns.into_iter().map(|c| (c.name, c.ty)).collect())
    }

    /// Every row of `parts`, in their order, into the frame `into` builds.
    pub(crate) fn load(
        &self,
        format: FileFormat,
        parts: &[Part<'_>],
        into: Box<dyn FrameBuilder>,
    ) -> Result<Arc<dyn Frame>, TextError> {
        self.load_each(format, parts, into, || ())
    }

    /// [`TextRead::load`], calling `done` when every row of a part is in: what a builder that
    /// must know which part a row came from is told by.
    pub(crate) fn load_each(
        &self,
        format: FileFormat,
        parts: &[Part<'_>],
        mut into: Box<dyn FrameBuilder>,
        done: impl Fn(),
    ) -> Result<Arc<dyn Frame>, TextError> {
        let plan = self.plan(format, parts)?;
        if let Some(most) = plan.bounds.held {
            let held = shape::held(&plan.columns, plan.rows, into.layout());
            if held > most {
                return Err(TextError::Unreadable(format!(
                    "its {} rows of {} columns would hold {held} bytes in memory, over this \
                     source's limit of {most} bytes",
                    plan.rows,
                    plan.columns.len()
                )));
            }
        }
        // A plain CSV that nobody bounded is laid out as it always has been: the backend guesses
        // at its text. Whatever is held to a limit is sized by what was counted against it.
        let sized = plan.bounds.held.is_some();
        shape::begin(&plan.columns, plan.rows, sized, &mut *into);
        for part in parts {
            let text = match &plan.text {
                Some(text) => Cow::Borrowed(&**text),
                None => decode(part.bytes, format, plan.bounds.text).map_err(|e| part.named(e))?,
            };
            match &plan.names {
                Names::Csv(names) => {
                    let dialect = self.dialect.of(part.file);
                    csv::fill(&text, dialect, &plan.columns, names, &mut *into)
                        .map_err(|e| e.to_string())
                }
                Names::Json(tree) => json::fill(
                    &text,
                    self.records.as_deref(),
                    &plan.columns,
                    tree,
                    &mut *into,
                ),
            }
            .map_err(|why| part.named(TextError::Unreadable(why)))?;
            done();
        }
        Ok(into.finish())
    }

    /// The first pass, over every part.
    fn plan<'a>(&self, format: FileFormat, parts: &[Part<'a>]) -> Result<Plan<'a>, TextError> {
        self.check(format)?;
        let compressed = parts.iter().any(|p| Codec::of(p.bytes).is_some());
        let bounds = self.bounds(format, compressed, parts.len() > 1);
        let mut probe = match format {
            FileFormat::Json => Probe::Json(json::Probe::new(&self.text, self.records.as_deref())),
            _ => Probe::Csv(csv::Probe::default()),
        };
        let mut read = 0u64;
        let mut kept = None;
        for part in parts {
            let text = decode(part.bytes, format, bounds.text).map_err(|e| part.named(e))?;
            read = read.saturating_add(text.len() as u64);
            if let Some(most) = bounds.text.filter(|most| read > *most) {
                return Err(part.named(TextError::Unreadable(format!(
                    "with what comes before it, it is {read} bytes of text, over this source's \
                     limit of {most} bytes"
                ))));
            }
            if self.unnamed && json::opens_with_a_document(&text) {
                return Err(part.named(TextError::Misconfigured(
                    "it is JSON, and without a `format` it would be read as CSV; add `format = \
                     \"json\"`"
                        .to_string(),
                )));
            }
            let (seen, rows) = match &mut probe {
                Probe::Csv(p) => (
                    p.see(&text, self.dialect.of(part.file), bounds.rows)
                        .map_err(|e| e.to_string()),
                    p.rows(),
                ),
                Probe::Json(p) => (p.see(&text, bounds.rows), p.rows()),
            };
            seen.map_err(|why| part.named(TextError::Unreadable(why)))?;
            if let Some(most) = bounds.rows.filter(|most| rows > *most) {
                return Err(TextError::Unreadable(format!(
                    "it holds more than {most} rows, this source's limit; a dashboard is meant \
                     to read an aggregated table"
                )));
            }
            if parts.len() == 1 {
                kept = Some(text);
            }
        }
        let (mut columns, names, rows) = match probe {
            Probe::Csv(p) => {
                let rows = p.rows();
                let (columns, names) = p.settle(&self.text);
                (columns, Names::Csv(names), rows)
            }
            Probe::Json(p) => {
                let rows = p.rows();
                let (columns, tree) = p.settle().map_err(TextError::Unreadable)?;
                (columns, Names::Json(tree), rows)
            }
        };
        if columns.is_empty() {
            // Only JSON gets here, with no rows: a CSV has a header or is refused.
            if self.declared.is_empty() {
                return Err(TextError::Unreadable(
                    "it holds no rows, and JSON names its columns only in its rows; declare them \
                     with `[[source.column]]` to start from an empty source"
                        .to_string(),
                ));
            }
            columns = self
                .declared
                .iter()
                .map(|(name, ty)| Planned::empty(name.clone(), *ty))
                .collect();
        }
        Ok(Plan {
            columns,
            rows,
            names,
            bounds,
            text: kept,
        })
    }
}
