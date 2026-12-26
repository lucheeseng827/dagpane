//! A source that is a URL returning CSV, JSON or Parquet. **Behind the `http` feature; off by default.**
//!
//! This is the first network client in the tree, and the invariant it replaces was worth
//! something: *a data-app runtime that can phone home is not one anybody self-hosts.* What
//! makes it acceptable to weaken is the shape, not the intention — the client is compiled in
//! only when somebody asks for it by feature, a default `cargo build` of this workspace
//! links no HTTP stack at all, and CI names this crate's manifest as the only place the
//! dependency may appear.

mod ask;
pub mod oauth;
pub mod pages;

use std::sync::Arc;
use std::time::{Duration, Instant};

use dagpane_core::frame::{Frame, FrameBuilder};
use dagpane_core::ColumnType;
use ureq::http::{header, HeaderName, HeaderValue};
use ureq::ResponseExt;

use self::ask::Ask;
use self::oauth::{ClientCredentials, NoToken, Tokens};
use self::pages::{Follow, Page};
use crate::csv::CsvDialect;
use crate::decode::decode;
use crate::error::SourceError;
use crate::file::FileFormat;
use crate::read::{Part, TextRead};
use crate::version::{Version, VersionPart};
use crate::{Label, Loaded, Source};

/// How long to wait before calling a URL unreachable.
///
/// A default rather than a constant a caller cannot change: the number that matters is that
/// there **is** one. A source with no timeout turns a scheduler into a thread pool holding
/// sockets open against a server that stopped answering, and the symptom is a control plane
/// that appears to be doing nothing.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// How much body to accept.
///
/// The row limit this runtime is honest about is roughly a hundred thousand rows; a response
/// far past that is a mistake somebody wants to hear about rather than an out-of-memory kill
/// with no message. Configurable, because "roughly" is doing work in that sentence.
pub const DEFAULT_MAX_BYTES: u64 = crate::DEFAULT_MAX_BYTES;

/// How many redirects one read follows. A source that refused them would break on every host that
/// serves a canonical URL; one that followed them without a bound is a loop somebody else
/// controls.
const MAX_REDIRECTS: u32 = 5;

/// How ureq begins the message that quotes a `Location` it could not parse.
const BAD_LOCATION: &str = "location header is malformed";

/// Headers that say how the request itself is framed, which are this client's to send.
const FRAMING: [HeaderName; 8] = [
    header::HOST,
    header::CONTENT_LENGTH,
    header::TRANSFER_ENCODING,
    header::CONNECTION,
    header::EXPECT,
    header::UPGRADE,
    header::TE,
    header::TRAILER,
];

/// A URL that returns CSV, or JSON or Parquet with [`HttpSource::with_format`].
#[derive(Clone, Debug)]
pub struct HttpSource {
    url: String,
    timeout: Duration,
    /// What the body is. CSV unless the manifest says otherwise.
    format: FileFormat,
    /// The columns of a Parquet body to read, in this order; every column when `None`.
    columns: Option<Vec<String>>,
    /// What a text body is told beyond its text, and the limits every format is held to.
    read: TextRead,
    /// The environment variable holding a bearer token, when the server wants one. The **name**
    /// is kept, never the value: the token is read for each request and dropped after it, so it
    /// is never in this struct, its `Debug`, a log line or a compiled app.
    bearer_env: Option<String>,
    /// A bearer credential its caller keeps, read at each request — see
    /// [`crate::network::Credential`].
    bearer: Option<Arc<dyn crate::network::Credential>>,
    /// A header a server takes its key in, and the environment variable holding the key — again
    /// the name, never the value.
    header_env: Option<(HeaderName, String)>,
    /// A bearer token fetched with a client's credentials, and kept until it expires.
    oauth: Option<Tokens>,
    /// What is sent in a `POST`, for an API that is asked that way.
    body: Option<serde_json::Value>,
    /// Where requests find the server's addresses, when the caller decides — see
    /// [`crate::network::Resolve`].
    resolver: Option<Arc<dyn crate::network::Resolve>>,
    /// How to find the pages after the first, and the most there may be.
    pages: Option<(Follow, u32)>,
}

/// One response: its body, its label, its `Link` header and where it came from.
struct Fetched {
    /// What was asked for, or where that redirected to.
    url: String,
    body: Vec<u8>,
    label: Option<Label>,
    link: Option<String>,
}

impl HttpSource {
    /// A source at this URL, with the default timeout and size cap.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a scheme this source will not fetch. Only `http`
    /// and `https`: `file://` would be [`crate::FileSource`] wearing a disguise and would
    /// let a manifest read a path the manifest's own `file` field would have resolved
    /// differently, and everything else is a surprise.
    pub fn new(url: impl Into<String>) -> Result<HttpSource, SourceError> {
        let url = url.into();
        let lower = url.to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            return Err(SourceError::Misconfigured {
                source: redact(&url),
                reason: "a URL source is http:// or https:// — a local path is a `file` source"
                    .to_string(),
            });
        }
        Ok(HttpSource {
            url,
            timeout: DEFAULT_TIMEOUT,
            format: FileFormat::Csv,
            columns: None,
            read: TextRead {
                unnamed: true,
                ..TextRead::default()
            },
            bearer_env: None,
            bearer: None,
            header_env: None,
            oauth: None,
            body: None,
            resolver: None,
            pages: None,
        })
    }

    /// Send `Authorization: Bearer <token>` with every request, the token read from the
    /// environment variable `var` at the moment of the request.
    ///
    /// A **name**, because a manifest is a file people commit and a URL is a string people
    /// paste: the token belongs in neither. It is read per request, so an unset variable is an
    /// error naming the variable, never an unauthenticated request that fails later as a 401. A
    /// program that rotates tokens while it runs hands them over with a
    /// [`crate::network::Credential`]: nobody outside a process can change its environment.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a name that is not an environment variable name, and
    /// for a plain `http://` URL to anything but this machine: a bearer token sent in clear text
    /// across a network is a token given to everyone on the path. Use `https://`, or a loopback
    /// address when the server is on the same host.
    pub fn with_bearer_env(mut self, var: impl Into<String>) -> Result<HttpSource, SourceError> {
        let var = var.into();
        if !is_variable(&var) {
            return Err(self.misconfigured(format!(
                "`bearer_env = {var:?}` is not an environment variable name (letters, digits \
                 and `_`, not starting with a digit)"
            )));
        }
        self.check_token_transport("a bearer token")?;
        self.check_one_authorization()?;
        if self.oauth.is_some() {
            return Err(self.two_bearers());
        }
        // The last setter wins, whichever it is.
        self.bearer = None;
        self.bearer_env = Some(var);
        Ok(self)
    }

    /// Send `Authorization: Bearer <value>` with every request, the value read from
    /// `credential` at each one — a store the caller keeps rather than this process's
    /// environment. Takes the place of [`HttpSource::with_bearer_env`].
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a plain `http://` URL to anything but this machine,
    /// as [`HttpSource::with_bearer_env`].
    pub fn with_bearer(
        mut self,
        credential: Arc<dyn crate::network::Credential>,
    ) -> Result<HttpSource, SourceError> {
        self.check_token_transport("a bearer token")?;
        self.check_one_authorization()?;
        if self.oauth.is_some() {
            return Err(self.two_bearers());
        }
        self.bearer_env = None;
        self.bearer = Some(credential);
        Ok(self)
    }

    /// Send a bearer token fetched from an OAuth 2.0 endpoint with a client's credentials, and
    /// fetch another before it expires or when the server refuses it.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a token endpoint or a URL that is plain `http://` to
    /// anything but this machine, a variable name that is not one, and a source that already sends
    /// a bearer token.
    pub fn with_oauth(mut self, client: ClientCredentials) -> Result<HttpSource, SourceError> {
        if self.bearer.is_some() || self.bearer_env.is_some() {
            return Err(self.two_bearers());
        }
        self.check_token_transport("a bearer token")?;
        self.check_one_authorization()?;
        self.oauth = Some(Tokens::new(client).map_err(|why| self.misconfigured(why))?);
        Ok(self)
    }

    fn two_bearers(&self) -> SourceError {
        self.misconfigured(
            "`oauth` fetches a bearer token and `bearer_env` names one; leave one or the other out"
                .to_string(),
        )
    }

    /// Ask with a `POST` of this JSON rather than a `GET`: an API that takes a query in a body.
    /// It is sent at every refresh, so what it asks for must be a read. A parameter that
    /// [`HttpSource::with_pages`] names is then a field of it.
    pub fn with_body(mut self, body: serde_json::Value) -> HttpSource {
        self.body = Some(body);
        self
    }

    /// Send the header `name` with every request to the URL, its value read from the environment
    /// variable `var` at the moment of the request: how an API that takes a key in `X-Api-Key`,
    /// and not as a bearer token, is given one. The value is held to what
    /// [`HttpSource::with_bearer_env`] holds a token to: it is never kept or printed, and an
    /// unset or empty variable is an error naming the variable. It is sent to the URL and to
    /// nothing the URL redirects to.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a name that is not a header's or is one this client
    /// frames its requests with (`Host`, `Content-Length`), for a variable name that is not one,
    /// for a plain `http://` URL to anything but this machine, and for `Authorization` beside a
    /// bearer token, which is that header.
    pub fn with_header_env(
        mut self,
        name: &str,
        var: impl Into<String>,
    ) -> Result<HttpSource, SourceError> {
        let var = var.into();
        let header = HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
            self.misconfigured(format!(
                "`header_env` names {name:?}, which is not a header name"
            ))
        })?;
        if FRAMING.contains(&header) {
            return Err(self.misconfigured(format!(
                "`header_env` names `{name}`, which says how the request itself is sent and is \
                 not a source's to set"
            )));
        }
        if !is_variable(&var) {
            return Err(self.misconfigured(format!(
                "`header_env` reads {var:?}, which is not an environment variable name (letters, \
                 digits and `_`, not starting with a digit)"
            )));
        }
        self.check_token_transport("the value of `header_env`")?;
        self.header_env = Some((header, var));
        if self.bearer.is_some() || self.bearer_env.is_some() || self.oauth.is_some() {
            self.check_one_authorization()?;
        }
        Ok(self)
    }

    /// Find the server's addresses through `resolver`, and connect only to what it returns —
    /// each request, and each redirect. No proxy is used: one would resolve the name itself.
    pub fn with_resolver(mut self, resolver: Arc<dyn crate::network::Resolve>) -> HttpSource {
        self.resolver = Some(resolver);
        self
    }

    fn check_token_transport(&self, what: &str) -> Result<(), SourceError> {
        if !self.is_https() && !is_loopback(&self.url) {
            return Err(self.misconfigured(format!(
                "{what} is sent only over https://, or over http:// to this machine (localhost, \
                 127.0.0.1, [::1]); over plain http to anywhere else it travels in clear text"
            )));
        }
        Ok(())
    }

    /// A bearer token is an `Authorization` header, so a source sends one or the other.
    fn check_one_authorization(&self) -> Result<(), SourceError> {
        if matches!(&self.header_env, Some((name, _)) if *name == header::AUTHORIZATION) {
            return Err(self.misconfigured(
                "`header_env` names `Authorization`, which is the header a bearer token is sent \
                 in; name one of the two"
                    .to_string(),
            ));
        }
        Ok(())
    }

    fn misconfigured(&self, reason: String) -> SourceError {
        SourceError::Misconfigured {
            source: self.describe(),
            reason,
        }
    }

    /// Wait no longer than this for the whole exchange.
    pub fn with_timeout(mut self, timeout: Duration) -> HttpSource {
        self.timeout = timeout;
        self
    }

    /// Accept no more than this many bytes of body. A compressed body is held to it again once
    /// decompressed, and the rows of a Parquet, JSON or compressed one to it as they are held in
    /// memory.
    pub fn with_max_bytes(mut self, max_bytes: u64) -> HttpSource {
        self.read.max_bytes = Some(max_bytes);
        self
    }

    /// Read the body as this format. A URL says nothing reliable about its body's format — an
    /// export endpoint answers `?fmt=parquet` and `?fmt=csv` at one path — so it is named, never
    /// guessed. A body nobody named a format for is read as CSV, and refused when it is JSON
    /// objects or arrays.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a format this build was compiled without, naming the
    /// feature to rebuild with.
    pub fn with_format(mut self, format: FileFormat) -> Result<HttpSource, SourceError> {
        if let Some(reason) = format.not_compiled_reason() {
            return Err(self.misconfigured(reason));
        }
        self.read.check(format).map_err(|e| e.of(self.describe()))?;
        if self.pages.is_some() && format != FileFormat::Json {
            return Err(self.pages_are_json());
        }
        self.format = format;
        self.read.unnamed = false;
        Ok(self)
    }

    fn pages_are_json(&self) -> SourceError {
        self.misconfigured(
            "`pages` follows the pages of a JSON API; add `format = \"json\"`".to_string(),
        )
    }

    /// Read a CSV written with something other than commas between its fields, or commas in its
    /// numbers.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a format that is not CSV.
    pub fn with_dialect(mut self, dialect: CsvDialect) -> Result<HttpSource, SourceError> {
        self.read.dialect = dialect;
        self.read
            .check(self.format)
            .map_err(|e| e.of(self.describe()))?;
        Ok(self)
    }

    /// Refuse a body of more rows than this. Without it the limit is
    /// [`crate::DEFAULT_MAX_ROWS`], except for a CSV body that is not compressed, which only its
    /// bytes bound.
    pub fn with_max_rows(mut self, max_rows: u64) -> HttpSource {
        self.read.max_rows = Some(max_rows);
        self
    }

    /// Read only these columns of a Parquet body, as [`crate::FileSource::with_columns`]. The
    /// body is still fetched whole and held to `max_bytes`. A text body ignores it.
    pub fn with_columns(mut self, columns: Vec<String>) -> HttpSource {
        self.columns = Some(columns);
        self
    }

    /// Read these columns of a text body as text whatever their values look like, as
    /// [`crate::FileSource::with_text_columns`]. A Parquet body has its types in its footer and
    /// ignores it.
    pub fn with_text_columns(mut self, names: impl IntoIterator<Item = String>) -> HttpSource {
        self.read.text.extend(names);
        self
    }

    /// The columns the body is declared to have, as
    /// [`crate::FileSource::with_declared_columns`]: the shape of a JSON body with no rows.
    pub fn with_declared_columns(mut self, columns: Vec<(String, ColumnType)>) -> HttpSource {
        self.read.declared = columns;
        self
    }

    /// Where the rows are inside each JSON document, as [`crate::FileSource::with_records`]:
    /// `data.items`.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a path that is not names with dots between, and for a
    /// source that does not read JSON, so [`HttpSource::with_format`] comes first.
    pub fn with_records(mut self, path: impl Into<String>) -> Result<HttpSource, SourceError> {
        self.read
            .set_records(path.into())
            .and_then(|()| self.read.check(self.format))
            .map_err(|e| e.of(self.describe()))?;
        Ok(self)
    }

    /// Read the pages after the first as well, found as `follow` says, and refuse an API with
    /// more than `max` of them. [`HttpSource::with_timeout`] is then each page's, and the limits
    /// are all of theirs together.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a source that does not read JSON, so
    /// [`HttpSource::with_format`] comes first, and for a name that can be none.
    pub fn with_pages(mut self, follow: Follow, max: u32) -> Result<HttpSource, SourceError> {
        if self.format != FileFormat::Json {
            return Err(self.pages_are_json());
        }
        if max == 0 {
            return Err(self.misconfigured(
                "`pages.max = 0` would refuse every load; leave it out for the default".to_string(),
            ));
        }
        follow.check().map_err(|why| self.misconfigured(why))?;
        self.pages = Some((follow, max));
        Ok(self)
    }

    /// What the body is read as.
    pub fn format(&self) -> FileFormat {
        self.format
    }

    /// The URL, as given.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// What asks for this source's rows, or for the first page of them.
    fn ask(&self) -> Ask {
        Ask {
            url: self.url.clone(),
            body: self.body.clone(),
        }
    }

    fn agent(&self) -> ureq::Agent {
        let token = self.bearer_env.is_some()
            || self.bearer.is_some()
            || self.header_env.is_some()
            || self.oauth.is_some();
        self.agent_to(self.is_https(), token)
    }

    /// What a request is sent with, to an address that is `https` or not, with or without a
    /// `credential`.
    fn agent_to(&self, https: bool, credential: bool) -> ureq::Agent {
        let builder = ureq::Agent::config_builder();
        // A token over plain http is allowed only because the request never leaves this
        // machine (see `with_bearer_env`). ureq's default reads HTTP_PROXY/ALL_PROXY from the
        // environment and would send that request, token and all, in clear text to the proxy,
        // unless NO_PROXY happened to cover the host. So a credentialed http:// request goes
        // direct. Over https a proxy only tunnels the encrypted bytes, and is kept.
        // And a source with a resolver connects only where it said, which a proxy would not.
        let builder = if (credential && !https) || self.resolver.is_some() {
            builder.proxy(None)
        } else {
            builder
        };
        let config = builder
            .timeout_global(Some(self.timeout))
            .max_redirects(MAX_REDIRECTS)
            // A status is a RESPONSE here, not a transport failure. ureq's default folds a
            // 404 into the same `Err` as a refused connection, and the two must not be one
            // thing: `SourceError::is_retryable` is what a scheduler backs off on, and a
            // scheduler that retries a 404 every minute forever is the consequence of
            // letting the client make that judgement. `classify` below makes it here, once.
            .http_status_as_error(false)
            // A credential is never carried to wherever a redirect points. ureq's default, set
            // here so a future default cannot quietly change it: a server that redirects an
            // authenticated request elsewhere gets an unauthenticated one, and says 401.
            .redirect_auth_headers(ureq::config::RedirectAuthHeaders::Never)
            .build();
        crate::network::agent(config, self.resolver.as_ref())
    }

    fn is_https(&self) -> bool {
        is_https(&self.url)
    }

    /// The `Authorization` value for this request, or `None` for a source that sends none.
    fn authorization(&self) -> Result<Option<String>, SourceError> {
        if let Some(credential) = &self.bearer {
            return match credential.value() {
                Ok(token) if !token.trim().is_empty() => {
                    Ok(Some(format!("Bearer {}", token.trim())))
                }
                Ok(_) => Err(SourceError::Misconfigured {
                    source: self.describe(),
                    reason: "its bearer credential is empty".to_string(),
                }),
                Err(why) => Err(SourceError::Misconfigured {
                    source: self.describe(),
                    reason: format!("its bearer credential could not be read: {why}"),
                }),
            };
        }
        let Some(var) = &self.bearer_env else {
            return Ok(None);
        };
        match std::env::var(var) {
            Ok(token) if !token.trim().is_empty() => Ok(Some(format!("Bearer {}", token.trim()))),
            // Not retryable: a variable does not set itself between two refreshes, and a
            // schedule that retried this every minute would only fill a log.
            _ => Err(SourceError::Misconfigured {
                source: self.describe(),
                reason: format!(
                    "`bearer_env` names the environment variable `{var}`, and it is not set \
                     (or is empty) in this process"
                ),
            }),
        }
    }

    /// The header [`HttpSource::with_header_env`] names, with its value for this request.
    fn header(&self) -> Result<Option<(HeaderName, HeaderValue)>, SourceError> {
        let Some((name, var)) = &self.header_env else {
            return Ok(None);
        };
        let value = std::env::var(var).unwrap_or_default();
        let value = value.trim();
        if value.is_empty() {
            return Err(self.misconfigured(format!(
                "`header_env` names the environment variable `{var}`, and it is not set (or is \
                 empty) in this process"
            )));
        }
        let mut value = HeaderValue::from_str(value).map_err(|_| {
            self.misconfigured(format!(
                "the value of the environment variable `{var}`, which `header_env` names, holds \
                 a character a header cannot"
            ))
        })?;
        value.set_sensitive(true);
        Ok(Some((name.clone(), value)))
    }

    /// One request, to this source's URL or to another page of it, and whatever it redirects to:
    /// the response, of any status.
    fn request(
        &self,
        ask: &Ask,
        head: bool,
    ) -> Result<ureq::http::Response<ureq::Body>, SourceError> {
        let agent = self.agent();
        let Some(tokens) = &self.oauth else {
            return self.send(&agent, ask, head, self.authorization()?);
        };
        let token = || {
            // The address it is at decides whether a proxy may carry it there, not the source's.
            let agent = || self.agent_to(tokens.over_https(), true);
            tokens.token(agent).map_err(|e| match e {
                NoToken::Later(reason) => SourceError::Unreachable {
                    source: self.describe(),
                    reason,
                },
                NoToken::Wrong(reason) => self.misconfigured(reason),
            })
        };
        let (held, fresh) = token()?;
        let response = self.send(&agent, ask, head, Some(format!("Bearer {held}")))?;
        // One that was kept may have been revoked, or have lasted less long than it said.
        if fresh || response.status().as_u16() != 401 {
            return Ok(response);
        }
        tokens.refused(&held);
        let (new, _) = token()?;
        self.send(&agent, ask, head, Some(format!("Bearer {new}")))
    }

    /// [`HttpSource::request`], with what it signs in with decided.
    fn send(
        &self,
        agent: &ureq::Agent,
        ask: &Ask,
        head: bool,
        authorization: Option<String>,
    ) -> Result<ureq::http::Response<ureq::Body>, SourceError> {
        if let Some(body) = &ask.body {
            return self.post(agent, &ask.url, body, authorization);
        }
        let url = ask.url.as_str();
        let to = |url: &str| {
            if head {
                agent.head(url)
            } else {
                agent.get(url)
            }
        };
        let started = Instant::now();
        let mut request = to(url);
        if let Some(value) = authorization {
            request = request.header(header::AUTHORIZATION, value);
        }
        let Some((name, value)) = self.header()? else {
            return request.call().map_err(|e| self.unreachable(&e));
        };
        // ureq leaves `Authorization` behind at a redirect and carries every other header along,
        // and this one is a credential too. So the first redirect is followed here, by a request
        // that never had it.
        let response = request
            .header(name, value)
            .config()
            .max_redirects(0)
            .build()
            .call()
            .map_err(|e| self.unreachable(&e))?;
        let Some(location) = matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308)
            .then(|| response.headers().get(header::LOCATION))
            .flatten()
        else {
            return Ok(response);
        };
        let next = location
            .to_str()
            .ok()
            .and_then(|location| redirected(url, location))
            .ok_or_else(|| SourceError::Unreadable {
                source: self.describe(),
                reason: "it redirects to something that is not an http:// or https:// URL"
                    .to_string(),
            })?;
        to(&next)
            .config()
            .max_redirects(MAX_REDIRECTS - 1)
            .timeout_global(Some(self.timeout.saturating_sub(started.elapsed())))
            .build()
            .call()
            .map_err(|e| self.unreachable(&e))
    }

    fn post(
        &self,
        agent: &ureq::Agent,
        url: &str,
        body: &serde_json::Value,
        authorization: Option<String>,
    ) -> Result<ureq::http::Response<ureq::Body>, SourceError> {
        // A redirect of a `POST` is followed by a `GET` as often as not, which would ask for
        // something else and be answered.
        let mut request = agent.post(url).config().max_redirects(0).build();
        if let Some(value) = authorization {
            request = request.header(header::AUTHORIZATION, value);
        }
        if let Some((name, value)) = self.header()? {
            request = request.header(name, value);
        }
        let response = request
            .header(header::CONTENT_TYPE, "application/json")
            .send(body.to_string())
            .map_err(|e| self.unreachable(&e))?;
        if response.status().is_redirection() {
            return Err(SourceError::Unreadable {
                source: self.describe(),
                reason: format!(
                    "HTTP {}: it redirects a `POST`, which is not followed; set `url` to the \
                     address it moved to",
                    response.status().as_u16()
                ),
            });
        }
        Ok(response)
    }

    /// Every page's body, and their label when it is the same one: a table that changed between
    /// two pages is neither of its versions.
    fn fetch(&self) -> Result<(Vec<Vec<u8>>, Option<Label>), SourceError> {
        let (max_rows, max_bytes) = self.read.limits();
        let Some((follow, max)) = &self.pages else {
            let only = self.fetch_one(&self.ask(), max_bytes)?;
            return Ok((vec![only.body], only.label));
        };
        let unreadable = |number: u64, reason: String| SourceError::Unreadable {
            source: self.describe(),
            reason: format!("page {number}: {reason}"),
        };
        let mut bodies: Vec<Vec<u8>> = Vec::new();
        let mut label = None;
        let mut left = max_bytes;
        let mut so_far = 0;
        let asked = self.ask();
        let mut ask = follow
            .first(&asked)
            .map_err(|why| self.misconfigured(why))?;
        loop {
            let number = bodies.len() as u64 + 1;
            if number > u64::from(*max) {
                return Err(SourceError::Unreadable {
                    source: self.describe(),
                    reason: pages::too_many(*max),
                });
            }
            let page = self.fetch_one(&ask, left)?;
            left -= page.body.len() as u64;
            // The page before, whatever was asked: every one after it would be too. Two pages
            // with no rows in them are alike and are no such thing.
            let again = bodies.last() == Some(&page.body);
            let next = {
                let text = decode(&page.body, FileFormat::Json, Some(max_bytes))
                    .map_err(|e| e.within(&format!("page {number}")).of(self.describe()))?;
                let rows = crate::json::count(&text, self.read.records.as_deref())
                    .map_err(|why| unreadable(number, why))?;
                if again && rows > 0 {
                    return Err(SourceError::Unreadable {
                        source: self.describe(),
                        reason: pages::again(number, follow),
                    });
                }
                so_far += rows;
                // The reader says this too, once it has them all, and there may be many.
                if so_far > max_rows {
                    return Err(SourceError::Unreadable {
                        source: self.describe(),
                        reason: format!(
                            "its first {number} pages hold more than {max_rows} rows, this \
                             source's limit"
                        ),
                    });
                }
                let read = Page {
                    number,
                    url: &page.url,
                    text: &text,
                    link: page.link.as_deref(),
                    rows,
                    so_far,
                };
                let next = follow.after(&asked, &read);
                // Past the last, and nothing to read: unless it is all there is.
                if rows == 0 && number > 1 && follow.ends_empty() {
                    return Ok((bodies, label));
                }
                next.map_err(|why| unreadable(number, why))?
            };
            if number == 1 {
                label = page.label;
            } else if label != page.label {
                label = None;
            }
            bodies.push(page.body);
            match next {
                None => return Ok((bodies, label)),
                Some(next) => ask = next,
            }
        }
    }

    /// The bodies as the reader takes them, each told by its number when there are several.
    fn parts<'a>(names: &'a [String], bodies: &'a [Vec<u8>]) -> Vec<Part<'a>> {
        let several = bodies.len() > 1;
        let named = names.iter().zip(bodies);
        named
            .map(|(name, bytes)| Part {
                file: None,
                name: several.then_some(name.as_str()),
                bytes,
            })
            .collect()
    }

    /// One body, and the [`Label`] its response's headers give: a Lakeleto export's
    /// `lakeleto-provenance` and `lakeleto-mart`, read from the response that carried these
    /// very bytes, so the label is always the label of the rows parsed from them.
    fn fetch_one(&self, ask: &Ask, left: u64) -> Result<Fetched, SourceError> {
        let response = self.request(ask, false)?;

        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(self.status_error(status));
        }

        let named = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let label = Label::from_lakeleto_headers(
            named("lakeleto-provenance").as_deref(),
            named("lakeleto-mart").as_deref(),
        );
        // A server may send the header more than once, which is one with commas between. One that
        // is not UTF-8 is the Latin-1 it once had to be: left out, it would say there is no more.
        let links = response.headers().get_all(header::LINK);
        let links: Vec<String> = links
            .iter()
            .map(|v| match std::str::from_utf8(v.as_bytes()) {
                Ok(text) => text.to_string(),
                Err(_) => v.as_bytes().iter().map(|b| char::from(*b)).collect(),
            })
            .collect();
        let from = response.get_uri().to_string();
        let link = (!links.is_empty()).then(|| links.join(", "));
        let (_, max_bytes) = self.read.limits();
        let too_large = || SourceError::Unreadable {
            source: self.describe(),
            reason: match self.pages {
                Some(_) => format!("its pages are larger than the limit of {max_bytes} bytes"),
                None => format!("the response body is larger than the limit of {max_bytes} bytes"),
            },
        };
        // One byte past the limit is asked for: ureq refuses a read *at* its limit, whether or
        // not the body ended there.
        let body = response
            .into_body()
            .with_config()
            .limit(left.saturating_add(1))
            .read_to_vec()
            .map_err(|e| match e {
                ureq::Error::BodyExceedsLimit(_) => too_large(),
                // Cut off half-way, or too slow: what asking again may well mend.
                ureq::Error::Io(_) | ureq::Error::Timeout(_) => SourceError::Unreachable {
                    source: self.describe(),
                    reason: format!("the response stopped before its end: {e}"),
                },
                e => SourceError::Unreadable {
                    source: self.describe(),
                    reason: format!("could not read the response body: {e}"),
                },
            })?;
        if body.len() as u64 > left {
            return Err(too_large());
        }
        Ok(Fetched {
            url: from,
            body,
            label,
            link,
        })
    }

    /// A non-success status, split by whether waiting could plausibly help.
    ///
    /// The split is the whole reason this is a function. **5xx and 429 are `Unreachable`** —
    /// the server is saying "not now", and a refresh schedule should back off and come back.
    /// **Every other 4xx is `Unreadable`** — a 404, a 401, a 403 is the configuration being
    /// wrong, and retrying it every minute until somebody notices is how a source that was
    /// deleted last quarter is still generating traffic today.
    fn status_error(&self, status: u16) -> SourceError {
        let reason = format!("HTTP {status}");
        if status >= 500 || status == 429 {
            SourceError::Unreachable {
                source: self.describe(),
                reason,
            }
        } else {
            SourceError::Unreadable {
                source: self.describe(),
                reason,
            }
        }
    }

    fn unreachable(&self, e: &ureq::Error) -> SourceError {
        // A resolver refusing the request is a decision about where it may go, not an outage:
        // retrying it changes nothing until somebody changes the URL or the policy.
        if let Some(why) = crate::network::refusal(e) {
            return SourceError::Misconfigured {
                source: self.describe(),
                reason: format!("this host does not fetch it: {why}"),
            };
        }
        // `e.to_string()` and never the debug form: ureq's `Debug` can carry the request, and a
        // request carries whatever is in the URL. Two of its messages quote a URL whole, though,
        // and where a server redirects to is as likely to be signed as where it was asked.
        let said = e.to_string();
        if matches!(e, ureq::Error::BadUri(_)) || said.contains(BAD_LOCATION) {
            return SourceError::Unreadable {
                source: self.describe(),
                reason: "it is, or redirects to, something that is not a URL".to_string(),
            };
        }
        SourceError::Unreachable {
            source: self.describe(),
            reason: said,
        }
    }
}

#[cfg(feature = "parquet")]
impl HttpSource {
    fn limits(&self) -> crate::parquet::Limits {
        let (max_rows, max_bytes) = self.read.limits();
        crate::parquet::Limits {
            max_rows,
            max_bytes,
        }
    }

    fn parquet_schema(&self, body: Vec<u8>) -> Result<Vec<(String, ColumnType)>, SourceError> {
        let body = bytes::Bytes::from(body);
        crate::parquet::schema_bytes(&body, self.limits(), self.columns.as_deref())
            .map_err(|e| crate::file::parquet_error(self.describe(), e))
    }

    fn parquet_load(
        &self,
        body: Vec<u8>,
        into: Box<dyn FrameBuilder>,
    ) -> Result<Arc<dyn Frame>, SourceError> {
        let body = bytes::Bytes::from(body);
        // A body that arrived is never `Unreachable` because of what is in it.
        let columns = self.columns.as_deref();
        crate::parquet::load_bytes(body, self.limits(), columns, into).map_err(|e| {
            SourceError::Unreadable {
                source: self.describe(),
                reason: e.to_string(),
            }
        })
    }
}

/// `with_format` refuses Parquet in a build without the feature, so these are unreachable in
/// practice; they refuse rather than misread if a source is built some other way.
#[cfg(not(feature = "parquet"))]
impl HttpSource {
    fn parquet_schema(&self, _body: Vec<u8>) -> Result<Vec<(String, ColumnType)>, SourceError> {
        Err(self.parquet_not_compiled())
    }

    fn parquet_load(
        &self,
        _body: Vec<u8>,
        _into: Box<dyn FrameBuilder>,
    ) -> Result<Arc<dyn Frame>, SourceError> {
        Err(self.parquet_not_compiled())
    }

    fn parquet_not_compiled(&self) -> SourceError {
        SourceError::Misconfigured {
            source: self.describe(),
            reason: FileFormat::Parquet
                .not_compiled_reason()
                .unwrap_or_default(),
        }
    }
}

impl Source for HttpSource {
    /// The URL with its query string and any userinfo removed — see [`redact`].
    fn describe(&self) -> String {
        format!("url {}", redact(&self.url))
    }

    fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
        // One request, and the types come from the body, so this costs exactly a load. Said
        // out loud because over a network the difference between "cheap" and "the same as
        // loading" is somebody's rate limit.
        let (mut bodies, _) = self.fetch()?;
        match self.format {
            FileFormat::Parquet => self.parquet_schema(bodies.remove(0)),
            format => self
                .read
                .schema(format, &Self::parts(&numbered(&bodies), &bodies))
                .map_err(|e| e.of(self.describe())),
        }
    }

    fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
        self.load_labelled(into).map(|loaded| loaded.frame)
    }

    /// The rows, and the label the same response's headers gave them.
    fn load_labelled(&self, into: Box<dyn FrameBuilder>) -> Result<Loaded, SourceError> {
        let (mut bodies, label) = self.fetch()?;
        let frame = match self.format {
            FileFormat::Parquet => self.parquet_load(bodies.remove(0), into)?,
            format => self
                .read
                .load(format, &Self::parts(&numbered(&bodies), &bodies), into)
                .map_err(|e| e.of(self.describe()))?,
        };
        Ok(Loaded { frame, label })
    }

    /// A `HEAD` request, and the validators the server chose to send.
    ///
    /// `ETag` first, `Last-Modified` second, and **[`Version::unknowable`] when there is
    /// neither** — which makes every refresh reload. That is the deliberate choice: a server
    /// with no validator has told us nothing, and reporting an equal version because two
    /// responses happened to have the same length is how a dashboard shows yesterday's
    /// number with today's timestamp on it. `Content-Length` is included when a validator is
    /// present and never on its own.
    ///
    /// A source of pages has none either: the first page's says nothing of the others. Nor has one
    /// that is asked in a `POST`, whose answer is no page of the address for a `HEAD` to ask about.
    fn version(&self) -> Result<Version, SourceError> {
        if self.pages.is_some() || self.body.is_some() {
            return Ok(Version::unknowable());
        }
        let response = self.request(&self.ask(), true)?;

        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            // A server that refuses `HEAD` — some answer 405, some 501 — has told us nothing
            // about staleness, and failing the refresh over it would strand the source
            // entirely. Reload instead. A 5xx or a 404 is a different matter: that is the
            // source being unreachable or gone, and it is reported as such so a schedule can
            // back off and a person can be told.
            if status == 405 || status == 501 {
                return Ok(Version::unknowable());
            }
            return Err(self.status_error(status));
        }

        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let etag = header("etag");
        let modified = header("last-modified");

        if etag.is_none() && modified.is_none() {
            return Ok(Version::unknowable());
        }

        let length = header("content-length");
        Ok(Version::of(
            b'h',
            &[
                etag.as_deref()
                    .map_or(VersionPart::Absent, VersionPart::Text),
                modified
                    .as_deref()
                    .map_or(VersionPart::Absent, VersionPart::Text),
                length
                    .as_deref()
                    .map_or(VersionPart::Absent, VersionPart::Text),
            ],
        ))
    }
}

/// What each page is called in an error.
fn numbered(bodies: &[Vec<u8>]) -> Vec<String> {
    (1..=bodies.len()).map(|n| format!("page {n}")).collect()
}

/// Whether `name` can name an environment variable: letters, digits and `_`, not starting with a
/// digit.
fn is_variable(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The URL a redirect from `base` to `location` leads to (RFC 3986 §5.2), without the userinfo
/// `base` may hold, or `None` when it is not an HTTP one.
fn redirected(base: &str, location: &str) -> Option<String> {
    let location = location.split('#').next().unwrap_or_default();
    let (scheme, rest) = base.split_once("://")?;
    if let Some(network) = location.strip_prefix("//") {
        return Some(format!("{scheme}://{network}"));
    }
    // A scheme is what stands before a `:` that no `/` or `?` comes ahead of.
    let head = &location[..location.find(['/', '?']).unwrap_or(location.len())];
    if let Some((other, _)) = head.split_once(':') {
        let http = other.eq_ignore_ascii_case("http") || other.eq_ignore_ascii_case("https");
        return http.then(|| location.to_string());
    }
    let (authority, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let document = path.split('#').next().unwrap_or_default();
    // Nothing, or nothing but a fragment, is the same document: its query is part of which.
    if location.is_empty() {
        return Some(format!("{scheme}://{host}{document}"));
    }
    let path = document.split('?').next().unwrap_or_default();
    if location.starts_with('?') {
        return Some(format!("{scheme}://{host}{path}{location}"));
    }
    let (to, query) = location.split_at(location.find('?').unwrap_or(location.len()));
    let mut segments: Vec<&str> = if to.starts_with('/') {
        Vec::new()
    } else {
        // Beside the document at `path`, not under it.
        path.split('/').skip(1).collect()
    };
    segments.pop();
    let steps: Vec<&str> = to.strip_prefix('/').unwrap_or(to).split('/').collect();
    for (i, step) in steps.iter().enumerate() {
        let last = i + 1 == steps.len();
        match *step {
            "." | ".." => {
                if *step == ".." {
                    segments.pop();
                }
                if last {
                    segments.push("");
                }
            }
            step => segments.push(step),
        }
    }
    Some(format!("{scheme}://{host}/{}{query}", segments.join("/")))
}

fn is_https(url: &str) -> bool {
    url.to_ascii_lowercase().starts_with("https://")
}

/// Whether `url`'s host is this machine: `localhost`, `127.0.0.0/8` or `[::1]`.
///
/// Decided on the text of the URL, not by resolving it — a name that resolves to a loopback
/// address today is a name somebody can point elsewhere tomorrow.
pub(crate) fn is_loopback(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(v6) = host_port.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let host = host.to_ascii_lowercase();
    host == "localhost"
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_loopback())
}

/// A URL with everything that could be a secret removed: userinfo, and the whole query.
///
/// Signed URLs put a token in the query string and plenty of APIs put a key there, so the
/// query goes whole rather than by a list of parameter names somebody has to keep current.
/// What is left — scheme, host, path — is what a person needs to recognise which source
/// failed. A fragment goes too: it is never sent, so whatever is in one was put there by mistake.
pub fn redact(url: &str) -> String {
    // A password with a `/`, a `?` or a `#` in it that nobody escaped ends the host early, and
    // the rest of it would be a path. What stands where a port should is then no number.
    if let Some((scheme, rest)) = url.split_once("://") {
        let (host, after) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
        let port = match host.rsplit_once(':') {
            Some((_, port)) if !host.starts_with('[') => port,
            _ => "",
        };
        if !host.contains('@')
            && after.contains('@')
            && port.contains(|c: char| !c.is_ascii_digit())
        {
            return format!("{scheme}://***");
        }
    }

    let cut = url.find(['?', '#']);
    let before_query = &url[..cut.unwrap_or(url.len())];

    // `scheme://userinfo@host/path` — the userinfo is between `//` and the FIRST `@` that
    // precedes the first `/` of the path.
    let redacted = match before_query.split_once("://") {
        Some((scheme, rest)) => {
            let authority_end = rest.find('/').unwrap_or(rest.len());
            match rest[..authority_end].rsplit_once('@') {
                Some((_, host)) => format!("{scheme}://***@{host}{}", &rest[authority_end..]),
                None => before_query.to_string(),
            }
        }
        None => before_query.to_string(),
    };

    match cut {
        Some(at) => format!("{redacted}{}***", &url[at..=at]),
        None => redacted,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whichever bearer setter runs last is the one a request uses: a credential set and then
    /// replaced by an environment variable does not linger and take precedence.
    #[test]
    fn the_last_bearer_setter_wins() {
        #[derive(Debug)]
        struct Fixed;
        impl crate::network::Credential for Fixed {
            fn value(&self) -> Result<String, String> {
                Ok("from-the-store".to_string())
            }
        }
        let s = HttpSource::new("https://example.com/a.csv")
            .unwrap()
            .with_bearer(Arc::new(Fixed))
            .unwrap()
            .with_bearer_env("SOME_TOKEN")
            .unwrap();
        assert!(s.bearer.is_none());
        assert_eq!(s.bearer_env.as_deref(), Some("SOME_TOKEN"));
        let s = s.with_bearer(Arc::new(Fixed)).unwrap();
        assert!(s.bearer_env.is_none());
        assert_eq!(
            s.authorization().unwrap().as_deref(),
            Some("Bearer from-the-store")
        );
    }

    #[test]
    fn a_redirect_leads_where_a_browser_would_go() {
        let from = |base: &str, location: &str| redirected(base, location);
        let base = "https://user:pass@api.example.com:8443/v1/export/rows?page=1#top";
        for (location, to) in [
            (
                "https://cdn.example.net/x?sig=1",
                "https://cdn.example.net/x?sig=1",
            ),
            ("HTTP://cdn.example.net/x", "HTTP://cdn.example.net/x"),
            ("//cdn.example.net/x", "https://cdn.example.net/x"),
            ("/v2/rows", "https://api.example.com:8443/v2/rows"),
            ("/", "https://api.example.com:8443/"),
            (
                "rows.json",
                "https://api.example.com:8443/v1/export/rows.json",
            ),
            ("./a/b", "https://api.example.com:8443/v1/export/a/b"),
            (
                "../rows?q=a/../b",
                "https://api.example.com:8443/v1/rows?q=a/../b",
            ),
            ("../../../../x", "https://api.example.com:8443/x"),
            ("..", "https://api.example.com:8443/v1/"),
            (
                "?page=2",
                "https://api.example.com:8443/v1/export/rows?page=2",
            ),
            // Nothing but a fragment is the same document, query and all.
            (
                "#next",
                "https://api.example.com:8443/v1/export/rows?page=1",
            ),
            ("", "https://api.example.com:8443/v1/export/rows?page=1"),
            ("?#next", "https://api.example.com:8443/v1/export/rows?"),
            (
                "a?t=12:30",
                "https://api.example.com:8443/v1/export/a?t=12:30",
            ),
        ] {
            assert_eq!(from(base, location).as_deref(), Some(to), "{location}");
        }
        assert_eq!(
            from("http://127.0.0.1:80", "x").as_deref(),
            Some("http://127.0.0.1:80/x")
        );
        // A `?` in a fragment begins no query.
        assert_eq!(
            from("http://127.0.0.1/a#b?c", "#d").as_deref(),
            Some("http://127.0.0.1/a")
        );
        for elsewhere in ["file:///etc/passwd", "ftp://example.com/x", "data:,x"] {
            assert_eq!(from(base, elsewhere), None, "{elsewhere}");
        }
    }

    #[test]
    fn a_query_string_and_any_userinfo_are_removed() {
        assert_eq!(
            redact("https://example.com/data.csv?token=hunter2"),
            "https://example.com/data.csv?***"
        );
        assert_eq!(
            redact("https://user:pass@example.com/data.csv"),
            "https://***@example.com/data.csv"
        );
        assert_eq!(
            redact("https://user:pass@example.com/d.csv?sig=abc"),
            "https://***@example.com/d.csv?***"
        );
        assert_eq!(
            redact("https://example.com/data.csv"),
            "https://example.com/data.csv"
        );
        // An `@` in the PATH is not userinfo, and must not be mistaken for it.
        assert_eq!(
            redact("https://example.com/a@b/data.csv"),
            "https://example.com/a@b/data.csv"
        );
        assert_eq!(
            redact("http://[::1]:8080/a@b.csv"),
            "http://[::1]:8080/a@b.csv"
        );
        assert_eq!(
            redact("https://example.com/data.csv#token=hunter2?x"),
            "https://example.com/data.csv#***"
        );
        // A password that should have been escaped is one all the same, wherever it was cut.
        for wrong in ["hunt/er2", "hunt?er2", "hunt#er2", "h:unt/er2"] {
            assert_eq!(
                redact(&format!("https://user:{wrong}@example.com/data.csv")),
                "https://***"
            );
        }
    }

    #[test]
    fn a_bearer_token_never_travels_in_clear_text_off_this_machine() {
        for ok in [
            "https://example.com/x.csv",
            "http://127.0.0.1:7979/v1/export?path=/m.parquet",
            "http://localhost/x.csv",
            "http://[::1]:8080/x.csv",
            "http://127.1.2.3/x.csv",
        ] {
            assert!(
                HttpSource::new(ok)
                    .unwrap()
                    .with_bearer_env("TOKEN")
                    .is_ok(),
                "{ok}"
            );
        }
        for bad in [
            "http://example.com/x.csv",
            "http://10.0.0.5:7979/x.csv",
            // A name that only looks local is not trusted: it is decided on text, not DNS.
            "http://localhost.example.com/x.csv",
            "http://127.0.0.1.example.com/x.csv",
        ] {
            let err = HttpSource::new(bad)
                .unwrap()
                .with_bearer_env("TOKEN")
                .unwrap_err();
            assert!(
                matches!(err, SourceError::Misconfigured { .. }),
                "{bad}: {err:?}"
            );
        }
        for name in ["", "1ABC", "MY-TOKEN", "A B", "$TOKEN"] {
            assert!(
                HttpSource::new("https://example.com/x.csv")
                    .unwrap()
                    .with_bearer_env(name)
                    .is_err(),
                "{name:?}"
            );
        }
    }

    #[test]
    fn a_scheme_this_source_will_not_fetch_is_refused_before_anything_is_opened() {
        for bad in [
            "file:///etc/passwd",
            "ftp://example.com/x.csv",
            "/tmp/x.csv",
        ] {
            let err = HttpSource::new(bad).unwrap_err();
            assert!(
                matches!(err, SourceError::Misconfigured { .. }),
                "{bad}: {err:?}"
            );
            assert!(!err.is_retryable(), "{bad} is not fixed by retrying");
        }
        assert!(HttpSource::new("HTTPS://Example.com/x.csv").is_ok());
    }
}
