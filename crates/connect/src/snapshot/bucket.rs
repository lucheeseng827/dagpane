//! A store under a prefix of a bucket.

use std::time::Duration;

use super::path::{StoreDir, StorePath};
use super::store::{Expect, Got, Listed, Put, Store, StoreError};
use crate::bucket::client::{BucketClient, Fetched};
use crate::SourceError;

/// How long one request for a snapshot's rows may take, either way. The client's own thirty
/// seconds are plenty for a status and a listing, and not for the hundreds of megabytes that a
/// source with raised limits may be.
const PATIENCE: Duration = Duration::from_secs(300);

/// The longest object the client's own timeout is for.
const SMALL: u64 = 1024 * 1024;

/// The variables a region is read from, the first that is set.
const REGION: [&str; 2] = ["AWS_REGION", "AWS_DEFAULT_REGION"];

/// The variables an endpoint is read from, the first that is set.
const ENDPOINT: [&str; 2] = ["AWS_ENDPOINT_URL_S3", "AWS_ENDPOINT_URL"];

/// A store of objects under one prefix of a bucket.
///
/// An object's times and ETags are the store's own. A write that expects something is made with
/// `If-Match` or `If-None-Match`; with a store that says it does not do those, the last writer
/// wins, and [`Store::conditional_writes`] is false from then on.
#[derive(Clone, Debug)]
pub struct BucketStore {
    client: BucketClient,
    /// The same client with [`PATIENCE`].
    patient: BucketClient,
    /// Empty, or ending in `/`.
    prefix: String,
}

impl BucketStore {
    /// The store at `uri` — `s3://bucket/prefix`, `gs://bucket/prefix`, or an Azure container's —
    /// with the credentials of where this process runs and, for S3, a region and an endpoint from
    /// the variables `environment` gives.
    ///
    /// # Errors
    ///
    /// [`StoreError::Unusable`] for a URI that is not a bucket and a prefix, and for an endpoint
    /// that is not an origin or is plain `http` on another machine.
    pub fn open(
        uri: &str,
        environment: &dyn Fn(&str) -> Option<String>,
    ) -> Result<BucketStore, StoreError> {
        let set = |names: [&'static str; 2]| {
            names.into_iter().find_map(|name| {
                let value = environment(name)?.trim().to_string();
                (!value.is_empty()).then_some((name, value))
            })
        };
        let mut client = BucketClient::new(&whole(uri)?).map_err(of_the_store)?;
        if !client.is_s3() {
            // AWS's variables say where its own store is, and nothing of another's.
            let client = client.with_ambient_credentials().map_err(of_the_store)?;
            return BucketStore::over(client);
        }
        if let Some((_, region)) = set(REGION) {
            client = client.with_region(region);
        }
        // Before the endpoint, which is held to what it will carry.
        client = client.with_ambient_credentials().map_err(of_the_store)?;
        if let Some((name, endpoint)) = set(ENDPOINT) {
            client = client.with_endpoint(endpoint).map_err(|e| {
                let mut error = of_the_store(e);
                if let StoreError::Unusable { reason, .. } = &mut error {
                    *reason = format!("the endpoint in `{name}`: {reason}");
                }
                error
            })?;
        }
        BucketStore::over(client)
    }

    /// The store under `client`'s own prefix, reached and signed as `client` is.
    ///
    /// # Errors
    ///
    /// [`StoreError::Unusable`] for a prefix with an empty part, or one of dots alone.
    pub fn over(client: BucketClient) -> Result<BucketStore, StoreError> {
        let prefix = match client.prefix().trim_end_matches('/') {
            "" => String::new(),
            prefix => format!("{prefix}/"),
        };
        let odd = |part: &str| matches!(part, "" | "." | "..") || part.contains(char::is_control);
        if prefix.trim_end_matches('/').split('/').any(odd) && !prefix.is_empty() {
            return Err(StoreError::Unusable {
                store: client.describe(),
                reason: "a part of its prefix is empty, `.` or `..`, which tools and stores do \
                         not agree on"
                    .to_string(),
            });
        }
        Ok(BucketStore {
            patient: client.clone().with_timeout(PATIENCE),
            client,
            prefix,
        })
    }

    fn key(&self, path: &str) -> String {
        format!("{}{path}", self.prefix)
    }

    fn client_for(&self, bytes: u64) -> &BucketClient {
        if bytes > SMALL {
            &self.patient
        } else {
            &self.client
        }
    }
}

/// `uri` without the slash it may end in, or why it is not a store's.
fn whole(uri: &str) -> Result<String, StoreError> {
    let refused = |reason: &str| {
        // Not repeated: what makes it wrong may be a secret in it.
        Err(StoreError::Unusable {
            store: match uri.split_once("://") {
                Some((scheme @ ("s3" | "gs" | "abfss" | "https"), _)) => {
                    format!("the store `{scheme}://\u{2026}`")
                }
                _ => "the store".to_string(),
            },
            reason: reason.to_string(),
        })
    };
    let (scheme, rest) = uri.split_once("://").unwrap_or(("s3", uri));
    let bucket = rest.split('/').next().unwrap_or_default();
    // An Azure container is written before its account's host, with an `@`, and that is no password.
    if scheme != "abfss" && bucket.contains(['@', ':']) {
        return refused(
            "a store's URI carries no credentials: they are the ones of where dagpane runs \
             (`AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`, or the pod's or instance's role)",
        );
    }
    if rest.contains(['?', '#']) {
        return refused(
            "a store's URI is a bucket and a prefix, with no `?` or `#`; its region is \
             `AWS_REGION`, and another store's endpoint `AWS_ENDPOINT_URL_S3`",
        );
    }
    Ok(format!("{scheme}://{}", rest.trim_end_matches('/')))
}

/// A failure of the client's, as the store's. Whatever the store answered and did not do — no such
/// bucket, a key it does not know, a write that is not allowed — it will answer again.
fn of_the_store(error: SourceError) -> StoreError {
    match error {
        SourceError::Unreachable { source, reason } => StoreError::Unreachable {
            store: source,
            reason,
        },
        SourceError::Unreadable { source, reason }
        | SourceError::Refused { source, reason }
        | SourceError::Misconfigured { source, reason } => StoreError::Unusable {
            store: source,
            // The client's word is a `bucket` source's setting, and a store has a variable.
            reason: reason.replace("set `region`", "set `AWS_REGION`"),
        },
    }
}

/// A refusal of one object, which may be how the store says that there is none.
fn denied(error: SourceError) -> StoreError {
    match of_the_store(error) {
        StoreError::Unusable { store, reason } => StoreError::Denied { store, reason },
        other => other,
    }
}

/// What an object is served as, to somebody who opens the bucket in a browser.
fn content_type(path: &StorePath) -> &'static str {
    match path.name().rsplit_once('.').map(|(_, extension)| extension) {
        Some("json") => "application/json",
        Some("parquet") => "application/vnd.apache.parquet",
        _ => "application/octet-stream",
    }
}

impl Store for BucketStore {
    fn describe(&self) -> String {
        self.client.describe()
    }

    fn get(&self, path: &StorePath, limit: u64) -> Result<Option<Got>, StoreError> {
        let fetched = self
            .client_for(limit)
            .fetch(&self.key(path.as_str()), None, limit)
            .map_err(of_the_store)?;
        match fetched {
            Fetched::Moved(got) => Ok(Some(got)),
            Fetched::Absent | Fetched::Unmoved => Ok(None),
            Fetched::Over => Err(StoreError::TooLarge {
                store: self.describe(),
                reason: format!("`{path}` is over the {limit} bytes it may hold"),
            }),
            Fetched::Denied(error) => Err(denied(error)),
        }
    }

    fn size(&self, path: &StorePath) -> Result<Option<u64>, StoreError> {
        // The answer to a `HEAD` has no body, so a refusal does not say what of. Whether the store
        // can be used at all is for the requests beside this one to find out, which do.
        let object = self.client.head(&self.key(path.as_str())).map_err(denied)?;
        Ok(object.map(|object| object.size))
    }

    fn put(&self, path: &StorePath, bytes: &[u8], expect: Expect<'_>) -> Result<Put, StoreError> {
        self.client_for(bytes.len() as u64)
            .put(&self.key(path.as_str()), bytes, content_type(path), expect)
            .map_err(of_the_store)
    }

    fn delete(&self, path: &StorePath) -> Result<(), StoreError> {
        self.client
            .delete(&self.key(path.as_str()))
            .map_err(of_the_store)
    }

    fn list(&self, dir: &StoreDir) -> Result<Vec<Listed>, StoreError> {
        let under = self.key(dir.as_str());
        let objects = self.client.list(&under).map_err(of_the_store)?;
        let mut out = Vec::with_capacity(objects.len());
        for object in objects {
            // The directory itself, which some tools write an empty object for.
            let Some(name) = object.key.strip_prefix(&under).filter(|n| !n.is_empty()) else {
                continue;
            };
            let Some(modified_unix_ms) = crate::calendar::unix_ms(&object.last_modified) else {
                return Err(StoreError::Unusable {
                    store: self.describe(),
                    reason: format!(
                        "its listing dates an object `{}`, which is not a time that can be read",
                        crate::text::shown(&object.last_modified)
                    ),
                });
            };
            out.push(Listed {
                name: name.to_string(),
                bytes: object.size,
                modified_unix_ms,
                etag: object.etag,
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    fn conditional_writes(&self) -> bool {
        self.client.conditional_writes()
    }
}
