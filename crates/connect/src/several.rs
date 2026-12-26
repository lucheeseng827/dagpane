//! What a prefix of a bucket and a folder on disk have in common: which names under them are data,
//! and how several Parquet files become one frame.
//!
//! A Parquet file says what its columns are, so the first file's are the source's and a later one
//! that differs is refused. Text says nothing: its columns are what all of the files hold together,
//! which `crate::read` decides.

use std::collections::BTreeMap;

#[cfg(any(feature = "bucket", feature = "parquet"))]
pub(crate) use self::concat::{load_each, one_schema, Limits, Several};

/// Whether a file is read, by the last part of its name: what `pattern` matches, or without one
/// whatever does not start with `_` or `.`, the convention that hides `_SUCCESS` and `.crc` files.
pub(crate) fn wanted(pattern: Option<&str>, name: &str) -> bool {
    match pattern {
        Some(pattern) => glob(pattern, name),
        None => !name.starts_with(['_', '.']),
    }
}

/// Whether a directory is a writer's own rather than a part of what it wrote: `_temporary/`,
/// where Spark keeps the files of a write that has not finished, `_spark_metadata/`,
/// `.hive-staging_…/`. A column may be called `_day`, so — as Spark has it — `_day=1/` is not.
pub(crate) fn hidden(directory: &str) -> bool {
    directory.starts_with('.') || (directory.starts_with('_') && !directory.contains('='))
}

/// The lake tables a listing shows, each by the prefix its files are under, and what it is: a
/// Delta table keeps its log in `_delta_log/`, an Iceberg one its versions in
/// `metadata/*.metadata.json`. Which of their data files are rows, and which rows of them have
/// been deleted, only those say.
pub(crate) fn lake_tables<'a>(
    listed: impl IntoIterator<Item = &'a str>,
) -> BTreeMap<String, &'static str> {
    let mut tables = BTreeMap::new();
    for key in listed {
        let (directory, name) = key.rsplit_once('/').unwrap_or(("", key));
        // With a slash before it as after it, a folder is found whole, at the root as anywhere;
        // what precedes it is then as long as the prefix the table is under.
        if let Some(at) = format!("/{directory}/").find("/_delta_log/") {
            tables
                .entry(key[..at].to_string())
                .or_insert("a Delta Lake");
        } else if directory.rsplit('/').next() == Some("metadata")
            && (name.ends_with(".metadata.json") || name.ends_with(".metadata.json.gz"))
        {
            let table = directory.strip_suffix("metadata").unwrap_or_default();
            tables
                .entry(table.to_string())
                .or_insert("an Apache Iceberg");
        }
    }
    tables
}

/// Why the files of a lake table are not read as they lie; `whole` is what a table at the root is
/// called.
pub(crate) fn lake_refusal(table: &str, format: &str, whole: &str) -> String {
    format!(
        "{} is {format} table, and `select = \"all\"` would read the files in it as they lie, \
         with the rows the table has since deleted or replaced; publish a mart from it as plain \
         files, or read it through the engine that owns it",
        match table {
            "" => whole.to_string(),
            table => format!("`{table}`"),
        }
    )
}

/// `name` against `pattern`: `*` any run of characters, `?` any one, everything else itself.
fn glob(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < n.len() {
        match p.get(i) {
            Some('*') => {
                star = Some((i, j));
                i += 1;
            }
            Some(&c) if c == '?' || c == n[j] => {
                i += 1;
                j += 1;
            }
            _ => match star {
                Some((si, sj)) => {
                    i = si + 1;
                    j = sj + 1;
                    star = Some((si, sj + 1));
                }
                None => return false,
            },
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

#[cfg(any(feature = "bucket", feature = "parquet"))]
mod concat {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use dagpane_core::frame::{ColumnHint, Frame, FrameBuilder, Layout, TableBuilder};
    use dagpane_core::ColumnType;

    use crate::SourceError;

    /// What a source of several files may hold.
    #[derive(Clone, Copy, Debug)]
    pub(crate) struct Limits {
        pub(crate) rows: u64,
        pub(crate) bytes: u64,
    }

    /// The files of a source, as an error speaks of them.
    #[derive(Clone, Copy)]
    pub(crate) struct Several<'a, T> {
        /// `objects` or `files`.
        pub(crate) what: &'static str,
        pub(crate) items: &'a [T],
        pub(crate) name: fn(&T) -> &str,
        /// The source's own [`SourceError::Unreadable`].
        pub(crate) unreadable: &'a dyn Fn(String) -> SourceError,
    }

    /// The frame `all` builds: the caller's builder, filled by each file in turn.
    struct Concat {
        what: &'static str,
        inner: Box<dyn FrameBuilder>,
        /// The first file's columns, which every later one must have.
        schema: Vec<(String, ColumnType)>,
        first: String,
        /// The first difference found, which refuses the source.
        mismatch: Option<String>,
        /// Rows pushed so far: values pushed into the first column.
        rows: u64,
        /// What the frame holds so far, counted as the reader counts it under [`Part::layout`]:
        /// a number's slot, a boolean's, a text's and its bytes.
        held: u64,
        /// Those slots' sizes, from the caller's builder's layout.
        slots: (u64, u64, u64),
    }

    /// One file's view of [`Concat`]: the first file begins the columns, every later one is
    /// checked against them, column for column, and pushes into the same ones.
    struct Part {
        shared: Rc<RefCell<Concat>>,
        name: String,
        first: bool,
        begun: usize,
    }

    impl Part {
        fn differs(&self, concat: &mut Concat, why: String) {
            concat.mismatch.get_or_insert_with(|| {
                format!(
                    "`select = \"all\"` reads {} of one shape, and `{}` {why} where `{}` has the \
                 source's columns",
                    concat.what, self.name, concat.first
                )
            });
        }
    }

    impl FrameBuilder for Part {
        fn begin_column(&mut self, name: &str, ty: ColumnType, hint: ColumnHint) -> usize {
            let i = self.begun;
            self.begun += 1;
            let shared = Rc::clone(&self.shared);
            let mut concat = shared.borrow_mut();
            if self.first {
                concat.schema.push((name.to_string(), ty));
                // Sized for the rows this file has: later files grow the buffers. Text is
                // never hinted to be a dictionary, because the next file's values are not known.
                return concat.inner.begin_column(
                    name,
                    ty,
                    ColumnHint {
                        rows: hint.rows,
                        ..ColumnHint::default()
                    },
                );
            }
            match concat.schema.get(i).cloned() {
                Some((n, t)) if n == name && t == ty => {}
                Some((n, t)) if n == name => self.differs(
                    &mut concat,
                    format!("has column `{name}` as {ty:?}, not {t:?},"),
                ),
                Some((n, _)) => self.differs(
                    &mut concat,
                    format!("has column `{name}` where the source has `{n}`"),
                ),
                None => self.differs(&mut concat, format!("has an extra column `{name}`")),
            }
            i
        }

        fn push_int(&mut self, col: usize, v: Option<i64>) {
            let mut concat = self.shared.borrow_mut();
            if concat.mismatch.is_none() {
                concat.rows += u64::from(col == 0);
                concat.held = concat.held.saturating_add(concat.slots.0);
                concat.inner.push_int(col, v);
            }
        }

        fn push_float(&mut self, col: usize, v: Option<f64>) {
            let mut concat = self.shared.borrow_mut();
            if concat.mismatch.is_none() {
                concat.rows += u64::from(col == 0);
                concat.held = concat.held.saturating_add(concat.slots.0);
                concat.inner.push_float(col, v);
            }
        }

        fn push_bool(&mut self, col: usize, v: Option<bool>) {
            let mut concat = self.shared.borrow_mut();
            if concat.mismatch.is_none() {
                concat.rows += u64::from(col == 0);
                concat.held = concat.held.saturating_add(concat.slots.1);
                concat.inner.push_bool(col, v);
            }
        }

        fn push_text(&mut self, col: usize, v: Option<&str>) {
            let mut concat = self.shared.borrow_mut();
            if concat.mismatch.is_none() {
                concat.rows += u64::from(col == 0);
                let cost = concat.slots.2 + v.map_or(0, |v| v.len() as u64);
                concat.held = concat.held.saturating_add(cost);
                concat.inner.push_text(col, v);
            }
        }

        /// The file is done: a later one that stopped short of the source's columns is a
        /// mismatch too. The frame is [`Concat`]'s, finished once every file is in.
        fn finish(self: Box<Self>) -> Arc<dyn Frame> {
            let shared = Rc::clone(&self.shared);
            let mut concat = shared.borrow_mut();
            if !self.first && self.begun < concat.schema.len() {
                let missing = concat.schema[self.begun].0.clone();
                self.differs(&mut concat, format!("has no column `{missing}`"));
            }
            Box::new(TableBuilder::new()).finish()
        }

        /// Counted as plain text whatever the backend: whether the frame keeps a column as a
        /// dictionary was decided from the first file, and a later one must not be counted as
        /// if it shared that dictionary.
        fn layout(&self) -> Layout {
            match self.shared.borrow().inner.layout() {
                Layout::Columnar => Layout::PerCell {
                    number: 8,
                    boolean: 1,
                    text: 4,
                },
                per_cell => per_cell,
            }
        }
    }

    /// Every one of `several` into one frame, `load`ing each within what is left of `limits`.
    ///
    /// The byte limit is a running budget: each file may read and hold what the files before it have
    /// not — counted as the reader counts it, a slot a value and a text's bytes — so a small file
    /// beside a large one is never starved, and the frame stays within the limit however they split
    /// it. Rows are counted down the same way.
    pub(crate) fn load_each<T>(
        several: Several<'_, T>,
        limits: Limits,
        into: Box<dyn FrameBuilder>,
        load: impl Fn(&T, Limits, Box<dyn FrameBuilder>) -> Result<(), SourceError>,
    ) -> Result<Arc<dyn Frame>, SourceError> {
        let Several {
            what,
            items,
            name,
            unreadable,
        } = several;
        let slots = match into.layout() {
            Layout::Columnar => (8, 1, 4),
            Layout::PerCell {
                number,
                boolean,
                text,
            } => (number as u64, boolean as u64, text as u64),
        };
        let shared = Rc::new(RefCell::new(Concat {
            what,
            inner: into,
            schema: Vec::new(),
            first: items
                .first()
                .map(|item| name(item).to_string())
                .unwrap_or_default(),
            mismatch: None,
            rows: 0,
            held: 0,
            slots,
        }));
        let mut rows_left = limits.rows;
        for (k, item) in items.iter().enumerate() {
            let budget = limits.bytes.saturating_sub(shared.borrow().held);
            if budget == 0 {
                return Err(unreadable(format!(
                    "the {what} before `{}` fill this source's limit of {} bytes",
                    name(item),
                    limits.bytes
                )));
            }
            let part = Box::new(Part {
                shared: Rc::clone(&shared),
                name: name(item).to_string(),
                first: k == 0,
                begun: 0,
            });
            let left = Limits {
                rows: rows_left.max(1),
                bytes: budget,
            };
            load(item, left, part)?;
            if let Some(why) = shared.borrow_mut().mismatch.take() {
                return Err(unreadable(why));
            }
            let rows = shared.borrow().rows;
            if rows > limits.rows {
                return Err(unreadable(format!(
                    "the {what} selected hold more than this source's limit of {} rows",
                    limits.rows
                )));
            }
            rows_left = limits.rows.saturating_sub(rows);
        }
        let concat = Rc::try_unwrap(shared)
            .map_err(|_| unreadable("a file's reader kept hold of the frame".to_string()))?
            .into_inner();
        let frame = concat.inner.finish();
        if frame.memory_size() as u64 > limits.bytes {
            return Err(unreadable(format!(
                "the {what} selected hold {} bytes together, over this source's limit of {} bytes",
                frame.memory_size(),
                limits.bytes
            )));
        }
        Ok(frame)
    }

    /// The one shape `several` have, by `schema` of each, or which differs and where.
    pub(crate) fn one_schema<T>(
        several: Several<'_, T>,
        schema: impl Fn(&T) -> Result<Vec<(String, ColumnType)>, SourceError>,
    ) -> Result<Vec<(String, ColumnType)>, SourceError> {
        let mut one: Option<(Vec<(String, ColumnType)>, &str)> = None;
        for item in several.items {
            let this = schema(item)?;
            let name = (several.name)(item);
            match &one {
                None => one = Some((this, name)),
                Some((first, of)) if *first != this => {
                    let which = first
                        .iter()
                        .zip(&this)
                        .find(|(a, b)| a != b)
                        .map(|(a, _)| a.0.clone())
                        .or_else(|| first.get(this.len()).map(|c| c.0.clone()))
                        .or_else(|| this.get(first.len()).map(|c| c.0.clone()))
                        .unwrap_or_default();
                    return Err((several.unreadable)(format!(
                        "`select = \"all\"` reads {} of one shape, and `{name}` differs from \
                         `{of}` at column `{which}`",
                        several.what
                    )));
                }
                Some(_) => {}
            }
        }
        Ok(one.map(|(schema, _)| schema).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_as_a_shell_does() {
        assert!(glob("*.parquet", "part-00000.parquet"));
        assert!(!glob("*.parquet", "part-00000.parquet.crc"));
        assert!(glob("part-?????.csv", "part-00001.csv"));
        assert!(!glob("part-?????.csv", "part-001.csv"));
        assert!(glob("*", ""));
        assert!(glob("a*b*c", "aXXbYYc"));
        assert!(!glob("a*b*c", "aXXbYY"));
        assert!(glob("*_*", "dt_2026"));
    }
}
