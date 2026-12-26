//! What a source declares itself to be, and the check every read of it is put through.
//!
//! `[[source.column]]` entries name the columns a source's rows must have, and their types.
//! **With them, the declaration is the source's schema**: the app is compiled against the
//! declared columns, in the declared order, and every read — the one at compile, and each
//! refresh's — is held to them before anything sees it.
//!
//! ```text
//!   read ──> declared column missing, or of another type? ──yes──> refused, by column
//!                         │
//!                         no
//!                         │
//!            the declared columns, in declared order ──> the app
//!            any column not declared ──> dropped, and reported
//! ```
//!
//! A refusal at compile is `dagpane check` failing; a refusal at refresh keeps the rows the
//! app had, as any failed read does. A column the producer *added* is not a refusal: nothing in
//! the app can name a column the declaration does not, so it is dropped and said to have been,
//! and the dashboard keeps working while somebody decides whether to declare it. A column
//! *removed* or *retyped* is the case that stays refused — that is the one that would otherwise
//! reach a cell and fail there.
//!
//! A declaration also tells the reader three things before it reads, which no check after it
//! could recover (the manifest passes them on): a CSV or JSON column declared `text` is read as
//! written rather than inferred, so a zip code keeps its leading zero and an object in a JSON row
//! stays one column of JSON; a JSON source that holds no rows, and so names no column, has the
//! declared ones; and a Parquet source that names no `columns` reads only the declared ones, so a
//! column it does not declare is never read — and never a reason to refuse the file.
//!
//! Two differences inference makes are not refused, because a source cannot choose how its CSV or
//! JSON is inferred and a declaration exists to say what the column *is*: an `int` column where
//! `float` is declared — whole numbers in that export — is read as floats, and a column with no
//! value in any row — which is read as text — is read as nulls of the declared type. A key that
//! no row of a JSON source has is not such a column: nothing says it was ever there. Any
//! other difference is refused: an `int` column declared `text` from a source whose types are
//! its own (Parquet, SQL), or from rows a host supplied without telling its reader — turning
//! a parsed value back into text would show something other than what was written.
//!
//! The check is on the rows, after the reader, so what a reader refuses first is still
//! refused: a Parquet column dagpane does not map that `columns` names, and, under a bucket's
//! `select = "all"`, a Parquet object whose columns as read — the declared ones — differ from the
//! first object's. CSV and JSON objects are read together: a column is decided over all of them,
//! and is null in the rows of one that lacks it.
//!
//! No declaration, no check: a source with no `[[source.column]]` entries is read as it always
//! was, and a refresh refuses any change to its columns at all.

use std::borrow::Cow;
use std::sync::Arc;

use dagpane_core::frame::Frame;
use dagpane_core::{Column, ColumnData, ColumnType};

/// The most characters of a column name from the data that a message shows: the data is not
/// the app author's, and a message goes to a log line and a page.
const SHOWN_NAME: usize = 64;

/// The most of a read's columns a message lists.
const SHOWN_COLUMNS: usize = 12;

/// A source's declared columns: names, unique and non-empty, with their types, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Declared {
    columns: Arc<[(String, ColumnType)]>,
}

/// A read, held to a declaration.
#[derive(Debug)]
pub struct Conformed {
    /// The declared columns, in declared order.
    pub frame: Arc<dyn Frame>,
    /// The columns the read had that the declaration does not name, in the read's order.
    /// Dropped from [`Conformed::frame`].
    pub undeclared: Vec<String>,
}

impl Declared {
    /// A declaration of these columns.
    ///
    /// # Errors
    ///
    /// A sentence naming the column, for an empty name or a name declared twice.
    pub fn new(columns: Vec<(String, ColumnType)>) -> Result<Declared, String> {
        for (i, (name, _)) in columns.iter().enumerate() {
            if name.is_empty() {
                return Err("a declared column has an empty name".to_string());
            }
            if columns[..i].iter().any(|(earlier, _)| earlier == name) {
                return Err(format!("column `{name}` is declared twice"));
            }
        }
        Ok(Declared {
            columns: columns.into(),
        })
    }

    /// The declared columns, in order.
    pub fn columns(&self) -> &[(String, ColumnType)] {
        &self.columns
    }

    /// `frame` as the declaration says it is: the declared columns, in declared order, an `int`
    /// column declared `float` read as floats, and a column with no value read as nulls of its
    /// declared type.
    ///
    /// # Errors
    ///
    /// A sentence naming every declared column the read is missing or has as another type,
    /// and the columns it does have.
    pub fn conform(&self, frame: Arc<dyn Frame>) -> Result<Conformed, String> {
        self.conform_as(frame, "declared", true)
    }

    /// [`Declared::conform`], with `said` for the word a refusal uses for how the column came
    /// to be expected — "declared" for a `[[source.column]]`, "held" for [`project`]'s — and
    /// `blank_stands_in` for whether a column with no value in any row may stand for any type.
    fn conform_as(
        &self,
        frame: Arc<dyn Frame>,
        said: &str,
        blank_stands_in: bool,
    ) -> Result<Conformed, String> {
        let schema = frame.schema();
        // Each declared column's place in the read, and whether it is read as another type.
        let mut picked: Vec<(usize, bool)> = Vec::with_capacity(self.columns.len());
        let mut problems = Vec::new();
        for (name, declared) in self.columns.iter() {
            match schema.iter().position(|(have, _)| have == name) {
                None => problems.push(format!("column `{name}` is missing — {said} {declared}")),
                Some(col) => {
                    let found = schema[col].1;
                    if found == *declared {
                        picked.push((col, false));
                    } else if accepts(*declared, found, &*frame, col, blank_stands_in) {
                        picked.push((col, true));
                    } else {
                        problems.push(format!("column `{name}` is {found} — {said} {declared}"));
                    }
                }
            }
        }
        if !problems.is_empty() {
            return Err(format!(
                "{}; the source has {}",
                problems.join("; "),
                described(&schema)
            ));
        }

        let undeclared: Vec<String> = schema
            .iter()
            .filter(|(name, _)| !self.columns.iter().any(|(d, _)| d == name))
            .map(|(name, _)| name.clone())
            .collect();

        let frame = if picked.iter().any(|&(_, convert)| convert) {
            // A column to convert: every declared column rebuilt, in the read's own
            // representation. Only a read that differs from its declaration by inference pays
            // for this.
            let columns = picked
                .iter()
                .zip(self.columns.iter())
                .map(|(&(col, _), (name, declared))| rebuilt(&*frame, col, name, *declared))
                .collect();
            frame.same_kind(columns)
        } else if picked.len() == schema.len()
            && picked.iter().enumerate().all(|(i, &(col, _))| i == col)
        {
            frame
        } else {
            let cols: Vec<usize> = picked.iter().map(|&(col, _)| col).collect();
            frame.select_columns(&cols)
        };
        Ok(Conformed { frame, undeclared })
    }
}

/// New rows of a source that declares nothing, put in the shape the app holds: its columns, by
/// name, in its order, each read as the app holds it.
///
/// What lets an upstream team add a column without the page going stale. The app was checked
/// against `held`, so `held` is what every cell is handed — a column added upstream is dropped
/// and named in [`Conformed::undeclared`], and a reorder is absorbed — and nothing the app
/// was checked against moves. A held column that is gone, or that the read has as another type
/// it cannot be read as, is refused by name exactly as a declared one is: a cell that filters on
/// it would fail, and the app keeps the rows it had. It is the rule `[[source.column]]` states
/// out loud, with the columns of the first read standing in for the declaration.
///
/// # Errors
///
/// As [`Declared::conform`], saying "held" where it says "declared"; and for rows the app holds
/// under a column name twice, which no read can be projected onto.
///
/// Stricter than a declaration in one way: a held column with **no value in any row**, read as
/// another type, is refused rather than read as nulls. A declaration says what may come; held
/// columns only say what came before, and a column an export bug blanked is a breakage to keep
/// the old rows through, not numbers to silently replace with nothing.
pub fn project(held: &[(String, ColumnType)], frame: Arc<dyn Frame>) -> Result<Conformed, String> {
    Declared::new(held.to_vec())?.conform_as(frame, "held", false)
}

/// Whether a column the read has as `found` may stand for one declared `declared`: an `int`
/// for a `float`, or — when `blank_stands_in` — a column with no value in any row for anything.
fn accepts(
    declared: ColumnType,
    found: ColumnType,
    frame: &dyn Frame,
    col: usize,
    blank_stands_in: bool,
) -> bool {
    (declared == ColumnType::Float && found == ColumnType::Int)
        || (blank_stands_in && (0..frame.rows()).all(|row| frame.is_null(row, col)))
}

/// Column `col` of `frame`, as a column of type `to` named `name`.
fn rebuilt(frame: &dyn Frame, col: usize, name: &str, to: ColumnType) -> Column {
    let rows = 0..frame.rows();
    let data = match to {
        ColumnType::Int => ColumnData::Int(rows.map(|r| frame.value_at(r, col).as_int()).collect()),
        ColumnType::Float => {
            ColumnData::Float(rows.map(|r| frame.value_at(r, col).as_float()).collect())
        }
        ColumnType::Text => ColumnData::Text(
            rows.map(|r| frame.value_at(r, col).as_text().map(str::to_string))
                .collect(),
        ),
        ColumnType::Bool => {
            ColumnData::Bool(rows.map(|r| frame.value_at(r, col).as_bool()).collect())
        }
    };
    Column::new(name, data)
}

/// `3 columns: day: text, region: text, units: int`, for a message somebody has to read.
fn described(schema: &[(String, ColumnType)]) -> String {
    let mut parts: Vec<String> = schema
        .iter()
        .take(SHOWN_COLUMNS)
        .map(|(name, ty)| format!("{}: {ty}", shown(name)))
        .collect();
    if schema.len() > SHOWN_COLUMNS {
        parts.push(format!("and {} more", schema.len() - SHOWN_COLUMNS));
    }
    match schema.len() {
        0 => "no columns".to_string(),
        1 => format!("1 column: {}", parts.join(", ")),
        n => format!("{n} columns: {}", parts.join(", ")),
    }
}

/// `a, b, c`, or the first few and how many more: names from the data, as a message shows them.
pub fn listed(names: &[String]) -> String {
    let mut parts: Vec<String> = names
        .iter()
        .take(SHOWN_COLUMNS)
        .map(|name| shown(name).into_owned())
        .collect();
    if names.len() > SHOWN_COLUMNS {
        parts.push(format!("and {} more", names.len() - SHOWN_COLUMNS));
    }
    parts.join(", ")
}

/// A name from the data as a message shows it: whole when short and printable, else its first
/// [`SHOWN_NAME`] characters, control characters replaced.
fn shown(name: &str) -> Cow<'_, str> {
    let long = name.chars().nth(SHOWN_NAME).is_some();
    if !long && !name.chars().any(char::is_control) {
        return Cow::Borrowed(name);
    }
    let mut out: String = name
        .chars()
        .take(SHOWN_NAME)
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .collect();
    if long {
        out.push('…');
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dagpane_core::{Table, Value};

    fn read(columns: Vec<Column>) -> Arc<dyn Frame> {
        Arc::new(Table::new(columns).unwrap())
    }

    fn declared(columns: &[(&str, ColumnType)]) -> Declared {
        Declared::new(
            columns
                .iter()
                .map(|(n, t)| ((*n).to_string(), *t))
                .collect(),
        )
        .unwrap()
    }

    fn sales() -> Arc<dyn Frame> {
        read(vec![
            Column::text("region", vec![Some("n".into()), Some("s".into())]),
            Column::float("revenue", vec![Some(1.5), None]),
            Column::int("units", vec![Some(3), Some(4)]),
        ])
    }

    #[test]
    fn a_read_that_is_its_declaration_passes_through_untouched() {
        let frame = sales();
        let ok = declared(&[
            ("region", ColumnType::Text),
            ("revenue", ColumnType::Float),
            ("units", ColumnType::Int),
        ])
        .conform(Arc::clone(&frame))
        .unwrap();
        assert!(Arc::ptr_eq(&ok.frame, &frame));
        assert!(ok.undeclared.is_empty());
    }

    #[test]
    fn the_declared_columns_come_out_in_declared_order_and_the_rest_are_reported() {
        let ok = declared(&[("units", ColumnType::Int), ("region", ColumnType::Text)])
            .conform(sales())
            .unwrap();
        assert_eq!(
            ok.frame.schema(),
            vec![
                ("units".to_string(), ColumnType::Int),
                ("region".to_string(), ColumnType::Text)
            ]
        );
        assert_eq!(ok.frame.value_at(1, 0), Value::Int { v: 4 });
        assert_eq!(ok.undeclared, vec!["revenue".to_string()]);
    }

    #[test]
    fn a_missing_or_retyped_column_is_refused_by_name_with_what_the_read_has() {
        let why = declared(&[
            ("revenue", ColumnType::Float),
            ("region", ColumnType::Int),
            ("cost", ColumnType::Float),
        ])
        .conform(sales())
        .unwrap_err();
        assert_eq!(
            why,
            "column `region` is text — declared int; column `cost` is missing — declared \
             float; the source has 3 columns: region: text, revenue: float, units: int"
        );
    }

    #[test]
    fn whole_numbers_where_floats_are_declared_are_read_as_floats() {
        let ok = declared(&[("units", ColumnType::Float), ("region", ColumnType::Text)])
            .conform(sales())
            .unwrap();
        assert_eq!(
            ok.frame.schema()[0],
            ("units".to_string(), ColumnType::Float)
        );
        assert_eq!(ok.frame.value_at(0, 0), Value::Float { v: 3.0 });
        assert_eq!(ok.frame.value_at(1, 1).as_text(), Some("s"));
        // Not the other way: a float is not an int.
        assert!(declared(&[("revenue", ColumnType::Int)])
            .conform(sales())
            .is_err());
    }

    #[test]
    fn a_column_with_no_value_is_read_as_nulls_of_its_declared_type() {
        let frame = read(vec![
            Column::text("note", vec![None, None]),
            Column::int("units", vec![Some(1), Some(2)]),
        ]);
        let ok = declared(&[("note", ColumnType::Float)])
            .conform(frame)
            .unwrap();
        assert_eq!(
            ok.frame.schema(),
            vec![("note".to_string(), ColumnType::Float)]
        );
        assert_eq!(ok.frame.rows(), 2);
        assert!(ok.frame.is_null(1, 0));
    }

    #[test]
    fn a_declaration_names_each_column_once() {
        assert_eq!(
            Declared::new(vec![
                ("a".into(), ColumnType::Int),
                ("a".into(), ColumnType::Text)
            ])
            .unwrap_err(),
            "column `a` is declared twice"
        );
        assert!(Declared::new(vec![(String::new(), ColumnType::Int)]).is_err());
    }

    #[test]
    fn names_from_the_data_are_capped_in_a_refusal() {
        let long = "x".repeat(100);
        let frame = read(vec![Column::int(long, vec![Some(1)])]);
        let why = declared(&[("a", ColumnType::Int)])
            .conform(frame)
            .unwrap_err();
        assert!(
            why.ends_with(&format!("1 column: {}…: int", "x".repeat(64))),
            "{why}"
        );
        let many: Vec<String> = (0..20).map(|i| format!("c{i}")).collect();
        assert!(listed(&many).ends_with("c11, and 8 more"));
    }
}
