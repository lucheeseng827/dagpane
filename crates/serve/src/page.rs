//! The page as it is sent: the page as it is kept, without the comments between its lines.
//!
//! A third of it is words for whoever changes it, and every viewer of every app is sent the page
//! whole. They come out while the crate is compiled, so there is no build step and nothing else
//! differs: what is left is the source line for line, and as easy to read in a browser.
//!
//! A comment goes when it has its lines to itself: a line that starts with `//`, and from one that
//! starts with `/*` or `<!--` to the one that ends it. One beside code stays. So no line of a
//! string may start with any of the three, and a comment ends its line, which is checked here.

/// How long `page` is when it is sent.
pub(crate) const fn sent_len(page: &str) -> usize {
    copy(page.as_bytes(), &mut [])
}

/// `page` as it is sent, for `N` of [`sent_len`].
pub(crate) const fn sent<const N: usize>(page: &str) -> [u8; N] {
    let mut sent = [0; N];
    assert!(copy(page.as_bytes(), &mut sent) == N);
    sent
}

/// Copy what is sent of `page` into `to`, or only count it where `to` has no room at all.
const fn copy(page: &[u8], to: &mut [u8]) -> usize {
    let (mut at, mut sent) = (0, 0);
    while at < page.len() {
        let line = at;
        while at < page.len() && page[at] == b' ' {
            at += 1;
        }
        if starts(page, at, b"//") {
            at = next_line(page, at);
        } else if starts(page, at, b"/*") {
            at = after(page, at, b"*/");
        } else if starts(page, at, b"<!--") {
            at = after(page, at, b"-->");
        } else {
            let end = next_line(page, at);
            at = line;
            while at < end {
                if !to.is_empty() {
                    to[sent] = page[at];
                }
                sent += 1;
                at += 1;
            }
        }
    }
    sent
}

const fn starts(page: &[u8], at: usize, with: &[u8]) -> bool {
    let mut n = 0;
    while n < with.len() {
        if at + n >= page.len() || page[at + n] != with[n] {
            return false;
        }
        n += 1;
    }
    true
}

const fn next_line(page: &[u8], mut at: usize) -> usize {
    while at < page.len() && page[at] != b'\n' {
        at += 1;
    }
    if at < page.len() {
        at + 1
    } else {
        at
    }
}

/// The line after the comment that `close` ends.
const fn after(page: &[u8], mut at: usize, close: &[u8]) -> usize {
    while !starts(page, at, close) {
        assert!(at < page.len(), "a comment in the page has no end");
        at += 1;
    }
    at += close.len();
    assert!(
        at == page.len() || page[at] == b'\n',
        "a comment in the page that starts its line has something after it"
    );
    next_line(page, at)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEPT: &str = "<!doctype html>\n<!--\n  why\n-->\n<style>\n  /* One. */\n  a { }  /* b */\n\
                        \x20 /* Two\n     lines. */\n</style>\n<script>\n// All of it.\n\
                        \x20 // And `in`.\nlet u = \"https://x\"; // beside\n\nf(a / b);\n</script>\n";
    const SENT: &str = "<!doctype html>\n<style>\n  a { }  /* b */\n</style>\n<script>\n\
                        let u = \"https://x\"; // beside\n\nf(a / b);\n</script>\n";

    #[test]
    fn a_comment_with_lines_to_itself_is_not_sent_and_all_else_is() {
        const N: usize = sent_len(KEPT);
        assert_eq!(std::str::from_utf8(&sent::<N>(KEPT)), Ok(SENT));
        // Nothing is left to take out, with or without an end to its last line.
        assert_eq!(sent_len(SENT), SENT.len());
        assert_eq!(sent_len(SENT.trim_end()), SENT.len() - 1);
        assert_eq!(sent_len("a\n// b"), 2);
    }

    #[test]
    #[should_panic(expected = "something after it")]
    fn code_after_a_comment_is_not_lost_with_it() {
        sent_len("/* a */ b();\n");
    }
}
