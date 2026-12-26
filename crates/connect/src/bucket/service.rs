//! Which store a URI is in, and the few things that differ between them: where it is, how a
//! listing is asked for, and what says a request is allowed.
//!
//! - **S3**, `s3://bucket/prefix/`, and every store that speaks its protocol.
//! - **Google Cloud Storage**, `gs://bucket/prefix/`, over its XML API, which is S3's in all but a
//!   write's condition: that is on the object's generation, a number, and not on its ETag.
//! - **Azure Blob Storage**, `abfss://container@account.dfs.core.windows.net/prefix/` or the URL the
//!   portal shows, `https://account.blob.core.windows.net/container/prefix/`.

use std::borrow::Cow;

use super::listing::{self, Page};
use super::sigv4;
use crate::text::shown;

/// The version of Azure's protocol spoken: one that says which blobs are directories.
pub(super) const AZURE_VERSION: &str = "2021-12-02";

/// What an Azure account's host may end in: the public cloud, its two national ones, and the
/// accounts that have a DNS zone of their own. A token is good for every account its holder may
/// read, so without an `endpoint` it is sent to no other host.
const AZURE_CLOUDS: [&str; 4] = [
    "core.windows.net",
    "core.usgovcloudapi.net",
    "core.chinacloudapi.cn",
    "storage.azure.net",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Service {
    S3,
    Google,
    Azure {
        account: String,
        /// `account.blob.core.windows.net`.
        host: String,
    },
}

/// A URI, taken apart.
pub(super) struct Place {
    pub service: Service,
    /// Azure's container is one too.
    pub bucket: String,
    pub prefix: String,
}

/// Where a request goes.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Address {
    pub origin: String,
    /// The `Host` header.
    pub host: String,
    /// Percent-encoded.
    pub path: String,
}

/// Take `uri` apart, or why it is not a bucket's. The reason never repeats what may be a secret.
pub(super) fn place(uri: &str) -> Result<Place, String> {
    if let Some(rest) = uri.strip_prefix("s3://") {
        let (bucket, prefix) = bucket_and_prefix(rest)?;
        named(bucket, "a bucket name", 63, |b| matches!(b, b'.' | b'-'))?;
        return Ok(Place {
            service: Service::S3,
            bucket: bucket.to_string(),
            prefix: prefix.to_string(),
        });
    }
    if let Some(rest) = uri.strip_prefix("gs://") {
        let (bucket, prefix) = bucket_and_prefix(rest)?;
        // One made of parts may be longer than any part of it.
        let parts = bucket.contains('.') && bucket.split('.').all(|part| part.len() <= 63);
        named(bucket, "a bucket name", if parts { 222 } else { 63 }, |b| {
            matches!(b, b'.' | b'-' | b'_')
        })?;
        return Ok(Place {
            service: Service::Google,
            bucket: bucket.to_string(),
            prefix: prefix.to_string(),
        });
    }
    let written = "an Azure container is written \
                   `abfss://container@account.dfs.core.windows.net/prefix/`, or as the URL the \
                   portal shows, `https://account.blob.core.windows.net/container/prefix/`";
    let (host, container, prefix) = if let Some(rest) = uri.strip_prefix("abfss://") {
        let (authority, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        let (container, host) = authority.split_once('@').ok_or(written)?;
        // `user:password@`, which is not to be named in what is said next.
        if container.contains([':', '%']) {
            return Err(NO_CREDENTIALS.to_string());
        }
        (host, container, Cow::Borrowed(prefix))
    } else if let Some(rest) = uri.strip_prefix("https://") {
        if rest.contains(['?', '#']) {
            return Err(
                "a bucket's URL has no query: a signature in it is a credential, and a shared \
                 access signature is not one dagpane takes. Sign in with `credentials = \
                 \"ambient\"`, or name the variable that holds the account's key with \
                 `secret_key_env`"
                    .to_string(),
            );
        }
        let (host, rest) = rest.split_once('/').unwrap_or((rest, ""));
        let (container, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        // A `+` in a URL's path is a plus.
        let prefix = listing::percent_decode(&prefix.replace('+', "%2B"))
            .map_err(|_| "the URL's path is not percent-encoded text".to_string())?;
        (host, container, Cow::Owned(prefix))
    } else {
        return Err(format!("a bucket URI starts `s3://` or `gs://`; {written}"));
    };
    let (account, host) = azure_host(host).ok_or(written)?;
    if !matches!(container, "$web" | "$root") {
        named(container, "a container name", 63, |b| b == b'-')?;
    }
    Ok(Place {
        service: Service::Azure { account, host },
        bucket: container.to_string(),
        prefix: prefix.into_owned(),
    })
}

const NO_CREDENTIALS: &str = "a bucket URI carries no credentials: name the environment variables \
                              that hold them, with `access_key_env` and `secret_key_env`";

fn bucket_and_prefix(rest: &str) -> Result<(&str, &str), String> {
    let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
    if bucket.contains(['@', ':']) {
        return Err(NO_CREDENTIALS.to_string());
    }
    Ok((bucket, prefix))
}

/// Refuse `name` unless it is one: 3 to `most` lower-case letters and digits, and in between them
/// the bytes `also` takes.
fn named(name: &str, what: &str, most: usize, also: impl Fn(u8) -> bool) -> Result<(), String> {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let ends = |b: Option<&u8>| b.is_some_and(|b| plain(*b));
    let bytes = name.as_bytes();
    if (3..=most).contains(&bytes.len())
        && bytes.iter().all(|b| plain(*b) || also(*b))
        && ends(bytes.first())
        && ends(bytes.last())
    {
        return Ok(());
    }
    let between: String = [(b'.', "dots"), (b'_', "underscores")]
        .into_iter()
        .filter(|(b, _)| also(*b))
        .map(|(_, name)| format!(", {name}"))
        .collect();
    Err(format!(
        "`{}` is not {what}: 3 to {most} lower-case letters, digits{between} and hyphens",
        shown(name)
    ))
}

/// The account a host is of, and the host its blobs are at: Azure's `dfs` one is the same
/// account's, for another protocol.
fn azure_host(host: &str) -> Option<(String, String)> {
    let cloud = AZURE_CLOUDS
        .iter()
        .find_map(|cloud| host.strip_suffix(cloud)?.strip_suffix('.').map(|_| *cloud))?;
    let labels: Vec<&str> = host[..host.len() - cloud.len() - 1].split('.').collect();
    let (account, zone, kind) = match labels.as_slice() {
        [account, kind] => (*account, None, *kind),
        [account, zone, kind] if zone.starts_with('z') => (*account, Some(*zone), *kind),
        _ => return None,
    };
    let plain = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    };
    if !(3..=24).contains(&account.len())
        || !plain(account)
        || !zone.is_none_or(plain)
        || !matches!(kind, "blob" | "dfs")
    {
        return None;
    }
    let zone = zone.map(|z| format!("{z}.")).unwrap_or_default();
    Some((account.to_string(), format!("{account}.{zone}blob.{cloud}")))
}

impl Service {
    /// The region requests are signed for when nobody says another. Google's takes any, by this
    /// name.
    pub(super) fn region(&self) -> &'static str {
        match self {
            Service::Google => "auto",
            _ => "us-east-1",
        }
    }

    /// How a person names `prefix` of `bucket`.
    pub(super) fn describe(&self, bucket: &str, prefix: &str) -> String {
        match self {
            Service::S3 => format!("bucket s3://{bucket}/{prefix}"),
            Service::Google => format!("bucket gs://{bucket}/{prefix}"),
            Service::Azure { host, .. } => format!("container https://{host}/{bucket}/{prefix}"),
        }
    }

    /// Where `key` of `bucket` is — or the bucket itself, for an empty one.
    pub(super) fn address(
        &self,
        endpoint: Option<&str>,
        region: &str,
        bucket: &str,
        key: &str,
    ) -> Address {
        let key = sigv4::encode(key, true);
        let by_path = match self {
            // Azure reads a slash after the container as the start of a blob's name.
            Service::Azure { .. } if key.is_empty() => format!("/{}", sigv4::encode(bucket, true)),
            Service::Azure { .. } => format!("/{}/{key}", sigv4::encode(bucket, true)),
            _ => format!("/{bucket}/{key}"),
        };
        if let Some(endpoint) = endpoint {
            let (port, host) = match endpoint.split_once("://") {
                Some(("https", host)) => (":443", host),
                Some((_, host)) => (":80", host),
                None => ("", endpoint),
            };
            return Address {
                origin: endpoint.to_string(),
                // The port a scheme has anyway is not sent, and what is signed is what is sent.
                host: host.strip_suffix(port).unwrap_or(host).to_string(),
                // The account is in Azure's host name, and so in the path of any other host.
                path: match self {
                    Service::Azure { account, .. } => format!("/{account}{by_path}"),
                    _ => by_path,
                },
            };
        }
        let (host, path) = match self {
            // A bucket name with a dot is not covered by AWS's wildcard certificate as a
            // subdomain, so it is addressed by path, which AWS still serves.
            Service::S3 if bucket.contains('.') => (format!("s3.{region}.amazonaws.com"), by_path),
            Service::S3 => (
                format!("{bucket}.s3.{region}.amazonaws.com"),
                format!("/{key}"),
            ),
            Service::Google => ("storage.googleapis.com".to_string(), by_path),
            Service::Azure { host, .. } => (host.clone(), by_path),
        };
        Address {
            origin: format!("https://{host}"),
            host,
            path,
        }
    }

    /// The query that asks for a page of what is under `prefix`, after the one that gave `token`.
    pub(super) fn listing<'a>(
        &self,
        prefix: &'a str,
        token: Option<&'a str>,
    ) -> Vec<(&'static str, &'a str)> {
        let (mut query, next) = match self {
            Service::Azure { .. } => (vec![("restype", "container"), ("comp", "list")], "marker"),
            _ => (
                vec![("list-type", "2"), ("encoding-type", "url")],
                "continuation-token",
            ),
        };
        query.push(("prefix", prefix));
        query.extend(token.map(|token| (next, token)));
        query
    }

    /// Read such a page.
    pub(super) fn page(&self, xml: &[u8]) -> Result<Page, String> {
        match self {
            Service::Azure { .. } => listing::azure_page(xml),
            _ => listing::page(xml),
        }
    }

    /// Whether what a store said about a `404` is that there is no such bucket at all.
    pub(super) fn no_bucket(&self, said: &str) -> bool {
        said.starts_with(match self {
            Service::Azure { .. } => "ContainerNotFound",
            _ => "NoSuchBucket",
        })
    }
}

/// A Google object's version, as this crate carries one: its ETag, which is what a read is
/// conditional on, and its generation, which is what a write is. A generation is digits, and an
/// ETag from Google has no `@`.
pub(super) fn google_tag(etag: &str, generation: Option<&str>) -> String {
    match generation {
        Some(generation) if !etag.is_empty() => format!("{etag}@{generation}"),
        _ => etag.to_string(),
    }
}

/// Its two halves.
pub(super) fn google_halves(tag: &str) -> (&str, Option<&str>) {
    match tag.rsplit_once('@') {
        Some((etag, generation)) => (etag, Some(generation)),
        None => (tag, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn azure(uri: &str) -> (String, String, String) {
        let place = place(uri).unwrap_or_else(|e| panic!("{uri}: {e}"));
        let Service::Azure { host, .. } = place.service else {
            panic!("{uri} is not Azure's");
        };
        (host, place.bucket, place.prefix)
    }

    #[test]
    fn a_container_is_named_as_spark_names_it_or_as_the_portal_does() {
        let same = (
            "acmelake.blob.core.windows.net".to_string(),
            "marts".to_string(),
            "orders/a b+c/".to_string(),
        );
        for uri in [
            "abfss://marts@acmelake.dfs.core.windows.net/orders/a b+c/",
            "https://acmelake.blob.core.windows.net/marts/orders/a%20b+c/",
            "https://acmelake.dfs.core.windows.net/marts/orders/a%20b%2Bc/",
        ] {
            assert_eq!(azure(uri), same, "{uri}");
        }
        assert_eq!(
            azure("https://acmelake.z12.blob.storage.azure.net/$web").0,
            "acmelake.z12.blob.storage.azure.net"
        );
        let google = place("gs://acme_lake/marts/").unwrap();
        assert_eq!(google.service, Service::Google);
        assert_eq!((&*google.bucket, &*google.prefix), ("acme_lake", "marts/"));
    }

    /// Google's own rule: 63 characters, or 222 in parts of 63.
    #[test]
    fn a_google_bucket_with_dots_in_its_name_may_be_a_long_one() {
        let forty = "a".repeat(40);
        for name in [
            format!("{forty}.{forty}"),
            vec!["b".repeat(54); 4].join("."),
        ] {
            assert_eq!(place(&format!("gs://{name}/x")).unwrap().bucket, name);
            assert!(place(&format!("s3://{name}/x")).is_err());
        }
        let long = "a".repeat(64);
        for name in [
            long.clone(),
            format!("{long}.b"),
            vec!["b".repeat(56); 4].join("."),
        ] {
            assert!(place(&format!("gs://{name}/x")).is_err(), "{name}");
        }
    }

    /// A token is good for every account its holder may read, so it goes to Azure's hosts alone.
    #[test]
    fn a_uri_that_is_not_one_says_so_and_repeats_no_secret() {
        for (uri, says) in [
            ("marts/", "starts `s3://` or `gs://`"),
            (
                "http://acmelake.blob.core.windows.net/marts/",
                "starts `s3://`",
            ),
            (
                "https://acmelake.blob.core.windows.net.evil.example/marts/",
                "is written",
            ),
            (
                "https://evil.example/acmelake.blob.core.windows.net/",
                "is written",
            ),
            ("https://evilcore.windows.net/marts/", "is written"),
            (
                "https://user:hunter2@acmelake.blob.core.windows.net/marts/",
                "is written",
            ),
            (
                "https://acmelake.queue.core.windows.net/marts/",
                "is written",
            ),
            ("abfss://acmelake.dfs.core.windows.net/marts/", "is written"),
            (
                "https://acmelake.blob.core.windows.net/",
                "is not a container name",
            ),
            (
                "abfss://Marts@acmelake.dfs.core.windows.net/",
                "is not a container name",
            ),
            (
                "https://acmelake.blob.core.windows.net/marts/?sv=2021&sig=hunter2",
                "a shared access signature is not one",
            ),
            ("gs://key:hunter2@lake/", "carries no credentials"),
            (
                "abfss://user:hunter2@acmelake.dfs.core.windows.net/marts/",
                "carries no credentials",
            ),
            (
                "abfss://user%3Ahunter2@acmelake.dfs.core.windows.net/marts/",
                "carries no credentials",
            ),
            ("s3://acme_lake/", "letters, digits, dots and hyphens"),
        ] {
            let why = place(uri)
                .err()
                .unwrap_or_else(|| panic!("{uri} was taken"));
            assert!(why.contains(says), "{uri}: {why}");
            assert!(!why.contains("hunter2"), "{why}");
        }
    }

    #[test]
    fn each_store_is_where_its_cloud_has_it() {
        let at = |uri: &str, endpoint: Option<&str>, key: &str| {
            let place = place(uri).unwrap();
            let there = place
                .service
                .address(endpoint, "eu-west-1", &place.bucket, key);
            format!("{}{}", there.origin, there.path)
        };
        let azure = "abfss://marts@acmelake.dfs.core.windows.net/";
        let local = Some("http://127.0.0.1:10000");
        for (uri, endpoint, key, says) in [
            (
                "s3://lake/",
                None,
                "a b",
                "https://lake.s3.eu-west-1.amazonaws.com/a%20b",
            ),
            (
                "gs://lake/",
                None,
                "a b",
                "https://storage.googleapis.com/lake/a%20b",
            ),
            (
                "gs://lake/",
                None,
                "",
                "https://storage.googleapis.com/lake/",
            ),
            (
                azure,
                None,
                "a b",
                "https://acmelake.blob.core.windows.net/marts/a%20b",
            ),
            (
                azure,
                None,
                "",
                "https://acmelake.blob.core.windows.net/marts",
            ),
            (azure, local, "a", "http://127.0.0.1:10000/acmelake/marts/a"),
            ("gs://lake/", local, "a", "http://127.0.0.1:10000/lake/a"),
        ] {
            assert_eq!(at(uri, endpoint, key), says);
        }
    }

    #[test]
    fn a_google_version_is_an_etag_and_a_generation() {
        assert_eq!(google_tag("\"e\"", Some("17")), "\"e\"@17");
        assert_eq!(google_halves("\"e\"@17"), ("\"e\"", Some("17")));
        assert_eq!(google_tag("\"e\"", None), "\"e\"");
        assert_eq!(google_halves("\"e\""), ("\"e\"", None));
        // One without an ETag has no version to ask for.
        assert_eq!(google_tag("", Some("17")), "");
    }
}
