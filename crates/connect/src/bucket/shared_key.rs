//! Azure's Shared Key: a request signed with a storage account's own key. For an account that has
//! no identities to sign in with, and for the emulator.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::prelude::{Engine as _, BASE64_STANDARD};

use super::sigv4::hmac;

/// A request, as far as its signature goes.
pub(super) struct Request<'a> {
    pub method: &'a str,
    pub account: &'a str,
    /// Percent-encoded, as sent.
    pub path: &'a str,
    /// As they were before they were encoded.
    pub query: &'a [(&'a str, &'a str)],
    /// Every header sent but `Host` and the length, by lower-case name, `x-ms-date` and
    /// `x-ms-version` among them.
    pub headers: &'a [(&'a str, &'a str)],
    pub length: usize,
}

/// The `Authorization` that signs `request` with `key`, or `None` for a key that is not base64.
pub(super) fn authorization(request: &Request<'_>, key: &str) -> Option<String> {
    let key = BASE64_STANDARD.decode(key).ok()?;
    let signature = BASE64_STANDARD.encode(hmac(&key, to_sign(request).as_bytes()));
    Some(format!("SharedKey {}:{signature}", request.account))
}

fn to_sign(request: &Request<'_>) -> String {
    let header = |name: &str| {
        request
            .headers
            .iter()
            .find(|(n, _)| *n == name)
            .map_or("", |(_, v)| v.trim())
    };
    let length = match request.length {
        0 => String::new(),
        length => length.to_string(),
    };
    let mut text = [
        request.method,
        header("content-encoding"),
        header("content-language"),
        &length,
        header("content-md5"),
        header("content-type"),
        // The date is `x-ms-date`, among the headers below.
        "",
        header("if-modified-since"),
        header("if-match"),
        header("if-none-match"),
        header("if-unmodified-since"),
        header("range"),
    ]
    .join("\n");
    let mut own: Vec<_> = request
        .headers
        .iter()
        .filter(|(name, _)| name.starts_with("x-ms-"))
        .collect();
    own.sort();
    for (name, value) in own {
        text.push_str(&format!("\n{name}:{}", value.trim()));
    }
    text.push_str(&format!("\n/{}{}", request.account, request.path));
    let mut query = request.query.to_vec();
    query.sort_unstable();
    for (name, value) in query {
        text.push_str(&format!("\n{name}:{value}"));
    }
    text
}

/// `now` as an HTTP date: `Thu, 24 Dec 2026 17:16:00 GMT`.
pub(super) fn http_date(now: SystemTime) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let seconds = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    let (year, month, day) = crate::calendar::civil(days as i64);
    format!(
        "{}, {day:02} {} {year:04} {:02}:{:02}:{:02} GMT",
        DAYS[(days % 7) as usize],
        MONTHS[month as usize - 1],
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Laid out by hand from Azure's description of the string it signs.
    #[test]
    fn what_is_signed_is_laid_out_as_azure_lays_it_out() {
        let request = Request {
            method: "PUT",
            account: "acme",
            path: "/lake/marts/a%20b.csv",
            query: &[("timeout", "30"), ("comp", "x y")],
            headers: &[
                ("x-ms-version", "2021-12-02"),
                ("content-type", "text/csv"),
                ("if-match", "\"0x1\""),
                ("x-ms-blob-type", "BlockBlob"),
                ("x-ms-date", "Thu, 24 Dec 2026 17:16:00 GMT"),
            ],
            length: 12,
        };
        assert_eq!(
            to_sign(&request),
            "PUT\n\n\n12\n\ntext/csv\n\n\n\"0x1\"\n\n\n\nx-ms-blob-type:BlockBlob\n\
             x-ms-date:Thu, 24 Dec 2026 17:16:00 GMT\nx-ms-version:2021-12-02\n\
             /acme/lake/marts/a%20b.csv\ncomp:x y\ntimeout:30"
        );
        assert!(authorization(&request, "not base64!").is_none());
        assert!(authorization(&request, "a2V5")
            .unwrap()
            .starts_with("SharedKey acme:"));
    }

    #[test]
    fn a_date_is_written_as_http_writes_one() {
        for (seconds, says) in [
            (0, "Thu, 01 Jan 1970 00:00:00 GMT"),
            (784_111_777, "Sun, 06 Nov 1994 08:49:37 GMT"),
            (1_798_132_560, "Thu, 24 Dec 2026 17:16:00 GMT"),
        ] {
            assert_eq!(http_date(UNIX_EPOCH + Duration::from_secs(seconds)), says);
        }
    }
}
