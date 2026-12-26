//! A JSON API that answers a page at a time: where the next page is, and when there is none.
//!
//! What a server says of the next page chooses its path and its query and nothing else. The
//! scheme, the host and whoever signs in are the manifest's, for every page: an address in a body
//! is data, and data does not get to say who is sent this source's token.

use crate::json;
use crate::text::shown;

use super::ask::Ask;
use super::redirected;

/// The most pages a read follows unless told otherwise.
pub const DEFAULT_MAX_PAGES: u32 = 100;

/// How an API says where its next page is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Follow {
    /// In the `Link` header, as the one whose `rel` is `next` (RFC 8288).
    Link,
    /// In a field of the body, as an address: `links.next`.
    Next(String),
    /// In a field of the body, as a token to send back in a parameter.
    Cursor {
        /// Where the token is in the body.
        field: String,
        /// The parameter it is sent back in.
        param: String,
    },
    /// Nowhere: pages are numbered, and one with no rows is past the last.
    Number {
        /// The parameter the number is sent in.
        param: String,
        /// The first page's number.
        from: u64,
    },
    /// Nowhere: a page starts after the rows of those before it, and one with no rows is past the
    /// last.
    Offset {
        /// The parameter the number of rows to skip is sent in.
        param: String,
    },
}

impl Follow {
    /// Whether the fields and parameters it names can be ones.
    pub(super) fn check(&self) -> Result<(), String> {
        let (field, param) = match self {
            Follow::Link => (None, None),
            Follow::Next(field) => (Some(field), None),
            Follow::Cursor { field, param } => (Some(field), Some(param)),
            Follow::Number { param, .. } | Follow::Offset { param } => (None, Some(param)),
        };
        if field.is_some_and(|f| f.split('.').any(|name| name.trim().is_empty())) {
            return Err(
                "`pages` names no field of the body; it is the names of the fields that lead to \
                 it, with a dot between: `next = \"links.next\"`"
                    .to_string(),
            );
        }
        if param.is_some_and(|p| p.trim().is_empty()) {
            return Err("`pages` names no parameter".to_string());
        }
        Ok(())
    }

    /// What asks for the first page, of what the manifest asks.
    pub(super) fn first(&self, ask: &Ask) -> Result<Ask, String> {
        match self {
            Follow::Number { param, from } => ask.with(param, &from.to_string(), true),
            _ => Ok(ask.clone()),
        }
    }

    /// Whether an empty page is how this one ends.
    pub(super) fn ends_empty(&self) -> bool {
        matches!(self, Follow::Number { .. } | Follow::Offset { .. })
    }

    /// What asks for the page after this one, or `None` when this is the last.
    pub(super) fn after(&self, ask: &Ask, page: &Page<'_>) -> Result<Option<Ask>, String> {
        let field = |key: &str, name: &str| json::told(page.text, key, name, page.number == 1);
        let there = |to: &str| Ask {
            url: at(&ask.url, page.url, to),
            body: ask.body.clone(),
        };
        Ok(match self {
            Follow::Link => match page.link {
                Some(header) => next_link(header)?.map(there),
                None => None,
            },
            Follow::Next(name) => field("pages.next", name)?.map(|to| there(&to)),
            Follow::Cursor { field: name, param } => match field("pages.cursor", name)? {
                Some(token) => Some(ask.with(param, &token, false)?),
                None => None,
            },
            Follow::Number { .. } | Follow::Offset { .. } if page.rows == 0 => None,
            Follow::Number { param, from } => Some(counted(ask, param, *from, page.number)?),
            // From where the manifest itself starts, when it says.
            Follow::Offset { param } => {
                let start = match ask.says(param) {
                    None => 0,
                    Some(said) => said.parse().map_err(|_| {
                        format!(
                            "`{}` in the source's {} is not a number of rows",
                            shown(param),
                            if ask.body.is_some() { "`body`" } else { "URL" },
                        )
                    })?,
                };
                Some(counted(ask, param, start, page.so_far)?)
            }
        })
    }
}

/// A page that has been read, as the one after it is found from it.
pub(super) struct Page<'a> {
    /// Which it is, from 1.
    pub number: u64,
    /// Where it was, after any redirect: what an address in it is beside.
    pub url: &'a str,
    pub text: &'a str,
    /// Its `Link` header.
    pub link: Option<&'a str>,
    pub rows: u64,
    /// Its rows and those of every page before it.
    pub so_far: u64,
}

/// The address `to`, as the page at `from` gives it, at the scheme and host of `url`.
fn at(url: &str, from: &str, to: &str) -> String {
    // Resolved as a redirect is. What is no address leaves nothing to take a path from.
    let to = redirected(from, to.trim()).unwrap_or_default();
    let after_host = |url: &str| -> Option<usize> {
        let host = url.find("://")? + 3;
        Some(
            url[host..]
                .find(['/', '?', '#'])
                .map_or(url.len(), |i| host + i),
        )
    };
    let base = &url[..after_host(url).unwrap_or(url.len())];
    let path = after_host(&to).map_or("", |i| &to[i..]);
    // Written by a program that joined strings, it may hold what no address can.
    let path: String = path
        .split('#')
        .next()
        .unwrap_or_default()
        .bytes()
        .map(|b| match b {
            b'!'..=b'~' if !b"\"<>\\^`{|}".contains(&b) => char::from(b).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    match path.starts_with('/') {
        true => format!("{base}{path}"),
        false => format!("{base}/{path}"),
    }
}

/// `ask` with this parameter `more` past `from`.
fn counted(ask: &Ask, param: &str, from: u64, more: u64) -> Result<Ask, String> {
    let next = from
        .checked_add(more)
        .ok_or_else(|| format!("`{}` has no number after it", shown(param)))?;
    ask.with(param, &next.to_string(), true)
}

/// What `url` says for this parameter: the first, as [`with_param`] replaces.
pub(super) fn param_of(url: &str, name: &str) -> Option<String> {
    let (_, query) = url.split('#').next()?.split_once('?')?;
    query.split('&').find_map(|part| {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        (escaped_name(key) == name).then(|| escaped_name(value))
    })
}

/// `url` with this parameter in its query, in place of one of that name.
pub(super) fn with_param(url: &str, name: &str, value: &str) -> String {
    let url = url.split('#').next().unwrap_or_default();
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let name = escaped(name);
    let ours = format!("{name}={}", escaped(value));
    let mut placed = false;
    let mut parts: Vec<&str> = Vec::new();
    for part in query.split('&').filter(|part| !part.is_empty()) {
        if part.split('=').next().map(escaped_name) == Some(escaped_name(&name)) {
            if !std::mem::replace(&mut placed, true) {
                parts.push(&ours);
            }
        } else {
            parts.push(part);
        }
    }
    if !placed {
        parts.push(&ours);
    }
    format!("{path}?{}", parts.join("&"))
}

/// A parameter's name with its escapes undone, so that `page%5Bnumber%5D` is `page[number]`.
fn escaped_name(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = |i: usize| bytes.get(i).and_then(|b| char::from(*b).to_digit(16));
        match (bytes[at], hex(at + 1), hex(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                at += 3;
            }
            (byte, ..) => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(super) fn escaped(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The address whose `rel` is `next` in a `Link` header: `<…?page=2>; rel="next", <…>; rel="last"`.
///
/// `None` is that there is no such link, which is that this page is the last. A header that cannot
/// be read is an error and never `None`: the pages so far would pass for all of them.
fn next_link(header: &str) -> Result<Option<&str>, String> {
    // The header is not quoted: an address in it may be signed.
    let unread = || {
        "its `Link` header cannot be read, so whether there is another page is not known"
            .to_string()
    };
    let mut rest = header;
    loop {
        rest = rest.trim_start_matches(|c: char| c == ',' || c.is_whitespace());
        if rest.is_empty() {
            return Ok(None);
        }
        let (address, after) = rest
            .strip_prefix('<')
            .and_then(|rest| rest.split_once('>'))
            .ok_or_else(unread)?;
        let (mut params, others) = unquoted(after, ',').ok_or_else(unread)?;
        let mut rel = None;
        if !params.trim().is_empty() {
            params = params.trim_start().strip_prefix(';').ok_or_else(unread)?;
        }
        while !params.is_empty() {
            let (param, more) = unquoted(params, ';').ok_or_else(unread)?;
            let (key, value) = param.split_once('=').unwrap_or((param, ""));
            // The first is the one that counts.
            if key.trim().eq_ignore_ascii_case("rel") && rel.is_none() {
                rel = Some(value.trim().trim_matches('"'));
            }
            params = more;
        }
        let mut names = rel.unwrap_or_default().split_ascii_whitespace();
        if names.any(|name| name.eq_ignore_ascii_case("next")) {
            return Ok(Some(address));
        }
        rest = others;
    }
}

/// `text` before and after the first `end` that is in no quoted string, or all of it and nothing.
/// `None` when a quote is never closed.
fn unquoted(text: &str, end: char) -> Option<(&str, &str)> {
    let (mut quoted, mut escaped) = (false, false);
    for (i, c) in text.char_indices() {
        if std::mem::take(&mut escaped) {
            continue;
        }
        match c {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            c if c == end && !quoted => return Some((&text[..i], &text[i + end.len_utf8()..])),
            _ => {}
        }
    }
    (!quoted).then_some((text, ""))
}

/// Why a read that follows pages stopped short of the last.
pub(super) fn too_many(max: u32) -> String {
    format!(
        "it has more than {max} page{}, the source's `pages.max`; ask for more rows a page, or \
         raise it",
        if max == 1 { "" } else { "s" }
    )
}

pub(super) fn again(number: u64, follow: &Follow) -> String {
    let hint = match follow {
        Follow::Number { param, .. } | Follow::Offset { param } | Follow::Cursor { param, .. } => {
            format!("; `{}` may not be the parameter it takes", shown(param))
        }
        _ => String::new(),
    };
    format!("page {number} is the page before it again{hint}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_next_link_is_found_among_others() {
        for (header, next) in [
            (
                r#"<https://a/x?page=1>; rel="prev", <https://a/x?page=3>; rel="next""#,
                Some("https://a/x?page=3"),
            ),
            (
                r#"</x?page=2>; title="a, b"; rel="next last""#,
                Some("/x?page=2"),
            ),
            (r#"<?c=2>; REL=next, <?c=9>; rel=last"#, Some("?c=2")),
            (r#"<https://a/x>; rel="last""#, None),
            // What a quoted string holds is no part of the header around it.
            (
                r#"</x?page=2>; title="items < 10; rel=last, \"all\""; rel="next""#,
                Some("/x?page=2"),
            ),
            (
                r#"</a>; title="rel=next"; rel=prev, </b,c>;rel=next"#,
                Some("/b,c"),
            ),
            (r#"</a>; rel=prev; rel=next"#, None),
            ("</style.css>; rel=preload; nopush", None),
            ("</a>, , </b>", None),
            ("", None),
        ] {
            assert_eq!(next_link(header), Ok(next), "{header}");
        }
    }

    #[test]
    fn a_link_header_that_cannot_be_read_is_not_the_last_page() {
        for header in [
            "<https://a/x?key=hunter2",
            "https://a/x?key=hunter2; rel=next",
            r#"</x?key=hunter2>; title="cut off; rel=next"#,
            r#"</x?key=hunter2> rel="next""#,
        ] {
            let why = next_link(header).unwrap_err();
            assert!(!why.contains("hunter2"), "{why}");
        }
    }

    #[test]
    fn a_count_starts_where_the_address_does_and_never_wraps() {
        let after = |follow: &Follow, url: &str, rows| {
            let page = Page {
                number: 1,
                url,
                text: "{}",
                link: None,
                rows,
                so_far: rows,
            };
            let ask = Ask {
                url: url.to_string(),
                body: None,
            };
            let next = follow.after(&ask, &page)?;
            Ok::<_, String>(next.map(|ask| ask.url))
        };
        let offset = Follow::Offset {
            param: "page[offset]".into(),
        };
        for (url, next) in [
            ("http://a/x", "http://a/x?page%5Boffset%5D=2"),
            (
                "http://a/x?page%5Boffset%5D=4&z=1",
                "http://a/x?page%5Boffset%5D=6&z=1",
            ),
        ] {
            assert_eq!(after(&offset, url, 2), Ok(Some(next.to_string())));
            assert_eq!(after(&offset, url, 0), Ok(None));
        }
        assert!(after(&offset, "http://a/x?page[offset]=all", 2).is_err());
        let number = Follow::Number {
            param: "page".into(),
            from: u64::MAX,
        };
        assert!(after(&number, "http://a/x", 2).is_err());
        assert_eq!(after(&number, "http://a/x", 0), Ok(None));
    }

    #[test]
    fn a_page_is_only_ever_asked_for_where_the_manifest_said() {
        let url = "https://me:pw@api.example.com:8443/v1/orders?per=2";
        for (to, asked) in [
            (
                "https://api.example.com/v1/orders?page=2",
                "/v1/orders?page=2",
            ),
            // As an API behind something that ends its TLS writes it.
            (
                "http://api.example.com/v1/orders?page=2",
                "/v1/orders?page=2",
            ),
            ("https://evil.example/v1/orders?page=2", "/v1/orders?page=2"),
            ("//evil.example/x", "/x"),
            ("/v2/more?c=1#top", "/v2/more?c=1"),
            ("?c=1", "/v1/orders?c=1"),
            ("?q=a b|é&c=%20", "/v1/orders?q=a%20b%7C%C3%A9&c=%20"),
            ("next", "/v1/next"),
            ("@evil.example/x", "/v1/@evil.example/x"),
            ("ftp://evil.example/x", "/"),
        ] {
            assert_eq!(
                at(url, url, to),
                format!("https://me:pw@api.example.com:8443{asked}"),
                "{to}"
            );
        }
    }

    #[test]
    fn a_parameter_takes_the_place_of_the_one_there() {
        for (url, asked) in [
            ("http://a/x", "http://a/x?page=a%26b"),
            (
                "http://a/x?per=2&page=1&z=3",
                "http://a/x?per=2&page=a%26b&z=3",
            ),
            ("http://a/x?page=1&page=2#f", "http://a/x?page=a%26b"),
        ] {
            assert_eq!(with_param(url, "page", "a&b"), asked);
        }
        assert_eq!(
            with_param("http://a/x?page%5Bnumber%5D=1", "page[number]", "2"),
            "http://a/x?page%5Bnumber%5D=2"
        );
    }
}
