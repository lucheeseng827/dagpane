//! A bucket prefix: the objects under a prefix of an S3-compatible store, read as one source
//! (USER-JOURNEY §3, **B5**).
//!
//! A prefix is many objects and a source is one frame, so a source says which: `newest` — the
//! single newest object matching `match`, the default; `all` — every one, concatenated in key
//! order, columns and types agreeing or refused by name; `key` — one exact key. `ready` names a
//! marker (`_SUCCESS`) that must be present and no older than what is selected, so a poll that
//! lands in the middle of a publish waits for the next one rather than reading half of it — when
//! the publisher keeps the marker's side of the bargain: it removes the marker before it changes
//! the prefix and writes it after the objects. A publisher that deletes objects and leaves the
//! marker in place leaves a marker newer than what remains, and the listing is taken as whole.
//!
//! # How it versions itself
//!
//! By the **digest of the selected listing**: key, ETag, size and modification time of each
//! object selected, and of the marker. One `ListObjectsV2` (or one `HEAD`, for `key`) and no
//! object bytes, so a poll over a mart that publishes daily moves its bytes once a day.
//!
//! Where an equal version can lie: nowhere a listing is honest — S3's ETag is derived from the
//! content, and a replaced object moves its ETag, size or time. The weak direction is the
//! opposite one: a listing taken mid-publish is a real version of an incomplete prefix. `ready`
//! is what closes it, and a prefix published object by object should name one.
//!
//! # What it reads
//!
//! `ListObjectsV2` pages (with `encoding-type=url`, so a key cannot confuse the XML), `HEAD`,
//! and `GET` — whole, or by ranges for a Parquet object that names its `columns`, which reads
//! its footer and only those columns' chunks as a file does. A request is a round trip, so
//! ranges up to 1 MiB apart are read as one (the smallest gaps first, as far as the byte limit
//! allows the gaps), and the footer comes with one request for the object's last 64 KiB — or
//! a quarter of the byte limit, the footer's own share, where that is less. Those bytes are held
//! while the chunks are read, and count against the limit like them.
//!
//! Every `GET` sends `If-Match` with the ETag the listing gave, so an object replaced while it
//! is read is refused (and retried by the next refresh), never read half old and half new. A
//! store that gives an object no ETag has it read whole, in one response, or not at all: its
//! ranges could not be pinned.
//!
//! Every error's reason is capped and kept to one line (the crate's `text` module): a key, a
//! listing and a store's error message are the store's own text.
//!
//! Requests are signed with SigV4 when the source names its credentials' environment
//! variables, read for each request and never kept; with none named they are sent unsigned, for
//! a public bucket. `describe` renders the bucket and prefix, and never a credential.

mod listing;
mod sigv4;

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
#[cfg(feature = "parquet")]
use std::sync::Mutex;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use dagpane_core::frame::{ColumnHint, Frame, FrameBuilder, Layout, TableBuilder};
use dagpane_core::ColumnType;

use self::listing::Object;
use self::sigv4::Credentials;
use crate::file::FileFormat;
use crate::http::{is_loopback, redact};
use crate::version::{Version, VersionPart};
use crate::{csv, Source, SourceError};

/// How long one request may take, unless a source says otherwise.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// The most objects a listing may name before the source is refused: a dashboard reads a
/// published mart, and a prefix of a hundred thousand objects is a lake to narrow.
pub const MAX_LISTED: usize = 100_000;

/// The most bytes of one listing page read.
const MAX_LISTING_PAGE: u64 = 16 * 1024 * 1024;

/// The most bytes of an error's body read: enough for S3's `<Error>`, and no more of a store
/// that answers an error with something else.
const MAX_ERROR_BODY: u64 = 4 * 1024;

/// Which objects under the prefix a source reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Select {
    /// The single newest object matching `match`.
    Newest,
    /// Every object matching `match`, concatenated in key order.
    All,
    /// The URI names one object exactly.
    Key,
}

impl Select {
    /// `newest`, `all` or `key`.
    pub fn of_name(name: &str) -> Option<Select> {
        match name {
            "newest" => Some(Select::Newest),
            "all" => Some(Select::All),
            "key" => Some(Select::Key),
            _ => None,
        }
    }
}

/// The environment variables a bucket source's credentials are read from. Names only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialsEnv {
    /// The access key ID's variable.
    pub access_key: String,
    /// The secret access key's variable.
    pub secret_key: String,
    /// A session token's variable, for temporary credentials.
    pub session_token: Option<String>,
}

/// The objects under a prefix of an S3-compatible bucket, read as one source.
#[derive(Clone, Debug)]
pub struct BucketSource {
    bucket: String,
    /// The key prefix, or for [`Select::Key`] the whole key. No leading `/`.
    prefix: String,
    select: Select,
    pattern: Option<String>,
    ready: Option<String>,
    /// A store other than AWS's (MinIO, R2, a test), addressed path-style.
    endpoint: Option<String>,
    region: String,
    format: Option<FileFormat>,
    max_rows: u64,
    max_bytes: u64,
    columns: Option<Vec<String>>,
    /// Columns a Parquet object reads when `columns` names none: a CSV object is read whole and
    /// ignores them, and an object with no ETag to pin ranges to is read whole and decodes only
    /// them.
    parquet_columns: Option<Vec<String>>,
    /// What a CSV object is told beyond its text.
    csv: crate::csv::CsvOptions,
    timeout: Duration,
    credentials: Option<CredentialsEnv>,
    /// Where requests find the store's addresses, when the caller decides — see
    /// [`crate::network::Resolve`].
    resolver: Option<Arc<dyn crate::network::Resolve>>,
    /// The client, built at the first request and reused, so a read of many ranges shares its
    /// connections. Built afresh by any setting that changes it.
    agent: OnceLock<ureq::Agent>,
}

impl BucketSource {
    /// The objects under `uri`, `s3://bucket/prefix/`: the newest of them, by default.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a URI that is not `s3://` and a bucket name.
    pub fn new(uri: &str) -> Result<BucketSource, SourceError> {
        // A URI refused here is still described redacted: it may carry userinfo.
        let misconfigured = |reason: String| SourceError::Misconfigured {
            source: format!("bucket {}", redact(uri)),
            reason,
        };
        let rest = uri
            .strip_prefix("s3://")
            .ok_or_else(|| misconfigured("a bucket URI starts `s3://`".to_string()))?;
        let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        if bucket.contains(['@', ':']) {
            return Err(misconfigured(
                "a bucket URI carries no credentials: name the environment variables that hold \
                 them, with `access_key_env` and `secret_key_env`"
                    .to_string(),
            ));
        }
        let valid = (3..=63).contains(&bucket.len())
            && bucket
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
            && !bucket.starts_with(['.', '-'])
            && !bucket.ends_with(['.', '-']);
        if !valid {
            return Err(misconfigured(format!(
                "`{}` is not a bucket name: 3 to 63 lower-case letters, digits, dots and hyphens",
                crate::text::shown(bucket)
            )));
        }
        Ok(BucketSource {
            bucket: bucket.to_string(),
            prefix: prefix.to_string(),
            select: Select::Newest,
            pattern: None,
            ready: None,
            endpoint: None,
            region: "us-east-1".to_string(),
            format: None,
            max_rows: crate::DEFAULT_MAX_ROWS,
            max_bytes: crate::DEFAULT_MAX_BYTES,
            columns: None,
            parquet_columns: None,
            csv: crate::csv::CsvOptions::default(),
            timeout: DEFAULT_TIMEOUT,
            credentials: None,
            resolver: None,
            agent: OnceLock::new(),
        })
    }

    /// Which objects to read.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for `key` with a URI that ends in `/`, which names a
    /// prefix and not an object.
    pub fn with_select(mut self, select: Select) -> Result<BucketSource, SourceError> {
        if select == Select::Key && (self.prefix.is_empty() || self.prefix.ends_with('/')) {
            return Err(self.misconfigured(
                "`select = \"key\"` reads the one object the URI names, and this URI names a \
                 prefix"
                    .to_string(),
            ));
        }
        self.select = select;
        Ok(self)
    }

    /// Read only objects whose name — the last part of the key — matches `pattern`: `*` any
    /// run of characters, `?` any one. Without one, every object is read whose name does not
    /// start with `_` or `.`, the convention that hides `_SUCCESS` and `.crc` files.
    pub fn with_match(mut self, pattern: impl Into<String>) -> BucketSource {
        self.pattern = Some(pattern.into());
        self
    }

    /// Take a listing as a version only when this marker, under the prefix, is present and no
    /// older than every object selected.
    pub fn with_ready(mut self, marker: impl Into<String>) -> BucketSource {
        self.ready = Some(marker.into());
        self
    }

    /// The store's region, for signing and for AWS's own endpoint. `us-east-1` by default.
    pub fn with_region(mut self, region: impl Into<String>) -> BucketSource {
        self.region = region.into();
        self
    }

    /// A store other than AWS's — `http://127.0.0.1:9000`, `https://<account>.r2...` —
    /// addressed path-style.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for anything but a bare `http` or `https` origin, and for
    /// plain `http` to anything but this machine when the source signs its requests.
    pub fn with_endpoint(
        mut self,
        endpoint: impl Into<String>,
    ) -> Result<BucketSource, SourceError> {
        let endpoint = endpoint.into().trim_end_matches('/').to_string();
        let Some(rest) = endpoint
            .strip_prefix("https://")
            .or_else(|| endpoint.strip_prefix("http://"))
        else {
            return Err(self.misconfigured(format!(
                "`endpoint = {:?}` is not an http or https URL",
                redact(&endpoint)
            )));
        };
        if rest.is_empty() || rest.contains(['/', '?', '#', '@']) {
            return Err(self.misconfigured(
                "`endpoint` is an origin — scheme, host and port — with no path, query or \
                 credentials in it"
                    .to_string(),
            ));
        }
        self.endpoint = Some(endpoint);
        self.agent = OnceLock::new();
        self.check_transport()?;
        Ok(self)
    }

    /// The source's format, rather than each object's extension.
    pub fn with_format(mut self, format: FileFormat) -> BucketSource {
        self.format = Some(format);
        self
    }

    /// Hold the source to these limits: rows, and bytes read and held, across every object.
    pub fn with_limits(mut self, max_rows: u64, max_bytes: u64) -> BucketSource {
        self.max_rows = max_rows;
        self.max_bytes = max_bytes;
        self
    }

    /// Read only these columns of a Parquet object, as [`crate::FileSource::with_columns`]: by
    /// ranged `GET`s of its footer and their chunks. A CSV object ignores it.
    pub fn with_columns(mut self, columns: Vec<String>) -> BucketSource {
        self.columns = Some(columns);
        self
    }

    /// Read only these columns of a Parquet object when [`BucketSource::with_columns`] names
    /// none — what a source's declared columns choose. Softer than `columns`: a CSV object is
    /// read whole rather than refused, and an object with no ETag to pin ranges to is fetched
    /// whole and decodes only these.
    pub fn with_parquet_columns(mut self, columns: Vec<String>) -> BucketSource {
        self.parquet_columns = Some(columns);
        self
    }

    /// Read these columns of a CSV object as text whatever their values look like, as
    /// [`crate::FileSource::with_text_columns`]. A Parquet object ignores it.
    pub fn with_text_columns(mut self, names: impl IntoIterator<Item = String>) -> BucketSource {
        self.csv = self.csv.with_text_columns(names);
        self
    }

    /// The columns a Parquet object reads, when not all of them.
    #[cfg_attr(not(feature = "parquet"), allow(dead_code))]
    fn parquet_read(&self) -> Option<&[String]> {
        self.columns.as_deref().or(self.parquet_columns.as_deref())
    }

    /// The columns a Parquet object reads by ranged requests, when it is read that way: when it
    /// reads some of its columns and has an ETag to pin the ranges to — or names `columns`,
    /// which refuses one that has none. `None` for an object fetched whole.
    #[cfg_attr(not(feature = "parquet"), allow(dead_code))]
    fn ranged(&self, object: &Object) -> Option<&[String]> {
        match (&self.columns, &self.parquet_columns) {
            (Some(columns), _) => Some(columns),
            (None, Some(columns)) if !object.etag.is_empty() => Some(columns),
            _ => None,
        }
    }

    /// Wait no longer than this for one request.
    pub fn with_timeout(mut self, timeout: Duration) -> BucketSource {
        self.timeout = timeout;
        self.agent = OnceLock::new();
        self
    }

    /// Find the store's addresses through `resolver`, and connect only to what it returns, as
    /// [`crate::HttpSource::with_resolver`]. No proxy is used.
    pub fn with_resolver(mut self, resolver: Arc<dyn crate::network::Resolve>) -> BucketSource {
        self.resolver = Some(resolver);
        self.agent = OnceLock::new();
        self
    }

    /// Sign every request with credentials read from these environment variables at each
    /// request. The **names** are kept, never the values.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for an empty name, and for credentials over plain `http`
    /// to anything but this machine.
    pub fn with_credentials_env(
        mut self,
        credentials: CredentialsEnv,
    ) -> Result<BucketSource, SourceError> {
        let names = [Some(&credentials.access_key), Some(&credentials.secret_key)]
            .into_iter()
            .chain([credentials.session_token.as_ref()]);
        if names.flatten().any(|n| n.trim().is_empty()) {
            return Err(self.misconfigured(
                "a credential's environment variable is named by its name, and an empty name \
                 names none"
                    .to_string(),
            ));
        }
        self.credentials = Some(credentials);
        self.agent = OnceLock::new();
        self.check_transport()?;
        Ok(self)
    }

    /// The bucket's name.
    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    /// The prefix, or the key for [`Select::Key`].
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    fn check_transport(&self) -> Result<(), SourceError> {
        if let (Some(endpoint), Some(_)) = (&self.endpoint, &self.credentials) {
            if endpoint.starts_with("http://") && !is_loopback(endpoint) {
                return Err(self.misconfigured(
                    "credentials are not sent over plain http to another machine; use an \
                     https endpoint"
                        .to_string(),
                ));
            }
        }
        Ok(())
    }

    fn misconfigured(&self, reason: String) -> SourceError {
        SourceError::Misconfigured {
            source: self.describe(),
            reason: kept(reason),
        }
    }

    fn unreachable(&self, reason: impl Into<String>) -> SourceError {
        SourceError::Unreachable {
            source: self.describe(),
            reason: kept(reason.into()),
        }
    }

    fn unreadable(&self, reason: impl Into<String>) -> SourceError {
        SourceError::Unreadable {
            source: self.describe(),
            reason: kept(reason.into()),
        }
    }
}

/// The most characters of an error's reason. Keys, a listing's text and a store's messages are
/// the store's to choose, and every error here passes through [`kept`] on its way out.
const MAX_REASON: usize = 1000;

/// `reason` as an error carries it: at most [`MAX_REASON`] characters, on one line. A key is
/// percent-decoded from a listing, so `%0A` would otherwise be a newline in a log; a store's
/// error message is whatever the store says.
fn kept(reason: String) -> String {
    match crate::text::capped(&reason, MAX_REASON) {
        std::borrow::Cow::Borrowed(_) => reason,
        std::borrow::Cow::Owned(capped) => capped,
    }
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// What a `HEAD` or a listing says of one object, and the response a `GET` hands back.
struct Response {
    status: u16,
    headers: ureq::http::HeaderMap,
    body: ureq::Body,
}

impl BucketSource {
    /// The origin, the `Host` header, and the path a key is at.
    fn address(&self, key: &str) -> (String, String, String) {
        let key = sigv4::encode(key, true);
        match &self.endpoint {
            Some(endpoint) => {
                let host = endpoint
                    .split_once("://")
                    .map_or(endpoint.as_str(), |(_, h)| h)
                    .to_string();
                (endpoint.clone(), host, format!("/{}/{key}", self.bucket))
            }
            // A bucket name with a dot is not covered by AWS's wildcard certificate as a
            // subdomain, so it is addressed by path, which AWS still serves for reads.
            None if self.bucket.contains('.') => {
                let host = format!("s3.{}.amazonaws.com", self.region);
                (
                    format!("https://{host}"),
                    host,
                    format!("/{}/{key}", self.bucket),
                )
            }
            None => {
                let host = format!("{}.s3.{}.amazonaws.com", self.bucket, self.region);
                (format!("https://{host}"), host, format!("/{key}"))
            }
        }
    }

    fn credentials(&self) -> Result<Option<Credentials>, SourceError> {
        let Some(names) = &self.credentials else {
            return Ok(None);
        };
        let read = |var: &str| match std::env::var(var) {
            Ok(v) if !v.trim().is_empty() => Ok(v.trim().to_string()),
            // Not retryable: a variable does not set itself between two refreshes.
            _ => Err(self.misconfigured(format!(
                "the credentials are read from the environment variable `{var}`, and it is not \
                 set (or is empty) in this process"
            ))),
        };
        Ok(Some(Credentials {
            access_key: read(&names.access_key)?,
            secret_key: read(&names.secret_key)?,
            session_token: names.session_token.as_deref().map(read).transpose()?,
        }))
    }

    fn agent(&self) -> ureq::Agent {
        self.agent.get_or_init(|| self.new_agent()).clone()
    }

    fn new_agent(&self) -> ureq::Agent {
        let builder = ureq::Agent::config_builder();
        // As `HttpSource`: a signed request over plain http (to this machine, the only place
        // `check_transport` allows one) does not go through a proxy in clear.
        let builder = match &self.endpoint {
            Some(e) if self.credentials.is_some() && e.starts_with("http://") => {
                builder.proxy(None)
            }
            // A source with a resolver connects only where it said, which a proxy would not.
            _ if self.resolver.is_some() => builder.proxy(None),
            _ => builder,
        };
        let config = builder
            .timeout_global(Some(self.timeout))
            // A store that redirects a signed request is saying the bucket is in another
            // region; the signature would not survive the move, and the error says where.
            .max_redirects(0)
            .http_status_as_error(false)
            .build();
        crate::network::agent(config, self.resolver.as_ref())
    }

    /// Send `method` for `key` (or the bucket, for a listing) with `query` and `headers`,
    /// signed when the source has credentials.
    fn send(
        &self,
        method: &str,
        key: &str,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
    ) -> Result<Response, SourceError> {
        let (origin, host, path) = self.address(key);
        let query = sigv4::canonical_query(query);
        let url = if query.is_empty() {
            format!("{origin}{path}")
        } else {
            format!("{origin}{path}?{query}")
        };
        let signature = match self.credentials()? {
            Some(credentials) => sigv4::sign(
                &sigv4::Request {
                    method,
                    host: &host,
                    path: &path,
                    query: &query,
                    headers,
                    region: &self.region,
                    amz_date: &sigv4::amz_date(SystemTime::now()),
                },
                &credentials,
            ),
            None => Vec::new(),
        };
        let agent = self.agent();
        let result = if method == "HEAD" {
            let mut request = agent.head(&url);
            for (name, value) in headers.iter().copied() {
                request = request.header(name, value);
            }
            for (name, value) in &signature {
                request = request.header(*name, value.as_str());
            }
            request.call()
        } else {
            let mut request = agent.get(&url);
            for (name, value) in headers.iter().copied() {
                request = request.header(name, value);
            }
            for (name, value) in &signature {
                request = request.header(*name, value.as_str());
            }
            request.call()
        };
        // `e.to_string()`, never the debug form: a request's debug form carries its headers.
        let response = result.map_err(|e| match crate::network::refusal(&e) {
            // A resolver's refusal is where the request may go, not an outage to retry.
            Some(why) => self.misconfigured(format!("this host does not fetch it: {why}")),
            None => self.unreachable(e.to_string()),
        })?;
        let status = response.status().as_u16();
        let (parts, body) = response.into_parts();
        Ok(Response {
            status,
            headers: parts.headers,
            body,
        })
    }

    /// A status that is not success, with what the store said about it, split as
    /// `HttpSource` splits one: 5xx, 429 and a failed `If-Match` are worth waiting for; the
    /// rest is configuration.
    fn status_error(&self, what: &str, response: Response) -> SourceError {
        // The first few KiB, whatever the body's length: S3's `<Code>` comes first, and a
        // store that sends more than that is not owed the memory to say it.
        let mut xml = Vec::new();
        let _ = std::io::Read::read_to_end(
            &mut std::io::Read::take(response.body.into_reader(), MAX_ERROR_BODY),
            &mut xml,
        );
        let said = listing::error(&xml)
            .map(|said| crate::text::capped(&said, crate::text::SHOWN_MESSAGE).into_owned());
        let reason = match (&said, response.status) {
            (_, 412) => format!(
                "{what}: the object changed while it was read; the next refresh reads the new one"
            ),
            (Some(said), 301) => {
                format!("{what}: HTTP 301, the bucket is in another region ({said}); set `region`")
            }
            (Some(said), status) => format!("{what}: HTTP {status}, {said}"),
            (None, status) => format!("{what}: HTTP {status}"),
        };
        match response.status {
            s if s >= 500 || s == 429 || s == 412 => self.unreachable(reason),
            _ => self.unreadable(reason),
        }
    }

    /// Every object under the prefix, page by page.
    fn list(&self) -> Result<Vec<Object>, SourceError> {
        let mut objects = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut query = vec![
                ("list-type", "2"),
                ("encoding-type", "url"),
                ("prefix", self.prefix.as_str()),
            ];
            if let Some(token) = &token {
                query.push(("continuation-token", token.as_str()));
            }
            let response = self.send("GET", "", &query, &[])?;
            if response.status != 200 {
                return Err(self.status_error("listing the prefix", response));
            }
            let xml = response
                .body
                .into_with_config()
                .limit(MAX_LISTING_PAGE)
                .read_to_vec()
                .map_err(|e| self.unreachable(format!("reading the listing: {e}")))?;
            let page =
                listing::page(&xml).map_err(|e| self.unreadable(format!("the listing: {e}")))?;
            objects.extend(page.objects);
            if objects.len() > MAX_LISTED {
                return Err(self.unreadable(format!(
                    "more than {MAX_LISTED} objects under the prefix; a dashboard reads a \
                     published mart, so narrow the prefix to one"
                )));
            }
            match page.next {
                Some(next) if Some(&next) != token.as_ref() => token = Some(next),
                Some(_) => {
                    return Err(self.unreadable(
                        "the listing hands back the token it was given, and would never end",
                    ))
                }
                None => return Ok(objects),
            }
        }
    }

    /// One object, by `HEAD`.
    fn head(&self, key: &str) -> Result<Object, SourceError> {
        self.head_if_present(key, false)?
            .ok_or_else(|| self.unreadable(format!("`{key}`: HTTP 404")))
    }

    /// One object, by `HEAD` — or `None` when it is not there and `absent_ok`.
    fn head_if_present(&self, key: &str, absent_ok: bool) -> Result<Option<Object>, SourceError> {
        let response = self.send("HEAD", key, &[], &[])?;
        if absent_ok && response.status == 404 {
            return Ok(None);
        }
        if response.status != 200 {
            return Err(self.status_error(&format!("`{key}`"), response));
        }
        let header = |name: &str| {
            response
                .headers
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        Ok(Some(Object {
            key: key.to_string(),
            etag: header("etag").unwrap_or_default(),
            size: header("content-length")
                .and_then(|n| n.parse().ok())
                .ok_or_else(|| self.unreadable(format!("`{key}`: HEAD gave no length")))?,
            last_modified: header("last-modified").unwrap_or_default(),
        }))
    }

    /// `object`'s bytes — all of them, or `len` at `start` — as the listing described it:
    /// `If-Match` its ETag, so a replaced object is refused rather than read across.
    fn get(&self, object: &Object, range: Option<(u64, usize)>) -> Result<Vec<u8>, SourceError> {
        let range_header = range.map(|(start, len)| {
            format!("bytes={start}-{}", start + (len as u64).saturating_sub(1))
        });
        let mut headers: Vec<(&str, &str)> = Vec::new();
        if !object.etag.is_empty() {
            headers.push(("if-match", object.etag.as_str()));
        }
        if let Some(r) = &range_header {
            headers.push(("range", r.as_str()));
        }
        let response = self.send("GET", &object.key, &[], &headers)?;
        let expected = if range.is_some() { 206 } else { 200 };
        if response.status != expected {
            return Err(self.status_error(&format!("`{}`", object.key), response));
        }
        let want = range.map_or(object.size, |(_, len)| len as u64);
        let bytes = response
            .body
            .into_with_config()
            .limit(want.saturating_add(1))
            .read_to_vec()
            .map_err(|e| self.unreachable(format!("reading `{}`: {e}", object.key)))?;
        if bytes.len() as u64 != want {
            return Err(self.unreachable(format!(
                "`{}` sent {} bytes where {want} were asked for",
                object.key,
                bytes.len()
            )));
        }
        Ok(bytes)
    }
}

// ---------------------------------------------------------------------------
// Which objects
// ---------------------------------------------------------------------------

/// The objects a version is of, and the marker that let them be one.
struct Selection {
    /// In key order.
    objects: Vec<Object>,
    marker: Option<Object>,
}

impl BucketSource {
    /// The key prefix's directory: where `ready` is looked for.
    fn directory(&self) -> &str {
        match self.prefix.rfind('/') {
            Some(i) => &self.prefix[..=i],
            None => "",
        }
    }

    fn matches(&self, key: &str) -> bool {
        let name = key.rsplit('/').next().unwrap_or(key);
        // A key ending in `/` is a folder's placeholder, never data.
        !name.is_empty()
            && match &self.pattern {
                Some(pattern) => glob(pattern, name),
                None => !name.starts_with(['_', '.']),
            }
    }

    fn selection(&self) -> Result<Selection, SourceError> {
        if self.select == Select::Key {
            return Ok(Selection {
                objects: vec![self.head(&self.prefix)?],
                marker: None,
            });
        }
        let listed = self.list()?;
        let marker_key = self
            .ready
            .as_ref()
            .map(|r| format!("{}{r}", self.directory()));
        // Under the listed prefix, the listing has the marker or it is not there. Outside it — a
        // prefix like `m/part-` puts the marker at `m/_SUCCESS` — it is asked for by `HEAD`.
        let marker = match &marker_key {
            None => None,
            Some(k) if k.starts_with(&self.prefix) => listed.iter().find(|o| &o.key == k).cloned(),
            Some(k) => self.head_if_present(k, true)?,
        };
        let mut chosen: Vec<Object> = listed
            .into_iter()
            .filter(|o| Some(&o.key) != marker_key.as_ref() && self.matches(&o.key))
            .collect();
        if chosen.is_empty() {
            // Retryable: a prefix being republished is empty for a moment.
            return Err(self.unreachable(match &self.pattern {
                Some(p) => format!("no object under the prefix matches `{p}`"),
                None => "no object under the prefix".to_string(),
            }));
        }
        chosen.sort_by(|a, b| a.key.cmp(&b.key));
        if self.select == Select::Newest {
            let newest = chosen
                .iter()
                .max_by(|a, b| {
                    let (ta, tb) = (instant(&a.last_modified), instant(&b.last_modified));
                    ta.as_ref()
                        .map(Instant::key)
                        .cmp(&tb.as_ref().map(Instant::key))
                        .then_with(|| a.key.cmp(&b.key))
                })
                .cloned()
                .expect("not empty");
            chosen = vec![newest];
        }
        if let Some(name) = &self.ready {
            let newest = chosen
                .iter()
                .max_by(|a, b| {
                    let (ta, tb) = (instant(&a.last_modified), instant(&b.last_modified));
                    ta.as_ref()
                        .map(Instant::key)
                        .cmp(&tb.as_ref().map(Instant::key))
                })
                .expect("not empty");
            match &marker {
                None => {
                    return Err(self.unreachable(format!(
                        "not ready: no `{name}` under the prefix, so it is not published yet (or \
                         is mid-publish); the next refresh looks again"
                    )))
                }
                Some(m) if instant(&m.last_modified).is_none() => {
                    return Err(self.unreachable(format!(
                        "not ready: `{name}` gives no time it was written ({:?}), so it cannot \
                         say the prefix is complete",
                        m.last_modified
                    )))
                }
                Some(m)
                    if instant(&m.last_modified)
                        .zip(instant(&newest.last_modified))
                        .is_some_and(|(marker, object)| marker.older_than(&object)) =>
                {
                    return Err(self.unreachable(format!(
                        "not ready: `{name}` ({}) is older than `{}` ({}), so the prefix is \
                         mid-publish; the next refresh looks again",
                        m.last_modified, newest.key, newest.last_modified
                    )))
                }
                Some(_) => {}
            }
        }
        Ok(Selection {
            objects: chosen,
            marker,
        })
    }

    /// What one object is read as.
    fn format_of(&self, object: &Object) -> Result<FileFormat, SourceError> {
        let format = match self.format {
            Some(f) => f,
            None => FileFormat::of_extension(Path::new(&object.key)).ok_or_else(|| {
                self.misconfigured(format!(
                    "`{}` has no `.csv` or `.parquet` extension; name the source's `format`",
                    object.key
                ))
            })?,
        };
        if let Some(reason) = format.not_compiled_reason() {
            return Err(self.misconfigured(reason));
        }
        Ok(format)
    }
}

/// A store's time, as precise as the store gave it: a listing's ISO 8601 carries fractions of a
/// second (`2026-11-14T06:12:00.900Z`), a `HEAD`'s HTTP date only whole seconds (`Sat, 14 Nov
/// 2026 06:12:00 GMT`). The two meet when a `ready` marker is found by `HEAD`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Instant {
    /// `YYYY-MM-DDTHH:MM:SS`, which sorts.
    second: String,
    /// Nanoseconds into that second, when the store said.
    nanos: Option<u32>,
}

impl Instant {
    /// Whether this is strictly earlier than `other`, as far as both can tell: within one
    /// second, only when both carry its fraction. A marker dated to the second is not taken for
    /// older than an object from inside that second — it may well be newer, and a marker taken
    /// for older there would be taken for older on every poll after.
    fn older_than(&self, other: &Instant) -> bool {
        match self.second.cmp(&other.second) {
            std::cmp::Ordering::Less => true,
            std::cmp::Ordering::Greater => false,
            std::cmp::Ordering::Equal => match (self.nanos, other.nanos) {
                (Some(a), Some(b)) => a < b,
                _ => false,
            },
        }
    }

    /// An order for choosing the newest of a listing, whose times all carry their fraction.
    fn key(&self) -> (&str, u32) {
        (&self.second, self.nanos.unwrap_or(0))
    }
}

/// `text` as an [`Instant`], from either form; `None` for anything else.
fn instant(text: &str) -> Option<Instant> {
    let t = text.trim();
    let b = t.as_bytes();
    if b.len() >= 19 && b[4] == b'-' && b[7] == b'-' && b[10] == b'T' {
        let second = t.get(..19)?.to_string();
        let digits: String = t[19..]
            .strip_prefix('.')
            .unwrap_or("")
            .chars()
            .take_while(char::is_ascii_digit)
            .take(9)
            .collect();
        let nanos = format!("{digits:0<9}").parse().ok()?;
        return Some(Instant {
            second,
            nanos: Some(nanos),
        });
    }
    let parts: Vec<&str> = t.split_whitespace().collect();
    if let [_, day, month, year, time, "GMT"] = parts.as_slice() {
        const MONTHS: [&str; 12] = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ];
        let month = MONTHS.iter().position(|m| m == month)? + 1;
        let (day, year): (u32, u32) = (day.parse().ok()?, year.parse().ok()?);
        if time.len() == 8 && time.as_bytes()[2] == b':' && time.as_bytes()[5] == b':' {
            return Some(Instant {
                second: format!("{year:04}-{month:02}-{day:02}T{time}"),
                nanos: None,
            });
        }
    }
    None
}

/// `name` against `pattern`: `*` any run of characters, `?` any one, everything else itself.
fn glob(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < n.len() {
        match p.get(i) {
            Some('*') => {
                star = Some((i, j));
                i += 1;
            }
            Some(&c) if c == '?' || c == n[j] => {
                i += 1;
                j += 1;
            }
            _ => match star {
                Some((si, sj)) => {
                    i = si + 1;
                    j = sj + 1;
                    star = Some((si, sj + 1));
                }
                None => return false,
            },
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

// ---------------------------------------------------------------------------
// Reading an object
// ---------------------------------------------------------------------------

impl BucketSource {
    /// One object into `into`, held to `max_rows` and `max_bytes`.
    fn load_object(
        &self,
        object: &Object,
        format: FileFormat,
        max_rows: u64,
        max_bytes: u64,
        into: Box<dyn FrameBuilder>,
    ) -> Result<Arc<dyn Frame>, SourceError> {
        match format {
            FileFormat::Csv => {
                let text = self.text(object, max_bytes)?;
                csv::parse_into_with(&text, into, &self.csv)
                    .map_err(|e| self.unreadable(format!("`{}`: {e}", object.key)))
            }
            FileFormat::Parquet => self.load_parquet(object, max_rows, max_bytes, into),
        }
    }

    fn text(&self, object: &Object, max_bytes: u64) -> Result<String, SourceError> {
        if self.columns.is_some() {
            return Err(self.misconfigured(format!(
                "`columns` names what a Parquet object reads, and `{}` is CSV, which is parsed \
                 whole",
                object.key
            )));
        }
        self.fits(object, max_bytes)?;
        String::from_utf8(self.get(object, None)?).map_err(|_| {
            self.unreadable(format!(
                "`{}` is not UTF-8 text; a CSV object is read as text",
                object.key
            ))
        })
    }

    fn fits(&self, object: &Object, max_bytes: u64) -> Result<(), SourceError> {
        if object.size > max_bytes {
            return Err(self.unreadable(format!(
                "`{}` is {} bytes, over the {max_bytes} bytes this source may read of it",
                object.key, object.size
            )));
        }
        Ok(())
    }

    /// One object's columns and their types, at no more cost than loading it.
    fn object_schema(
        &self,
        object: &Object,
        format: FileFormat,
    ) -> Result<Vec<(String, ColumnType)>, SourceError> {
        match format {
            FileFormat::Csv => {
                let text = self.text(object, self.max_bytes)?;
                let columns = csv::parse_columns_with(&text, &self.csv)
                    .map_err(|e| self.unreadable(format!("`{}`: {e}", object.key)))?;
                Ok(columns
                    .iter()
                    .map(|c| (c.name.clone(), c.data.column_type()))
                    .collect())
            }
            FileFormat::Parquet => self.parquet_schema(object),
        }
    }
}

#[cfg(feature = "parquet")]
impl BucketSource {
    fn limits(&self, max_rows: u64, max_bytes: u64) -> crate::parquet::Limits {
        crate::parquet::Limits {
            max_rows,
            max_bytes,
        }
    }

    fn load_parquet(
        &self,
        object: &Object,
        max_rows: u64,
        max_bytes: u64,
        into: Box<dyn FrameBuilder>,
    ) -> Result<Arc<dyn Frame>, SourceError> {
        let limits = self.limits(max_rows, max_bytes);
        match self.ranged(object) {
            None => {
                self.fits(object, max_bytes)?;
                let body = bytes::Bytes::from(self.get(object, None)?);
                crate::parquet::load_bytes(body, limits, self.parquet_read(), into)
                    .map_err(|e| self.parquet_error(object, e))
            }
            Some(columns) => {
                self.pinned(object)?;
                let remote = Remote::new(self, object, max_bytes);
                crate::parquet::load_ranges(&remote, object.size, limits, columns, into).map_err(
                    |e| {
                        remote
                            .failure()
                            .unwrap_or_else(|| self.parquet_error(object, e))
                    },
                )
            }
        }
    }

    fn parquet_schema(&self, object: &Object) -> Result<Vec<(String, ColumnType)>, SourceError> {
        let limits = self.limits(self.max_rows, self.max_bytes);
        match self.ranged(object) {
            None => {
                self.fits(object, self.max_bytes)?;
                let body = bytes::Bytes::from(self.get(object, None)?);
                crate::parquet::schema_bytes(&body, limits, self.parquet_read())
                    .map_err(|e| self.parquet_error(object, e))
            }
            Some(columns) => {
                self.pinned(object)?;
                let remote = Remote::new(self, object, self.max_bytes);
                crate::parquet::schema_ranges(&remote, object.size, limits, columns).map_err(|e| {
                    remote
                        .failure()
                        .unwrap_or_else(|| self.parquet_error(object, e))
                })
            }
        }
    }

    /// A ranged read is many requests, and each must read the same version of the object: by
    /// its ETag, which a store that sends none cannot give.
    fn pinned(&self, object: &Object) -> Result<(), SourceError> {
        if object.etag.is_empty() {
            return Err(self.unreadable(format!(
                "the store gave `{}` no ETag, so its ranges cannot be pinned to one version of \
                 it; read it without `columns`",
                object.key
            )));
        }
        Ok(())
    }

    fn parquet_error(&self, object: &Object, e: crate::parquet::ParquetError) -> SourceError {
        match e {
            crate::parquet::ParquetError::Io(e) => {
                self.unreachable(format!("`{}`: {e}", object.key))
            }
            other => self.unreadable(format!("`{}`: {other}", object.key)),
        }
    }
}

#[cfg(not(feature = "parquet"))]
impl BucketSource {
    fn load_parquet(
        &self,
        _object: &Object,
        _max_rows: u64,
        _max_bytes: u64,
        _into: Box<dyn FrameBuilder>,
    ) -> Result<Arc<dyn Frame>, SourceError> {
        Err(self.misconfigured(
            FileFormat::Parquet
                .not_compiled_reason()
                .unwrap_or_default(),
        ))
    }

    fn parquet_schema(&self, _object: &Object) -> Result<Vec<(String, ColumnType)>, SourceError> {
        Err(self.misconfigured(
            FileFormat::Parquet
                .not_compiled_reason()
                .unwrap_or_default(),
        ))
    }
}

/// An object read by ranges: what the Parquet reader reads a footer and chunks from. A request
/// that fails keeps its [`SourceError`] here, so a store that went away is reported as
/// unreachable — and retried — rather than as a file that is not Parquet.
#[cfg(feature = "parquet")]
struct Remote<'a> {
    source: &'a BucketSource,
    object: &'a Object,
    failed: Mutex<Option<SourceError>>,
    /// The most of the object's end read with its footer's length: [`TAIL`], or the footer's
    /// own share of the byte limit when that is less.
    tail_len: u64,
    /// The object's last bytes, read once: a footer's length and the footer itself are two reads
    /// a few bytes apart at the end, which one request answers.
    tail: Mutex<Option<(u64, bytes::Bytes)>>,
}

/// The most bytes between two ranges of an object worth reading through rather than asking for
/// each apart: a request is a round trip, and a megabyte of bytes costs a store less than one.
#[cfg(feature = "parquet")]
const COALESCE_GAP: u64 = 1024 * 1024;

/// How much of an object's end is read when its footer is: enough for most footers whole.
#[cfg(feature = "parquet")]
const TAIL: u64 = 64 * 1024;

#[cfg(feature = "parquet")]
impl<'a> Remote<'a> {
    /// `object` read under `max_bytes`, what this one object may still read and hold.
    fn new(source: &'a BucketSource, object: &'a Object, max_bytes: u64) -> Remote<'a> {
        Remote {
            source,
            object,
            failed: Mutex::new(None),
            tail_len: TAIL.min(max_bytes / crate::parquet::FOOTER_SHARE),
            tail: Mutex::new(None),
        }
    }

    fn failure(&self) -> Option<SourceError> {
        self.failed.lock().ok().and_then(|mut f| f.take())
    }

    fn fetch(&self, start: u64, len: usize) -> Result<bytes::Bytes, String> {
        if len == 0 {
            return Ok(bytes::Bytes::new());
        }
        let end = start.saturating_add(len as u64);
        if let Ok(tail) = self.tail.lock() {
            if let Some((at, bytes)) = tail.as_ref() {
                if start >= *at && end <= at + bytes.len() as u64 {
                    let from = (start - at) as usize;
                    return Ok(bytes.slice(from..from + len));
                }
            }
        }
        // A read that ends where the object does is the footer's length: read the end the
        // footer itself is in, once — when as much of it as the limit allows covers the read.
        let at = self.object.size.saturating_sub(self.tail_len);
        if end == self.object.size && start >= at {
            let tail = self.request(at, (self.object.size - at) as usize)?;
            let from = (start - at) as usize;
            let out = tail.slice(from..from + len);
            if let Ok(mut cached) = self.tail.lock() {
                *cached = Some((at, tail));
            }
            return Ok(out);
        }
        self.request(start, len)
    }

    fn request(&self, start: u64, len: usize) -> Result<bytes::Bytes, String> {
        match self.source.get(self.object, Some((start, len))) {
            Ok(bytes) => Ok(bytes::Bytes::from(bytes)),
            Err(e) => {
                let said = e.to_string();
                if let Ok(mut failed) = self.failed.lock() {
                    failed.get_or_insert(e);
                }
                Err(said)
            }
        }
    }
}

#[cfg(feature = "parquet")]
impl ::parquet::file::reader::Length for Remote<'_> {
    fn len(&self) -> u64 {
        self.object.size
    }
}

#[cfg(feature = "parquet")]
impl ::parquet::file::reader::ChunkReader for Remote<'_> {
    type T = bytes::buf::Reader<bytes::Bytes>;

    fn get_read(&self, start: u64) -> ::parquet::errors::Result<Self::T> {
        Err(::parquet::errors::ParquetError::General(format!(
            "an object is read by ranges, not as a stream from offset {start}"
        )))
    }

    fn get_bytes(&self, start: u64, length: usize) -> ::parquet::errors::Result<bytes::Bytes> {
        self.fetch(start, length)
            .map_err(::parquet::errors::ParquetError::General)
    }
}

#[cfg(feature = "parquet")]
impl crate::parquet::Ranges for Remote<'_> {
    fn read_range(&self, start: u64, len: usize) -> std::io::Result<bytes::Bytes> {
        self.fetch(start, len).map_err(std::io::Error::other)
    }

    fn gap(&self) -> u64 {
        COALESCE_GAP
    }

    fn tail(&self) -> u64 {
        self.tail
            .lock()
            .ok()
            .and_then(|t| t.as_ref().map(|(_, bytes)| bytes.len() as u64))
            .unwrap_or(0)
    }
}

// ---------------------------------------------------------------------------
// `all`: several objects, one frame
// ---------------------------------------------------------------------------

/// The frame `all` builds: the caller's builder, filled by each object in turn.
struct Concat {
    inner: Box<dyn FrameBuilder>,
    /// The first object's columns, which every later one must have.
    schema: Vec<(String, ColumnType)>,
    first: String,
    /// The first difference found, which refuses the source.
    mismatch: Option<String>,
    /// Rows pushed so far: values pushed into the first column.
    rows: u64,
    /// What the frame holds so far, counted as the reader counts it under [`Part::layout`]:
    /// a number's slot, a boolean's, a text's and its bytes.
    held: u64,
    /// Those slots' sizes, from the caller's builder's layout.
    slots: (u64, u64, u64),
}

/// One object's view of [`Concat`]: the first object begins the columns, every later one is
/// checked against them, column for column, and pushes into the same ones.
struct Part {
    shared: Rc<RefCell<Concat>>,
    key: String,
    first: bool,
    begun: usize,
}

impl Part {
    fn differs(&self, concat: &mut Concat, why: String) {
        concat.mismatch.get_or_insert_with(|| {
            format!(
                "`select = \"all\"` reads objects of one shape, and `{}` {why} where `{}` has \
                 the source's columns",
                self.key, concat.first
            )
        });
    }
}

impl FrameBuilder for Part {
    fn begin_column(&mut self, name: &str, ty: ColumnType, hint: ColumnHint) -> usize {
        let i = self.begun;
        self.begun += 1;
        let shared = Rc::clone(&self.shared);
        let mut concat = shared.borrow_mut();
        if self.first {
            concat.schema.push((name.to_string(), ty));
            // Sized for the rows this object has: later objects grow the buffers. Text is
            // never hinted to be a dictionary, because the next object's values are not known.
            return concat.inner.begin_column(
                name,
                ty,
                ColumnHint {
                    rows: hint.rows,
                    ..ColumnHint::default()
                },
            );
        }
        match concat.schema.get(i).cloned() {
            Some((n, t)) if n == name && t == ty => {}
            Some((n, t)) if n == name => self.differs(
                &mut concat,
                format!("has column `{name}` as {ty:?}, not {t:?},"),
            ),
            Some((n, _)) => self.differs(
                &mut concat,
                format!("has column `{name}` where the source has `{n}`"),
            ),
            None => self.differs(&mut concat, format!("has an extra column `{name}`")),
        }
        i
    }

    fn push_int(&mut self, col: usize, v: Option<i64>) {
        let mut concat = self.shared.borrow_mut();
        if concat.mismatch.is_none() {
            concat.rows += u64::from(col == 0);
            concat.held = concat.held.saturating_add(concat.slots.0);
            concat.inner.push_int(col, v);
        }
    }

    fn push_float(&mut self, col: usize, v: Option<f64>) {
        let mut concat = self.shared.borrow_mut();
        if concat.mismatch.is_none() {
            concat.rows += u64::from(col == 0);
            concat.held = concat.held.saturating_add(concat.slots.0);
            concat.inner.push_float(col, v);
        }
    }

    fn push_bool(&mut self, col: usize, v: Option<bool>) {
        let mut concat = self.shared.borrow_mut();
        if concat.mismatch.is_none() {
            concat.rows += u64::from(col == 0);
            concat.held = concat.held.saturating_add(concat.slots.1);
            concat.inner.push_bool(col, v);
        }
    }

    fn push_text(&mut self, col: usize, v: Option<&str>) {
        let mut concat = self.shared.borrow_mut();
        if concat.mismatch.is_none() {
            concat.rows += u64::from(col == 0);
            let cost = concat.slots.2 + v.map_or(0, |v| v.len() as u64);
            concat.held = concat.held.saturating_add(cost);
            concat.inner.push_text(col, v);
        }
    }

    /// The object is done: a later one that stopped short of the source's columns is a
    /// mismatch too. The frame is [`Concat`]'s, finished once every object is in.
    fn finish(self: Box<Self>) -> Arc<dyn Frame> {
        let shared = Rc::clone(&self.shared);
        let mut concat = shared.borrow_mut();
        if !self.first && self.begun < concat.schema.len() {
            let missing = concat.schema[self.begun].0.clone();
            self.differs(&mut concat, format!("has no column `{missing}`"));
        }
        Box::new(TableBuilder::new()).finish()
    }

    /// Counted as plain text whatever the backend: whether the frame keeps a column as a
    /// dictionary was decided from the first object, and a later one must not be counted as
    /// if it shared that dictionary.
    fn layout(&self) -> Layout {
        match self.shared.borrow().inner.layout() {
            Layout::Columnar => Layout::PerCell {
                number: 8,
                boolean: 1,
                text: 4,
            },
            per_cell => per_cell,
        }
    }
}

impl BucketSource {
    /// Every object selected, into one frame. The byte limit is a running budget: each object may
    /// read and hold what the objects before it have not — counted as the reader counts it, a
    /// slot a value and a text's bytes — so a small object beside a large one is never starved,
    /// and the frame stays within the limit however they split it. Rows are counted down the
    /// same way.
    fn load_all(
        &self,
        objects: &[Object],
        into: Box<dyn FrameBuilder>,
    ) -> Result<Arc<dyn Frame>, SourceError> {
        let formats = objects
            .iter()
            .map(|o| self.format_of(o))
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(i) = formats.iter().position(|f| *f != formats[0]) {
            return Err(self.unreadable(format!(
                "`{}` is {} where `{}` is {}; `select = \"all\"` reads objects of one format",
                objects[i].key, formats[i], objects[0].key, formats[0]
            )));
        }
        // Refused up front only for what is fetched whole: an object read by ranges costs its
        // footer and chunks, which the running budget below holds it to, never its size.
        let whole: Vec<&Object> = objects
            .iter()
            .filter(|o| formats[0] != FileFormat::Parquet || self.ranged(o).is_none())
            .collect();
        let total: u64 = whole.iter().map(|o| o.size).fold(0, u64::saturating_add);
        if total > self.max_bytes {
            return Err(self.unreadable(format!(
                "the {} objects selected that are read whole are {total} bytes, over this \
                 source's limit of {} bytes",
                whole.len(),
                self.max_bytes
            )));
        }
        let slots = match into.layout() {
            Layout::Columnar => (8, 1, 4),
            Layout::PerCell {
                number,
                boolean,
                text,
            } => (number as u64, boolean as u64, text as u64),
        };
        let shared = Rc::new(RefCell::new(Concat {
            inner: into,
            schema: Vec::new(),
            first: objects[0].key.clone(),
            mismatch: None,
            rows: 0,
            held: 0,
            slots,
        }));
        let mut rows_left = self.max_rows;
        for (k, object) in objects.iter().enumerate() {
            let budget = self.max_bytes.saturating_sub(shared.borrow().held);
            if budget == 0 {
                return Err(self.unreadable(format!(
                    "the objects before `{}` fill this source's limit of {} bytes",
                    object.key, self.max_bytes
                )));
            }
            let part = Box::new(Part {
                shared: Rc::clone(&shared),
                key: object.key.clone(),
                first: k == 0,
                begun: 0,
            });
            let frame = self.load_object(object, formats[k], rows_left.max(1), budget, part)?;
            drop(frame);
            if let Some(why) = shared.borrow_mut().mismatch.take() {
                return Err(self.unreadable(why));
            }
            // Rows bound a Parquet source, as for a file; a CSV is read whole.
            let rows = shared.borrow().rows;
            if formats[0] == FileFormat::Parquet && rows > self.max_rows {
                return Err(self.unreadable(format!(
                    "the objects selected hold more than this source's limit of {} rows",
                    self.max_rows
                )));
            }
            rows_left = self.max_rows.saturating_sub(rows);
        }
        let concat = Rc::try_unwrap(shared)
            .map_err(|_| self.unreadable("an object's reader kept hold of the frame"))?
            .into_inner();
        let frame = concat.inner.finish();
        if frame.memory_size() as u64 > self.max_bytes {
            return Err(self.unreadable(format!(
                "the objects selected hold {} bytes together, over this source's limit of {} \
                 bytes",
                frame.memory_size(),
                self.max_bytes
            )));
        }
        Ok(frame)
    }
}

// ---------------------------------------------------------------------------
// The source
// ---------------------------------------------------------------------------

impl Source for BucketSource {
    /// `bucket s3://name/prefix`, and the endpoint when it is not AWS's — never a credential,
    /// which is never in this struct to render.
    fn describe(&self) -> String {
        match &self.endpoint {
            Some(endpoint) => format!(
                "bucket s3://{}/{} at {}",
                self.bucket,
                self.prefix,
                redact(endpoint)
            ),
            None => format!("bucket s3://{}/{}", self.bucket, self.prefix),
        }
    }

    fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
        let selection = self.selection()?;
        let mut schema: Option<(Vec<(String, ColumnType)>, &str)> = None;
        for object in &selection.objects {
            let format = self.format_of(object)?;
            let this = self.object_schema(object, format)?;
            match &schema {
                None => schema = Some((this, &object.key)),
                Some((first, key)) if *first != this => {
                    let which = first
                        .iter()
                        .zip(&this)
                        .find(|(a, b)| a != b)
                        .map(|(a, _)| a.0.clone())
                        .or_else(|| first.get(this.len()).map(|c| c.0.clone()))
                        .or_else(|| this.get(first.len()).map(|c| c.0.clone()))
                        .unwrap_or_default();
                    return Err(self.unreadable(format!(
                        "`select = \"all\"` reads objects of one shape, and `{}` differs from \
                         `{key}` at column `{which}`",
                        object.key
                    )));
                }
                Some(_) => {}
            }
        }
        Ok(schema.map(|(s, _)| s).unwrap_or_default())
    }

    fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
        let selection = self.selection()?;
        match selection.objects.as_slice() {
            [one] => {
                let format = self.format_of(one)?;
                self.load_object(one, format, self.max_rows, self.max_bytes, into)
            }
            objects => self.load_all(objects, into),
        }
    }

    /// The digest of the selected listing. One list call (one `HEAD` for `key`); no object
    /// bytes.
    fn version(&self) -> Result<Version, SourceError> {
        let selection = self.selection()?;
        // An object with neither an ETag nor a time — a store whose `HEAD` sends neither — has
        // told us nothing a same-length rewrite would move: reload every time, as `HttpSource`
        // does, rather than report an equal version over data that changed.
        if selection
            .objects
            .iter()
            .chain(&selection.marker)
            .any(|o| o.etag.is_empty() && o.last_modified.is_empty())
        {
            return Ok(Version::unknowable());
        }
        let mut parts: Vec<VersionPart<'_>> =
            vec![VersionPart::Num(selection.objects.len() as u64)];
        for o in selection.objects.iter().chain(&selection.marker) {
            parts.push(VersionPart::Text(&o.key));
            parts.push(VersionPart::Text(&o.etag));
            parts.push(VersionPart::Num(o.size));
            parts.push(VersionPart::Text(&o.last_modified));
        }
        Ok(Version::of(b'b', &parts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listing_time_and_a_head_time_compare_as_instants() {
        let at = |t: &str| instant(t).unwrap();
        // Within one second, a listing's fractions order it…
        assert!(at("2026-11-14T06:12:00.100Z").older_than(&at("2026-11-14T06:12:00.900Z")));
        assert!(!at("2026-11-14T06:12:00.900Z").older_than(&at("2026-11-14T06:12:00.100Z")));
        assert!(at("2026-11-14T06:12:00.000Z").older_than(&at("2026-11-14T06:12:00.000001Z")));
        assert!(at("2026-11-14T06:12:00.1Z").key() > at("2026-11-14T06:12:00.09Z").key());
        // …and a HEAD's date, which has none, is older only by a whole second.
        let head = at("Sat, 14 Nov 2026 06:12:00 GMT");
        assert!(!head.older_than(&at("2026-11-14T06:12:00.900Z")));
        assert!(head.older_than(&at("2026-11-14T06:12:01.000Z")));
        assert!(at("Sat, 14 Nov 2026 06:11:59 GMT").older_than(&at("2026-11-14T06:12:00.000Z")));
        assert_eq!(at("2026-11-14T06:12:00Z").nanos, Some(0));
        assert_eq!(instant(""), None);
        assert_eq!(instant("yesterday"), None);
    }

    #[test]
    fn a_rejected_uri_is_described_without_its_credentials() {
        for uri in [
            "https://user:hunter2@host/data",
            "s3://user:hunter2@lake/data",
        ] {
            let err = BucketSource::new(uri).unwrap_err();
            let shown = format!("{err} {}", err.source_name());
            assert!(!shown.contains("hunter2"), "{shown}");
        }
    }

    #[test]
    fn globs_as_a_shell_does() {
        assert!(glob("*.parquet", "part-00000.parquet"));
        assert!(!glob("*.parquet", "part-00000.parquet.crc"));
        assert!(glob("part-?????.csv", "part-00001.csv"));
        assert!(!glob("part-?????.csv", "part-001.csv"));
        assert!(glob("*", ""));
        assert!(glob("a*b*c", "aXXbYYc"));
        assert!(!glob("a*b*c", "aXXbYY"));
        assert!(glob("*_*", "dt_2026"));
    }

    #[test]
    fn a_uri_names_a_bucket_and_a_prefix() {
        let s = BucketSource::new("s3://acme-lake/marts/orders/").unwrap();
        assert_eq!((s.bucket(), s.prefix()), ("acme-lake", "marts/orders/"));
        assert_eq!(s.directory(), "marts/orders/");
        assert_eq!(s.describe(), "bucket s3://acme-lake/marts/orders/");
        let whole = BucketSource::new("s3://acme-lake").unwrap();
        assert_eq!(whole.prefix(), "");
        for bad in [
            "https://acme-lake/x",
            "s3://Acme/x",
            "s3://ab/x",
            "s3://-lake/x",
        ] {
            assert!(BucketSource::new(bad).is_err(), "{bad}");
        }
        assert!(BucketSource::new("s3://acme-lake/marts/")
            .unwrap()
            .with_select(Select::Key)
            .is_err());
    }

    #[test]
    fn hidden_names_are_not_read_unless_matched() {
        let s = BucketSource::new("s3://acme-lake/m/").unwrap();
        assert!(s.matches("m/dt=1/part-0.parquet"));
        assert!(!s.matches("m/_SUCCESS"));
        assert!(!s.matches("m/.part-0.parquet.crc"));
        assert!(!s.matches("m/dir/"));
        let s = s.with_match("_*");
        assert!(s.matches("m/_SUCCESS"));
        assert!(!s.clone().with_match("*").matches("m/dir/"));
    }

    #[test]
    fn a_dotted_bucket_is_addressed_by_path() {
        let s = BucketSource::new("s3://acme.lake/m/")
            .unwrap()
            .with_region("eu-west-1");
        assert_eq!(
            s.address("m/a.csv"),
            (
                "https://s3.eu-west-1.amazonaws.com".to_string(),
                "s3.eu-west-1.amazonaws.com".to_string(),
                "/acme.lake/m/a.csv".to_string()
            )
        );
        let s = BucketSource::new("s3://acme-lake/m/").unwrap();
        assert_eq!(s.address("m/a b.csv").2, "/m/a%20b.csv");
        assert_eq!(s.address("").2, "/");
    }

    #[test]
    fn credentials_never_travel_in_clear_to_another_machine() {
        let creds = CredentialsEnv {
            access_key: "A".into(),
            secret_key: "S".into(),
            session_token: None,
        };
        let s = BucketSource::new("s3://acme-lake/m/").unwrap();
        assert!(s
            .clone()
            .with_endpoint("http://minio.internal:9000")
            .unwrap()
            .with_credentials_env(creds.clone())
            .is_err());
        assert!(s
            .clone()
            .with_credentials_env(creds.clone())
            .unwrap()
            .with_endpoint("http://127.0.0.1:9000")
            .is_ok());
        assert!(s.clone().with_endpoint("https://u:p@host").is_err());
        assert!(s.with_endpoint("https://host/path").is_err());
    }
}
