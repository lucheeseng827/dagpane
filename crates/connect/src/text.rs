//! Text from outside — a column name a file gives, a key or an error message a store sends —
//! as an error shows it. An error goes to a log line and a page, and neither should be floodable
//! or splittable by whoever wrote the file or runs the store.

use std::borrow::Cow;

/// The most characters of a name an error shows.
pub(crate) const SHOWN_NAME: usize = 64;

/// The most characters of a message from elsewhere — a store's own error text — an error shows.
#[cfg_attr(
    not(any(feature = "parquet", feature = "bucket", feature = "sql")),
    allow(dead_code)
)]
pub(crate) const SHOWN_MESSAGE: usize = 200;

/// A name as an error shows it: whole when it is short and printable, else its first
/// [`SHOWN_NAME`] characters, with control characters replaced.
pub(crate) fn shown(name: &str) -> Cow<'_, str> {
    capped(name, SHOWN_NAME)
}

/// `text`, whole when it is at most `max` characters and printable; else its first `max`
/// characters, control characters replaced, and an ellipsis.
pub(crate) fn capped(text: &str, max: usize) -> Cow<'_, str> {
    let long = text.chars().nth(max).is_some();
    if !long && !text.chars().any(char::is_control) {
        return Cow::Borrowed(text);
    }
    let mut out: String = text
        .chars()
        .take(max)
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .collect();
    if long {
        out.push('…');
    }
    Cow::Owned(out)
}

/// `text` with its `%XX` escapes undone. A `%` that begins none is itself, and what does not come
/// out as UTF-8 was not written as escapes: it is left as it was.
#[cfg(any(feature = "bucket", feature = "sql", feature = "snapshots"))]
pub(crate) fn unescaped(text: &str) -> Cow<'_, str> {
    if !text.contains('%') {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let hex = |at: usize| bytes.get(at).and_then(|b| char::from(*b).to_digit(16));
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        match (byte, hex(at + 1), hex(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                at += 3;
            }
            _ => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8(out).map_or(Cow::Borrowed(text), Cow::Owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_and_keeps_to_one_line() {
        assert!(matches!(shown("region"), Cow::Borrowed("region")));
        assert_eq!(shown("a\nb"), "a\u{FFFD}b");
        let long = "x".repeat(100);
        assert_eq!(shown(&long), format!("{}…", "x".repeat(64)));
        assert_eq!(capped("é".repeat(3).as_str(), 2), "éé…");
    }
}
