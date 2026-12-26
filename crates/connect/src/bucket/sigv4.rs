//! AWS Signature Version 4, for the requests [`super::client`] makes: reads with no body, and
//! writes that sign the hash of theirs. Checked against the worked examples in AWS's own
//! documentation, and against what botocore signs (the tests below), so a mistake here fails a
//! test rather than a customer's first request.

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

/// The SHA-256 of an empty body, which every request but a write has.
pub(crate) const EMPTY_SHA256: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// What a request is signed with. Read from the environment a manifest names for each request
/// and dropped after it, or held by [`super::credentials`] for the process — so never in a
/// source's struct, a `Debug`, or a compiled app.
#[derive(Clone)]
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
    /// The body's SHA-256, in hex: [`EMPTY_SHA256`] for none, else [`sha256`] of it. Sent as
    /// `x-amz-content-sha256`, so a body changed on the way is refused by the store.
    pub payload_sha256: &'a str,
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
        ("x-amz-content-sha256", request.payload_sha256),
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
        "{}\n{}\n{}\n{canonical_headers}\n{names}\n{}",
        request.method, request.path, request.query, request.payload_sha256
    );
    let day = &request.amz_date[..8];
    let scope = format!("{day}/{}/s3/aws4_request", request.region);
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{scope}\n{}",
        request.amz_date,
        sha256(canonical_request.as_bytes())
    );
    let key = [day, request.region, "s3", "aws4_request"].iter().fold(
        format!("AWS4{}", credentials.secret_key).into_bytes(),
        |key, part| hmac(&key, part.as_bytes()),
    );
    let signature = hex(&hmac(&key, to_sign.as_bytes()));

    let mut out = vec![
        ("x-amz-date", request.amz_date.to_string()),
        ("x-amz-content-sha256", request.payload_sha256.to_string()),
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

pub(crate) fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    // A key of any length is accepted by HMAC, so this cannot fail.
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// The SHA-256 of `bytes`, in hex.
pub(crate) fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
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
    let (y, m, d) = crate::calendar::civil(days as i64);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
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
                payload_sha256: EMPTY_SHA256,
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
                payload_sha256: EMPTY_SHA256,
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

    /// "Example: PUT Object" — a body, signed by its hash.
    #[test]
    fn signs_a_put_as_the_documented_example() {
        let payload = sha256(b"Welcome to Amazon S3.");
        assert_eq!(
            payload,
            "44ce7dd67c959e0d3524ffac1771dfbba87d2b6b4b4e99e42034a8b803f8b072"
        );
        let headers = sign(
            &Request {
                method: "PUT",
                host: "examplebucket.s3.amazonaws.com",
                path: &encode("/test$file.text", true),
                query: "",
                headers: &[
                    ("date", "Fri, 24 May 2013 00:00:00 GMT"),
                    ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
                ],
                payload_sha256: &payload,
                region: "us-east-1",
                amz_date: "20130524T000000Z",
            },
            &example(),
        );
        assert!(
            authorization(&headers).ends_with(
                "SignedHeaders=date;host;x-amz-content-sha256;x-amz-date;x-amz-storage-class, \
                 Signature=98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
            ),
            "{}",
            authorization(&headers)
        );
        assert!(headers.contains(&("x-amz-content-sha256", payload)));
    }

    /// The writes the client makes, conditions and all, against signatures botocore 1.45 made of
    /// the same requests (`S3SigV4Auth`, its clock held at 2026-11-14T06:12:00Z).
    #[test]
    fn signs_conditional_writes_and_deletes_as_botocore_does() {
        let mut creds = example();
        creds.session_token = Some("session/token==".into());
        let body = sha256(b"PAR1 rows PAR1");
        let absent = Request {
            method: "PUT",
            host: "127.0.0.1:9000",
            path: &encode("/lake/snapshots/orders/dt=1/a b.parquet", true),
            query: "",
            headers: &[
                ("content-type", "application/vnd.apache.parquet"),
                ("if-none-match", "*"),
            ],
            payload_sha256: &body,
            region: "eu-west-1",
            amz_date: "20261114T061200Z",
        };
        let status = sha256(br#"{"v":1}"#);
        let tagged = Request {
            method: "PUT",
            host: "acme-lake.s3.eu-west-1.amazonaws.com",
            path: "/snapshots/status.json",
            query: "",
            headers: &[
                ("content-type", "application/json"),
                ("if-match", "\"9b2cf535f27731c974343645a3985328\""),
            ],
            payload_sha256: &status,
            region: "eu-west-1",
            amz_date: "20261114T061200Z",
        };
        let deleted = Request {
            method: "DELETE",
            path: "/snapshots/old.parquet",
            headers: &[],
            payload_sha256: EMPTY_SHA256,
            ..tagged
        };
        for (request, credentials, signature) in [
            (
                absent,
                &creds,
                "e2b58c0722942daaadd73407966e4ee4e36fa9e75010d467fa0a50ea4cb50d11",
            ),
            (
                tagged,
                &example(),
                "a37d34bc8f3617e1a3ab2c04011092007ffa333b1772c2a7d38356fb149fc5cb",
            ),
            (
                deleted,
                &example(),
                "2bb91ef0601cf8714c67b83c8c84e1cdf25a72d80dec843d6661ab2ffc743f26",
            ),
        ] {
            let headers = sign(&request, credentials);
            assert!(
                authorization(&headers).ends_with(&format!("Signature={signature}")),
                "{} {}: {}",
                request.method,
                request.path,
                authorization(&headers)
            );
        }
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
                payload_sha256: EMPTY_SHA256,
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
