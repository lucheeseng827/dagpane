//! An S3-compatible store, as this crate talks to one: list, `HEAD`, `GET`, `PUT` and `DELETE`
//! over the one HTTP client, signed with SigV4.
//!
//! [`BucketClient`] is the transport and nothing more. It knows a bucket, where the store is, how
//! long to wait and what to sign with; what the objects mean is its caller's — a
//! [`BucketSource`](super::BucketSource) reads a user's published prefix through it, and never
//! writes. The writing half is here for bytes dagpane itself owns.
//!
//! # Conditional requests
//!
//! Every read of a listed object can be pinned to the ETag the listing gave (`If-Match`), and a
//! small object asked for often is asked for only when it moved (`If-None-Match`). A write says
//! what it expects to replace ([`Expect`]), and one that lost to another writer is [`Put::Lost`]
//! rather than an error: losing is an answer. A store that says it does not do conditional
//! writes (`501`, or a `400` whose body says so) is written unconditionally from then on, and
//! [`BucketClient::conditional_writes`] says so — with such a store, the last writer wins. A store
//! that ignores the condition without saying so cannot be told apart from here.
//!
//! # What an error says
//!
//! The bucket and prefix, the key, the status, and the store's own code and message — capped and
//! kept to one line, because they are the store's text. Never a credential, and never a
//! request's debug form, which carries its headers.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use ureq::http::Method;

use super::credentials::{Ambient, Failure, Kind};
use super::listing;
pub use super::listing::Object;
use super::service::{self, Address, Place, Service};
use super::shared_key;
use super::sigv4::{self, Credentials};
use super::tokens::Tokens;
use crate::http::{is_loopback, redact};
pub use crate::object::{Expect, Got, Put};
use crate::SourceError;

/// How long one request may take, unless its caller says otherwise.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// The most objects a listing may name before it is refused: a dashboard reads a published mart,
/// and a prefix of a hundred thousand objects is a lake to narrow.
pub const MAX_LISTED: usize = 100_000;

/// The most requests a caller here makes of one store at a time, and so the connections kept
/// open to it between them.
pub(super) const AT_ONCE: usize = 8;

/// The most bytes of one listing page read.
const MAX_LISTING_PAGE: u64 = 16 * 1024 * 1024;

/// The most bytes of an error's body read: enough for S3's `<Error>`, and no more of a store
/// that answers an error with something else.
const MAX_ERROR_BODY: u64 = 4 * 1024;

/// The most characters of an error's reason. Keys, a listing's text and a store's messages are
/// the store's to choose, and every error here passes through [`kept`] on its way out.
const MAX_REASON: usize = 1000;

/// The environment variables a store's credentials are read from. Names only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialsEnv {
    /// The access key ID's variable.
    pub access_key: String,
    /// The secret access key's variable.
    pub secret_key: String,
    /// A session token's variable, for temporary credentials.
    pub session_token: Option<String>,
}

/// What requests are signed with, and where it is found. Never a value: each is read when a
/// request is about to be signed.
#[derive(Clone, Debug)]
enum Signing {
    /// Not signed: a public bucket.
    Unsigned,
    /// From the environment variables named, at each request.
    Env(CredentialsEnv),
    /// Azure's: the account's own key, from the environment variable named, at each request.
    AccountKey(String),
    /// From where the workload runs.
    Ambient(Arc<Ambient>),
    /// The same, for the clouds that give a token and not a key.
    Token(Arc<Tokens>),
}

/// What one request is signed with.
enum Signature {
    None,
    SigV4(Credentials),
    /// An account's key, in base64.
    SharedKey(String),
    Bearer(String),
}

/// What asking for an object only if it moved found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IfMoved {
    /// It still has the ETag named.
    Unmoved,
    /// There is no such object.
    Absent,
    /// It moved, or no ETag was named: its bytes.
    Moved(Got),
}

/// What [`BucketClient::fetch`] found: [`IfMoved`], and what that makes an error of.
#[derive(Debug)]
pub(crate) enum Fetched {
    Unmoved,
    Absent,
    Moved(Got),
    /// It is longer than the caller would take.
    Over,
    /// `403 AccessDenied`: it may not be read, or it is not there and that may not be said.
    Denied(SourceError),
}

/// One bucket of an S3-compatible store. Cheap to clone, and safe to use from many threads.
#[derive(Clone, Debug)]
pub struct BucketClient {
    service: Service,
    bucket: String,
    /// The part of the bucket this is used for, as its URI gave it, for [`BucketClient::describe`].
    /// Every method takes whole keys. No leading `/`.
    prefix: String,
    /// A store other than AWS's (MinIO, R2, a test), addressed path-style.
    endpoint: Option<String>,
    region: String,
    timeout: Duration,
    signing: Signing,
    /// Where requests find the store's addresses, when the caller decides — see
    /// [`crate::network::Resolve`].
    resolver: Option<Arc<dyn crate::network::Resolve>>,
    /// The HTTP client, built at the first request and reused, so a read of many ranges shares
    /// its connections. Built afresh by any setting that changes it.
    agent: OnceLock<ureq::Agent>,
    /// Set once the store has said it does not do conditional writes.
    unconditional: Arc<AtomicBool>,
}

impl BucketClient {
    /// The bucket `uri` names, `s3://bucket/prefix/`, unsigned, at AWS's own endpoint in
    /// `us-east-1`.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a URI that is not `s3://` and a bucket name.
    pub fn new(uri: &str) -> Result<BucketClient, SourceError> {
        // A URI refused here is still described redacted: it may carry userinfo.
        let Place {
            service,
            bucket,
            prefix,
        } = service::place(uri).map_err(|reason| SourceError::Misconfigured {
            source: format!("bucket {}", redact(uri)),
            reason,
        })?;
        Ok(BucketClient {
            region: service.region().to_string(),
            service,
            bucket,
            prefix,
            endpoint: None,
            timeout: DEFAULT_TIMEOUT,
            signing: Signing::Unsigned,
            resolver: None,
            agent: OnceLock::new(),
            unconditional: Arc::default(),
        })
    }

    /// The store's region, for signing and for AWS's own endpoint. `us-east-1` by default.
    pub fn with_region(mut self, region: impl Into<String>) -> BucketClient {
        self.region = region.into();
        self
    }

    /// A store other than AWS's — `http://127.0.0.1:9000`, `https://<account>.r2...` —
    /// addressed path-style.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for anything but a bare `http` or `https` origin, and for
    /// plain `http` to anything but this machine when requests are signed.
    pub fn with_endpoint(
        mut self,
        endpoint: impl Into<String>,
    ) -> Result<BucketClient, SourceError> {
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
                 credentials in it",
            ));
        }
        self.endpoint = Some(endpoint);
        self.agent = OnceLock::new();
        self.unconditional = Arc::default();
        self.check_transport()?;
        Ok(self)
    }

    /// Wait no longer than this for one request.
    pub fn with_timeout(mut self, timeout: Duration) -> BucketClient {
        self.timeout = timeout;
        self.agent = OnceLock::new();
        self
    }

    /// Find the store's addresses through `resolver`, and connect only to what it returns, as
    /// [`crate::HttpSource::with_resolver`]. No proxy is used.
    pub fn with_resolver(mut self, resolver: Arc<dyn crate::network::Resolve>) -> BucketClient {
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
        self,
        credentials: CredentialsEnv,
    ) -> Result<BucketClient, SourceError> {
        let names = [Some(&credentials.access_key), Some(&credentials.secret_key)]
            .into_iter()
            .chain([credentials.session_token.as_ref()]);
        if self.is_azure() {
            return Err(self.misconfigured(
                "an Azure storage account has one key and its name is in the URI: name the \
                 variable that holds the key with `secret_key_env`, and leave `access_key_env` and \
                 `session_token_env` out",
            ));
        }
        if names.flatten().any(|n| n.trim().is_empty()) {
            return Err(self.misconfigured(
                "a credential's environment variable is named by its name, and an empty name \
                 names none",
            ));
        }
        self.signed(Signing::Env(credentials))
    }

    /// Sign every request with an Azure storage account's own key, read from the environment
    /// variable `name` at each request. The **name** is kept, never the value.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a bucket that is not Azure's, for an empty name, and for
    /// plain `http` to anything but this machine.
    pub fn with_account_key_env(
        self,
        name: impl Into<String>,
    ) -> Result<BucketClient, SourceError> {
        let name = name.into();
        if !self.is_azure() {
            return Err(self.misconfigured(
                "a secret key goes with an access key ID: name both variables, with \
                 `access_key_env` and `secret_key_env`",
            ));
        }
        if name.trim().is_empty() {
            return Err(self.misconfigured(
                "a credential's environment variable is named by its name, and an empty name \
                 names none",
            ));
        }
        self.signed(Signing::AccountKey(name))
    }

    /// Whether this is a container of an Azure storage account.
    pub fn is_azure(&self) -> bool {
        matches!(self.service, Service::Azure { .. })
    }

    /// Whether this is a bucket on S3, or on a store that speaks its protocol.
    pub fn is_s3(&self) -> bool {
        self.service == Service::S3
    }

    /// Sign every request with the credentials of where this process runs. Found at the first
    /// request, held for the whole process until shortly before they expire, and found again then.
    ///
    /// - **S3**: AWS's own environment variables, an EKS service account's role, the container's
    ///   credentials endpoint (EKS Pod Identity, ECS) or an EC2 instance's role, in that order.
    /// - **Google Cloud Storage**: the file `GOOGLE_APPLICATION_CREDENTIALS` names, what `gcloud
    ///   auth application-default login` left, or the metadata server (GKE's workload identity,
    ///   Cloud Run, a virtual machine).
    /// - **Azure**: AKS's workload identity, `AZURE_CLIENT_SECRET`, or a managed identity.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for an endpoint of plain `http` to anything but this
    /// machine.
    pub fn with_ambient_credentials(self) -> Result<BucketClient, SourceError> {
        match self.service {
            Service::S3 => self.with_ambient(Ambient::of_this_process()),
            Service::Google => self.signed(Signing::Token(Tokens::of_google())),
            Service::Azure { .. } => self.signed(Signing::Token(Tokens::of_azure())),
        }
    }

    /// [`BucketClient::with_ambient_credentials`], found through `ambient`: the process's, or one a
    /// test has pointed at a server of its own.
    pub(super) fn with_ambient(self, ambient: Arc<Ambient>) -> Result<BucketClient, SourceError> {
        self.signed(Signing::Ambient(ambient))
    }

    fn signed(mut self, signing: Signing) -> Result<BucketClient, SourceError> {
        self.signing = signing;
        self.agent = OnceLock::new();
        self.check_transport()?;
        Ok(self)
    }

    /// The bucket's name.
    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    /// The prefix its URI named, or the key.
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// `bucket s3://name/prefix`, and the endpoint when it is not AWS's — never a credential,
    /// which is never in this struct to render.
    pub fn describe(&self) -> String {
        let place = self.service.describe(&self.bucket, &self.prefix);
        match &self.endpoint {
            Some(endpoint) => format!("{place} at {}", redact(endpoint)),
            None => place,
        }
    }

    /// Whether the store has not said that it cannot do conditional writes. Until a conditional
    /// write has been answered, this is only that nothing has been said.
    pub fn conditional_writes(&self) -> bool {
        !self.unconditional.load(Ordering::Relaxed)
    }

    fn check_transport(&self) -> Result<(), SourceError> {
        if let (Some(endpoint), true) = (&self.endpoint, self.signs()) {
            if endpoint.starts_with("http://") && !is_loopback(endpoint) {
                return Err(self.misconfigured(
                    "credentials are not sent over plain http to another machine; use an \
                     https endpoint",
                ));
            }
        }
        Ok(())
    }

    /// Whether requests carry a signature.
    fn signs(&self) -> bool {
        !matches!(self.signing, Signing::Unsigned)
    }

    pub(super) fn misconfigured(&self, reason: impl Into<String>) -> SourceError {
        SourceError::Misconfigured {
            source: self.describe(),
            reason: kept(reason.into()),
        }
    }

    pub(super) fn unreachable(&self, reason: impl Into<String>) -> SourceError {
        SourceError::Unreachable {
            source: self.describe(),
            reason: kept(reason.into()),
        }
    }

    pub(super) fn unreadable(&self, reason: impl Into<String>) -> SourceError {
        SourceError::Unreadable {
            source: self.describe(),
            reason: kept(reason.into()),
        }
    }
}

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

/// What the store answered.
struct Response {
    status: u16,
    headers: ureq::http::HeaderMap,
    body: ureq::Body,
}

impl Response {
    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    }

    /// The store's code and message, from the body of an answer that is not success.
    fn said(self) -> Option<String> {
        // The first few KiB, whatever the body's length: S3's `<Code>` comes first, and a
        // store that sends more than that is not owed the memory to say it.
        let mut xml = Vec::new();
        let _ = std::io::Read::read_to_end(
            &mut std::io::Read::take(self.body.into_reader(), MAX_ERROR_BODY),
            &mut xml,
        );
        listing::error(&xml)
            .map(|said| crate::text::capped(&said, crate::text::SHOWN_MESSAGE).into_owned())
    }
}

impl BucketClient {
    /// Where the object at `key` is, or the bucket.
    fn address(&self, key: &str) -> Address {
        self.service
            .address(self.endpoint.as_deref(), &self.region, &self.bucket, key)
    }

    fn signature(&self) -> Result<Signature, SourceError> {
        let failed = |failure: Failure| match failure.kind {
            Kind::Later => self.unreachable(failure.why),
            Kind::Refused => self.unreadable(failure.why),
            Kind::Misconfigured => self.misconfigured(failure.why),
        };
        let read = |var: &str| match std::env::var(var) {
            Ok(v) if !v.trim().is_empty() => Ok(v.trim().to_string()),
            // Not retryable: a variable does not set itself between two refreshes.
            _ => Err(self.misconfigured(format!(
                "the credentials are read from the environment variable `{var}`, and it is not \
                 set (or is empty) in this process"
            ))),
        };
        match &self.signing {
            Signing::Unsigned => Ok(Signature::None),
            Signing::Ambient(ambient) => ambient
                .credentials(&self.region)
                .map(Signature::SigV4)
                .map_err(failed),
            Signing::Token(tokens) => tokens.token().map(Signature::Bearer).map_err(failed),
            Signing::AccountKey(name) => read(name).map(Signature::SharedKey),
            Signing::Env(names) => Ok(Signature::SigV4(Credentials {
                access_key: read(&names.access_key)?,
                secret_key: read(&names.secret_key)?,
                session_token: names.session_token.as_deref().map(read).transpose()?,
            })),
        }
    }

    fn agent(&self) -> ureq::Agent {
        self.agent.get_or_init(|| self.new_agent()).clone()
    }

    fn new_agent(&self) -> ureq::Agent {
        let builder = ureq::Agent::config_builder();
        // As `HttpSource`: a signed request over plain http (to this machine, the only place
        // `check_transport` allows one) does not go through a proxy in clear.
        let builder = match &self.endpoint {
            Some(e) if self.signs() && e.starts_with("http://") => builder.proxy(None),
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
            // As many as are ever in use at once, so a read of many objects does not open a
            // connection, and make a TLS handshake, for most of them.
            .max_idle_connections_per_host(AT_ONCE)
            .build();
        crate::network::agent(config, self.resolver.as_ref())
    }

    /// Send `method` for `key` (or the bucket, for a listing) with `query`, `headers` and
    /// `body`, signed when there are credentials to sign with.
    fn send(
        &self,
        method: Method,
        key: &str,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> Result<Response, SourceError> {
        let Address { origin, host, path } = self.address(key);
        let encoded = sigv4::canonical_query(query);
        let url = if encoded.is_empty() {
            format!("{origin}{path}")
        } else {
            format!("{origin}{path}?{encoded}")
        };
        let now = SystemTime::now();
        // What the service wants said of every request, signed or not.
        let date;
        let mut headers = headers.to_vec();
        match self.service {
            Service::S3 => {}
            // An object kept compressed is otherwise decompressed on its way here, and is then not
            // the length it was listed with.
            Service::Google => headers.push(("accept-encoding", "gzip")),
            Service::Azure { .. } => {
                date = shared_key::http_date(now);
                headers.push(("x-ms-version", service::AZURE_VERSION));
                headers.push(("x-ms-date", &date));
            }
        }
        let signature = match self.signature()? {
            Signature::None => Vec::new(),
            Signature::Bearer(token) => vec![("authorization", format!("Bearer {token}"))],
            Signature::SigV4(credentials) => sigv4::sign(
                &sigv4::Request {
                    method: method.as_str(),
                    host: &host,
                    path: &path,
                    query: &encoded,
                    headers: &headers,
                    payload_sha256: &body
                        .map_or_else(|| sigv4::EMPTY_SHA256.to_string(), sigv4::sha256),
                    region: &self.region,
                    amz_date: &sigv4::amz_date(now),
                },
                &credentials,
            ),
            Signature::SharedKey(key) => {
                let Service::Azure { account, .. } = &self.service else {
                    unreachable!("an account's key is taken for Azure alone");
                };
                let request = shared_key::Request {
                    method: method.as_str(),
                    account,
                    path: &path,
                    query,
                    headers: &headers,
                    length: body.map_or(0, <[u8]>::len),
                };
                let signed = shared_key::authorization(&request, &key).ok_or_else(|| {
                    self.misconfigured(
                        "the account's key is not base64, which every storage account's is",
                    )
                })?;
                vec![("authorization", signed)]
            }
        };
        let mut request = ureq::http::Request::builder().method(method).uri(&url);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        for (name, value) in &signature {
            request = request.header(*name, value.as_str());
        }
        let agent = self.agent();
        let result = match body {
            None => request
                .body(())
                .map_err(ureq::Error::from)
                .and_then(|r| agent.run(r)),
            Some(bytes) => request
                .body(bytes)
                .map_err(ureq::Error::from)
                .and_then(|r| agent.run(r)),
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

    /// The version of the object an answer is about, as [`Object::etag`] carries one.
    fn tag_of(&self, response: &Response) -> String {
        let etag = response.header("etag").unwrap_or_default();
        match self.service {
            Service::Google => {
                service::google_tag(&etag, response.header("x-goog-generation").as_deref())
            }
            _ => etag,
        }
    }

    /// The ETag in such a version, which is what a read is conditional on.
    fn etag_in<'a>(&self, tag: &'a str) -> &'a str {
        match self.service {
            Service::Google => service::google_halves(tag).0,
            _ => tag,
        }
    }

    /// An answer that is not success, with what the store said about it.
    fn status_error(&self, what: &str, response: Response) -> SourceError {
        let status = response.status;
        self.refused(what, status, response.said().as_deref())
    }

    /// A status that is not success, split as `HttpSource` splits one: 5xx, 429, a failed
    /// `If-Match` and a write that met another are worth waiting for; the rest is
    /// configuration.
    fn refused(&self, what: &str, status: u16, said: Option<&str>) -> SourceError {
        let reason = match (said, status) {
            (_, 412) => format!(
                "{what}: the object changed while it was read; the next refresh reads the new one"
            ),
            (Some(said), 301) if self.service == Service::S3 => {
                format!("{what}: HTTP 301, the bucket is in another region ({said}); set `region`")
            }
            (Some(said), status) => format!("{what}: HTTP {status}, {said}"),
            (None, status) => format!("{what}: HTTP {status}"),
        };
        match status {
            s if s >= 500 || matches!(s, 409 | 412 | 429) => self.unreachable(reason),
            _ => self.unreadable(reason),
        }
    }

    /// Every object under `prefix`, page by page, in the order the store lists them.
    ///
    /// # Errors
    ///
    /// A store that cannot be reached or does not allow it, a listing that cannot be read, and
    /// more than [`MAX_LISTED`] objects.
    pub fn list(&self, prefix: &str) -> Result<Vec<Object>, SourceError> {
        self.list_pages(prefix).map(|(objects, _)| objects)
    }

    /// The same, and how many requests it took: each is answered as of its own moment.
    pub(super) fn list_pages(&self, prefix: &str) -> Result<(Vec<Object>, usize), SourceError> {
        let mut objects = Vec::new();
        let mut token: Option<String> = None;
        let mut given = HashSet::new();
        loop {
            let query = self.service.listing(prefix, token.as_deref());
            let response = self.send(Method::GET, "", &query, &[], None)?;
            if response.status != 200 {
                return Err(self.status_error("listing the prefix", response));
            }
            let xml = response
                .body
                .into_with_config()
                .limit(MAX_LISTING_PAGE)
                .read_to_vec()
                .map_err(|e| self.unreachable(format!("reading the listing: {e}")))?;
            let page = self
                .service
                .page(&xml)
                .map_err(|e| match listing::error(&xml) {
                    // A store that had answered `200` when it failed: its trouble, and worth another
                    // try.
                    Some(said) => self.unreachable(format!(
                        "listing the prefix: HTTP 200, {}",
                        crate::text::capped(&said, crate::text::SHOWN_MESSAGE)
                    )),
                    None => self.unreadable(format!("the listing: {e}")),
                })?;
            objects.extend(page.objects);
            if objects.len() > MAX_LISTED {
                return Err(self.unreadable(format!(
                    "more than {MAX_LISTED} objects under the prefix; a dashboard reads a \
                     published mart, so narrow the prefix to one"
                )));
            }
            match page.next {
                Some(next) if given.insert(next.clone()) => token = Some(next),
                Some(_) => {
                    return Err(self.unreadable(
                        "the listing goes round: it gives a token it gave before, and would \
                         never end",
                    ))
                }
                None => return Ok((objects, given.len() + 1)),
            }
        }
    }

    /// The object at `key`, by `HEAD`, or `None` when there is none.
    ///
    /// # Errors
    ///
    /// A store that cannot be reached, does not allow it, or does not say how long the object
    /// is.
    pub fn head(&self, key: &str) -> Result<Option<Object>, SourceError> {
        let response = self.send(Method::HEAD, key, &[], &[], None)?;
        if response.status == 404 {
            return Ok(None);
        }
        if response.status != 200 {
            return Err(self.status_error(&format!("`{key}`"), response));
        }
        Ok(Some(Object {
            key: key.to_string(),
            etag: self.tag_of(&response),
            size: response
                .header("content-length")
                .and_then(|n| n.parse().ok())
                .ok_or_else(|| self.unreadable(format!("`{key}`: HEAD gave no length")))?,
            last_modified: response.header("last-modified").unwrap_or_default(),
        }))
    }

    /// The bytes of an object a listing, a `HEAD` or another object named — all of them, or
    /// `len` at `start` of a `range` — of the version `if_match` names when it names one, so an
    /// object replaced since is refused rather than read across.
    ///
    /// # Errors
    ///
    /// Retryable when the object is not the one that was named any more: replaced, gone, or
    /// longer than the `limit` bytes the caller knew it to have. Otherwise as every request:
    /// retryable for a store that cannot be reached, not for one that refuses.
    pub fn get(
        &self,
        key: &str,
        if_match: Option<&str>,
        range: Option<(u64, usize)>,
        limit: u64,
    ) -> Result<Got, SourceError> {
        let range_header = range.map(|(start, len)| {
            format!("bytes={start}-{}", start + (len as u64).saturating_sub(1))
        });
        let mut headers: Vec<(&str, &str)> = Vec::new();
        headers.extend(if_match.map(|tag| ("if-match", self.etag_in(tag))));
        headers.extend(range_header.as_deref().map(|r| ("range", r)));
        let response = self.send(Method::GET, key, &[], &headers, None)?;
        let expected = if range.is_some() { 206 } else { 200 };
        if response.status == 404 {
            // Named a moment ago and gone now: a publisher is rewriting the prefix, and the
            // next listing will say so. A bucket that is not there is not that.
            let said = response.said().unwrap_or_default();
            return Err(if self.service.no_bucket(&said) {
                self.refused(&format!("`{key}`"), 404, Some(&said))
            } else {
                self.unreachable(format!(
                    "`{key}`: HTTP 404: the object is gone since it was listed; the next refresh \
                     lists the prefix again"
                ))
            });
        }
        if response.status != expected {
            return Err(self.status_error(&format!("`{key}`"), response));
        }
        let etag = self.tag_of(&response);
        match self.body(key, response, limit)? {
            Some(bytes) => Ok(Got { bytes, etag }),
            None => Err(self.unreachable(format!(
                "`{key}` sent more than the {limit} bytes that were asked for"
            ))),
        }
    }

    /// The object at `key`, unless it still has the ETag `etag` — one small request for what is
    /// asked for often and moves seldom.
    ///
    /// # Errors
    ///
    /// As every request, and not retryable for an object of more than `limit` bytes.
    pub fn get_if_none_match(
        &self,
        key: &str,
        etag: Option<&str>,
        limit: u64,
    ) -> Result<IfMoved, SourceError> {
        match self.fetch(key, etag, limit)? {
            Fetched::Unmoved => Ok(IfMoved::Unmoved),
            Fetched::Absent => Ok(IfMoved::Absent),
            Fetched::Moved(got) => Ok(IfMoved::Moved(got)),
            Fetched::Over => {
                Err(self.unreadable(format!("`{key}` is over the {limit} bytes it may hold")))
            }
            Fetched::Denied(error) => Err(error),
        }
    }

    /// [`BucketClient::get_if_none_match`], with the two answers told apart that a caller may do
    /// something about besides reporting them.
    ///
    /// S3 answers a `GET` of an object that is not there with `403 AccessDenied`, and not `404`,
    /// to a caller that may not list the bucket. Only the caller knows whether the object is one
    /// that may well not be there yet.
    pub(crate) fn fetch(
        &self,
        key: &str,
        etag: Option<&str>,
        limit: u64,
    ) -> Result<Fetched, SourceError> {
        let mut headers: Vec<(&str, &str)> = Vec::new();
        headers.extend(
            etag.filter(|etag| !etag.is_empty())
                .map(|tag| ("if-none-match", self.etag_in(tag))),
        );
        let response = self.send(Method::GET, key, &[], &headers, None)?;
        match response.status {
            200 => {}
            304 => return Ok(Fetched::Unmoved),
            404 => {
                let said = response.said().unwrap_or_default();
                if self.service.no_bucket(&said) {
                    return Err(self.refused(&format!("`{key}`"), 404, Some(&said)));
                }
                return Ok(Fetched::Absent);
            }
            403 => {
                let said = response.said();
                let error = self.refused(&format!("`{key}`"), 403, said.as_deref());
                // A bad key ID, a bad signature and an expired token are `403` too, under codes
                // of their own, and no object's absence is behind any of them.
                return match said {
                    Some(said) if !said.starts_with("AccessDenied") => Err(error),
                    _ => Ok(Fetched::Denied(error)),
                };
            }
            _ => return Err(self.status_error(&format!("`{key}`"), response)),
        }
        let etag = self.tag_of(&response);
        Ok(match self.body(key, response, limit)? {
            Some(bytes) => Fetched::Moved(Got { bytes, etag }),
            None => Fetched::Over,
        })
    }

    /// A response's whole body, or `None` when it is more than `limit` bytes.
    fn body(
        &self,
        key: &str,
        response: Response,
        limit: u64,
    ) -> Result<Option<Vec<u8>>, SourceError> {
        // One byte past the limit is asked for: the HTTP client refuses a read *at* its limit,
        // whether or not the body ended there.
        let bytes = match response
            .body
            .into_with_config()
            .limit(limit.saturating_add(1))
            .read_to_vec()
        {
            Ok(bytes) => bytes,
            Err(ureq::Error::BodyExceedsLimit(_)) => return Ok(None),
            Err(e) => return Err(self.unreachable(format!("reading `{key}`: {e}"))),
        };
        Ok((bytes.len() as u64 <= limit).then_some(bytes))
    }

    /// Write `bytes` at `key`, if it holds what the write [`Expect`]s.
    ///
    /// A write that fails without an answer — a timeout, a connection cut — may still have
    /// landed: read the key before writing it again.
    ///
    /// # Errors
    ///
    /// As every request. A write that lost to another is [`Put::Lost`], never an error.
    pub fn put(
        &self,
        key: &str,
        bytes: &[u8],
        content_type: &str,
        expect: Expect<'_>,
    ) -> Result<Put, SourceError> {
        let what = format!("writing `{key}`");
        let condition = match (expect, &self.service) {
            (Expect::Any | Expect::Tag(""), _) => None,
            // Google holds a write to the object's generation, and to nothing else.
            (Expect::Absent, Service::Google) => Some(("x-goog-if-generation-match", "0")),
            (Expect::Tag(tag), Service::Google) => match service::google_halves(tag).1 {
                Some(generation) => Some(("x-goog-if-generation-match", generation)),
                None => {
                    return Err(self.unreadable(format!(
                        "{what}: the store did not say which generation it is to replace"
                    )))
                }
            },
            (Expect::Absent, _) => Some(("if-none-match", "*")),
            (Expect::Tag(etag), _) => Some(("if-match", etag)),
        };
        let mut always = vec![("content-type", content_type)];
        if let Service::Azure { .. } = self.service {
            always.push(("x-ms-blob-type", "BlockBlob"));
        }
        if let Some(condition) = condition.filter(|_| self.conditional_writes()) {
            let mut headers = always.clone();
            headers.push(condition);
            let response = self.send(Method::PUT, key, &[], &headers, Some(bytes))?;
            let status = response.status;
            if (200..300).contains(&status) {
                return Ok(Put::Stored {
                    etag: self.tag_of(&response),
                });
            }
            let said = response.said();
            let text = said.as_deref().unwrap_or_default();
            match status {
                409 | 412 => return Ok(Put::Lost),
                // The object the write was to replace is gone, which is one way to lose to
                // another writer — a missing bucket is not.
                404 if matches!(expect, Expect::Tag(_)) && !self.service.no_bucket(text) => {
                    return Ok(Put::Lost)
                }
                501 => {}
                400 if not_implemented(text) => {}
                _ => return Err(self.refused(&what, status, said.as_deref())),
            }
            self.unconditional.store(true, Ordering::Relaxed);
        }
        let response = self.send(Method::PUT, key, &[], &always, Some(bytes))?;
        if !(200..300).contains(&response.status) {
            return Err(self.status_error(&what, response));
        }
        Ok(Put::Stored {
            etag: self.tag_of(&response),
        })
    }

    /// Delete the object at `key`. One that is not there is deleted already.
    ///
    /// # Errors
    ///
    /// As every request.
    pub fn delete(&self, key: &str) -> Result<(), SourceError> {
        let response = self.send(Method::DELETE, key, &[], &[], None)?;
        match response.status {
            200..=299 | 404 => Ok(()),
            _ => Err(self.status_error(&format!("deleting `{key}`"), response)),
        }
    }
}

/// Whether a `400`'s code or message says the request asks for something the store does not do.
/// Every other `400` — an expired token, a bad digest — says nothing about conditional writes.
fn not_implemented(said: &str) -> bool {
    let said = said.to_ascii_lowercase();
    said.starts_with("notimplemented") || said.contains("not implemented")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dotted_bucket_is_addressed_by_path() {
        let s = BucketClient::new("s3://acme.lake/m/")
            .unwrap()
            .with_region("eu-west-1");
        assert_eq!(
            s.address("m/a.csv"),
            Address {
                origin: "https://s3.eu-west-1.amazonaws.com".to_string(),
                host: "s3.eu-west-1.amazonaws.com".to_string(),
                path: "/acme.lake/m/a.csv".to_string()
            }
        );
        let s = BucketClient::new("s3://acme-lake/m/").unwrap();
        assert_eq!(s.address("m/a b.csv").path, "/m/a%20b.csv");
        assert_eq!(s.address("").path, "/");
    }

    /// The HTTP client leaves the scheme's own port out of `Host`, so a signature over it would be
    /// of another request than the one that arrives.
    #[test]
    fn the_host_that_is_signed_is_the_one_that_is_sent() {
        for (endpoint, host) in [
            ("https://minio.example.com:443", "minio.example.com"),
            ("https://minio.example.com:80", "minio.example.com:80"),
            ("https://minio.example.com:9443", "minio.example.com:9443"),
            ("http://localhost:80", "localhost"),
            ("http://[::1]:80", "[::1]"),
            ("http://[::1]:9000", "[::1]:9000"),
            ("http://localhost", "localhost"),
        ] {
            let s = BucketClient::new("s3://lake/").unwrap();
            let s = s.with_endpoint(endpoint).unwrap();
            assert_eq!(s.address("a").host, host, "{endpoint}");
        }
    }

    #[test]
    fn only_a_400_that_says_so_is_a_store_without_conditional_writes() {
        assert!(not_implemented(
            "NotImplemented: A header you provided implies functionality that is not implemented"
        ));
        assert!(not_implemented(
            "InvalidArgument: If-None-Match is not implemented"
        ));
        assert!(!not_implemented(
            "ExpiredToken: The provided token has expired."
        ));
        assert!(!not_implemented(""));
    }

    #[test]
    fn what_was_read_is_shown_by_its_length() {
        let got = Got {
            bytes: b"region,revenue".to_vec(),
            etag: "\"e\"".into(),
        };
        assert_eq!(format!("{got:?}"), r#"Got { bytes: 14, etag: "\"e\"" }"#);
    }
}
