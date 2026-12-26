//! A bucket prefix: the objects under a prefix of an S3-compatible store, read as one source
//! (USER-JOURNEY §3, **B5**).
//!
//! A prefix is many objects and a source is one frame, so a source says which: `newest` — the
//! single newest object matching `match`, the default; `all` — every one, concatenated in key
//! order, all of one format; `key` — one exact key. `ready` names a marker (`_SUCCESS`) that
//! must be present and no older than what is selected, so a poll that lands in the middle of a
//! publish waits for the next one rather than reading half of it — when the publisher keeps
//! the marker's side of the bargain: it removes the marker before it changes the prefix and
//! writes it after the objects. A publisher that deletes objects and leaves the marker in
//! place leaves a marker newer than what remains, and the listing is taken as whole.
//!
//! # How it versions itself
//!
//! By the **digest of the selected listing**: key, ETag, size and modification time of each
//! object selected, and of the marker. One `ListObjectsV2` (or one `HEAD`, for `key`) and no
//! object bytes, so a poll over a mart that publishes daily moves its bytes once a day. The load
//! that follows a version reads the listing the version was taken from rather than asking for
//! another, so a tick that finds a change lists the prefix once too.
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
//! Under `all`, objects are fetched up to eight at a time and the bytes read are held for the
//! next load: one new object under a prefix of many is one `GET`. They are the objects' own
//! bytes, at most `max_bytes` of them beside the frame, found only under the key, ETag and size
//! the listing gives now, and dropped once a load does not use them. An object with no ETag is
//! never held. `newest` and `key` hold nothing: when what they read moves, all of it has.
//!
//! Every error's reason is capped and kept to one line (the crate's `text` module): a key, a
//! listing and a store's error message are the store's own text.
//!
//! Requests are signed with SigV4 when the source names its credentials' environment
//! variables, read for each request and never kept, or takes the credentials of where the
//! process runs ([`BucketSource::with_ambient_credentials`]); with neither they are sent
//! unsigned, for a public bucket. `describe` renders the bucket and prefix, and never a
//! credential.
//!
//! The requests themselves are [`client`]'s, which can write as well. A source never does.

mod cache;
pub mod client;
mod credentials;
mod kept;
mod listing;
mod partitions;
mod prefetch;
mod service;
mod shared_key;
mod sigv4;
mod tokens;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
#[cfg(feature = "parquet")]
use std::sync::Mutex;
use std::time::Duration;

use dagpane_core::frame::{Frame, FrameBuilder};
use dagpane_core::ColumnType;

use self::cache::Cache;
use self::client::BucketClient;
pub use self::client::{CredentialsEnv, DEFAULT_TIMEOUT, MAX_LISTED};
use self::listing::Object;
use self::partitions::Tally;
use crate::csv::CsvDialect;
use crate::decode::TextError;
use crate::file::FileFormat;
use crate::read::{Part as TextPart, TextRead};
use crate::several::{self, Several};
use crate::version::{Version, VersionPart};
use crate::{Source, SourceError};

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

/// The objects under a prefix of an S3-compatible bucket, read as one source.
#[derive(Clone, Debug)]
pub struct BucketSource {
    /// The bucket, how it is reached, and the key prefix: for [`Select::Key`], the whole key.
    client: BucketClient,
    select: Select,
    pattern: Option<String>,
    ready: Option<String>,
    /// Under [`Select::All`], how many of the newest objects are read; all of them for `None`.
    last: Option<usize>,
    format: Option<FileFormat>,
    max_rows: u64,
    max_bytes: u64,
    columns: Option<Vec<String>>,
    /// Columns a Parquet object reads when `columns` names none: a text object is read whole and
    /// ignores them, and an object with no ETag to pin ranges to is read whole and decodes only
    /// them.
    parquet_columns: Option<Vec<String>>,
    /// The `key=value` directories of a key that are columns too. Neither list above has them.
    partitions: Vec<String>,
    /// What a text object is told beyond its text, and the limits somebody named.
    read: TextRead,
    /// What one call leaves for the next. Clones share it, because they read the same objects;
    /// a setting that changes which, or from where, starts an empty one.
    cache: Arc<Cache>,
}

impl BucketSource {
    /// The objects under `uri`, `s3://bucket/prefix/`: the newest of them, by default.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a URI that is not `s3://` and a bucket name.
    pub fn new(uri: &str) -> Result<BucketSource, SourceError> {
        Ok(BucketSource {
            client: BucketClient::new(uri)?,
            select: Select::Newest,
            pattern: None,
            ready: None,
            last: None,
            format: None,
            max_rows: crate::DEFAULT_MAX_ROWS,
            max_bytes: crate::DEFAULT_MAX_BYTES,
            columns: None,
            parquet_columns: None,
            partitions: Vec::new(),
            read: TextRead::default(),
            cache: Arc::default(),
        })
    }

    /// This source once a setting changed what it reads or where from: what it remembered was
    /// of another source.
    fn afresh(mut self) -> BucketSource {
        self.cache = Arc::default();
        self
    }

    /// Which objects to read.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for `key` with a URI that ends in `/`, which names a
    /// prefix and not an object.
    pub fn with_select(mut self, select: Select) -> Result<BucketSource, SourceError> {
        if select == Select::Key && (self.prefix().is_empty() || self.prefix().ends_with('/')) {
            return Err(self.misconfigured(
                "`select = \"key\"` reads the one object the URI names, and this URI names a \
                 prefix"
                    .to_string(),
            ));
        }
        self.select = select;
        self.last = None;
        Ok(self.afresh())
    }

    /// Of [`Select::All`]'s objects read only the `last` newest — newest as [`Select::Newest`]
    /// has it — still in key order: a window over a prefix that only grows. Set after
    /// [`BucketSource::with_select`].
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for none, and for a source that does not read them all.
    pub fn with_last(mut self, last: usize) -> Result<BucketSource, SourceError> {
        if self.select != Select::All {
            return Err(self.misconfigured(
                "`last` keeps the newest of the objects `select = \"all\"` reads, and this \
                 source reads one object; set `select = \"all\"`, or leave `last` out"
                    .to_string(),
            ));
        }
        if last == 0 {
            return Err(self.misconfigured(
                "`last = 0` would read nothing; leave it out to read every object".to_string(),
            ));
        }
        self.last = Some(last);
        Ok(self.afresh())
    }

    /// Read only objects whose name — the last part of the key — matches `pattern`: `*` any
    /// run of characters, `?` any one. Without a pattern, every object is read whose name does not
    /// start with `_` or `.`, the convention that hides `_SUCCESS` and `.crc` files.
    ///
    /// Either way nothing is read from a directory beneath the prefix that the same convention
    /// hides, such as the `_temporary/` of a write under way: a prefix that names such a directory
    /// is how to read one.
    pub fn with_match(mut self, pattern: impl Into<String>) -> BucketSource {
        self.pattern = Some(pattern.into());
        self.afresh()
    }

    /// Take a listing as a version only when this marker, under the prefix, is present and no
    /// older than every object selected.
    pub fn with_ready(mut self, marker: impl Into<String>) -> BucketSource {
        self.ready = Some(marker.into());
        self.afresh()
    }

    /// The store's region, for signing and for AWS's own endpoint. `us-east-1` by default.
    pub fn with_region(mut self, region: impl Into<String>) -> BucketSource {
        self.client = self.client.with_region(region);
        self.afresh()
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
        self.client = self.client.with_endpoint(endpoint)?;
        Ok(self.afresh())
    }

    /// The source's format, rather than each object's extension.
    pub fn with_format(mut self, format: FileFormat) -> BucketSource {
        self.format = Some(format);
        self
    }

    /// Hold the source to these limits: [`BucketSource::with_max_rows`] and
    /// [`BucketSource::with_max_bytes`].
    pub fn with_limits(self, max_rows: u64, max_bytes: u64) -> BucketSource {
        self.with_max_rows(max_rows).with_max_bytes(max_bytes)
    }

    /// Refuse more rows than this across every object. Without it the limit is
    /// [`crate::DEFAULT_MAX_ROWS`], except for CSV that is not compressed, which only its bytes
    /// bound.
    pub fn with_max_rows(mut self, max_rows: u64) -> BucketSource {
        self.max_rows = max_rows;
        self.read.max_rows = Some(max_rows);
        self
    }

    /// Refuse more bytes than this, read and held, across every object: of text, once it is
    /// decompressed. Without it the limit is [`crate::DEFAULT_MAX_BYTES`].
    pub fn with_max_bytes(mut self, max_bytes: u64) -> BucketSource {
        self.max_bytes = max_bytes;
        self.read.max_bytes = Some(max_bytes);
        self.afresh()
    }

    /// Read only these columns of a Parquet object, as [`crate::FileSource::with_columns`]: by
    /// ranged `GET`s of its footer and their chunks. A text object is parsed whole, and refused
    /// when this names some of it.
    pub fn with_columns(mut self, columns: Vec<String>) -> BucketSource {
        self.columns = Some(columns);
        self.ask_files_for_their_own();
        self
    }

    /// Read only these columns of a Parquet object when [`BucketSource::with_columns`] names
    /// none — what a source's declared columns choose. Softer than `columns`: a text object is
    /// read whole rather than refused, and an object with no ETag to pin ranges to is fetched
    /// whole and decodes only these. When they are all [partitions](BucketSource::with_partitions),
    /// an object is read for how many rows it has and nothing else.
    pub fn with_parquet_columns(mut self, columns: Vec<String>) -> BucketSource {
        self.parquet_columns = Some(columns);
        self.ask_files_for_their_own();
        self
    }

    /// Read these columns of a text object as text whatever their values look like, as
    /// [`crate::FileSource::with_text_columns`]. A Parquet object ignores it.
    pub fn with_text_columns(mut self, names: impl IntoIterator<Item = String>) -> BucketSource {
        self.read.text.extend(names);
        self
    }

    /// The columns the objects are declared to have, as
    /// [`crate::FileSource::with_declared_columns`]: the shape of JSON objects with no rows
    /// between them.
    pub fn with_declared_columns(mut self, columns: Vec<(String, ColumnType)>) -> BucketSource {
        self.read.declared = columns;
        self
    }

    /// Where the rows are inside each JSON document, as [`crate::FileSource::with_records`]:
    /// `data.items`. With no format named, what an object is is known only once it is listed, and
    /// one that is not JSON is refused then.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a path that is not names with dots between, and where
    /// [`BucketSource::with_format`] has named a format that is not JSON.
    pub fn with_records(mut self, path: impl Into<String>) -> Result<BucketSource, SourceError> {
        self.read
            .set_records(path.into())
            .and_then(|()| self.format.map_or(Ok(()), |format| self.read.check(format)))
            .map_err(|e| e.of(self.describe()))?;
        Ok(self)
    }

    /// Read CSV objects written with something other than commas between their fields, or commas in
    /// their numbers, as [`crate::FileSource::with_dialect`]. Set after
    /// [`BucketSource::with_format`]; with no format named, objects that are not CSV are refused
    /// when they are listed, which is when what they are is known.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a format that is not CSV.
    pub fn with_dialect(mut self, dialect: CsvDialect) -> Result<BucketSource, SourceError> {
        self.read.dialect = dialect;
        self.format
            .map_or(Ok(()), |format| self.read.check(format))
            .map_err(|e| e.of(self.describe()))?;
        Ok(self)
    }

    /// The columns a Parquet object reads, when not all of them.
    fn parquet_read(&self) -> Option<&[String]> {
        self.columns.as_deref().or(self.parquet_columns.as_deref())
    }

    /// Whether a Parquet object has no column to give: all that are declared are partitions, which
    /// its key says. What is read of it is how many rows it has.
    fn only_partitions(&self) -> bool {
        !self.partitions.is_empty() && self.parquet_read().is_some_and(<[String]>::is_empty)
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
        self.client = self.client.with_timeout(timeout);
        self
    }

    /// Find the store's addresses through `resolver`, and connect only to what it returns, as
    /// [`crate::HttpSource::with_resolver`]. No proxy is used.
    pub fn with_resolver(mut self, resolver: Arc<dyn crate::network::Resolve>) -> BucketSource {
        self.client = self.client.with_resolver(resolver);
        self.afresh()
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
        self.client = self.client.with_credentials_env(credentials)?;
        Ok(self.afresh())
    }

    /// Sign every request with an Azure storage account's own key, as
    /// [`BucketClient::with_account_key_env`].
    ///
    /// # Errors
    ///
    /// As it.
    pub fn with_account_key_env(
        mut self,
        name: impl Into<String>,
    ) -> Result<BucketSource, SourceError> {
        self.client = self.client.with_account_key_env(name)?;
        Ok(self.afresh())
    }

    /// Whether this is a container of an Azure storage account.
    pub fn is_azure(&self) -> bool {
        self.client.is_azure()
    }

    /// Whether this is a bucket on S3, or on a store that speaks its protocol: one with a region.
    pub fn is_s3(&self) -> bool {
        self.client.is_s3()
    }

    /// Sign every request with the credentials of where this process runs, as
    /// [`BucketClient::with_ambient_credentials`] finds them. One lookup serves every source in the
    /// process.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for an endpoint of plain `http` to anything but this
    /// machine.
    pub fn with_ambient_credentials(mut self) -> Result<BucketSource, SourceError> {
        self.client = self.client.with_ambient_credentials()?;
        Ok(self.afresh())
    }

    /// The bucket's name.
    pub fn bucket(&self) -> &str {
        self.client.bucket()
    }

    /// The prefix, or the key for [`Select::Key`].
    pub fn prefix(&self) -> &str {
        self.client.prefix()
    }

    fn misconfigured(&self, reason: String) -> SourceError {
        self.client.misconfigured(reason)
    }

    fn unreachable(&self, reason: impl Into<String>) -> SourceError {
        self.client.unreachable(reason)
    }

    fn unreadable(&self, reason: impl Into<String>) -> SourceError {
        self.client.unreadable(reason)
    }

    /// Whether `object`'s bytes are held for the next load: when it is one of many, and its ETag
    /// can say that the next listing names the same bytes.
    fn keeps(&self, object: &Object) -> bool {
        self.select == Select::All && !object.etag.is_empty()
    }

    /// `object`'s bytes — all of them, or `len` at `start` — as the listing described it, from
    /// the cache when they are held there.
    #[cfg(feature = "parquet")]
    fn get(&self, object: &Object, range: Option<(u64, usize)>) -> Result<Vec<u8>, SourceError> {
        if !self.keeps(object) {
            return self.fetch(object, range);
        }
        let (start, len) = prefetch::span(object, range);
        if let Some(bytes) = self.cache.find(object, start, len) {
            return Ok(bytes);
        }
        let bytes = self.fetch(object, range)?;
        self.cache
            .keep(object, start, bytes.clone(), self.max_bytes);
        Ok(bytes)
    }

    /// All of `object`'s bytes, shared with the cache when they are held there.
    fn whole(&self, object: &Object) -> Result<Arc<Vec<u8>>, SourceError> {
        if !self.keeps(object) {
            return self.fetch(object, None).map(Arc::new);
        }
        if let Some(bytes) = self.cache.whole(object) {
            return Ok(bytes);
        }
        let bytes = Arc::new(self.fetch(object, None)?);
        self.cache
            .keep(object, 0, Arc::clone(&bytes), self.max_bytes);
        Ok(bytes)
    }

    /// The same, from the store: `If-Match` its ETag, so a replaced object is refused rather
    /// than read across.
    fn fetch(&self, object: &Object, range: Option<(u64, usize)>) -> Result<Vec<u8>, SourceError> {
        let etag = Some(object.etag.as_str()).filter(|etag| !etag.is_empty());
        let (_, want) = prefetch::span(object, range);
        let mut bytes = self.client.get(&object.key, etag, range, want)?.bytes;
        bytes.shrink_to_fit();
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
    /// How many requests listed them, each as of its own moment.
    pages: usize,
    /// What each partition named reads as over every object that matched, chosen or not: see
    /// [`BucketSource::partitions_of`].
    partition_types: Vec<ColumnType>,
}

impl BucketSource {
    /// The key prefix's directory: where `ready` is looked for.
    fn directory(&self) -> &str {
        match self.prefix().rfind('/') {
            Some(i) => &self.prefix()[..=i],
            None => "",
        }
    }

    fn matches(&self, key: &str) -> bool {
        let name = key.rsplit('/').next().unwrap_or(key);
        // A key ending in `/` is a folder's placeholder, never data.
        !name.is_empty()
            && several::wanted(self.pattern.as_deref(), name)
            // Whatever the pattern: `*.parquet` is what an unfinished write's files are called
            // too, and reading them counts their rows twice once it finishes.
            && !self.in_hidden_directory(key)
    }

    /// Whether a directory of `key` beneath the prefix is hidden. One the prefix itself names, or
    /// begins to, is one somebody asked for.
    fn in_hidden_directory(&self, key: &str) -> bool {
        let below = key.strip_prefix(self.prefix()).unwrap_or(key);
        let below = match self.prefix() {
            whole if whole.is_empty() || whole.ends_with('/') => below,
            _ => below.split_once('/').map_or("", |(_, rest)| rest),
        };
        below.rsplit('/').skip(1).any(several::hidden)
    }

    fn selection(&self) -> Result<Selection, SourceError> {
        if self.select == Select::Key {
            let key = self.prefix();
            let object = self
                .client
                .head(key)?
                .ok_or_else(|| self.unreadable(format!("`{key}`: HTTP 404")))?;
            return Ok(Selection {
                partition_types: self.partition_types(std::slice::from_ref(&object)),
                objects: vec![object],
                marker: None,
                pages: 1,
            });
        }
        let (listed, pages) = self.client.list_pages(self.prefix())?;
        let marker_key = self
            .ready
            .as_ref()
            .map(|r| format!("{}{r}", self.directory()));
        // Under the listed prefix, the listing has the marker or it is not there. Outside it — a
        // prefix like `m/part-` puts the marker at `m/_SUCCESS` — it is asked for by `HEAD`.
        let marker = match &marker_key {
            None => None,
            Some(k) if k.starts_with(self.prefix()) => listed.iter().find(|o| &o.key == k).cloned(),
            Some(k) => self.client.head(k)?,
        };
        let tables = match self.select {
            Select::All => several::lake_tables(listed.iter().map(|o| o.key.as_str())),
            Select::Newest | Select::Key => BTreeMap::new(),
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
        for (table, format) in &tables {
            let first = chosen.partition_point(|o| o.key.as_str() < table.as_str());
            if chosen
                .get(first)
                .is_some_and(|o| o.key.starts_with(table.as_str()))
            {
                return Err(self.misconfigured(several::lake_refusal(
                    table,
                    format,
                    "the whole bucket",
                )));
            }
        }
        let partition_types = self.partition_types(&chosen);
        match (self.select, self.last) {
            (Select::Newest, _) => chosen = newest(chosen, 1),
            (_, Some(last)) => chosen = newest(chosen, last),
            _ => {}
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
            pages,
            partition_types,
        })
    }

    /// Refuse a listing of several pages when an object of it that may be held is no longer as it
    /// was listed. What moved between two pages is listed beside what took its place, and for
    /// bytes that are fetched `If-Match` finds that out; for bytes that are held nothing is asked
    /// of the store, so it is asked here, once for all of them.
    fn pages_agree(&self, selection: &Selection) -> Result<(), SourceError> {
        if selection.pages < 2 || !selection.objects.iter().any(|o| self.keeps(o)) {
            return Ok(());
        }
        let now = self.client.list(self.prefix())?;
        let now: HashMap<&str, &Object> = now.iter().map(|o| (o.key.as_str(), o)).collect();
        match selection
            .objects
            .iter()
            .find(|o| self.keeps(o) && now.get(o.key.as_str()) != Some(o))
        {
            None => Ok(()),
            Some(moved) => Err(self.unreachable(format!(
                "`{}` was replaced or deleted while the prefix was listed; the next refresh lists \
                 it again",
                moved.key
            ))),
        }
    }

    /// What one object is read as.
    fn format_of(&self, object: &Object) -> Result<FileFormat, SourceError> {
        let format = match self.format {
            Some(f) => f,
            None => FileFormat::of_extension(Path::new(&object.key)).ok_or_else(|| {
                self.misconfigured(format!(
                    "`{}` has none of the extensions {}; name the source's `format`",
                    object.key,
                    FileFormat::EXTENSIONS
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

/// The `n` newest of `objects`, in key order. The newest is the one the store dates last, and of
/// two dated alike the one whose key sorts last; one with no time that can be read is older than
/// any that has one.
fn newest(objects: Vec<Object>, n: usize) -> Vec<Object> {
    let mut dated: Vec<(Option<Instant>, Object)> = objects
        .into_iter()
        .map(|o| (instant(&o.last_modified), o))
        .collect();
    dated.sort_by(|(a_at, a), (b_at, b)| {
        let (a_at, b_at) = (a_at.as_ref(), b_at.as_ref());
        (b_at.map(Instant::key), &b.key).cmp(&(a_at.map(Instant::key), &a.key))
    });
    dated.truncate(n);
    let mut kept: Vec<Object> = dated.into_iter().map(|(_, o)| o).collect();
    kept.sort_by(|a, b| a.key.cmp(&b.key));
    kept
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
    let mut second = crate::calendar::http_date(t)?;
    second.truncate(19);
    Some(Instant {
        second,
        nanos: None,
    })
}

// ---------------------------------------------------------------------------
// Reading an object
// ---------------------------------------------------------------------------

impl BucketSource {
    /// What every object is read as, which is one format or a refusal.
    fn one_format(&self, objects: &[Object]) -> Result<FileFormat, SourceError> {
        let mut one: Option<(FileFormat, &Object)> = None;
        for object in objects {
            let format = self.format_of(object)?;
            match one {
                None => one = Some((format, object)),
                Some((first, _)) if first == format => {}
                Some((first, of)) => {
                    return Err(self.unreadable(format!(
                        "`{}` is {format} where `{}` is {first}; `select = \"all\"` reads objects \
                         of one format",
                        object.key, of.key
                    )))
                }
            }
        }
        let (format, first) =
            one.ok_or_else(|| self.unreadable("no object was selected".to_string()))?;
        self.read
            .check(format)
            .map_err(|e| self.text_error(e.within(&first.key)))?;
        Ok(format)
    }

    /// The bytes of every object of a text format, as they were fetched. They are held together,
    /// which the limit allows for, because deciding a column over all of them takes every one
    /// before the first can be kept; what they decompress to is not. What the cache holds is
    /// shared with it, not copied.
    fn texts(
        &self,
        objects: &[Object],
        format: FileFormat,
    ) -> Result<Vec<Arc<Vec<u8>>>, SourceError> {
        if self.columns.is_some() {
            return Err(self.misconfigured(format!(
                "`columns` names what a Parquet object reads, and `{}` is {format}, which is \
                 parsed whole",
                objects[0].key
            )));
        }
        self.whole_fits(objects)?;
        objects
            .iter()
            .map(|object| {
                self.fits(object, self.max_bytes)?;
                self.whole(object)
            })
            .collect()
    }

    /// Refuse objects read whole that are more bytes between them than the source may read,
    /// before any is fetched.
    fn whole_fits<'a>(
        &self,
        objects: impl IntoIterator<Item = &'a Object>,
    ) -> Result<(), SourceError> {
        let (count, total) = objects.into_iter().fold((0, 0u64), |(n, total), o| {
            (n + 1, total.saturating_add(o.size))
        });
        if count > 1 && total > self.max_bytes {
            return Err(self.unreadable(format!(
                "the {count} objects selected that are read whole are {total} bytes, over this \
                 source's limit of {} bytes",
                self.max_bytes
            )));
        }
        Ok(())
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

    fn text_error(&self, e: TextError) -> SourceError {
        match e {
            TextError::Unreadable(why) => self.unreadable(why),
            TextError::Misconfigured(why) => self.misconfigured(why),
        }
    }
}

/// `objects`, each with its bytes in `texts`, as the reader takes them.
fn parts<'a>(objects: &'a [Object], texts: &'a [Arc<Vec<u8>>]) -> Vec<TextPart<'a>> {
    objects
        .iter()
        .zip(texts)
        .map(|(object, bytes)| TextPart {
            file: Some(&object.key),
            name: Some(&object.key),
            bytes,
        })
        .collect()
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
                crate::parquet::refuse_columns(&body, object.size, limits, &self.partitions)
                    .and_then(|()| {
                        crate::parquet::load_bytes(body, limits, self.parquet_read(), into)
                    })
                    .map_err(|e| self.parquet_error(object, e))
            }
            Some(columns) => {
                self.pinned(object)?;
                let remote = Remote::new(self, object, max_bytes);
                crate::parquet::refuse_columns(&remote, object.size, limits, &self.partitions)
                    .and_then(|()| {
                        crate::parquet::load_ranges(&remote, object.size, limits, columns, into)
                    })
                    .map_err(|e| {
                        remote
                            .failure()
                            .unwrap_or_else(|| self.parquet_error(object, e))
                    })
            }
        }
    }

    /// How many rows `object` has, by its footer and nothing else in it.
    fn parquet_rows(&self, object: &Object) -> Result<u64, SourceError> {
        let limits = self.limits(self.max_rows, self.max_bytes);
        match self.ranged(object) {
            None => {
                self.fits(object, self.max_bytes)?;
                let body = bytes::Bytes::from(self.get(object, None)?);
                crate::parquet::refuse_columns(&body, object.size, limits, &self.partitions)
                    .and_then(|()| crate::parquet::count_rows(&body, object.size, limits))
                    .map_err(|e| self.parquet_error(object, e))
            }
            Some(_) => {
                let remote = Remote::new(self, object, self.max_bytes);
                crate::parquet::refuse_columns(&remote, object.size, limits, &self.partitions)
                    .and_then(|()| crate::parquet::count_rows(&remote, object.size, limits))
                    .map_err(|e| {
                        remote
                            .failure()
                            .unwrap_or_else(|| self.parquet_error(object, e))
                    })
            }
        }
    }

    fn parquet_schema(&self, object: &Object) -> Result<Vec<(String, ColumnType)>, SourceError> {
        if self.only_partitions() {
            return self.parquet_rows(object).map(|_| Vec::new());
        }
        let limits = self.limits(self.max_rows, self.max_bytes);
        match self.ranged(object) {
            None => {
                self.fits(object, self.max_bytes)?;
                let body = bytes::Bytes::from(self.get(object, None)?);
                crate::parquet::refuse_columns(&body, object.size, limits, &self.partitions)
                    .and_then(|()| crate::parquet::schema_bytes(&body, limits, self.parquet_read()))
                    .map_err(|e| self.parquet_error(object, e))
            }
            Some(columns) => {
                self.pinned(object)?;
                let remote = Remote::new(self, object, self.max_bytes);
                crate::parquet::refuse_columns(&remote, object.size, limits, &self.partitions)
                    .and_then(|()| {
                        crate::parquet::schema_ranges(&remote, object.size, limits, columns)
                    })
                    .map_err(|e| {
                        remote
                            .failure()
                            .unwrap_or_else(|| self.parquet_error(object, e))
                    })
            }
        }
    }

    /// The ranges a read of `object` by ranges asks for once it has the footer, which is asked
    /// for here. Nothing, when the footer refuses: the read is what says why.
    fn ranges_wanted(&self, object: &Object) -> Result<Vec<Option<(u64, usize)>>, SourceError> {
        let Some(columns) = self.ranged(object) else {
            return Ok(Vec::new());
        };
        let limits = self.limits(self.max_rows, self.max_bytes);
        let remote = Remote::new(self, object, self.max_bytes);
        let wanted = crate::parquet::ranges_wanted(&remote, object.size, limits, columns);
        match remote.failure() {
            Some(unreached) => Err(unreached),
            None => Ok(wanted
                .unwrap_or_default()
                .into_iter()
                .map(|(start, end)| Some((start, (end - start) as usize)))
                .collect()),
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

    fn ranges_wanted(&self, _object: &Object) -> Result<Vec<Option<(u64, usize)>>, SourceError> {
        Ok(Vec::new())
    }

    fn parquet_rows(&self, _object: &Object) -> Result<u64, SourceError> {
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
// `all`: several Parquet objects, one frame
// ---------------------------------------------------------------------------

impl BucketSource {
    /// The rows of every Parquet object selected, for a source of nothing but partitions.
    fn count_all(
        &self,
        objects: &[Object],
        into: Box<dyn FrameBuilder>,
        tally: &Tally,
    ) -> Result<Arc<dyn Frame>, SourceError> {
        let mut rows = 0u64;
        for object in objects {
            let has = self.parquet_rows(object)?;
            rows = rows.saturating_add(has);
            if rows > self.max_rows {
                return Err(self.unreadable(format!(
                    "the objects selected hold more than this source's limit of {} rows",
                    self.max_rows
                )));
            }
            tally.object_of(has);
        }
        Ok(into.finish())
    }

    /// Every Parquet object selected, into one frame.
    fn load_all(
        &self,
        objects: &[Object],
        into: Box<dyn FrameBuilder>,
        tally: &Tally,
    ) -> Result<Arc<dyn Frame>, SourceError> {
        // Refused up front only for what is fetched whole: an object read by ranges costs its
        // footer and chunks, which the running budget holds it to, never its size.
        self.whole_fits(objects.iter().filter(|o| self.ranged(o).is_none()))?;
        several::load_each(
            self.several(objects, &|why| self.unreadable(why)),
            several::Limits {
                rows: self.max_rows,
                bytes: self.max_bytes,
            },
            into,
            |object, limits, part| {
                self.load_parquet(object, limits.rows, limits.bytes, part)
                    .map(|_| tally.object_done())
            },
        )
    }

    fn several<'a>(
        &self,
        objects: &'a [Object],
        unreadable: &'a dyn Fn(String) -> SourceError,
    ) -> Several<'a, Object> {
        Several {
            what: "objects",
            items: objects,
            name: |object| &object.key,
            unreadable,
        }
    }
}

// ---------------------------------------------------------------------------
// The source
// ---------------------------------------------------------------------------

impl Source for BucketSource {
    /// `bucket s3://name/prefix`, and the endpoint when it is not AWS's — never a credential,
    /// which is never in this struct to render.
    fn describe(&self) -> String {
        self.client.describe()
    }

    fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
        let selection = self.selection()?;
        let objects = &selection.objects;
        let format = self.one_format(objects)?;
        let partitions = self.partitions_of(&selection)?;
        if format.is_text() {
            let texts = self.texts(objects, format)?;
            let schema = self
                .text_read()
                .schema(format, &parts(objects, &texts))
                .map_err(|e| self.text_error(e))?;
            return self.beside(schema, partitions);
        }
        let schema = several::one_schema(
            self.several(objects, &|why| self.unreadable(why)),
            |object| self.parquet_schema(object),
        )?;
        self.beside(schema, partitions)
    }

    fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
        // The listing the version was taken from, when this thread just asked for one: the rows
        // are then of the very version it reports. One that has gone out of date since is found
        // out by the first object it is wrong about, and the next refresh lists again.
        let selection = match self.cache.take() {
            Some(selection) => selection,
            None => self.selection()?,
        };
        let objects = &selection.objects;
        // Before anything is fetched: a prefix of two formats is refused by its listing alone.
        let format = self.one_format(objects)?;
        let partitions = self.partitions_of(&selection)?;
        self.pages_agree(&selection)?;
        let mark = self.cache.begin(objects);
        self.prefetch(objects)?;
        let tally = Rc::new(Tally::default());
        let into = partitions::beside(into, partitions, &tally, self.max_bytes);
        let frame = if format.is_text() {
            let texts = self.texts(objects, format)?;
            self.text_read()
                .load_each(format, &parts(objects, &texts), into, || {
                    tally.object_done()
                })
                .map_err(|e| self.text_error(e))
        } else if self.only_partitions() {
            self.count_all(objects, into, &tally)
        } else if let [one] = objects.as_slice() {
            self.load_parquet(one, self.max_rows, self.max_bytes, into)
        } else {
            self.load_all(objects, into, &tally)
        }?;
        if let Some(why) = tally.refusal() {
            return Err(self.unreadable(why));
        }
        self.cache.end(mark);
        Ok(frame)
    }

    /// The digest of the selected listing. One list call (one `HEAD` for `key`); no object
    /// bytes.
    fn version(&self) -> Result<Version, SourceError> {
        // An earlier listing of this thread's is of no use to a load after this one, least of
        // all when this one fails.
        drop(self.cache.take());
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
            self.cache.offer(selection);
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
        let version = Version::of(b'b', &parts);
        self.cache.offer(selection);
        Ok(version)
    }

    fn held_bytes(&self) -> u64 {
        self.cache.bytes()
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
        // Whichever is set first, and wherever the credentials come from.
        let ambient = s.clone().with_ambient_credentials().unwrap();
        let err = ambient
            .clone()
            .with_endpoint("http://minio.internal:9000")
            .unwrap_err();
        assert!(err.to_string().contains("plain http"), "{err}");
        assert!(ambient.with_endpoint("http://127.0.0.1:9000").is_ok());
        assert!(s.clone().with_endpoint("https://u:p@host").is_err());
        assert!(s.with_endpoint("https://host/path").is_err());
    }
}
