//! `dagpane new <dir> --from data.csv`: a working dashboard from a file, in one command — a CSV,
//! JSON or NDJSON, compressed or not, or Parquet: whatever a `file` source reads.
//!
//! The first hour of a dashboard used to be a blank TOML file and the reference beside it. This
//! reads the file's columns — their types, the values a text column takes, the range a number
//! spans, whether a column holds dates — and writes a manifest that already works: a control or
//! two, a row of headline numbers, a breakdown, a trend when there is a date, and the rows
//! themselves, in sections. It is meant to be edited, under `dagpane run --watch`, and every
//! choice it makes is written as ordinary TOML a person would have written.
//!
//! **What it writes always compiles.** The manifest is compiled against the file before it is
//! written, and a manifest that does not compile is a bug in this module, reported as one —
//! never a file left behind for the person to debug. An existing manifest is never overwritten.
//!
//! **The data is referenced, not copied.** A dashboard somebody opens every morning is fed by
//! a pipeline that rewrites a file; pointing at that file, with a refresh schedule, is what
//! makes the page show this morning's rows. A copy would be a photograph of the day it was made.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use dagpane_app::{FileFormat, FileSource, Source};
use dagpane_core::frame::{FrameRef, TableBuilder};
use dagpane_core::{Column, ColumnData};

/// The most values a text column may take and still be offered as a dropdown. Past this a
/// dropdown is a search box nobody asked for.
const MAX_OPTIONS: usize = 20;

/// The rows a generated table pane sends.
const TABLE_ROWS: usize = 25;

/// How often a generated source is re-read while somebody is viewing it, in seconds.
const REFRESH_SECS: u64 = 300;

/// What the generator chose, for the summary it prints.
#[derive(Debug, PartialEq)]
pub struct Made {
    /// The manifest text.
    pub manifest: String,
    /// One line per control, for the person to read.
    pub controls: Vec<String>,
    /// Pane count.
    pub panes: usize,
    /// Section count.
    pub sections: usize,
}

/// The column roles a starter dashboard is built from.
#[derive(Debug, PartialEq)]
struct Roles {
    /// A text column with a few values: the dropdown, and the breakdown.
    category: Option<(String, Vec<String>)>,
    /// A number to total and to filter by, with its range.
    measure: Option<(String, f64, f64)>,
    /// A text column of ISO dates: the trend.
    time: Option<String>,
}

fn distinct_text(v: &[Option<String>]) -> BTreeSet<&str> {
    v.iter().flatten().map(String::as_str).collect()
}

/// `2026-08-01`, `2026-08`, or a timestamp starting with a date — what a `line` pane spaces by
/// time. Every non-empty value must be one, and there must be some.
fn is_dates(v: &[Option<String>]) -> bool {
    let date = |s: &str| {
        let b = s.as_bytes();
        let digits =
            |r: std::ops::Range<usize>| b.get(r).is_some_and(|x| x.iter().all(u8::is_ascii_digit));
        b.len() >= 7
            && digits(0..4)
            && b[4] == b'-'
            && digits(5..7)
            && (b.len() == 7 || (b.len() >= 10 && b[7] == b'-' && digits(8..10)))
    };
    let mut any = false;
    for s in v.iter().flatten() {
        if !date(s) {
            return false;
        }
        any = true;
    }
    any
}

/// Named like an id: `id`, `order_id`, `orderId`, `ID`.
fn id_named(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "id" || lower.ends_with("_id") || name.ends_with("Id") || name.ends_with("ID")
}

/// Names for the cells and inputs a starter writes, every one distinct.
///
/// Sources, inputs and cells share one namespace, and a repeat is a compile error naming a cell
/// the person never wrote — so a text column called `min_amount` beside a measure `amount`, or
/// one called `data`, must not be able to produce one. The fixed names are taken first.
struct Names(BTreeSet<String>);

impl Names {
    fn new() -> Names {
        Names(
            ["data", "filtered", "rows", "total", "over_time", "top_rows"]
                .into_iter()
                .map(str::to_string)
                .collect(),
        )
    }

    /// `want`, or `want_2`, `want_3`… — the first that is free, now taken.
    fn take(&mut self, want: &str) -> String {
        let mut name = want.to_string();
        let mut n = 2;
        while self.0.contains(&name) {
            name = format!("{want}_{n}");
            n += 1;
        }
        self.0.insert(name.clone());
        name
    }
}

/// The dropdown's "everything" option: `all`, unless the data has a value `all`, in which case
/// one it does not have — so the literal category stays selectable and selecting "everything"
/// still skips the filter.
fn everything(values: &[String]) -> String {
    ["all", "(all)", "(all values)", "(everything)"]
        .into_iter()
        .map(str::to_string)
        .chain((2..).map(|n| format!("(all {n})")))
        .find(|candidate| !values.contains(candidate))
        .expect("an unbounded sequence has a value not in a finite list")
}

/// A column that names rows rather than measuring them: `id`, `order_id`, `orderId`, or every
/// value different.
fn looks_like_an_id(name: &str, values: &[Option<i64>]) -> bool {
    if id_named(name) {
        return true;
    }
    let present: Vec<i64> = values.iter().flatten().copied().collect();
    present.len() > 1 && present.iter().collect::<BTreeSet<_>>().len() == present.len()
}

fn roles(columns: &[Column]) -> Roles {
    let mut roles = Roles {
        category: None,
        measure: None,
        time: None,
    };
    for c in columns {
        match &c.data {
            ColumnData::Text(v) if roles.time.is_none() && is_dates(v) => {
                roles.time = Some(c.name.clone());
            }
            ColumnData::Text(v) if roles.category.is_none() => {
                let values = distinct_text(v);
                if (2..=MAX_OPTIONS).contains(&values.len()) {
                    roles.category = Some((
                        c.name.clone(),
                        values.into_iter().map(str::to_string).collect(),
                    ));
                }
            }
            // The name check applies to decimal columns too: a `customer_id` read as floats is
            // still an id, and totalling it is the dashboard's first wrong number.
            ColumnData::Float(v) if roles.measure.is_none() && !id_named(&c.name) => {
                let present: Vec<f64> = v
                    .iter()
                    .flatten()
                    .copied()
                    .filter(|x| x.is_finite())
                    .collect();
                if let (Some(lo), Some(hi)) = (
                    present.iter().copied().reduce(f64::min),
                    present.iter().copied().reduce(f64::max),
                ) {
                    roles.measure = Some((c.name.clone(), lo, hi));
                }
            }
            _ => {}
        }
    }
    // A whole-number measure only when there is no decimal one: a decimal column is far more
    // often the money or the latency, and `units` beside `amount` should not win by coming
    // first.
    if roles.measure.is_none() {
        roles.measure = columns.iter().find_map(|c| match &c.data {
            ColumnData::Int(v) if !looks_like_an_id(&c.name, v) => {
                let present: Vec<i64> = v.iter().flatten().copied().collect();
                Some((
                    c.name.clone(),
                    *present.iter().min()? as f64,
                    *present.iter().max()? as f64,
                ))
            }
            _ => None,
        });
    }
    roles
}

/// A slider's step: a round number giving about twenty stops across the range.
fn nice_step(lo: f64, hi: f64) -> f64 {
    let span = hi - lo;
    // NaN as well as zero and negative: a column of one value, or none, still needs a step.
    if span.is_nan() || span <= 0.0 {
        return 1.0;
    }
    let raw = span / 20.0;
    let magnitude = 10f64.powf(raw.log10().floor());
    let unit = [1.0, 2.0, 5.0, 10.0]
        .into_iter()
        .find(|m| m * magnitude >= raw)
        .unwrap_or(10.0);
    unit * magnitude
}

/// A name for a cell or input built from a column name: lower-case letters, digits and `_`.
fn ident(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    let out = out.trim_end_matches('_').to_string();
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        format!("c_{out}")
    } else {
        out
    }
}

/// A label for a person: `order_amount` is "Order amount".
fn label(name: &str) -> String {
    let words = name.replace(['_', '-'], " ");
    let mut chars = words.trim().chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => name.to_string(),
    }
}

/// A TOML string. JSON's string escapes are a subset of TOML's basic-string escapes, so a
/// JSON-encoded string is a TOML one — and the CLI already depends on a JSON encoder.
fn q(s: &str) -> String {
    serde_json::to_string(s).expect("a string always encodes")
}

/// A float TOML will read as one, so a whole-number bound still declares a float slider.
fn num(x: f64) -> String {
    let s = format!("{x}");
    if s.contains(['.', 'e', 'E']) || !x.is_finite() {
        s
    } else {
        format!("{s}.0")
    }
}

/// The starter manifest for `columns`, titled `title`. `data` is the line of the source that
/// says where they were read from: `csv = "…"`.
pub fn starter(title: &str, data: &str, columns: &[Column]) -> Made {
    let roles = roles(columns);
    let mut m = String::new();
    let mut controls = Vec::new();
    let _ = writeln!(
        m,
        "# Generated by `dagpane new`. Edit freely; `dagpane run <this file> --watch` shows each\n\
         # save in the open page. Every key used here is in docs/CUSTOMISING.md.\n"
    );
    let _ = writeln!(m, "[app]\ntitle = {}\n", q(title));
    let _ = writeln!(
        m,
        "# The data. Re-read every {} minutes while anybody is viewing, so a file your pipeline\n\
         # rewrites each morning is what the page shows that morning. Change to taste.\n\
         [[source]]\nname = \"data\"\n{data}\nrefresh_secs = {REFRESH_SECS}\n",
        REFRESH_SECS / 60
    );

    // ── controls ──
    let mut names = Names::new();
    let category_input = roles.category.as_ref().map(|(col, values)| {
        let name = names.take(&ident(col));
        let all = everything(values);
        // The values are read from the data, so one that arrives next week is in the list then.
        let _ = writeln!(
            m,
            "[[input]]\nname = {}\nlabel = {}\nselect = {{ options = [{}], default = {}, \
             options_from = {{ source = \"data\", column = {} }} }}\n",
            q(&name),
            q(&label(col)),
            q(&all),
            q(&all),
            q(col)
        );
        controls.push(format!("{} ({}, {} values)", label(col), col, values.len()));
        (name, col.clone(), all)
    });
    let measure_input = roles.measure.as_ref().map(|(col, lo, hi)| {
        let name = names.take(&format!("min_{}", ident(col)));
        let step = nice_step(*lo, *hi);
        let lo = (lo / step).floor() * step;
        let hi = (hi / step).ceil() * step;
        let _ = writeln!(
            m,
            "[[input]]\nname = {}\nlabel = {}\nslider = {{ min = {}, max = {}, step = {}, default = {} }}\n",
            q(&name),
            q(&format!("Minimum {}", label(col).to_lowercase())),
            num(lo),
            num(hi),
            num(step),
            num(lo)
        );
        controls.push(format!("Minimum {} ({}, {} to {})", label(col).to_lowercase(), col, num(lo), num(hi)));
        (name, col.clone())
    });

    // ── cells ──
    let _ = writeln!(
        m,
        "# The rows the controls leave. Every pane below reads from here."
    );
    let _ = writeln!(m, "[[cell]]\nname = \"filtered\"\nfrom = \"data\"");
    if let Some((input, col)) = &measure_input {
        let _ = writeln!(
            m,
            "[[cell.step]]\nfilter = {{ column = {}, op = \"ge\", param = {} }}",
            q(col),
            q(input)
        );
    }
    if let Some((input, col, all)) = &category_input {
        let _ = writeln!(
            m,
            "[[cell.step]]\nfilter = {{ column = {}, op = \"eq\", param = {}, skip_when = {} }}",
            q(col),
            q(input),
            q(all)
        );
    }
    let _ = writeln!(
        m,
        "\n[[cell]]\nname = \"rows\"\nfrom = \"filtered\"\n[[cell.step]]\ncount = true\n"
    );
    if let Some((col, _, _)) = &roles.measure {
        let _ = writeln!(
            m,
            "[[cell]]\nname = \"total\"\nfrom = \"filtered\"\n[[cell.step]]\n\
             group_by = {{ agg = [{{ column = {}, agg = \"sum\", as = \"total\" }}] }}\n\
             [[cell.step]]\nscalar = {{ column = \"total\" }}\n",
            q(col)
        );
    }
    // The aggregate a breakdown or a trend shows: the measure's total, or a row count.
    let (agg, value_col) = match &roles.measure {
        Some((col, _, _)) => (
            format!("{{ column = {}, agg = \"sum\", as = \"total\" }}", q(col)),
            "total",
        ),
        None => ("{ agg = \"count\", as = \"rows\" }".to_string(), "rows"),
    };
    let by = roles
        .category
        .as_ref()
        .map(|(col, _)| names.take(&format!("by_{}", ident(col))));
    if let (Some((col, _)), Some(by)) = (&roles.category, &by) {
        let _ = writeln!(
            m,
            "[[cell]]\nname = {}\nfrom = \"filtered\"\n[[cell.step]]\n\
             group_by = {{ by = [{}], agg = [{agg}] }}\n\
             [[cell.step]]\nsort = {{ column = {}, descending = true }}\n",
            q(by),
            q(col),
            q(value_col)
        );
    }
    if let Some(col) = &roles.time {
        let _ = writeln!(
            m,
            "[[cell]]\nname = \"over_time\"\nfrom = \"filtered\"\n[[cell.step]]\n\
             group_by = {{ by = [{}], agg = [{agg}] }}\n\
             [[cell.step]]\nsort = {{ column = {} }}\n",
            q(col),
            q(col)
        );
    }
    let _ = writeln!(m, "[[cell]]\nname = \"top_rows\"\nfrom = \"filtered\"");
    if let Some((col, _, _)) = &roles.measure {
        let _ = writeln!(
            m,
            "[[cell.step]]\nsort = {{ column = {}, descending = true }}",
            q(col)
        );
    }
    let _ = writeln!(m, "[[cell.step]]\nlimit = {TABLE_ROWS}\n");

    // ── panes, and the sections that group them ──
    let mut summary = vec!["rows"];
    let mut breakdown = Vec::new();
    // The headline numbers share their row between them.
    let kpi = if roles.measure.is_some() { 6 } else { 4 };
    let _ = writeln!(m, "[[pane]]\ncell = \"rows\"\nmetric = {{ label = \"Rows\" }}\nlayout = {{ columns = {kpi} }}\n");
    if let Some((col, _, _)) = &roles.measure {
        let _ = writeln!(
            m,
            "[[pane]]\ncell = \"total\"\nmetric = {{ label = {}, decimals = 2 }}\nlayout = {{ columns = {kpi} }}\n",
            q(&format!("Total {}", label(col).to_lowercase()))
        );
        summary.push("total");
    }
    // `bar` and `line` panes, and not a `chart`: these draw whatever the file holds tomorrow, and a
    // chart refuses rows it has no one number for, so that nobody's first page can stop working.
    let wide = if roles.category.is_some() && roles.time.is_some() {
        6
    } else {
        12
    };
    if let (Some((col, _)), Some(by)) = (&roles.category, &by) {
        let _ = writeln!(
            m,
            "[[pane]]\ncell = {}\ntitle = {}\nbar = {{ label_column = {}, value_column = {} }}\nlayout = {{ columns = {wide} }}\n",
            q(by),
            q(&format!("By {}", label(col).to_lowercase())),
            q(col),
            q(value_col)
        );
        breakdown.push(by.as_str());
    }
    if let Some(col) = &roles.time {
        let _ = writeln!(
            m,
            "[[pane]]\ncell = \"over_time\"\ntitle = \"Over time\"\nline = {{ x_column = {}, y_column = {} }}\nlayout = {{ columns = {wide} }}\n",
            q(col),
            q(value_col)
        );
        breakdown.push("over_time");
    }
    let _ = writeln!(
        m,
        "[[pane]]\ncell = \"top_rows\"\ntitle = {}\ntable = {{ max_rows = {TABLE_ROWS} }}\n",
        q(if roles.measure.is_some() {
            "Largest rows"
        } else {
            "Rows"
        })
    );

    let list = |ids: &[&str]| ids.iter().map(|i| q(i)).collect::<Vec<_>>().join(", ");
    let mut sections = 0;
    let _ = writeln!(
        m,
        "# Sections group the panes; `[app.layout] sections = \"tabs\"` shows one at a time."
    );
    for (title, ids) in [
        ("Summary", summary.clone()),
        ("Breakdown", breakdown.clone()),
        ("Rows", vec!["top_rows"]),
    ] {
        if ids.is_empty() {
            continue;
        }
        sections += 1;
        let _ = writeln!(
            m,
            "[[section]]\ntitle = {}\npanes = [{}]\n",
            q(title),
            list(&ids)
        );
    }
    // One view, so the idea is on the page from the first run: the first value of the
    // dropdown's column, one click away. Viewers save their own beside it.
    if let (Some((input, col, _)), Some((_, values))) = (&category_input, &roles.category) {
        if let Some(first) = values.first() {
            let mut name = format!("{}: {first}", label(col));
            if name.chars().count() > dagpane_app::preset::MAX_NAME {
                name = name.chars().take(dagpane_app::preset::MAX_NAME).collect();
            }
            let _ = writeln!(
                m,
                "# A view is a whole state of the controls, one click away above them. Viewers\n\
                 # save their own there too, and can choose one to open with every morning.\n\
                 [[view]]\nname = {}\nset = {{ {} = {} }}\n",
                q(name.trim()),
                input,
                q(first)
            );
        }
    }
    let panes = summary.len() + breakdown.len() + 1;
    Made {
        manifest: m.trim_end().to_string() + "\n",
        controls,
        panes,
        sections,
    }
}

/// `to` relative to the directory `from`, both absolute: what a manifest in `from` writes to
/// name `to`, the way the compiler resolves it.
///
/// Absolute instead when the two share nothing below the root. `../../../../home/me/data.csv`
/// is an absolute path wearing a disguise: it breaks as soon as either end moves, and it reads
/// as though the two were related.
pub fn relative(from: &Path, to: &Path) -> PathBuf {
    let from: Vec<Component> = from.components().collect();
    let to_parts: Vec<Component> = to.components().collect();
    let common = from
        .iter()
        .zip(&to_parts)
        .take_while(|(a, b)| a == b)
        .count();
    let below_root = from
        .iter()
        .take(common)
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    if below_root == 0 {
        return to.to_path_buf();
    }
    let mut out = PathBuf::new();
    for _ in common..from.len() {
        out.push("..");
    }
    for part in &to_parts[common..] {
        out.push(part.as_os_str());
    }
    out
}

/// How the manifest names its data: by the path the person gave, made relative to the
/// directory, rather than by where symlinks happen to point today — a `current.csv` link that
/// is repointed each night must stay `current.csv`.
///
/// Nothing is folded by name, on either side: `x/link/..` leaves wherever `link` points, so
/// dropping it could name another path that merely reaches the same file *today*, and a
/// repoint would then split the two. Instead the path is made relative to the directory's
/// **real** path. Every prefix of a real path is a real directory with no symlink in it, so
/// climbing out of it with `..` is exact, and the rest is the given path, verbatim — the
/// result names exactly what the given path names. Checked anyway, and if it does not reach
/// the file (nothing in common but the root, say) the absolute path as given is used, and only
/// failing that the resolved one.
fn reference(data: &Path, dir_real: &Path, data_real: &Path) -> PathBuf {
    let reaches = |p: &Path| {
        std::fs::canonicalize(dir_real.join(p))
            .map(|r| r == data_real)
            .unwrap_or(false)
    };
    std::path::absolute(data)
        .ok()
        .into_iter()
        .flat_map(|given| [relative(dir_real, &given), given])
        .find(|c| reaches(c))
        .unwrap_or_else(|| relative(dir_real, data_real))
}

/// Write `target` only if nothing is there, and never leave half a file under its name.
///
/// The manifest is written to a temporary name beside it and hard-linked into place: the link
/// fails if `target` appeared since the check in [`run`], so a manifest saved by someone else in
/// the meantime is never replaced, and a reader never sees a partial one. Where hard links are
/// not supported, the file is created with `create_new`, which still refuses to replace.
fn publish(target: &Path, text: &str) -> Result<(), String> {
    use std::io::{ErrorKind, Write as _};
    let refuse = || {
        format!(
            "{} already exists; `dagpane new` never overwrites a manifest — pick another directory",
            target.display()
        )
    };
    let at = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());

    // A temporary name nobody else holds. A file already under one is somebody else's — a
    // crashed run, or a reused process id — so it is skipped, never written over or removed:
    // only a file this call created is ever deleted by it.
    let mut tmp = None;
    for n in 0..100u32 {
        let candidate = target.with_file_name(format!(".app.toml.new-{}-{n}", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => {
                tmp = Some((candidate, file));
                break;
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(at(&candidate, e)),
        }
    }
    let (tmp, mut file) =
        tmp.ok_or_else(|| format!("{}: no free temporary name beside it", target.display()))?;
    if let Err(e) = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
    {
        let _ = std::fs::remove_file(&tmp);
        return Err(at(&tmp, e));
    }
    drop(file);
    let linked = std::fs::hard_link(&tmp, target);
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Err(refuse()),
        // No hard links on this filesystem: `Unsupported`, or `PermissionDenied`, which is how
        // Linux reports one (EPERM, as FAT does). `create_new` still never replaces a manifest,
        // but a reader can see the file while it is being written — the one guarantee given up
        // here — and a write that fails removes the file it created rather than leave half a
        // manifest to block the next try. Any other failure to link is reported as it is.
        Err(e)
            if !matches!(
                e.kind(),
                ErrorKind::Unsupported | ErrorKind::PermissionDenied
            ) =>
        {
            Err(at(target, e))
        }
        Err(_) => {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(target)
                .map_err(|e| {
                    if e.kind() == ErrorKind::AlreadyExists {
                        refuse()
                    } else {
                        at(target, e)
                    }
                })?;
            f.write_all(text.as_bytes())
                .and_then(|()| f.sync_all())
                .map_err(|e| {
                    let _ = std::fs::remove_file(target);
                    at(target, e)
                })
        }
    }
}

/// The file at `path`, as a source of what its name says it is, and the format to write into the
/// manifest when the name says nothing.
///
/// A name that says nothing has always been read as CSV, and is, unless its text begins as JSON
/// does: read as CSV, that is one column named `{"id":1` and no error.
fn source_of(path: &Path) -> Result<(FileSource, Option<&'static str>), String> {
    if let Some(format) = FileFormat::of_extension(path) {
        return Ok((FileSource::new(path, format), None));
    }
    let csv = FileSource::new(path, FileFormat::Csv);
    let text = csv.text().map_err(|e| e.to_string())?;
    if begins_as_json(&text) {
        return Ok((FileSource::new(path, FileFormat::Json), Some("json")));
    }
    Ok((csv, None))
}

/// Whether `text` begins as an object or an array of them does. The bracket alone would not say:
/// `[Order ID],[Amount]` is how some databases export the header of a CSV. Nor does an empty pair
/// of them: what follows a whole document is another, and what follows a column named `[]` is not.
fn begins_as_json(text: &str) -> bool {
    let mut marks = text.chars().filter(|c| !c.is_whitespace());
    match (marks.next(), marks.next()) {
        (Some('{'), Some('"')) | (Some('['), Some('{' | '[')) => true,
        (Some('{'), Some('}')) | (Some('['), Some(']')) => {
            matches!(marks.next(), None | Some('{' | '['))
        }
        _ => false,
    }
}

/// The source's line in the manifest: `csv`, the short form, for a CSV, and `file` for the rest.
fn source_line(
    path: &str,
    source: &FileSource,
    format: Option<&str>,
    records: Option<&str>,
) -> String {
    if source.format() == FileFormat::Csv {
        return format!("csv = {}", q(path));
    }
    let mut line = format!("file = {{ path = {}", q(path));
    for (key, value) in [("format", format), ("records", records)] {
        if let Some(value) = value {
            let _ = write!(line, ", {key} = {}", q(value));
        }
    }
    line.push_str(" }");
    line
}

/// What a file is called, without what says how it is written: `sales` for `sales.csv.gz`.
fn stem(path: &Path) -> String {
    let once = |p: &Path| {
        let stem = p.file_stem().and_then(|s| s.to_str());
        stem.unwrap_or("data").to_string()
    };
    let name = once(path);
    // A compression came off, and the format is still there.
    let compressed = FileFormat::of_extension(path).is_some()
        && FileFormat::of_extension(Path::new(&name)).is_some();
    if compressed {
        once(Path::new(&name))
    } else {
        name
    }
}

/// `dagpane new`: write `<dir>/app.toml` from `data`, refusing to overwrite one. `records` is
/// where a JSON file's rows are, when it is not all rows.
pub fn run(
    dir: &Path,
    data: &Path,
    title: Option<&str>,
    records: Option<&str>,
) -> Result<String, String> {
    let target = dir.join("app.toml");
    if target.exists() {
        return Err(format!(
            "{} already exists; `dagpane new` never overwrites a manifest — pick another directory",
            target.display()
        ));
    }
    let data_abs = std::fs::canonicalize(data).map_err(|e| format!("{}: {e}", data.display()))?;
    // Read by the name given, which the manifest will say again: a link's own name tells what it
    // is, whatever the file it points at today is called.
    let (mut source, format) = source_of(data)?;
    if let Some(path) = records {
        source = source.with_records(path).map_err(|e| e.to_string())?;
    }
    let frame = source
        .load(Box::new(TableBuilder::new()))
        .map_err(|e| e.to_string())?;
    let table = FrameRef::new(frame).to_table();
    let columns = table.columns();
    let rows = columns.first().map(|c| c.data.len()).unwrap_or(0);
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let dir_abs = std::fs::canonicalize(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let reference = reference(data, &dir_abs, &data_abs);
    let title = title
        .map(str::to_string)
        .unwrap_or_else(|| label(&stem(data)));
    let line = source_line(&reference.to_string_lossy(), &source, format, records);
    let made = starter(&title, &line, columns);

    // Compiled before it is written: what this command leaves behind always works.
    let parsed = dagpane_app::manifest::parse(&made.manifest)
        .map_err(|e| format!("dagpane new wrote a manifest that does not parse — a bug: {e}"))?;
    let app = dagpane_app::compile(&parsed, &dir_abs)
        .map_err(|e| format!("dagpane new wrote a manifest that does not compile — a bug: {e}"))?;
    publish(&target, &made.manifest)?;

    let mut said = format!(
        "dagpane: wrote {} — {} panes in {} sections, {} cells, from {} ({rows} rows, {} columns)\n",
        target.display(),
        made.panes,
        made.sections,
        app.graph.len(),
        data.display(),
        columns.len()
    );
    if made.controls.is_empty() {
        said.push_str("  no controls: no column with a few text values or a number to filter by\n");
    }
    for c in &made.controls {
        let _ = writeln!(said, "  control: {c}");
    }
    let _ = write!(
        said,
        "next:\n  dagpane run {} --watch    # edit it; open pages show each save",
        target.display()
    );
    Ok(said)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(name: &str, v: &[&str]) -> Column {
        Column::text(name, v.iter().map(|s| Some(s.to_string())).collect())
    }

    #[test]
    fn roles_come_from_the_data() {
        let cols = vec![
            Column::int("order_id", vec![Some(1), Some(2), Some(3)]),
            text("day", &["2026-08-01", "2026-08-02", "2026-08-02"]),
            text("region", &["north", "south", "north"]),
            Column::float("amount", vec![Some(10.0), Some(250.5), None]),
        ];
        let r = roles(&cols);
        assert_eq!(r.time.as_deref(), Some("day"));
        assert_eq!(
            r.category,
            Some(("region".into(), vec!["north".into(), "south".into()]))
        );
        assert_eq!(r.measure, Some(("amount".into(), 10.0, 250.5)));
    }

    #[test]
    fn a_decimal_measure_wins_over_a_whole_number_one_that_comes_first() {
        let cols = vec![
            Column::int("units", vec![Some(1), Some(3), Some(3)]),
            Column::float("amount", vec![Some(9.5), Some(20.0), Some(5.0)]),
        ];
        assert_eq!(roles(&cols).measure, Some(("amount".into(), 5.0, 20.0)));
        // And with no decimal column, the whole-number one is used.
        assert_eq!(roles(&cols[..1]).measure, Some(("units".into(), 1.0, 3.0)));
    }

    #[test]
    fn an_id_is_not_a_measure_and_a_wide_text_column_is_not_a_dropdown() {
        let many: Vec<String> = (0..30).map(|i| format!("customer {i}")).collect();
        let cols = vec![
            Column::int("id", vec![Some(1), Some(2)]),
            Column::text("customer", many.iter().map(|s| Some(s.clone())).collect()),
        ];
        let r = roles(&cols);
        assert_eq!(r.measure, None);
        assert_eq!(r.category, None);
    }

    #[test]
    fn steps_are_round() {
        assert_eq!(nice_step(0.0, 800.0), 50.0);
        assert_eq!(nice_step(0.0, 1.0), 0.05);
        assert_eq!(nice_step(3.0, 3.0), 1.0);
        assert_eq!(nice_step(f64::NAN, 1.0), 1.0);
    }

    #[test]
    fn a_string_with_quotes_and_backslashes_survives_toml() {
        let nasty = "a \"quoted\" \\ path\twith\u{1} control";
        // Through the parser that will read the generated file.
        let doc = format!("[app]\ntitle = {}\n", q(nasty));
        let back = dagpane_app::manifest::parse(&doc).unwrap();
        assert_eq!(back.app.title, nasty);
    }

    #[test]
    fn names_are_identifiers_and_labels_are_words() {
        assert_eq!(ident("Order Amount ($)"), "order_amount");
        assert_eq!(ident("2024 sales"), "c_2024_sales");
        assert_eq!(label("order_amount"), "Order amount");
    }

    #[test]
    fn a_path_is_written_relative_to_the_manifest() {
        assert_eq!(
            relative(Path::new("/w/dash"), Path::new("/w/data/sales.csv")),
            PathBuf::from("../data/sales.csv")
        );
        assert_eq!(
            relative(Path::new("/w"), Path::new("/w/sales.csv")),
            PathBuf::from("sales.csv")
        );
        // Nothing in common below the root: absolute, not a climb to it.
        assert_eq!(
            relative(Path::new("/tmp/dash"), Path::new("/home/me/sales.csv")),
            PathBuf::from("/home/me/sales.csv")
        );
    }

    /// The starter for `cols` parses and compiles against an in-memory frame of them.
    fn compiles(cols: &[Column]) -> String {
        let made = starter("T", "csv = \"data.csv\"", cols);
        let dir = tempfile::tempdir().unwrap();
        let mut csv = cols
            .iter()
            .map(|c| c.name.clone())
            .collect::<Vec<_>>()
            .join(",");
        let rows = cols[0].data.len();
        for r in 0..rows {
            csv.push('\n');
            let cells: Vec<String> = cols
                .iter()
                .map(|c| match &c.data {
                    ColumnData::Text(v) => v[r].clone().unwrap_or_default(),
                    ColumnData::Float(v) => v[r].map(|x| x.to_string()).unwrap_or_default(),
                    ColumnData::Int(v) => v[r].map(|x| x.to_string()).unwrap_or_default(),
                    _ => String::new(),
                })
                .collect();
            csv.push_str(&cells.join(","));
        }
        std::fs::write(dir.path().join("data.csv"), csv).unwrap();
        let parsed = dagpane_app::manifest::parse(&made.manifest)
            .unwrap_or_else(|e| panic!("{e}\n{}", made.manifest));
        dagpane_app::compile(&parsed, dir.path())
            .unwrap_or_else(|e| panic!("{e}\n{}", made.manifest));
        made.manifest
    }

    #[test]
    fn a_category_called_all_stays_selectable() {
        let m = compiles(&[
            text("plan", &["all", "basic", "all", "pro"]),
            Column::float("amount", vec![Some(1.0), Some(2.0), Some(3.0), Some(4.0)]),
        ]);
        assert!(
            m.contains(r#"options = ["(all)"], default = "(all)", options_from = { source = "data", column = "plan" }"#),
            "{m}"
        );
        assert!(m.contains(r#"skip_when = "(all)""#), "{m}");
    }

    #[test]
    fn column_names_cannot_collide_with_the_starters_own() {
        // A category column called `min_amount` takes that name for its dropdown, so the
        // measure's `min_amount` slider must take another; `data` is a fixed cell.
        let m = compiles(&[
            text("min_amount", &["p", "q", "p"]),
            Column::float("amount", vec![Some(1.0), Some(2.0), Some(3.0)]),
        ]);
        assert!(
            m.contains("name = \"min_amount\"\nlabel = \"Min amount\""),
            "{m}"
        );
        assert!(m.contains("name = \"min_amount_2\""), "{m}");
        assert!(m.contains("name = \"by_min_amount\""), "{m}");
        let m = compiles(&[
            text("data", &["a", "b", "a"]),
            Column::float("rows", vec![Some(1.0), Some(2.0), Some(3.0)]),
        ]);
        assert!(m.contains("name = \"data_2\""), "{m}");
        assert!(m.contains("name = \"min_rows\""), "{m}");
    }

    #[test]
    fn a_file_whose_name_says_nothing_is_json_when_it_begins_as_json_does() {
        for json in [
            "{\"a\":1}",
            " \n{ \"a\": 1 }",
            "{}",
            "[{\"a\":1}]",
            "[\n  {",
            "[]",
            "[]\n",
            "{}\n{\"a\":1}\n",
            "[] [{\"a\":1}]",
        ] {
            assert!(begins_as_json(json), "{json}");
        }
        for csv in [
            "",
            "a,b\n",
            "[Order ID],[Amount]\n1,2\n",
            "{id},n\n",
            "[],amount\n1,2\n",
            "{},amount\n1,2\n",
            "[]\n1\n2\n",
            "[]amount;n\n1;2\n",
            "\"a\",\"b\"\n",
        ] {
            assert!(!begins_as_json(csv), "{csv}");
        }
    }

    #[test]
    fn a_title_is_the_files_name_without_what_says_how_it_is_written() {
        for (path, title) in [
            ("a/daily_sales.csv", "Daily sales"),
            ("daily_sales.csv.gz", "Daily sales"),
            ("events.ndjson.zst", "Events"),
            ("events.2026.json", "Events.2026"),
            ("sales.parquet", "Sales"),
            ("delivery-1", "Delivery 1"),
            ("orders.gz", "Orders"),
        ] {
            assert_eq!(label(&stem(Path::new(path))), title, "{path}");
        }
    }

    #[test]
    fn a_decimal_id_is_not_a_measure() {
        let cols = vec![
            Column::float(
                "customer_id",
                vec![Some(1001.0), Some(1002.0), Some(1003.0)],
            ),
            Column::float("amount", vec![Some(9.5), Some(20.0), Some(5.0)]),
        ];
        assert_eq!(roles(&cols).measure, Some(("amount".into(), 5.0, 20.0)));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_data_file_is_named_not_resolved() {
        let w = tempfile::tempdir().unwrap();
        std::fs::create_dir(w.path().join("snapshots")).unwrap();
        let real = w.path().join("snapshots/2026-12-19.csv");
        std::fs::write(&real, "region,amount\nnorth,1.5\nsouth,2\n").unwrap();
        std::os::unix::fs::symlink(&real, w.path().join("current.csv")).unwrap();
        run(
            &w.path().join("dash"),
            &w.path().join("current.csv"),
            None,
            None,
        )
        .unwrap();
        let m = std::fs::read_to_string(w.path().join("dash/app.toml")).unwrap();
        assert!(m.contains("\"../current.csv\""), "{m}");
        assert!(!m.contains("snapshots"), "{m}");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_reached_through_dot_dot_keeps_following_its_repoints() {
        // a/link -> b/sub, so a/link/../current.csv is b/current.csv — a symlink a pipeline
        // repoints. Folding `link/..` by name would name a/current.csv, which is not there.
        use std::os::unix::fs::symlink;
        let w = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(w.path()).unwrap();
        for d in ["a", "b/sub", "snapshots"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let csv = "region,amount\nnorth,1.5\nsouth,2\n";
        std::fs::write(root.join("snapshots/one.csv"), csv).unwrap();
        std::fs::write(root.join("snapshots/two.csv"), csv).unwrap();
        symlink(root.join("snapshots/one.csv"), root.join("b/current.csv")).unwrap();
        symlink(root.join("b/sub"), root.join("a/link")).unwrap();
        let dash = root.join("dash");
        run(&dash, &root.join("a/link/../current.csv"), None, None).unwrap();
        let m = std::fs::read_to_string(dash.join("app.toml")).unwrap();
        assert!(!m.contains("snapshots"), "{m}");
        let named = |m: &str| {
            let line = m.lines().find(|l| l.starts_with("csv = ")).unwrap();
            serde_json::from_str::<String>(line.trim_start_matches("csv = ")).unwrap()
        };
        let path = dash.join(named(&m));
        // The pipeline repoints the link: the manifest's path follows it.
        std::fs::remove_file(root.join("b/current.csv")).unwrap();
        symlink(root.join("snapshots/two.csv"), root.join("b/current.csv")).unwrap();
        assert_eq!(
            std::fs::canonicalize(&path).unwrap(),
            root.join("snapshots/two.csv"),
            "{m}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_dot_dot_in_the_directory_does_not_trade_one_symlink_for_another() {
        // a/link -> b/sub, so the directory a/link/../dash is really b/dash. Both a/dash and
        // b/dash hold a `current.csv` link to the same snapshot today; the person named
        // a/dash/current.csv. Folding the directory to a/dash would write `current.csv`, which
        // from b/dash reaches the *other* link — right until either is repointed.
        use std::os::unix::fs::symlink;
        let w = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(w.path()).unwrap();
        for d in ["a/dash", "b/sub", "b/dash", "snapshots"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let csv = "region,amount\nnorth,1.5\nsouth,2\n";
        std::fs::write(root.join("snapshots/one.csv"), csv).unwrap();
        std::fs::write(root.join("snapshots/two.csv"), csv).unwrap();
        symlink(
            root.join("snapshots/one.csv"),
            root.join("a/dash/current.csv"),
        )
        .unwrap();
        symlink(
            root.join("snapshots/one.csv"),
            root.join("b/dash/current.csv"),
        )
        .unwrap();
        symlink(root.join("b/sub"), root.join("a/link")).unwrap();
        let dir = root.join("a/link/../dash");
        run(&dir, &root.join("a/dash/current.csv"), None, None).unwrap();
        let m = std::fs::read_to_string(root.join("b/dash/app.toml")).unwrap();
        let line = m.lines().find(|l| l.starts_with("csv = ")).unwrap();
        let named: String = serde_json::from_str(line.trim_start_matches("csv = ")).unwrap();
        // Repoint the link the person named; the manifest must follow it, not the other one.
        std::fs::remove_file(root.join("a/dash/current.csv")).unwrap();
        symlink(
            root.join("snapshots/two.csv"),
            root.join("a/dash/current.csv"),
        )
        .unwrap();
        assert_eq!(
            std::fs::canonicalize(root.join("b/dash").join(&named)).unwrap(),
            root.join("snapshots/two.csv"),
            "{named}"
        );
    }

    #[test]
    fn publishing_never_replaces_a_manifest() {
        let w = tempfile::tempdir().unwrap();
        let target = w.path().join("app.toml");
        std::fs::write(&target, "mine").unwrap();
        let e = publish(&target, "theirs").unwrap_err();
        assert!(e.contains("never overwrites"), "{e}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "mine");
        // and no temporary file is left behind
        assert_eq!(std::fs::read_dir(w.path()).unwrap().count(), 1);
        // A temporary file somebody else left under this process's first name is neither
        // written over nor removed.
        let stale = w
            .path()
            .join(format!(".app.toml.new-{}-0", std::process::id()));
        std::fs::write(&stale, "someone else's").unwrap();
        let other = w.path().join("other.toml");
        publish(&other, "ours").unwrap();
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "ours");
        assert_eq!(std::fs::read_to_string(&stale).unwrap(), "someone else's");
        std::fs::remove_file(&stale).unwrap();
        std::fs::remove_file(&other).unwrap();
        let fresh = w.path().join("sub.toml");
        publish(&fresh, "new").unwrap();
        assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "new");
    }
}
