//! The `key=value` directories of an object's key, as columns beside the ones its file has.
//!
//! ```text
//!   orders/dt=2026-12-21/region=eu/part-0.parquet     id  amount │ dt          region
//!                                                     1    9.50  │ 2026-12-21  eu
//!                                                     2   12.00  │ 2026-12-21  eu
//! ```
//!
//! Spark, Athena and Firehose write a partitioned table this way, and leave the partition's
//! columns out of the files, because the path already says them. A source names the ones it wants
//! ([`BucketSource::with_partitions`]) and gets those: which directories mean something is the
//! writer's convention and not this crate's to guess.
//!
//! **What a directory says.** Its name and its value are what is either side of the first `=`,
//! with `%XX` escapes undone — Spark writes a time's `:` as `%3A` — and nothing else: a `+` is a
//! `+`. `__HIVE_DEFAULT_PARTITION__` is how every one of those writers spells a null; no value at
//! all is one too, as an empty field of a CSV is. The directories beneath the source's prefix are
//! looked in first and then the prefix's own, so that a source pointed at one partition of a
//! table still knows which one it is.
//!
//! **What type it is.** What a CSV column of the same values would be, decided over every object
//! that matched — not only the newest or the last few that are read, or `hour=09` would be text
//! and an hour later `hour=10` a number — with one difference: a value that would not print back as it was written keeps its
//! column text. `01` and `1.10` in a path are a month and a version, and no reader of the path
//! would call them 1 and 1.1. A declared column is the type it is declared, if every value reads
//! as that; one that does not is left as it is, for the declaration's own check to refuse.
//!
//! **What it costs.** The columns are begun once the last row of the last object is in, when how
//! many rows each value stands for is known: so a million rows of ninety days are a dictionary of
//! ninety strings where the backend has dictionaries.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use dagpane_core::frame::{ColumnHint, Frame, FrameBuilder, Layout};
use dagpane_core::ColumnType;

use super::listing::Object;
use super::{BucketSource, Selection};
use crate::read::TextRead;
use crate::shape::{self, ColumnProbe, Planned, Reads};
use crate::text::unescaped;
use crate::SourceError;

/// What Hive, and everything that writes its layout, calls the directory of a null.
const NULL: &str = "__HIVE_DEFAULT_PARTITION__";

/// One named partition over the objects selected.
pub(super) struct Partition {
    name: String,
    ty: ColumnType,
    /// Each object's value, in the objects' order.
    values: Vec<Option<String>>,
}

impl BucketSource {
    /// Make a column of each of these `key=value` directories: `dt` of
    /// `orders/dt=2026-12-21/part-0.parquet`. They come after the objects' own columns, in this
    /// order, whatever [`BucketSource::with_columns`] names; none is asked of a file, even one
    /// that names or declares it. An empty list is a source with no such columns.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a name that is empty, is given twice, or is not a
    /// name: a `/` or an `=` in it is a piece of a path.
    pub fn with_partitions(mut self, names: Vec<String>) -> Result<BucketSource, SourceError> {
        for (i, name) in names.iter().enumerate() {
            let wrong = if name.is_empty() {
                "`partitions` names a directory with an empty name, which no key has".to_string()
            } else if name.contains(['/', '=']) {
                format!(
                    "`partitions` names `{name}`, which is a piece of a path; a partition is named \
                     by what is before its `=`, as `dt` is for `dt=2026-12-21/`"
                )
            } else if names[..i].contains(name) {
                format!("`partitions` names `{name}` twice")
            } else {
                continue;
            };
            return Err(self.misconfigured(wrong));
        }
        self.partitions = names;
        self.ask_files_for_their_own();
        Ok(self)
    }

    /// Take the partitions out of the columns asked of a Parquet object, which does not have
    /// them. Called by whatever sets either, so that it does not matter which is set first.
    pub(super) fn ask_files_for_their_own(&mut self) {
        let partitions = &self.partitions;
        let asked = [&mut self.columns, &mut self.parquet_columns];
        for columns in asked.into_iter().flatten() {
            columns.retain(|name| !partitions.contains(name));
        }
    }

    /// What a text object is read with: the declared columns are its shape when no object has a
    /// row, and the partitions are not part of that.
    pub(super) fn text_read(&self) -> Cow<'_, TextRead> {
        if self.partitions.is_empty() {
            return Cow::Borrowed(&self.read);
        }
        let mut read = self.read.clone();
        read.declared
            .retain(|(name, _)| !self.partitions.contains(name));
        Cow::Owned(read)
    }

    /// What the values of each partition named read as together, over `objects`. One that has no
    /// such directory says nothing here: it is refused if it is read.
    pub(super) fn partition_types(&self, objects: &[Object]) -> Vec<ColumnType> {
        let read_as = |name: &String| {
            let mut probe = ColumnProbe::new();
            for object in objects {
                if let Ok(Some(value)) = self.partition_value(&object.key, name) {
                    probe.see(&value, prints_back_as(&value));
                }
            }
            probe.planned(String::new(), false).ty
        };
        self.partitions.iter().map(read_as).collect()
    }

    /// Every partition named, over the objects selected. Nothing is fetched: the keys say it all.
    pub(super) fn partitions_of(
        &self,
        selection: &Selection,
    ) -> Result<Vec<Partition>, SourceError> {
        if self.partitions.is_empty() {
            return Ok(Vec::new());
        }
        if self.columns.as_ref().is_some_and(Vec::is_empty) {
            return Err(self.misconfigured(
                "`columns` names only partitions, and a row is a row of a file; name one of the \
                 objects' own columns beside them, or leave `columns` out"
                    .to_string(),
            ));
        }
        self.partitions
            .iter()
            .zip(&selection.partition_types)
            .map(|(name, inferred)| {
                let values = selection
                    .objects
                    .iter()
                    .map(|object| self.partition_value(&object.key, name))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(Partition {
                    name: name.clone(),
                    ty: self.partition_type(name, &values, *inferred),
                    values,
                })
            })
            .collect()
    }

    /// What `key` says `name` is.
    fn partition_value(&self, key: &str, name: &str) -> Result<Option<String>, SourceError> {
        let (above, below) = match key.strip_prefix(self.directory()) {
            Some(below) => (self.directory(), below),
            None => ("", key),
        };
        // The last part of a key is the object's name, whatever is in it.
        let below = below
            .rsplit_once('/')
            .map_or("", |(directories, _)| directories);
        for directories in [below, above] {
            let mut found: Option<Cow<'_, str>> = None;
            for (_, value) in named(directories).filter(|(have, _)| have == name) {
                match &found {
                    Some(first) if *first != value => {
                        return Err(self.unreadable(format!(
                            "`{key}` says `{name}` twice, `{first}` and then `{value}`, and \
                             `partitions` names it as one column"
                        )))
                    }
                    _ => found = Some(value),
                }
            }
            if let Some(value) = found {
                return Ok((!value.is_empty() && value != NULL).then(|| value.into_owned()));
            }
        }
        let has: Vec<String> = named(above)
            .chain(named(below))
            .map(|(name, _)| format!("`{name}=`"))
            .collect();
        Err(self.unreadable(format!(
            "`partitions` names `{name}`, and `{key}` is under no `{name}=` directory; {}",
            if has.is_empty() {
                "it is under none of that form".to_string()
            } else {
                format!("it is under {}", has.join(", "))
            }
        )))
    }

    /// The type `name` is declared, or the one it was `inferred` to have.
    fn partition_type(
        &self,
        name: &str,
        values: &[Option<String>],
        inferred: ColumnType,
    ) -> ColumnType {
        let declared = self.read.declared.iter().find(|(have, _)| have == name);
        if self.read.text.contains(name) {
            return ColumnType::Text;
        }
        // A feed's columns are declared for a reader that decides for itself what the ones that
        // only order it are, so a declaration that does not hold is not refused here.
        if let Some((_, ty)) = declared {
            if values.iter().flatten().all(|value| reads_as(*ty, value)) {
                return *ty;
            }
        }
        inferred
    }

    /// `schema`, the objects' own, with the partitions after it.
    pub(super) fn beside(
        &self,
        mut schema: Vec<(String, ColumnType)>,
        partitions: Vec<Partition>,
    ) -> Result<Vec<(String, ColumnType)>, SourceError> {
        for partition in partitions {
            if schema.iter().any(|(name, _)| *name == partition.name) {
                return Err(self.unreadable(already_has(&partition.name)));
            }
            schema.push((partition.name, partition.ty));
        }
        Ok(schema)
    }
}

/// The objects have a column their keys name too, and which of the two is meant is not for this
/// to say.
pub(super) fn already_has(name: &str) -> String {
    format!(
        "the objects have a column `{name}` of their own, and `partitions` makes one of that name \
         from their keys; leave it out of `partitions` to read theirs"
    )
}

/// The `key=value` directories of a path, in its order, their escapes undone.
fn named(directories: &str) -> impl Iterator<Item = (Cow<'_, str>, Cow<'_, str>)> {
    directories
        .split('/')
        .filter_map(|directory| directory.split_once('='))
        .map(|(name, value)| (unescaped(name), unescaped(value)))
}

/// What `value` could be read as and be written again exactly as it was.
fn prints_back_as(value: &str) -> Reads {
    Reads {
        int: value.parse::<i64>().is_ok_and(|v| v.to_string() == value),
        float: value.parse::<f64>().is_ok_and(|v| v.to_string() == value),
        boolean: value == "true" || value == "false",
    }
}

/// Whether `value` reads as a `ty` at all: what a declared column asks.
fn reads_as(ty: ColumnType, value: &str) -> bool {
    match ty {
        ColumnType::Int => value.parse::<i64>().is_ok(),
        ColumnType::Float => value.parse::<f64>().is_ok(),
        ColumnType::Bool => boolean(value).is_some(),
        ColumnType::Text => true,
    }
}

/// `true` and `false`, in any case, as a CSV has them.
fn boolean(value: &str) -> Option<bool> {
    let is = |word| value.eq_ignore_ascii_case(word);
    is("true").then_some(true).or(is("false").then_some(false))
}

// ---------------------------------------------------------------------------
// Into the frame
// ---------------------------------------------------------------------------

/// How the rows a load read fall among its objects, and what the partitions made of that: shared
/// between the load, which knows where an object ends, and the builder, which counts rows.
#[derive(Default)]
pub(super) struct Tally {
    rows: Cell<u64>,
    /// The rows there were once each object was in.
    ends: RefCell<Vec<u64>>,
    refused: RefCell<Option<String>>,
}

impl Tally {
    /// Every row of the next object is in.
    pub(super) fn object_done(&self) {
        self.ends.borrow_mut().push(self.rows.get());
    }

    /// The next object has this many rows, and no column of its own to count them by.
    pub(super) fn object_of(&self, rows: u64) {
        self.rows.set(self.rows.get() + rows);
        self.object_done();
    }

    /// Why the frame finished is not to be used.
    pub(super) fn refusal(&self) -> Option<String> {
        self.refused.take()
    }

    /// How many rows each object has, as far as the last one that has any.
    fn runs(&self) -> Vec<u64> {
        let mut before = 0;
        let mut runs: Vec<u64> = self
            .ends
            .take()
            .into_iter()
            .map(|end| end - std::mem::replace(&mut before, end))
            .collect();
        // An object read alone is not marked: what is left is its rows.
        runs.push(self.rows.get() - before);
        runs
    }
}

/// `into`, which will have `partitions` beside whatever columns it is given — or `into` itself,
/// when there are none.
pub(super) fn beside(
    into: Box<dyn FrameBuilder>,
    partitions: Vec<Partition>,
    tally: &Rc<Tally>,
    max_bytes: u64,
) -> Box<dyn FrameBuilder> {
    if partitions.is_empty() {
        return into;
    }
    Box::new(Beside {
        inner: into,
        begun: 0,
        partitions,
        tally: Rc::clone(tally),
        max_bytes,
    })
}

/// The caller's builder, filled by the objects' readers as if it were theirs alone. The
/// partitions go in when it is finished.
struct Beside {
    inner: Box<dyn FrameBuilder>,
    /// Columns begun: where the partitions' will start.
    begun: usize,
    partitions: Vec<Partition>,
    tally: Rc<Tally>,
    max_bytes: u64,
}

impl Beside {
    /// A row is counted by its first column, which a reader fills in every row, null or not.
    fn count(&self, col: usize) {
        if col == 0 {
            self.tally.rows.set(self.tally.rows.get() + 1);
        }
    }

    /// The partitions as columns of the rows there turned out to be.
    fn planned(&self, runs: &[u64]) -> Vec<Planned> {
        self.partitions
            .iter()
            .map(|p| {
                let runs = p.values.iter().zip(runs);
                let filled = runs.filter_map(|(value, &rows)| Some((value.as_deref()?, rows)));
                Planned::repeated(p.name.clone(), p.ty, filled)
            })
            .collect()
    }
}

impl FrameBuilder for Beside {
    fn begin_column(&mut self, name: &str, ty: ColumnType, hint: ColumnHint) -> usize {
        if self.partitions.iter().any(|p| p.name == name) {
            self.tally
                .refused
                .borrow_mut()
                .get_or_insert_with(|| already_has(name));
        }
        self.begun += 1;
        self.inner.begin_column(name, ty, hint)
    }

    fn push_int(&mut self, col: usize, v: Option<i64>) {
        self.count(col);
        self.inner.push_int(col, v);
    }

    fn push_float(&mut self, col: usize, v: Option<f64>) {
        self.count(col);
        self.inner.push_float(col, v);
    }

    fn push_bool(&mut self, col: usize, v: Option<bool>) {
        self.count(col);
        self.inner.push_bool(col, v);
    }

    fn push_text(&mut self, col: usize, v: Option<&str>) {
        self.count(col);
        self.inner.push_text(col, v);
    }

    fn finish(mut self: Box<Self>) -> Arc<dyn Frame> {
        let runs = self.tally.runs();
        let rows = self.tally.rows.get();
        let columns = self.planned(&runs);
        // Asked before any of it is allocated: a value in a key is a few bytes of a listing, and
        // a string a row in a backend that holds them so.
        let held = shape::held(&columns, rows, self.inner.layout());
        if held > self.max_bytes {
            self.tally.refused.borrow_mut().get_or_insert_with(|| {
                format!(
                    "`partitions` would hold {held} bytes in memory over the {rows} rows read, \
                     over this source's limit of {} bytes",
                    self.max_bytes
                )
            });
        }
        if self.tally.refused.borrow().is_some() {
            return self.inner.finish();
        }
        let inner = &mut *self.inner;
        shape::begin(&columns, rows, true, inner);
        for (col, partition) in (self.begun..).zip(&self.partitions) {
            for (value, &rows) in partition.values.iter().zip(&runs) {
                let value = value.as_deref();
                match partition.ty {
                    ColumnType::Int => {
                        let v = value.and_then(|v| v.parse().ok());
                        (0..rows).for_each(|_| inner.push_int(col, v));
                    }
                    ColumnType::Float => {
                        let v = value.and_then(|v| v.parse().ok());
                        (0..rows).for_each(|_| inner.push_float(col, v));
                    }
                    ColumnType::Bool => {
                        let v = value.and_then(boolean);
                        (0..rows).for_each(|_| inner.push_bool(col, v));
                    }
                    ColumnType::Text => (0..rows).for_each(|_| inner.push_text(col, value)),
                }
            }
        }
        // Several objects are held to the limit between them, and this is part of what they hold.
        // One alone is what its reader let through, which for a plain CSV is any size.
        let several = self.partitions.iter().any(|p| p.values.len() > 1);
        let frame = self.inner.finish();
        let held = frame.memory_size() as u64;
        if several && held > self.max_bytes {
            self.tally.refused.replace(Some(format!(
                "the objects selected and their `partitions` hold {held} bytes together, over \
                 this source's limit of {} bytes",
                self.max_bytes
            )));
        }
        frame
    }

    fn layout(&self) -> Layout {
        self.inner.layout()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(uri: &str, names: &[&str]) -> BucketSource {
        BucketSource::new(uri)
            .unwrap()
            .with_partitions(names.iter().map(ToString::to_string).collect())
            .unwrap()
    }

    /// What `key` says `dt` is to a source at `uri`.
    fn dt(uri: &str, key: &str) -> Result<Option<String>, String> {
        source(uri, &["dt"])
            .partition_value(key, "dt")
            .map_err(|e| e.to_string())
    }

    #[test]
    fn a_value_is_what_is_after_the_first_equals_with_its_escapes_undone() {
        let value = |directory: &str| {
            dt("s3://lake/o/", &format!("o/{directory}/part-0.csv"))
                .unwrap()
                .unwrap()
        };
        assert_eq!(value("dt=2026-12-21"), "2026-12-21");
        assert_eq!(value("dt=2026-12-21 10%3A05%3a00"), "2026-12-21 10:05:00");
        assert_eq!(value("dt=a=b"), "a=b");
        assert_eq!(value("dt=a+b"), "a+b", "an escape is `%XX`, and only that");
        assert_eq!(value("dt=100%"), "100%");
        assert_eq!(value("dt=%zz%+5%4"), "%zz%+5%4");
        assert_eq!(value("dt=caf%C3%A9"), "café");
        assert_eq!(value("dt=%FF%41"), "%FF%41", "not UTF-8 once undone");
        assert_eq!(value("d%74=1"), "1", "a name is escaped as a value is");
        assert_eq!(value("dt=naïve"), "naïve");
    }

    #[test]
    fn a_null_is_the_directory_hive_gives_one_or_no_value() {
        let value = |v: &str| dt("s3://lake/o/", &format!("o/dt={v}/part-0.csv")).unwrap();
        assert_eq!(value("__HIVE_DEFAULT_PARTITION__"), None);
        assert_eq!(value(""), None);
        assert_eq!(value("null").as_deref(), Some("null"));
    }

    #[test]
    fn a_value_is_looked_for_beneath_the_prefix_and_then_in_it() {
        let found = |uri, key| dt(uri, key).unwrap().unwrap();
        assert_eq!(found("s3://lake/o/dt=1/", "o/dt=1/region=eu/p.csv"), "1");
        assert_eq!(found("s3://lake/o/dt=1/p.csv", "o/dt=1/p.csv"), "1");
        // A prefix that stops inside a value does not cut it.
        assert_eq!(
            found("s3://lake/o/dt=2026-1", "o/dt=2026-12/p.csv"),
            "2026-12"
        );
        assert_eq!(found("s3://lake/dt=9/o/", "dt=9/o/dt=1/p.csv"), "1");
        assert_eq!(found("s3://lake/o/", "o/dt=1/dt=1/p.csv"), "1");

        let refused = |uri, key| dt(uri, key).unwrap_err();
        let why = refused("s3://lake/o/", "o/dt=1/dt=2/p.csv");
        assert!(why.contains("says `dt` twice, `1` and then `2`"), "{why}");
        // The object's own name is not a directory, and neither is the bucket.
        let why = refused("s3://lake/o/", "o/region=eu/dt=1.csv");
        assert!(
            why.contains("`o/region=eu/dt=1.csv` is under no `dt=` directory")
                && why.contains("it is under `region=`"),
            "{why}"
        );
        let why = refused("s3://lake/", "p.csv");
        assert!(why.contains("under none of that form"), "{why}");
        // The case is the writer's, and the message shows it.
        assert!(refused("s3://lake/", "DT=1/p.csv").contains("under `DT=`"));
    }

    #[test]
    fn a_column_is_what_a_csvs_would_be_unless_it_would_not_print_back() {
        use ColumnType::{Bool, Float, Int, Text};
        let ty = |values: &[&str]| {
            let objects: Vec<_> = values
                .iter()
                .map(|v| Object {
                    key: format!("x={v}/p.csv"),
                    size: 0,
                    etag: String::new(),
                    last_modified: String::new(),
                })
                .collect();
            source("s3://lake/", &["x"]).partition_types(&objects)[0]
        };
        assert_eq!(ty(&["2025", "2026"]), Int);
        assert_eq!(ty(&["-3", "", "10"]), Int);
        assert_eq!(ty(&["1", "1.5"]), Float);
        assert_eq!(ty(&["true", "false"]), Bool);
        assert_eq!(ty(&["2026-12-21"]), Text);
        assert_eq!(ty(&["", ""]), Text);
        for written in ["01", "+5", "1.0", "1.10", "1e3", "True", " 1"] {
            assert_eq!(ty(&[written]), Text, "{written}");
            assert_eq!(ty(&["7", written]), Text, "{written}");
        }
        // Past an `i64`, digits are kept rather than rounded.
        assert_eq!(ty(&["12345678901234567890"]), Text);
        assert_eq!(ty(&["9007199254740993", "0.5"]), Text);
    }

    #[test]
    fn a_declared_type_wins_where_every_value_reads_as_it() {
        let declared = |ty: ColumnType, value: &str| {
            source("s3://lake/", &["x"])
                .with_text_columns((ty == ColumnType::Text).then(|| "x".to_string()))
                .with_declared_columns(vec![("x".to_string(), ty)])
                .partition_type("x", &[Some(value.to_string()), None], ColumnType::Text)
        };
        assert_eq!(declared(ColumnType::Int, "01"), ColumnType::Int);
        assert_eq!(declared(ColumnType::Float, "7"), ColumnType::Float);
        assert_eq!(declared(ColumnType::Bool, "True"), ColumnType::Bool);
        assert_eq!(declared(ColumnType::Text, "7"), ColumnType::Text);
        // Left as it is, for what holds a read to its declaration to refuse by name.
        assert_eq!(declared(ColumnType::Int, "2026-12"), ColumnType::Text);
    }

    #[test]
    fn a_file_is_asked_for_its_own_columns_whichever_is_said_first() {
        let names =
            |names: &[&str]| -> Vec<String> { names.iter().map(ToString::to_string).collect() };
        let bare = || BucketSource::new("s3://lake/o/").unwrap();
        for src in [
            bare()
                .with_columns(names(&["dt", "id"]))
                .with_parquet_columns(names(&["id", "dt"]))
                .with_partitions(names(&["dt"]))
                .unwrap(),
            source("s3://lake/o/", &["dt"])
                .with_columns(names(&["dt", "id"]))
                .with_parquet_columns(names(&["id", "dt"])),
        ] {
            assert_eq!(src.columns, Some(names(&["id"])));
            assert_eq!(src.parquet_columns, Some(names(&["id"])));
        }
        // Declared columns that are all partitions leave nothing of a file to be read.
        let src = source("s3://lake/o/", &["dt"]).with_parquet_columns(names(&["dt"]));
        assert_eq!(src.parquet_columns, Some(Vec::new()));
        assert!(src.only_partitions());
        // With no partitions, nothing is touched.
        let src = bare().with_partitions(Vec::new()).unwrap();
        assert_eq!(src.with_columns(Vec::new()).columns, Some(Vec::new()));
    }

    #[test]
    fn a_name_that_no_directory_has_is_refused() {
        let refused = |names: &[&str]| {
            let names = names.iter().map(ToString::to_string).collect();
            let err = BucketSource::new("s3://lake/o/")
                .unwrap()
                .with_partitions(names)
                .unwrap_err();
            assert!(matches!(err, SourceError::Misconfigured { .. }), "{err:?}");
            err.to_string()
        };
        assert!(refused(&["dt", "region", "dt"]).contains("`dt` twice"));
        assert!(refused(&["dt", ""]).contains("an empty name"));
        assert!(refused(&["dt=2026-12-21"]).contains("a piece of a path"));
        assert!(refused(&["orders/dt"]).contains("a piece of a path"));
    }
}
