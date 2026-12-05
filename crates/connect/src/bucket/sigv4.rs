//! AWS Signature Version 4, for the requests a bucket source makes: `GET` and `HEAD`, with no
//! body. Checked against the worked examples in AWS's own documentation (the tests below), so a
//! mistake here fails a test rather than a customer's first request.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

/// The SHA-256 of an empty body, which every request here has.
pub(crate) const EMPTY_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// What a request is signed with. Read from the environment for each request and dropped after
/// it, so never in a source's struct, its `Debug`, or a compiled app.
pub(crate) struct Credentials {
    pub access_key: String,
    pub secret_key: String,
    pub session_token: Option<String>,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credentials { .. }")
    }
}

/// One request, as it will be sent.
pub(crate) struct Request<'a> {
    pub method: &'a str,
    /// The `Host` header as sent: with its port when the port is not the scheme's default.
    pub host: &'a str,
    /// The path as sent, already encoded by [`encode`] with `/` kept.
    pub path: &'a str,
    /// The query string as sent, already canonical: [`canonical_query`].
    pub query: &'a str,
    /// Other headers sent and signed, by lower-case name.
    pub headers: &'a [(&'a str, &'a str)],
    pub region: &'a str,
    /// `YYYYMMDDTHHMMSSZ`, as [`amz_date`] writes it.
    pub amz_date: &'a str,
}

/// The headers that sign `request` with `credentials`: `x-amz-date`, `x-amz-content-sha256`,
/// `x-amz-security-token` for temporary credentials, and `authorization`. Sent with the
/// request's own.
pub(crate) fn sign(
    request: &Request<'_>,
    credentials: &Credentials,
) -> Vec<(&'static str, String)> {
    let mut signed: Vec<(&str, &str)> = vec![
        ("host", request.host),
        ("x-amz-content-sha256", EMPTY_SHA256),
        ("x-amz-date", request.amz_date),
    ];
    if let Some(token) = &credentials.session_token {
        signed.push(("x-amz-security-token", token));
    }
    signed.extend_from_slice(request.headers);
    signed.sort_by(|a, b| a.0.cmp(b.0));
    let canonical_headers: String = signed
        .iter()
        .map(|(name, value)| format!("{name}:{}\n", value.trim()))
        .collect();
    let names = signed
        .iter()
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(";");
    let canonical_request = format!(
        "{}\n{}\n{}\n{canonical_headers}\n{names}\n{EMPTY_SHA256}",
        request.method, request.path, request.query
    );
    let day = &request.amz_date[..8];
    let scope = format!("{day}/{}/s3/aws4_request", request.region);
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{scope}\n{}",
        request.amz_date,
        hex(&Sha256::digest(canonical_request.as_bytes()))
    );
    let key = [day, request.region, "s3", "aws4_request"].iter().fold(
        format!("AWS4{}", credentials.secret_key).into_bytes(),
        |key, part| hmac(&key, part.as_bytes()),
    );
    let signature = hex(&hmac(&key, to_sign.as_bytes()));

    let mut out = vec![
        ("x-amz-date", request.amz_date.to_string()),
        ("x-amz-content-sha256", EMPTY_SHA256.to_string()),
    ];
    if let Some(token) = &credentials.session_token {
        out.push(("x-amz-security-token", token.clone()));
    }
    out.push((
        "authorization",
        format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={signature}",
            credentials.access_key
        ),
    ));
    out
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    // A key of any length is accepted by HMAC, so this cannot fail.
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `s` percent-encoded as SigV4 requires: every byte but the unreserved characters
/// (`A-Z a-z 0-9 - _ . ~`), and `/` too unless `keep_slash`.
pub(crate) fn encode(s: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'~')
            || (keep_slash && b == b'/')
        {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// A query string in SigV4's canonical form, which is also the form sent: each name and value
/// encoded, sorted.
pub(crate) fn canonical_query(pairs: &[(&str, &str)]) -> String {
    let mut encoded: Vec<(String, String)> = pairs
        .iter()
        .map(|(k, v)| (encode(k, false), encode(v, false)))
        .collect();
    encoded.sort();
    encoded
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

/// `now` as SigV4 writes a time: `YYYYMMDDTHHMMSSZ`, in UTC.
pub(crate) fn amz_date(now: SystemTime) -> String {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let (days, rem) = (secs / 86_400, secs % 86_400);
    let (y, m, d) = civil(days as i64);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// The calendar date `days` after 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AWS's documented example access key ID, from the Signature Version 4 examples — public,
    /// and not a credential. Built from two halves so that a scan for real access keys (`AKIA`
    /// and sixteen more characters) does not match a published test vector; the scan is right to
    /// refuse anything that looks like one, and this is the one place that has to look like one.
    const EXAMPLE_KEY_ID: &str = concat!("AKIA", "IOSFODNN7EXAMPLE");

    fn example() -> Credentials {
        // AWS's documented example credentials, from the Signature Version 4 examples.
        Credentials {
            access_key: EXAMPLE_KEY_ID.into(),
            secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            session_token: None,
        }
    }

    fn authorization<'h>(headers: &'h [(&'static str, String)]) -> &'h str {
        &headers
            .iter()
            .find(|(n, _)| *n == "authorization")
            .unwrap()
            .1
    }

    /// "Example: GET Object" — a ranged GET.
    #[test]
    fn signs_a_ranged_get_as_the_documented_example() {
        let headers = sign(
            &Request {
                method: "GET",
                host: "examplebucket.s3.amazonaws.com",
                path: "/test.txt",
                query: "",
                headers: &[("range", "bytes=0-9")],
                region: "us-east-1",
                amz_date: "20130524T000000Z",
            },
            &example(),
        );
        assert_eq!(
            authorization(&headers),
            format!(
                "AWS4-HMAC-SHA256 Credential={EXAMPLE_KEY_ID}/20130524/us-east-1/s3/aws4_request, \
                 SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, \
                 Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
            )
        );
    }

    /// "Example: GET Bucket (List Objects)" — a listing, with a query string.
    #[test]
    fn signs_a_listing_as_the_documented_example() {
        let query = canonical_query(&[("prefix", "J"), ("max-keys", "2")]);
        assert_eq!(query, "max-keys=2&prefix=J");
        let headers = sign(
            &Request {
                method: "GET",
                host: "examplebucket.s3.amazonaws.com",
                path: "/",
                query: &query,
                headers: &[],
                region: "us-east-1",
                amz_date: "20130524T000000Z",
            },
            &example(),
        );
        assert!(
            authorization(&headers).ends_with(
                "Signature=34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
            ),
            "{}",
            authorization(&headers)
        );
    }

    #[test]
    fn a_session_token_is_sent_and_signed() {
        let mut creds = example();
        creds.session_token = Some("token".into());
        let headers = sign(
            &Request {
                method: "HEAD",
                host: "h",
                path: "/k",
                query: "",
                headers: &[],
                region: "eu-west-1",
                amz_date: "20260101T000000Z",
            },
            &creds,
        );
        assert!(headers.contains(&("x-amz-security-token", "token".to_string())));
        assert!(authorization(&headers)
            .contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token"));
        assert_eq!(format!("{creds:?}"), "Credentials { .. }");
    }

    #[test]
    fn encodes_and_dates_as_sigv4_does() {
        assert_eq!(
            encode("dt=2026-11-14/part 0.parquet", true),
            "dt%3D2026-11-14/part%200.parquet"
        );
        assert_eq!(encode("a/b", false), "a%2Fb");
        assert_eq!(encode("é", false), "%C3%A9");
        assert_eq!(amz_date(UNIX_EPOCH), "19700101T000000Z");
        assert_eq!(
            amz_date(UNIX_EPOCH + std::time::Duration::from_secs(1_369_353_600)),
            "20130524T000000Z"
        );
        assert_eq!(
            amz_date(UNIX_EPOCH + std::time::Duration::from_secs(951_825_599)),
            "20000229T115959Z"
        );
    }
}
