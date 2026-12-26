//! A connection string as text: where its options are, and without its password.
//!
//! Apart from the driver, because a build without one still has to know which database a manifest
//! names: what a replica reads was published by a process that could reach it.

use std::borrow::Cow;
use std::ops::Range;

use crate::text::unescaped;

/// A connection string, `postgres://…`, `mysql://…` or `host=… dbname=…`, with no password in it: its
/// host, database, user and options, which do not change when the password does. For telling one
/// database from another, and not a string to connect with.
#[cfg(feature = "snapshots")]
pub fn without_password(text: &str) -> String {
    // As the driver is given it. A URL behind a space is not seen to be one, and would keep its
    // password.
    let text = text.trim();
    let mut secret: Vec<Range<usize>> = options(text)
        .into_iter()
        .filter(|(key, _)| *key == "password")
        .map(|(_, value)| value)
        .collect();
    if let Some(held) = scheme(text).and_then(|start| credentials(text, start)) {
        // The user ends at the first `:`, and the password may hold others.
        if let Some(colon) = text[held.clone()].find(':') {
            secret.push(held.start + colon..held.end);
        }
    }
    secret.sort_by_key(|range| range.start);
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for range in secret {
        out.push_str(&text[at..range.start.max(at)]);
        at = range.end.max(at);
    }
    out.push_str(&text[at..]);
    out
}

/// Where a URL's authority starts, or `None` for a string in the other form.
fn scheme(text: &str) -> Option<usize> {
    ["postgres://", "postgresql://", "mysql://", "mariadb://"]
        .iter()
        .find(|scheme| text.starts_with(**scheme))
        .map(|scheme| scheme.len())
}

/// A URL's `user:password`. It ends at the first `@`, wherever that is, and may hold a `?`.
fn credentials(text: &str, start: usize) -> Option<Range<usize>> {
    text[start..].find('@').map(|at| start..start + at)
}

/// Each option in a connection string, and where its value is: `(key, value's range)`.
///
/// The same walk the driver makes, over the same two forms, so an option found here is one it
/// will find: in a URL, what follows the first `?` past the credentials, the key with its escapes
/// undone; in the other form, which has none, `key = value` with the value bare or in single
/// quotes, `\` keeping the next character. A string that breaks off is walked as far as it goes,
/// and refused by the driver.
pub(crate) fn options(text: &str) -> Vec<(Cow<'_, str>, Range<usize>)> {
    match scheme(text) {
        Some(start) => url_options(text, start),
        None => keyword_options(text),
    }
}

/// An option's value as the driver reads it, as far as a word with no quote or `\` in it goes.
#[cfg(feature = "sql")]
pub(crate) fn word(text: &str, value: Range<usize>) -> Cow<'_, str> {
    match scheme(text) {
        Some(_) => unescaped(&text[value]),
        None => Cow::Borrowed(text[value].trim_matches('\'')),
    }
}

fn url_options(text: &str, start: usize) -> Vec<(Cow<'_, str>, Range<usize>)> {
    let host = credentials(text, start).map_or(start, |held| held.end + 1);
    let Some(query) = text[host..].find('?').map(|at| host + at + 1) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut at = query;
    while let Some(eq) = text[at..].find('=').map(|i| at + i) {
        let end = text[eq..].find('&').map_or(text.len(), |i| eq + i);
        out.push((unescaped(&text[at..eq]), eq + 1..end));
        at = (end + 1).min(text.len());
    }
    out
}

fn keyword_options(text: &str) -> Vec<(Cow<'_, str>, Range<usize>)> {
    // Every byte looked for is ASCII, so no slice below can start inside a character.
    let bytes = text.as_bytes();
    let past_spaces = |mut at: usize| {
        while at < text.len() {
            match text[at..].chars().next() {
                Some(c) if c.is_whitespace() => at += c.len_utf8(),
                _ => break,
            }
        }
        at
    };
    let mut out = Vec::new();
    let mut at = past_spaces(0);
    while at < text.len() {
        let key_end = text[at..]
            .find(|c: char| c.is_whitespace() || c == '=')
            .map_or(text.len(), |i| at + i);
        let eq = past_spaces(key_end);
        if bytes.get(eq) != Some(&b'=') {
            break;
        }
        let start = past_spaces(eq + 1);
        let quoted = bytes.get(start) == Some(&b'\'');
        let mut end = if quoted { start + 1 } else { start };
        while let Some(c) = text[end..].chars().next() {
            match c {
                '\\' => {
                    end += 1;
                    end += text[end..].chars().next().map_or(0, char::len_utf8);
                    continue;
                }
                '\'' if quoted => {
                    end += 1;
                    break;
                }
                c if !quoted && c.is_whitespace() => break,
                _ => {}
            }
            end += c.len_utf8();
        }
        out.push((Cow::Borrowed(&text[at..key_end]), start..end));
        at = past_spaces(end);
    }
    out
}

#[cfg(all(test, feature = "snapshots"))]
mod tests {
    use super::*;

    #[test]
    fn a_connection_string_without_its_password_is_the_same_whatever_that_was() {
        for (one, other, without) in [
            (
                "postgres://app:hunter2@db:5432/sales?sslmode=require",
                "postgres://app:h%40:u/?x@db:5432/sales?sslmode=require",
                "postgres://app@db:5432/sales?sslmode=require",
            ),
            (
                "postgresql://app@db/sales?password=hunter2&sslmode=require",
                "postgresql://app@db/sales?password=x&sslmode=require",
                "postgresql://app@db/sales?password=&sslmode=require",
            ),
            (
                "mysql://app:hunter2@db:3306/sales?ssl-mode=REQUIRED",
                "mysql://app:x%40y@db:3306/sales?ssl-mode=REQUIRED",
                "mysql://app@db:3306/sales?ssl-mode=REQUIRED",
            ),
            (
                "mariadb://app:hunter2@db/sales",
                "mariadb://app:x@db/sales",
                "mariadb://app@db/sales",
            ),
            (
                "host=db user=app password=hunter2 dbname=sales",
                "host=db user=app password='two  words \\' dbname=x' dbname=sales",
                "host=db user=app password= dbname=sales",
            ),
            (
                "postgres://db/sales",
                "postgres://db/sales",
                "postgres://db/sales",
            ),
            (
                "password=a password=b",
                "password='' password=c",
                "password= password=",
            ),
            // In a URL an option's name may be escaped like its value, and the driver reads both.
            (
                "postgres://app@db/sales?pass%77ord=hunter2&sslmode=require",
                "postgres://app@db/sales?pass%77ord=x%26&sslmode=require",
                "postgres://app@db/sales?pass%77ord=&sslmode=require",
            ),
            // As a variable filled from a file, or a heredoc, holds one: the driver is given it
            // without the space around it.
            (
                " postgres://app:hunter2@db/sales\n",
                "\tpostgres://app:x@db/sales",
                "postgres://app@db/sales",
            ),
            (
                "\n  host=db  password = hunter2",
                "host=db  password = 'x y'  ",
                "host=db  password = ",
            ),
            ("", "", ""),
        ] {
            assert_eq!(without_password(one), without, "{one}");
            assert_eq!(without_password(other), without, "{other}");
        }
        // Broken off, and still no part of it is lost but the password.
        assert_eq!(
            without_password("host=db password='hun"),
            "host=db password="
        );
    }
}
