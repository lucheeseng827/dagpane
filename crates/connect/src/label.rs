//! What the rows a source read say about themselves: which table they are, which version of it,
//! and when it was made — read from **the same read as the rows**, so it can never name rows the
//! page does not hold.
//!
//! Two places say it today, both Lakeleto's:
//!
//! - **An export's headers.** `GET /v1/export` of a table Lakeleto wrote carries
//!   `lakeleto-provenance` (`name="marts/revenue/v…", created_at_ms=…`), and of a mart's version
//!   `lakeleto-mart` (`version="v…", state="promoted"`), each an RFC 8941 dictionary. A dashboard
//!   reading `<mart>@latest` learns from them which version a refresh brought.
//! - **A Parquet file's footer.** A table Lakeleto wrote keeps the same provenance under
//!   `lakeleto.provenance`, read here from the footer the load itself read.
//!
//! A label is information, never a reason to refuse rows: what will not parse, is too long or
//! holds a control character is not shown, and the rows load as they would without it. Only the
//! members named here are read, so nothing else a header carries reaches a page.

use std::sync::Arc;

use dagpane_core::frame::Frame;

/// The most bytes of a header this reads. Lakeleto's are well under it.
const MAX_HEADER: usize = 2048;
/// The longest table name shown.
const MAX_TABLE: usize = 256;
/// The longest version shown.
const MAX_VERSION: usize = 64;
/// Times past this are not milliseconds since the epoch a page can hold exactly (2^53).
const MAX_MS: u64 = 1 << 53;

/// What a source's rows say about themselves. Every field is optional, and a label with none is
/// no label.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Label {
    /// The table the rows are, as its writer named it: `marts/revenue`. A mart's version is
    /// in [`Label::version`], not here.
    pub table: Option<String>,
    /// The version of the table, when it is versioned: a mart's `v20261130T040000Z`.
    pub version: Option<String>,
    /// Whether that version was withdrawn — read by its name after its mart stopped serving it.
    pub withdrawn: bool,
    /// When the table was made, in milliseconds since the Unix epoch. Not when it was read:
    /// that is the source's freshness, a different thing.
    pub made_unix_ms: Option<u64>,
}

/// A load, and what its rows said about themselves in the same read.
pub struct Loaded {
    /// The rows.
    pub frame: Arc<dyn Frame>,
    /// Their label, when the source carries one.
    pub label: Option<Label>,
}

impl std::fmt::Debug for Loaded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Loaded")
            .field("rows", &self.frame.rows())
            .field("label", &self.label)
            .finish()
    }
}

impl Label {
    /// The label of a Lakeleto export, from its `lakeleto-provenance` and `lakeleto-mart`
    /// headers. Each is read on its own, so one that cannot be parsed costs only what it would
    /// have said; `None` when neither says anything this reads.
    pub fn from_lakeleto_headers(provenance: Option<&str>, mart: Option<&str>) -> Option<Label> {
        let provenance = provenance.and_then(dictionary);
        let mart = mart.and_then(dictionary);
        let member = |dict: &Option<Vec<(String, Item)>>, key: &str| -> Option<Item> {
            dict.as_ref()?
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        let table = match member(&provenance, "name") {
            Some(Item::Str(name)) => Some(name),
            _ => None,
        };
        let version = match member(&mart, "version") {
            Some(Item::Str(version)) => Some(version),
            _ => None,
        };
        let withdrawn = matches!(member(&mart, "state"), Some(Item::Str(s)) if s == "withdrawn");
        let made = match member(&provenance, "created_at_ms") {
            Some(Item::Int(ms)) => u64::try_from(ms).ok(),
            _ => None,
        };
        Label::shown(table, version, withdrawn, made)
    }

    /// The label of a table whose footer says `name` and `created_at_ms`.
    pub fn from_footer(name: Option<&str>, created_at_ms: Option<u64>) -> Option<Label> {
        Label::shown(name.map(str::to_string), None, false, created_at_ms)
    }

    /// A label kept elsewhere — in a snapshot's status — and read back: the fields as they were,
    /// each held again to what a page may be shown, since whoever may write there wrote them.
    #[cfg(feature = "snapshots")]
    pub(crate) fn read_back(
        table: Option<String>,
        version: Option<String>,
        withdrawn: bool,
        made_unix_ms: Option<u64>,
    ) -> Option<Label> {
        let label = Label {
            table: table.filter(|t| fits(t, MAX_TABLE)),
            version: version.filter(|v| fits(v, MAX_VERSION) && !v.contains(' ')),
            withdrawn,
            made_unix_ms: made_unix_ms.filter(|ms| *ms < MAX_MS),
        };
        (label != Label::default()).then_some(label)
    }

    /// The label these fields make, each held to what a page may be shown, or `None` when
    /// nothing is left. A table named for a mart's version (`marts/revenue/v20261130T040000Z`)
    /// is shown as the mart, with the version beside it.
    fn shown(
        table: Option<String>,
        version: Option<String>,
        withdrawn: bool,
        made: Option<u64>,
    ) -> Option<Label> {
        let mut table = table.filter(|t| fits(t, MAX_TABLE));
        let mut version = version.filter(|v| fits(v, MAX_VERSION) && !v.contains(' '));
        if let Some(name) = table.clone() {
            if let Some((mart, last)) = name.rsplit_once('/') {
                let names_version = match &version {
                    Some(v) => last == v,
                    None => is_version(last),
                };
                if names_version && !mart.is_empty() {
                    version.get_or_insert_with(|| last.to_string());
                    table = Some(mart.to_string());
                }
            }
        }
        let made = made.filter(|ms| *ms < MAX_MS);
        if table.is_none() && version.is_none() && made.is_none() && !withdrawn {
            return None;
        }
        Some(Label {
            table,
            version,
            withdrawn,
            made_unix_ms: made,
        })
    }
}

/// Whether `s` may be shown: not empty, at most `max` characters, no control character.
fn fits(s: &str, max: usize) -> bool {
    !s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control)
}

/// Whether `s` is a Lakeleto version's name, `v` and a UTC second: `v20261130T040000Z`.
fn is_version(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 17
        && b[0] == b'v'
        && b[9] == b'T'
        && b[16] == b'Z'
        && b[1..9].iter().all(u8::is_ascii_digit)
        && b[10..16].iter().all(u8::is_ascii_digit)
}

/// One member's value in an RFC 8941 dictionary, as far as this reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Item {
    Str(String),
    Int(i64),
    /// A token, a boolean, a byte sequence, a decimal or an inner list: present, not read.
    Other,
}

/// The members of an RFC 8941 dictionary, in order, or `None` when it is not one (or is longer
/// than [`MAX_HEADER`]). Strings and integers are read; every other value is kept as
/// [`Item::Other`]; parameters are skipped.
///
/// Deliberately partial: enough of RFC 8941 for what Lakeleto sends, which is strings and
/// integers. Some valid forms it does not step over — an inner list whose members carry
/// parameters — and those fail the whole header, which only costs the label.
fn dictionary(input: &str) -> Option<Vec<(String, Item)>> {
    if input.len() > MAX_HEADER || !input.is_ascii() {
        return None;
    }
    let b = input.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    skip_ows(b, &mut i);
    if i == b.len() {
        return Some(out);
    }
    loop {
        let key = key(b, &mut i)?;
        let value = if b.get(i) == Some(&b'=') {
            i += 1;
            item(b, &mut i)?
        } else {
            Item::Other
        };
        parameters(b, &mut i)?;
        out.push((key, value));
        skip_ows(b, &mut i);
        if i == b.len() {
            return Some(out);
        }
        if b[i] != b',' {
            return None;
        }
        i += 1;
        skip_ows(b, &mut i);
        if i == b.len() {
            // A trailing comma.
            return None;
        }
    }
}

fn skip_ows(b: &[u8], i: &mut usize) {
    while *i < b.len() && (b[*i] == b' ' || b[*i] == b'\t') {
        *i += 1;
    }
}

/// `lcalpha / "*"`, then `lcalpha / DIGIT / "_" / "-" / "." / "*"`.
fn key(b: &[u8], i: &mut usize) -> Option<String> {
    let start = *i;
    match b.get(*i) {
        Some(c) if c.is_ascii_lowercase() || *c == b'*' => *i += 1,
        _ => return None,
    }
    while let Some(c) = b.get(*i) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-' | b'.' | b'*') {
            *i += 1;
        } else {
            break;
        }
    }
    Some(String::from_utf8_lossy(&b[start..*i]).into_owned())
}

/// A bare item: a string or an integer read, anything else stepped over.
fn item(b: &[u8], i: &mut usize) -> Option<Item> {
    match b.get(*i)? {
        b'"' => {
            *i += 1;
            let mut s = String::new();
            loop {
                match b.get(*i)? {
                    b'\\' => {
                        let c = *b.get(*i + 1)?;
                        if c != b'"' && c != b'\\' {
                            return None;
                        }
                        s.push(c as char);
                        *i += 2;
                    }
                    b'"' => {
                        *i += 1;
                        return Some(Item::Str(s));
                    }
                    c @ 0x20..=0x7e => {
                        s.push(*c as char);
                        *i += 1;
                    }
                    _ => return None,
                }
            }
        }
        c if c.is_ascii_digit() || *c == b'-' => {
            let start = *i;
            *i += 1;
            while b.get(*i).is_some_and(u8::is_ascii_digit) {
                *i += 1;
            }
            if b.get(*i) == Some(&b'.') {
                // A decimal: present, not read.
                *i += 1;
                while b.get(*i).is_some_and(u8::is_ascii_digit) {
                    *i += 1;
                }
                return Some(Item::Other);
            }
            let digits = std::str::from_utf8(&b[start..*i]).ok()?;
            if digits.trim_start_matches('-').len() > 15 {
                return None;
            }
            Some(Item::Int(digits.parse().ok()?))
        }
        _ => {
            // A token, a boolean, a byte sequence or an inner list: stepped over to the next
            // parameter or member. None of them holds a comma or a semicolon outside quotes,
            // and an inner list's strings are skipped as strings.
            let mut quoted = false;
            while let Some(&c) = b.get(*i) {
                if quoted {
                    if c == b'\\' {
                        *i += 1;
                    } else if c == b'"' {
                        quoted = false;
                    }
                } else if c == b'"' {
                    quoted = true;
                } else if c == b',' || c == b';' {
                    break;
                }
                *i += 1;
            }
            if quoted {
                return None;
            }
            Some(Item::Other)
        }
    }
}

/// A member's parameters, `;key` or `;key=value` each, skipped.
fn parameters(b: &[u8], i: &mut usize) -> Option<()> {
    while b.get(*i) == Some(&b';') {
        *i += 1;
        skip_ows(b, i);
        key(b, i)?;
        if b.get(*i) == Some(&b'=') {
            *i += 1;
            item(b, i)?;
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROVENANCE: &str = r#"name="marts/revenue/v20261129T124838Z", created_at_ms=1795956518671, rows=999999, provenance_version=1, lakeleto_version="0.5.0""#;
    const MART: &str = r#"version="v20261129T124838Z", state="promoted""#;

    #[test]
    fn an_export_of_a_mart_version_is_the_mart_its_version_and_when_it_was_made() {
        let label = Label::from_lakeleto_headers(Some(PROVENANCE), Some(MART)).unwrap();
        assert_eq!(
            label,
            Label {
                table: Some("marts/revenue".into()),
                version: Some("v20261129T124838Z".into()),
                withdrawn: false,
                made_unix_ms: Some(1_795_956_518_671),
            }
        );
        let withdrawn = MART.replace("promoted", "withdrawn");
        assert!(
            Label::from_lakeleto_headers(Some(PROVENANCE), Some(&withdrawn))
                .unwrap()
                .withdrawn
        );
    }

    #[test]
    fn a_table_is_its_name_and_a_version_named_in_it_is_told_apart() {
        let plain = Label::from_lakeleto_headers(
            Some(r#"name="marts/channel_mix", created_at_ms=5"#),
            None,
        )
        .unwrap();
        assert_eq!(plain.table.as_deref(), Some("marts/channel_mix"));
        assert_eq!(plain.version, None);
        // A footer's name for a mart's version, with no mart header to say so.
        let footer = Label::from_footer(Some("marts/revenue/v20261129T124838Z"), Some(7)).unwrap();
        assert_eq!(footer.table.as_deref(), Some("marts/revenue"));
        assert_eq!(footer.version.as_deref(), Some("v20261129T124838Z"));
        // A last part that only looks like a version is part of the name.
        let not = Label::from_footer(Some("marts/v2026"), None).unwrap();
        assert_eq!(not.table.as_deref(), Some("marts/v2026"));
        assert_eq!(not.version, None);
    }

    /// Each header is read on its own: one that will not parse costs only what it said. A
    /// withdrawn version is the warning a label exists to give, so a garbled provenance beside
    /// a good mart header still marks it.
    #[test]
    fn a_header_that_does_not_parse_takes_only_itself_with_it() {
        let withdrawn = r#"version="v20261129T124838Z", state="withdrawn""#;
        assert_eq!(
            Label::from_lakeleto_headers(Some(r#"name="unterminated"#), Some(withdrawn)),
            Some(Label {
                table: None,
                version: Some("v20261129T124838Z".into()),
                withdrawn: true,
                made_unix_ms: None,
            })
        );
        assert_eq!(
            Label::from_lakeleto_headers(Some(PROVENANCE), Some("version=")),
            Some(Label {
                table: Some("marts/revenue".into()),
                version: Some("v20261129T124838Z".into()),
                withdrawn: false,
                made_unix_ms: Some(1_795_956_518_671),
            })
        );
        // Withdrawn and nothing else is still worth saying.
        assert_eq!(
            Label::from_lakeleto_headers(None, Some(r#"state="withdrawn""#)),
            Some(Label {
                withdrawn: true,
                ..Label::default()
            })
        );
    }

    #[test]
    fn what_does_not_parse_or_does_not_fit_is_not_shown() {
        for bad in [
            r#"name="unterminated"#,
            r#"name="a", "#,
            r#"Name="capital key""#,
            r#"name="bad \n escape""#,
            r#"name="x" garbage"#,
        ] {
            assert_eq!(Label::from_lakeleto_headers(Some(bad), None), None, "{bad}");
        }
        // Not one header member this reads.
        assert_eq!(Label::from_lakeleto_headers(Some("rows=3"), None), None);
        assert_eq!(Label::from_lakeleto_headers(None, None), None);
        // A name too long to show is dropped and the rest kept.
        let long = format!(r#"name="{}", created_at_ms=5"#, "a".repeat(300));
        assert_eq!(
            Label::from_lakeleto_headers(Some(&long), None),
            Some(Label {
                made_unix_ms: Some(5),
                ..Label::default()
            })
        );
        // An integer of more than 15 digits is not an RFC 8941 integer, so the header fails
        // whole — and no header can name a time past 2^53, which is 16 digits. A footer can.
        let past = r#"name="a", created_at_ms=9007199254740993"#;
        assert_eq!(Label::from_lakeleto_headers(Some(past), None), None);
        assert_eq!(
            Label::from_footer(Some("a"), Some(MAX_MS)),
            Some(Label {
                table: Some("a".into()),
                ..Label::default()
            })
        );
        let tab = Label::from_lakeleto_headers(
            Some("name=\"a\tb\", created_at_ms=3"),
            Some(r#"version="v1""#),
        );
        // A tab is not printable ASCII in an sf-string: the provenance goes, the mart's stays.
        assert_eq!(
            tab,
            Some(Label {
                version: Some("v1".into()),
                ..Label::default()
            })
        );
        assert_eq!(
            Label::from_lakeleto_headers(Some(&"x".repeat(MAX_HEADER + 1)), None),
            None
        );
    }

    #[test]
    fn members_and_values_this_does_not_read_are_stepped_over() {
        let label = Label::from_lakeleto_headers(
            Some(r#"writer=shapeshift;v=2, flag, ratio=1.5, name="t", list=("a" "b,c"), created_at_ms=4"#),
            None,
        )
        .unwrap();
        assert_eq!(label.table.as_deref(), Some("t"));
        assert_eq!(label.made_unix_ms, Some(4));
        let escaped =
            Label::from_lakeleto_headers(Some(r#"name="say \"hi\" \\ there""#), None).unwrap();
        assert_eq!(escaped.table.as_deref(), Some(r#"say "hi" \ there"#));
    }
}
