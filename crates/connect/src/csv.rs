//! A CSV reader with column type inference.
//!
//! Written in-tree rather than taken from the `csv` crate, and the reason is the second half
//! of the sentence: **the inference is the work**. A reader hands back strings; every column
//! in this project has a type, and deciding it means a pass over the values anyway. Doing
//! both in one pass is a hundred lines whose failure modes a reviewer can hold in their head,
//! against a dependency that would still leave the interesting half to write.
//!
//! What it supports: RFC 4180's shape — a header row, commas between the fields or whatever a
//! [`CsvDialect`] says is, `"` quoting with `""` for a literal quote, `\r\n` or `\n` line endings,
//! and an empty field meaning null. What it does not: comment lines, embedded newlines, or any
//! encoding other than UTF-8. This is enough for the CSV a data app is pointed at, and
//! the parser says so rather than guessing when it meets something else.
//!
//! A byte-order mark before the header is dropped. A file is decompressed before it gets here
//! (see [`crate::FileSource`]).
//!
//! Inference, per column, first match wins: every non-empty value parses as `i64` → int;
//! as `f64` → float; every value is `true`/`false` (any case) → bool; otherwise text. A
//! column of nothing but empty fields is text, which is the choice that loses the least.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use dagpane_core::frame::{Frame, FrameBuilder, FrameRef, TableBuilder};
use dagpane_core::{Column, ColumnType, Table};

use crate::shape::{self, ColumnProbe, Planned, Reads};
// Only the `#[cfg(test)]` inference oracle names it now — the reader pushes into a builder
// rather than constructing columns itself.
#[cfg(test)]
use dagpane_core::ColumnData;

/// What can go wrong reading a CSV. Every variant that names a line names it 1-based and
/// counted over the file as written, blank lines included, so it matches what an editor shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CsvError {
    /// The file has no header row — it is empty, or contains only blank lines. There is no
    /// zero-column table to fall back to, so this is an error rather than an empty result.
    Empty,
    /// A row with a different number of fields from the header. Reported with the line
    /// number, because a CSV nobody can find the bad line in is a CSV nobody fixes.
    Ragged {
        /// The offending line.
        line: usize,
        /// How many fields the header declared.
        expected: usize,
        /// How many this line has.
        found: usize,
    },
    /// A field opens a `"` that the line never closes. A newline inside quotes is one of the
    /// RFC 4180 features this reader does not support, and this is how it says so instead of
    /// silently truncating the row.
    UnterminatedQuote {
        /// The line the unclosed quote is on.
        line: usize,
    },
    /// The file could not be read, or the parsed columns could not form a table. Carries the
    /// underlying message, already prefixed with the path where there is one.
    Io(String),
}

impl fmt::Display for CsvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CsvError::Empty => f.write_str("the file has no header row"),
            CsvError::Ragged {
                line,
                expected,
                found,
            } => write!(
                f,
                "line {line} has {found} fields; the header has {expected}"
            ),
            CsvError::UnterminatedQuote { line } => {
                write!(f, "line {line} opens a quote and never closes it")
            }
            CsvError::Io(e) => f.write_str(e),
        }
    }
}

impl std::error::Error for CsvError {}

/// Read a file and parse it.
///
/// # Errors
///
/// [`CsvError::Io`] if the file cannot be read or is not UTF-8, or any [`parse`] error.
pub fn load(path: &Path) -> Result<Table, CsvError> {
    parse(&read(path)?)
}

/// Read a file into columns. What a source load actually calls.
pub fn load_columns(path: &Path) -> Result<Vec<Column>, CsvError> {
    parse_columns(&read(path)?)
}

/// [`load_columns`], told what the file's own text cannot say.
pub fn load_columns_with(path: &Path, options: &CsvOptions) -> Result<Vec<Column>, CsvError> {
    parse_columns_with(&read(path)?, options)
}

/// How a CSV is written, where it is not with commas between its fields and points in its numbers.
///
/// Said and never guessed, but for a file named `.tsv`, whose name says it: a `;` in a header may be
/// what separates two columns or part of what one is called.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CsvDialect {
    separator: Option<char>,
    decimal_comma: bool,
}

impl CsvDialect {
    /// The dialect a manifest names: `separator` is one character, or `tab`, and `decimal` is `,`
    /// where `12,5` is twelve and a half.
    ///
    /// # Errors
    ///
    /// What is wrong with either, for a separator that could not be told from what is in a field.
    pub fn named(separator: Option<&str>, decimal: Option<&str>) -> Result<CsvDialect, String> {
        let separator = match separator {
            None => None,
            Some("tab") => Some('\t'),
            Some(named) => {
                let mut chars = named.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None)
                        if c.is_ascii()
                            && !c.is_ascii_alphanumeric()
                            && !matches!(c, '"' | '\n' | '\r' | ' ' | '.' | '-' | '+') =>
                    {
                        Some(c)
                    }
                    _ => {
                        return Err(format!(
                            "`separator = {named:?}` is not one: it is a single character, such as \
                             `;` or `|`, or `tab`"
                        ))
                    }
                }
            }
        };
        let decimal_comma =
            match decimal {
                None | Some(".") => false,
                Some(",") if matches!(separator, None | Some(',')) => return Err(
                    "`decimal = \",\"` is for a CSV with something other than a comma between its \
                     fields; name that as `separator`, such as `separator = \";\"`"
                        .to_string(),
                ),
                Some(",") => true,
                Some(named) => {
                    return Err(format!(
                    "`decimal = {named:?}` is not one: it is `.`, as it is when left out, or `,`"
                ))
                }
            };
        Ok(CsvDialect {
            separator,
            decimal_comma,
        })
    }

    /// Whether it says anything.
    pub(crate) fn is_default(self) -> bool {
        self == CsvDialect::default()
    }

    /// The dialect of a text called `name`: tabs between the fields of a `.tsv` that nothing else
    /// was said of.
    pub(crate) fn of(mut self, name: Option<&str>) -> CsvDialect {
        if self.separator.is_none() && name.is_some_and(is_tsv) {
            self.separator = Some('\t');
        }
        self
    }

    fn separator(self) -> char {
        self.separator.unwrap_or(',')
    }

    /// `field` as a number is written everywhere else.
    fn number(self, field: &str) -> Cow<'_, str> {
        // A point in such a number stands between thousands, and what `1.234` is then is not for a
        // reader to say: it is left as something no number is.
        match self.decimal_comma {
            true if field.contains('.') => Cow::Borrowed(""),
            true if field.contains(',') => Cow::Owned(field.replacen(',', ".", 1)),
            _ => Cow::Borrowed(field),
        }
    }
}

/// Whether a file of this name is one with tabs, compressed or not.
fn is_tsv(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let name = ["gz", "gzip", "zst", "zstd"]
        .iter()
        .find_map(|c| name.strip_suffix(c)?.strip_suffix('.'))
        .unwrap_or(&name);
    name.ends_with(".tsv")
}

/// What a reader is told about a CSV beyond its text.
///
/// Inference decides a column's type from its values, and a value cannot say what it means: a
/// column of zip codes is a column of integers to the reader, and by the time anything else
/// sees it `01234` is `1234`. The only fix is to say so *before* the parse, which is what this
/// carries. The default is a reader told nothing, and reads as it always has.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CsvOptions {
    /// Columns read as text whatever their values look like: each field as written, an empty
    /// one a null. A name the header does not have is ignored here — what is missing is the
    /// caller's to report, with the caller's words.
    pub text: BTreeSet<String>,
}

impl CsvOptions {
    /// Read these columns as text.
    pub fn with_text_columns(mut self, names: impl IntoIterator<Item = String>) -> CsvOptions {
        self.text.extend(names);
        self
    }
}

fn read(path: &Path) -> Result<String, CsvError> {
    std::fs::read_to_string(path).map_err(|e| CsvError::Io(format!("{}: {e}", path.display())))
}

/// Parse CSV text into a table, inferring each column's type.
///
/// The first non-blank line is the header and names the columns; blank lines anywhere are
/// skipped. See the module docs for the inference rules and for what of RFC 4180 is and is
/// not supported.
///
/// # Errors
///
/// [`CsvError::Empty`] if there is no header, [`CsvError::Ragged`] if a row's field count
/// differs from the header's, or [`CsvError::UnterminatedQuote`] for an unclosed quote.
pub fn parse(text: &str) -> Result<Table, CsvError> {
    let columns = parse_columns(text)?;
    // Every column was built from the same number of rows by construction, so `new` cannot
    // actually fail here. It is still mapped rather than unwrapped: a panic in a CSV reader
    // takes down whatever is loading the app, and an error that cannot happen costs one line.
    Table::new(columns).map_err(|e| CsvError::Io(e.to_string()))
}

/// Parse into columns, without choosing a representation for them.
///
/// The split exists so a caller can build whichever [`dagpane_core::frame::Frame`] it wants
/// from the same parse. Type inference — which is the part with the interesting decisions in
/// it, and the part every published count depends on — happens here and only here, so no
/// backend can move a number by reading the file differently.
/// Parse into core's own columns.
///
/// Kept for `parse` and for the tests that diff this reader against the buffered one it
/// replaced. A source load goes through [`load_into`] instead, which is the path that avoids
/// building a representation the backend will only convert.
pub fn parse_columns(text: &str) -> Result<Vec<Column>, CsvError> {
    parse_columns_with(text, &CsvOptions::default())
}

/// [`parse_columns`], told what the text cannot say.
pub fn parse_columns_with(text: &str, options: &CsvOptions) -> Result<Vec<Column>, CsvError> {
    let frame = parse_into_with(text, Box::new(TableBuilder::new()), options)?;
    Ok(FrameRef::new(frame).to_table().columns().to_vec())
}

/// Parse into whichever frame the builder builds.
///
/// The entry point a source load uses. The caller chooses the representation and the reader
/// never learns which one it filled.
pub fn parse_into(text: &str, builder: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, CsvError> {
    parse_into_with(text, builder, &CsvOptions::default())
}

/// [`parse_into`], told what the text cannot say.
pub fn parse_into_with(
    text: &str,
    mut builder: Box<dyn FrameBuilder>,
    options: &CsvOptions,
) -> Result<Arc<dyn Frame>, CsvError> {
    let text = crate::decode::without_mark(text);
    let mut probe = Probe::default();
    let dialect = CsvDialect::default();
    probe.see(text, dialect, None)?;
    let rows = probe.rows();
    let (columns, names) = probe.settle(&options.text);
    // Not sized: a CSV read here is laid out as it always has been.
    shape::begin(&columns, rows, false, &mut *builder);
    fill(text, dialect, &columns, &names, &mut *builder)?;
    Ok(builder.finish())
}

/// Read a file into whichever frame the builder builds.
pub fn load_into(path: &Path, builder: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, CsvError> {
    parse_into(&read(path)?, builder)
}

/// [`load_into`], told what the file's text cannot say.
pub fn load_into_with(
    path: &Path,
    builder: Box<dyn FrameBuilder>,
    options: &CsvOptions,
) -> Result<Arc<dyn Frame>, CsvError> {
    parse_into_with(&read(path)?, builder, options)
}

/// Two passes over the text, holding nothing but the answer.
///
/// The obvious reader buffers every field into a `Vec<Vec<String>>` and infers afterwards,
/// and that is what this used to do. It costs one live `String` per cell: a 1M x 6 file held
/// six million of them at once and peaked at 393 MB to produce 34 MB of columns. Type
/// inference genuinely needs to see every value before it can name a column's type, so the
/// buffering looked forced.
///
/// It is not. Inference does not need the *values*, only three booleans per column — does
/// everything parse as an integer, as a float, as a bool — and those fold one row at a time.
/// So the first pass carries [`ColumnProbe`]s and discards every field as it goes, the second
/// parses straight into the typed column the first decided on, and peak memory becomes the
/// output plus one row.
///
/// The price is parsing the text twice. That is CPU against an order of magnitude of memory,
/// on a path that runs once at load rather than once per interaction.
fn header_of(text: &str, separator: char) -> Result<Vec<String>, CsvError> {
    let (_, line) = rows(text, separator).next().ok_or(CsvError::Empty)?;
    split_line(line, 1, separator)
}

/// Data rows, numbered as the file numbers them, with blank lines skipped — the header is
/// the caller's to drop.
fn rows(text: &str, separator: char) -> impl Iterator<Item = (usize, &str)> {
    // A line of nothing but tabs is a row of nothing but nulls, where tabs are what separates.
    let blank = move |c: char| c.is_whitespace() && c != separator;
    text.lines()
        .enumerate()
        .filter(move |(_, l)| !l.trim_matches(blank).is_empty())
        .map(|(i, l)| (i + 1, l))
}

/// Where a header's names are among the columns. A name given twice is two columns, so what a
/// name leads to is every one of them, in order.
#[derive(Debug, Default)]
pub(crate) struct Names(HashMap<String, Vec<usize>>);

impl Names {
    /// The column each field of `header` is: the first `x` in it is the first column `x`, the
    /// second is the second. `None` for a name past the columns there are.
    fn places(&self, header: &[String]) -> Vec<Option<usize>> {
        let mut met: HashMap<&str, usize> = HashMap::new();
        header
            .iter()
            .map(|name| {
                let nth = met.entry(name).or_default();
                *nth += 1;
                self.0.get(name)?.get(*nth - 1).copied()
            })
            .collect()
    }
}

/// Pass one: decide each column's type, keeping no values — over one text, or over several in
/// turn, whose columns are matched by name.
#[derive(Debug, Default)]
pub(crate) struct Probe {
    columns: Vec<(String, ColumnProbe)>,
    names: Names,
    rows: u64,
}

impl Probe {
    /// Fold one text in. Stops once there are more than `most` rows in all, which
    /// [`Probe::rows`] then says and the caller refuses.
    pub(crate) fn see(
        &mut self,
        text: &str,
        dialect: CsvDialect,
        most: Option<u64>,
    ) -> Result<(), CsvError> {
        let separator = dialect.separator();
        let header = header_of(text, separator)?;
        let places: Vec<usize> = self
            .names
            .places(&header)
            .into_iter()
            .zip(&header)
            .map(|(place, name)| place.unwrap_or_else(|| self.add(name)))
            .collect();
        for (number, line) in rows(text, separator).skip(1) {
            let fields = split_line(line, number, separator)?;
            check_width(&fields, &header, number)?;
            self.rows += 1;
            if most.is_some_and(|most| self.rows > most) {
                return Ok(());
            }
            for (&col, field) in places.iter().zip(&fields) {
                // An empty field is a null in every type, so it rules nothing out.
                if !field.is_empty() {
                    let probe = &mut self.columns[col].1;
                    probe.see(field, reads(field, probe.could(), dialect));
                }
            }
        }
        Ok(())
    }

    fn add(&mut self, name: &str) -> usize {
        let col = self.columns.len();
        self.columns.push((name.to_string(), ColumnProbe::new()));
        self.names.0.entry(name.to_string()).or_default().push(col);
        col
    }

    /// Data rows seen.
    pub(crate) fn rows(&self) -> u64 {
        self.rows
    }

    /// The columns, those named in `text` as text, and what [`fill`] finds them by.
    pub(crate) fn settle(self, text: &BTreeSet<String>) -> (Vec<Planned>, Names) {
        let columns = self
            .columns
            .into_iter()
            .map(|(name, probe)| {
                let as_text = text.contains(&name);
                probe.planned(name, as_text)
            })
            .collect();
        (columns, self.names)
    }
}

/// What a field that is not empty could be read as, of what its column still could: a column that
/// is already text has nothing left to parse for.
fn reads(field: &str, could: Reads, dialect: CsvDialect) -> Reads {
    let int = could.int && field.parse::<i64>().is_ok();
    Reads {
        int,
        // Whatever reads as an integer reads as a float.
        float: could.float && (int || dialect.number(field).parse::<f64>().is_ok()),
        boolean: could.boolean
            && (field.eq_ignore_ascii_case("true") || field.eq_ignore_ascii_case("false")),
    }
}

/// Pass two: parse straight into a builder's arrays.
///
/// Takes the builder rather than returning columns, so the reader never materialises a
/// representation the backend is only going to convert. Before this, loading an Arrow source
/// built the whole file as `Vec<Option<T>>` and converted, with both live at once — 139 MB
/// of intermediate against 34 MB of output on a 1M x 6 file.
///
/// A field that does not parse becomes a null rather than an error, exactly as the buffered
/// reader did. It can only happen for a value pass one never saw, which cannot occur while
/// both passes read the same text — but a reader that panicked on it would trade a null cell
/// for a dead process, which is the wrong trade in a file loader.
pub(crate) fn fill(
    text: &str,
    dialect: CsvDialect,
    columns: &[Planned],
    names: &Names,
    builder: &mut dyn FrameBuilder,
) -> Result<(), CsvError> {
    let separator = dialect.separator();
    let header = header_of(text, separator)?;
    let places = names.places(&header);
    // Columns another of the texts read together has and this one does not.
    let absent: Vec<usize> = (0..columns.len())
        .filter(|col| !places.contains(&Some(*col)))
        .collect();

    for (number, line) in rows(text, separator).skip(1) {
        let fields = split_line(line, number, separator)?;
        check_width(&fields, &header, number)?;
        for (col, field) in places.iter().zip(&fields) {
            let Some(col) = *col else { continue };
            let empty = field.is_empty();
            match columns[col].ty {
                ColumnType::Int => {
                    builder.push_int(col, if empty { None } else { field.parse().ok() })
                }
                ColumnType::Float => {
                    let float = || dialect.number(field).parse().ok();
                    builder.push_float(col, if empty { None } else { float() })
                }
                ColumnType::Bool => builder.push_bool(
                    col,
                    match field.to_ascii_lowercase().as_str() {
                        "true" => Some(true),
                        "false" => Some(false),
                        _ => None,
                    },
                ),
                // Borrowed, never cloned: the backend copies into its own storage if it
                // needs to, and an Arrow column copies into a shared byte buffer instead of
                // allocating a `String` per cell.
                ColumnType::Text => {
                    builder.push_text(col, if empty { None } else { Some(field.as_str()) })
                }
            }
        }
        for &col in &absent {
            shape::push_null(builder, col, columns[col].ty);
        }
    }
    Ok(())
}

fn check_width(fields: &[String], header: &[String], number: usize) -> Result<(), CsvError> {
    if fields.len() != header.len() {
        return Err(CsvError::Ragged {
            line: number,
            expected: header.len(),
            found: fields.len(),
        });
    }
    Ok(())
}

fn split_line(line: &str, number: usize, separator: char) -> Result<Vec<String>, CsvError> {
    // Most lines quote nothing, and then the separator is all there is to look for.
    if !line.contains('"') {
        return Ok(line
            .split(separator)
            .map(|f| trimmed(f).to_string())
            .collect());
    }
    split_quoted(line, number, separator)
}

/// An unquoted field without the spaces around it.
fn trimmed(field: &str) -> &str {
    if field.starts_with(' ') || field.ends_with(' ') {
        field.trim()
    } else {
        field
    }
}

fn split_quoted(line: &str, number: usize, separator: char) -> Result<Vec<String>, CsvError> {
    // Each field carries whether it was quoted, because that decides whether it may be
    // trimmed. Tracking it only in a loop-local `quoted` flag was a bug: the flag was already
    // false by the time the trim ran, so `" x "` came back as `"x"` — the exact case the
    // comment below says quoting exists to express.
    let mut out: Vec<(String, bool)> = Vec::new();
    let mut field = String::new();
    let mut chars = line.chars().peekable();
    let mut quoted = false;
    let mut closed_quote = false;
    let mut was_quoted = false;

    while let Some(c) = chars.next() {
        match c {
            '"' if !quoted && field.is_empty() && !closed_quote => {
                quoted = true;
                was_quoted = true;
            }
            '"' if quoted => {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                    closed_quote = true;
                }
            }
            c if c == separator && !quoted => {
                out.push((std::mem::take(&mut field), was_quoted));
                closed_quote = false;
                was_quoted = false;
            }
            c => field.push(c),
        }
    }
    if quoted {
        return Err(CsvError::UnterminatedQuote { line: number });
    }
    out.push((field, was_quoted));

    // An unquoted field is trimmed; a quoted one is taken exactly as written, which is the
    // only way to express a value with leading or trailing spaces.
    Ok(out
        .into_iter()
        .map(|(f, was_quoted)| {
            if !was_quoted && trimmed(&f).len() < f.len() {
                trimmed(&f).to_string()
            } else {
                f
            }
        })
        .collect())
}

/// The original buffered inference, kept **only** as a test oracle.
///
/// It is what every published count was measured against, so the two-pass reader that
/// replaced it has to agree with it exactly rather than approximately. Deleting it would
/// have left that agreement asserted by nothing. `#[cfg(test)]` so it is not compiled into
/// the binary it was removed from.
#[cfg(test)]
fn infer(values: &[String]) -> ColumnData {
    let filled: Vec<&String> = values.iter().filter(|v| !v.is_empty()).collect();

    if !filled.is_empty() && filled.iter().all(|v| v.parse::<i64>().is_ok()) {
        return ColumnData::Int(
            values
                .iter()
                .map(|v| if v.is_empty() { None } else { v.parse().ok() })
                .collect(),
        );
    }
    if !filled.is_empty() && filled.iter().all(|v| v.parse::<f64>().is_ok()) {
        return ColumnData::Float(
            values
                .iter()
                .map(|v| if v.is_empty() { None } else { v.parse().ok() })
                .collect(),
        );
    }
    if !filled.is_empty()
        && filled
            .iter()
            .all(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "false"))
    {
        return ColumnData::Bool(
            values
                .iter()
                .map(|v| match v.to_ascii_lowercase().as_str() {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                })
                .collect(),
        );
    }
    ColumnData::Text(
        values
            .iter()
            .map(|v| if v.is_empty() { None } else { Some(v.clone()) })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use dagpane_core::{ColumnType, Value};

    #[test]
    fn a_column_read_as_text_keeps_each_field_as_written() {
        let text = "zip,flag,n\n01234,true,1\n,false,2\n00001,TRUE,3\n";
        let options = CsvOptions::default().with_text_columns([
            "zip".to_string(),
            "flag".to_string(),
            "absent".to_string(),
        ]);
        let columns = parse_columns_with(text, &options).unwrap();
        let types: Vec<ColumnType> = columns.iter().map(|c| c.data.column_type()).collect();
        assert_eq!(types, [ColumnType::Text, ColumnType::Text, ColumnType::Int]);
        let table = Table::new(columns).unwrap();
        assert_eq!(table.value_at(0, 0).as_text(), Some("01234"));
        assert_eq!(
            table.value_at(1, 0),
            Value::Null,
            "an empty field is still a null"
        );
        assert_eq!(table.value_at(2, 1).as_text(), Some("TRUE"));
        // Told nothing, the same text infers as it always has.
        let inferred = parse_columns(text).unwrap();
        assert_eq!(inferred[0].data.column_type(), ColumnType::Int);
    }

    #[test]
    fn types_are_inferred_per_column() {
        let t = parse("a,b,c,d\n1,1.5,true,x\n2,2.5,false,y\n").unwrap();
        let types: Vec<ColumnType> = t.columns().iter().map(|c| c.data.column_type()).collect();
        assert_eq!(
            types,
            vec![
                ColumnType::Int,
                ColumnType::Float,
                ColumnType::Bool,
                ColumnType::Text
            ]
        );
    }

    #[test]
    fn one_non_numeric_value_makes_the_whole_column_text() {
        let t = parse("n\n1\n2\nn/a\n").unwrap();
        assert_eq!(t.column("n").unwrap().data.column_type(), ColumnType::Text);
    }

    #[test]
    fn an_empty_field_is_null_not_a_zero() {
        let t = parse("n\n1\n\n3\n").unwrap();
        assert_eq!(t.rows(), 2, "a blank line is not a row");
        let t = parse("n,m\n1,\n3,4\n").unwrap();
        assert_eq!(t.column("m").unwrap().data.value_at(0), Value::Null);
    }

    #[test]
    fn a_column_of_nothing_is_text_rather_than_a_guess() {
        let t = parse("a,b\n1,\n2,\n").unwrap();
        assert_eq!(t.column("b").unwrap().data.column_type(), ColumnType::Text);
    }

    #[test]
    fn quotes_protect_commas_and_double_up_for_a_literal_quote() {
        let t = parse("a,b\n\"x,y\",\"say \"\"hi\"\"\"\n").unwrap();
        assert_eq!(t.column("a").unwrap().data.value_at(0), Value::text("x,y"));
        assert_eq!(
            t.column("b").unwrap().data.value_at(0),
            Value::text("say \"hi\"")
        );
    }

    #[test]
    fn a_quoted_field_keeps_its_spaces_and_an_unquoted_one_does_not() {
        // The whole point of quoting. This was broken: the quoted flag was loop-local, so the
        // trim could not see it and `" x "` came back trimmed.
        let t = parse("a,b\n\" x \", y \n").unwrap();
        assert_eq!(t.column("a").unwrap().data.value_at(0), Value::text(" x "));
        assert_eq!(t.column("b").unwrap().data.value_at(0), Value::text("y"));
    }

    #[test]
    fn a_line_with_no_quote_splits_as_the_reader_of_quotes_would_split_it() {
        for line in [
            "",
            ",",
            "a",
            "a,b",
            "a,,b,",
            " a , b\t,\tc",
            "  ,x",
            " \t ",
            "\u{a0}a",
            " \u{a0}a",
            "é,日本 ,",
            "a;b,c|d",
        ] {
            assert!(!line.contains('"'));
            assert_eq!(
                split_line(line, 1, ',').unwrap(),
                split_quoted(line, 1, ',').unwrap(),
                "{line:?}"
            );
        }
    }

    fn read_as(
        text: &str,
        name: Option<&str>,
        separator: Option<&str>,
        decimal: Option<&str>,
    ) -> Vec<Column> {
        let dialect = CsvDialect::named(separator, decimal).unwrap().of(name);
        let mut probe = Probe::default();
        probe.see(text, dialect, None).unwrap();
        let rows = probe.rows();
        let (columns, names) = probe.settle(&BTreeSet::new());
        let mut builder: Box<dyn FrameBuilder> = Box::new(TableBuilder::new());
        shape::begin(&columns, rows, false, &mut *builder);
        fill(text, dialect, &columns, &names, &mut *builder).unwrap();
        FrameRef::new(builder.finish())
            .to_table()
            .columns()
            .to_vec()
    }

    #[test]
    fn a_dialect_changes_what_separates_and_nothing_else() {
        let plain = parse_columns("a,b,c\n1,\"x,y\",\n2,\"q\"\"q\",z\n").unwrap();
        for (separator, c) in [(";", ';'), ("|", '|'), ("tab", '\t'), ("\t", '\t')] {
            let text = format!("a{c}b{c}c\n1{c}\"x,y\"{c}\n2{c}\"q\"\"q\"{c}z\n");
            assert_eq!(read_as(&text, None, Some(separator), None), plain, "{c:?}");
            let quoted = format!("a{c}b\n1{c}\"x{c}y\"\n");
            assert_eq!(
                read_as(&quoted, None, Some(separator), None)[1].data,
                ColumnData::Text(vec![Some(format!("x{c}y"))])
            );
        }
    }

    #[test]
    fn a_row_of_empty_tabs_is_a_row_of_nulls_and_a_blank_line_is_not_a_row() {
        let columns = read_as("a\tb\n1\t2\n\t\n\n3\t\n", Some("x.tsv"), None, None);
        assert_eq!(
            columns[0].data,
            ColumnData::Int(vec![Some(1), None, Some(3)])
        );
        assert_eq!(columns[1].data, ColumnData::Int(vec![Some(2), None, None]));
    }

    #[test]
    fn a_tsv_is_known_by_its_name_until_something_else_is_said() {
        for name in ["a.tsv", "in/A.TSV", "a.tsv.gz", "a.tsv.ZST"] {
            assert_eq!(
                read_as("a\tb\n1\t2\n", Some(name), None, None).len(),
                2,
                "{name}"
            );
        }
        for name in ["a.csv", "tsv", "a.tsv.csv"] {
            assert_eq!(
                read_as("a\tb\n1\t2\n", Some(name), None, None).len(),
                1,
                "{name}"
            );
        }
        assert_eq!(
            read_as("a|b\n1|2\n", Some("a.tsv"), Some("|"), None).len(),
            2
        );
    }

    #[test]
    fn a_decimal_comma_makes_a_float_and_a_point_beside_it_is_no_number() {
        let columns = read_as(
            "price;n;id\n12,5;1;1.234,50\n-0,25;2;7\n3;3;8\n",
            None,
            Some(";"),
            Some(","),
        );
        assert_eq!(
            columns[0].data,
            ColumnData::Float(vec![Some(12.5), Some(-0.25), Some(3.0)])
        );
        assert_eq!(
            columns[1].data,
            ColumnData::Int(vec![Some(1), Some(2), Some(3)])
        );
        assert!(matches!(columns[2].data, ColumnData::Text(_)), "thousands");
        // A point alone is thousands to one reader and a fraction to another.
        let columns = read_as("v\n1.234\n", None, Some(";"), Some(","));
        assert_eq!(
            columns[0].data,
            ColumnData::Text(vec![Some("1.234".into())])
        );
        // Two commas are not a number either.
        let columns = read_as("v\n1,2,3\n", None, Some(";"), Some(","));
        assert!(matches!(columns[0].data, ColumnData::Text(_)));
    }

    #[test]
    fn a_separator_that_could_be_data_is_refused() {
        for bad in ["", "ab", "a", "1", "\"", ".", "-", " ", "\n", "é", "::"] {
            let why = CsvDialect::named(Some(bad), None).unwrap_err();
            assert!(why.contains("single character"), "{bad:?}: {why}");
        }
        for separator in [None, Some(",")] {
            let why = CsvDialect::named(separator, Some(",")).unwrap_err();
            assert!(why.contains("other than a comma"), "{why}");
        }
        assert!(CsvDialect::named(Some(";"), Some("'")).is_err());
        assert!(CsvDialect::named(Some(";"), Some(".")).is_ok());
    }

    #[test]
    fn a_short_row_is_an_error_that_names_the_line() {
        assert_eq!(
            parse("a,b\n1,2\n3\n"),
            Err(CsvError::Ragged {
                line: 3,
                expected: 2,
                found: 1
            })
        );
    }

    #[test]
    fn an_unterminated_quote_is_an_error() {
        assert!(matches!(
            parse("a\n\"oops\n"),
            Err(CsvError::UnterminatedQuote { .. })
        ));
    }

    #[test]
    fn an_empty_file_is_an_error_not_an_empty_table() {
        assert_eq!(parse(""), Err(CsvError::Empty));
    }

    #[test]
    fn a_header_with_no_rows_is_a_real_empty_table() {
        let t = parse("a,b\n").unwrap();
        assert_eq!((t.rows(), t.width()), (0, 2));
    }
}

#[cfg(test)]
mod streaming_equivalence {
    //! The two-pass reader against the buffered one it replaced.
    //!
    //! Type inference decides what every published count is a count *of*, so "the new reader
    //! is faster and uses less memory" is worth nothing unless it reads identically. These
    //! run both implementations over the same fields and compare the columns they produce.

    use super::*;

    /// Build a one-column CSV from raw fields and read it the new way.
    fn streamed(fields: &[&str]) -> ColumnData {
        let mut text = String::from("c\n");
        for f in fields {
            text.push_str(f);
            text.push('\n');
        }
        // A blank field on its own line is a blank *row*, which `rows` skips — so pad the
        // file to two columns and read the first, keeping empty fields reachable.
        let mut two = String::from("c,pad\n");
        for f in fields {
            two.push_str(f);
            two.push_str(",x\n");
        }
        parse_columns(&two).expect("valid csv").swap_remove(0).data
    }

    /// The buffered reader, fed **post-split** fields.
    ///
    /// `split_line` trims, so handing raw text to `infer` would compare the old reader's
    /// inference against the new reader's inference *plus* the splitter — and the first
    /// version of this test failed on `" 4"` for exactly that reason. Both sides must see
    /// what the splitter produces, because in production both did.
    fn buffered(fields: &[&str]) -> ColumnData {
        let split: Vec<String> = fields
            .iter()
            .map(|f| split_line(&format!("{f},x"), 1, ',').expect("one field and a pad")[0].clone())
            .collect();
        infer(&split)
    }

    /// Equal, with `NaN` treated as equal to itself.
    ///
    /// `nan` is a legitimate thing to find in a CSV and worth covering, but `NaN != NaN`, so
    /// a derived comparison reports two identical columns as different. That is a property of
    /// floats rather than of either reader.
    fn same(a: &ColumnData, b: &ColumnData) -> bool {
        match (a, b) {
            (ColumnData::Float(x), ColumnData::Float(y)) => {
                x.len() == y.len()
                    && x.iter().zip(y).all(|(p, q)| match (p, q) {
                        (Some(p), Some(q)) => p == q || (p.is_nan() && q.is_nan()),
                        (None, None) => true,
                        _ => false,
                    })
            }
            _ => a == b,
        }
    }

    fn agree(fields: &[&str]) {
        let (s, b) = (streamed(fields), buffered(fields));
        assert!(
            same(&s, &b),
            "the two readers disagreed on {fields:?}\n  new: {s:?}\n  old: {b:?}"
        );
    }

    #[test]
    fn the_four_column_types() {
        agree(&["1", "2", "3"]);
        agree(&["1.5", "2.25"]);
        agree(&["true", "false"]);
        agree(&["north", "south"]);
    }

    #[test]
    fn an_integer_wins_over_a_float_because_the_ladder_is_ordered() {
        // `1` parses as both; the column is an integer. Getting the order wrong here would
        // retype half the columns in every app.
        agree(&["1", "2"]);
        agree(&["1", "2.5"]);
    }

    #[test]
    fn empty_fields_are_nulls_in_every_type() {
        agree(&["1", "", "3"]);
        agree(&["1.5", "", "2.5"]);
        agree(&["true", "", "false"]);
        agree(&["a", "", "b"]);
    }

    #[test]
    fn a_column_of_nothing_but_blanks_is_text() {
        agree(&["", "", ""]);
    }

    #[test]
    fn one_stray_value_demotes_the_whole_column() {
        agree(&["1", "2", "x"]);
        agree(&["1.5", "oops"]);
        agree(&["true", "maybe"]);
    }

    #[test]
    fn bools_are_case_insensitive_and_nothing_else_is_a_bool() {
        agree(&["TRUE", "False", "true"]);
        agree(&["yes", "no"]);
        agree(&["1", "0"]);
    }

    #[test]
    fn numbers_at_the_awkward_edges() {
        agree(&["-1", "-2"]);
        agree(&["+1", "2"]);
        agree(&["1e3", "2e4"]);
        agree(&["0.0", "-0.0"]);
        agree(&["inf", "nan"]);
        // Too big for an i64, fine as an f64 — so a Float column, not an Int one.
        agree(&["99999999999999999999", "1"]);
        agree(&[" 1", "2"]);
        agree(&["1 ", "2"]);
    }

    #[test]
    fn a_generated_corpus_agrees_row_for_row() {
        // Deterministic, and wide enough that a rule missed in one branch shows up.
        let pool = [
            "1",
            "2",
            "-3",
            "1.5",
            "1e2",
            "true",
            "FALSE",
            "",
            "x",
            "north",
            "0",
            "99999999999999999999",
            " 4",
            "nan",
        ];
        let mut seed = 0x2545F491_4F6CDD1Du64;
        for case in 0..400 {
            let len = 1 + (case % 7);
            let fields: Vec<&str> = (0..len)
                .map(|_| {
                    seed = seed
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    pool[(seed >> 33) as usize % pool.len()]
                })
                .collect();
            let (new, old) = (streamed(&fields), buffered(&fields));
            assert!(
                same(&new, &old),
                "case {case} disagreed on {fields:?}\n  new: {new:?}\n  old: {old:?}"
            );
        }
    }
}
