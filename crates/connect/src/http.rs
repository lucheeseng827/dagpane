//! A source that is a URL returning CSV. **Behind the `http` feature; off by default.**
//!
//! This is the first network client in the tree, and the invariant it replaces was worth
//! something: *a data-app runtime that can phone home is not one anybody self-hosts.* What
//! makes it acceptable to weaken is the shape, not the intention — the client is compiled in
//! only when somebody asks for it by feature, a default `cargo build` of this workspace
//! links no HTTP stack at all, and CI names this crate's manifest as the only place the
//! dependency may appear.

use std::sync::Arc;
use std::time::Duration;

use dagpane_core::frame::{Frame, FrameBuilder};
use dagpane_core::ColumnType;

use crate::error::SourceError;
use crate::file::FileFormat;
use crate::version::{Version, VersionPart};
use crate::{csv, Label, Loaded, Source};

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

/// A URL that returns CSV, or Parquet with [`HttpSource::with_format`].
#[derive(Clone, Debug)]
pub struct HttpSource {
    url: String,
    timeout: Duration,
    max_bytes: u64,
    /// What the body is. CSV unless the manifest says otherwise.
    format: FileFormat,
    /// Rows a Parquet body may hold, checked against its footer before a row is decoded.
    max_rows: u64,
    /// The columns of a Parquet body to read, in this order; every column when `None`.
    columns: Option<Vec<String>>,
    /// What a CSV body is told beyond its text.
    csv: csv::CsvOptions,
    /// The environment variable holding a bearer token, when the server wants one. The **name**
    /// is kept, never the value: the token is read for each request and dropped after it, so it
    /// is never in this struct, its `Debug`, a log line or a compiled app.
    bearer_env: Option<String>,
    /// A bearer credential its caller keeps, read at each request — see
    /// [`crate::network::Credential`].
    bearer: Option<Arc<dyn crate::network::Credential>>,
    /// Where requests find the server's addresses, when the caller decides — see
    /// [`crate::network::Resolve`].
    resolver: Option<Arc<dyn crate::network::Resolve>>,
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
            max_bytes: DEFAULT_MAX_BYTES,
            format: FileFormat::Csv,
            max_rows: crate::DEFAULT_MAX_ROWS,
            columns: None,
            csv: csv::CsvOptions::default(),
            bearer_env: None,
            bearer: None,
            resolver: None,
        })
    }

    /// Send `Authorization: Bearer <token>` with every request, the token read from the
    /// environment variable `var` at the moment of the request.
    ///
    /// A **name**, because a manifest is a file people commit and a URL is a string people
    /// paste: the token belongs in neither. Reading it per request means a rotated token is
    /// picked up by the next refresh without recompiling anything, and an unset variable is an
    /// error naming the variable, never an unauthenticated request that fails later as a 401.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a name that is not an environment variable name, and
    /// for a plain `http://` URL to anything but this machine: a bearer token sent in clear text
    /// across a network is a token given to everyone on the path. Use `https://`, or a loopback
    /// address when the server is on the same host.
    pub fn with_bearer_env(mut self, var: impl Into<String>) -> Result<HttpSource, SourceError> {
        let var = var.into();
        let valid = !var.is_empty()
            && !var.starts_with(|c: char| c.is_ascii_digit())
            && var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            return Err(SourceError::Misconfigured {
                source: self.describe(),
                reason: format!(
                    "`bearer_env = {var:?}` is not an environment variable name \
                     (letters, digits and `_`, not starting with a digit)"
                ),
            });
        }
        self.check_token_transport()?;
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
        self.check_token_transport()?;
        self.bearer_env = None;
        self.bearer = Some(credential);
        Ok(self)
    }

    /// Find the server's addresses through `resolver`, and connect only to what it returns —
    /// each request, and each redirect. No proxy is used: one would resolve the name itself.
    pub fn with_resolver(mut self, resolver: Arc<dyn crate::network::Resolve>) -> HttpSource {
        self.resolver = Some(resolver);
        self
    }

    fn check_token_transport(&self) -> Result<(), SourceError> {
        if self.url.to_ascii_lowercase().starts_with("http://") && !is_loopback(&self.url) {
            return Err(SourceError::Misconfigured {
                source: self.describe(),
                reason: "a bearer token is sent only over https://, or over http:// to this \
                         machine (localhost, 127.0.0.1, [::1]); over plain http to anywhere \
                         else it travels in clear text"
                    .to_string(),
            });
        }
        Ok(())
    }

    /// Wait no longer than this for the whole exchange.
    pub fn with_timeout(mut self, timeout: Duration) -> HttpSource {
        self.timeout = timeout;
        self
    }

    /// Accept no more than this many bytes of body — and, for Parquet, no more than this many
    /// bytes once decoded.
    pub fn with_max_bytes(mut self, max_bytes: u64) -> HttpSource {
        self.max_bytes = max_bytes;
        self
    }

    /// Read the body as this format. A URL says nothing reliable about its body's format — an
    /// export endpoint answers `?fmt=parquet` and `?fmt=csv` at one path — so it is named, never
    /// guessed.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a format this build was compiled without, naming the
    /// feature to rebuild with.
    pub fn with_format(mut self, format: FileFormat) -> Result<HttpSource, SourceError> {
        if let Some(reason) = format.not_compiled_reason() {
            return Err(SourceError::Misconfigured {
                source: self.describe(),
                reason,
            });
        }
        self.format = format;
        Ok(self)
    }

    /// Refuse a Parquet body whose footer says it holds more rows than this.
    pub fn with_max_rows(mut self, max_rows: u64) -> HttpSource {
        self.max_rows = max_rows;
        self
    }

    /// Read only these columns of a Parquet body, as [`crate::FileSource::with_columns`]. The
    /// body is still fetched whole and held to `max_bytes`. A CSV body ignores it.
    pub fn with_columns(mut self, columns: Vec<String>) -> HttpSource {
        self.columns = Some(columns);
        self
    }

    /// Read these columns of a CSV as text whatever their values look like, each field as
    /// written: a column of zip codes keeps `01234` rather than becoming the integer `1234`.
    /// A Parquet body has its types in its footer and ignores it.
    pub fn with_text_columns(mut self, names: impl IntoIterator<Item = String>) -> HttpSource {
        self.csv = self.csv.with_text_columns(names);
        self
    }

    /// What the body is read as.
    pub fn format(&self) -> FileFormat {
        self.format
    }

    /// The URL, as given.
    pub fn url(&self) -> &str {
        &self.url
    }

    fn agent(&self) -> ureq::Agent {
        let builder = ureq::Agent::config_builder();
        // A token over plain http is allowed only because the request never leaves this
        // machine (see `with_bearer_env`). ureq's default reads HTTP_PROXY/ALL_PROXY from the
        // environment and would send that request, token and all, in clear text to the proxy,
        // unless NO_PROXY happened to cover the host. So a credentialed http:// request goes
        // direct. Over https a proxy only tunnels the encrypted bytes, and is kept.
        let token = self.bearer_env.is_some() || self.bearer.is_some();
        // And a source with a resolver connects only where it said, which a proxy would not.
        let builder = if (token && !self.is_https()) || self.resolver.is_some() {
            builder.proxy(None)
        } else {
            builder
        };
        let config = builder
            .timeout_global(Some(self.timeout))
            // Redirects are followed, with a bound. A source that refused them would break on
            // every host that serves a canonical URL; one that followed them without a bound
            // is a loop somebody else controls.
            .max_redirects(5)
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
        self.url.to_ascii_lowercase().starts_with("https://")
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

    fn text(&self, body: Vec<u8>) -> Result<String, SourceError> {
        String::from_utf8(body).map_err(|_| SourceError::Unreadable {
            source: self.describe(),
            reason: "the body is not UTF-8 text; a CSV source reads text (`format = \"parquet\"` \
                     reads a Parquet body)"
                .to_string(),
        })
    }

    /// The body, and the [`Label`] its response's headers give: a Lakeleto export's
    /// `lakeleto-provenance` and `lakeleto-mart`, read from the response that carried these
    /// very bytes, so the label is always the label of the rows parsed from them.
    fn fetch(&self) -> Result<(Vec<u8>, Option<Label>), SourceError> {
        let mut request = self.agent().get(&self.url);
        if let Some(value) = self.authorization()? {
            request = request.header("Authorization", value);
        }
        let response = request.call().map_err(|e| self.unreachable(&e))?;

        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(self.status_error(status));
        }

        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let label = Label::from_lakeleto_headers(
            header("lakeleto-provenance").as_deref(),
            header("lakeleto-mart").as_deref(),
        );
        let body = response
            .into_body()
            .with_config()
            .limit(self.max_bytes)
            .read_to_vec()
            .map_err(|e| SourceError::Unreadable {
                source: self.describe(),
                reason: format!(
                    "could not read the body within {} bytes: {e}",
                    self.max_bytes
                ),
            })?;
        Ok((body, label))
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
        SourceError::Unreachable {
            source: self.describe(),
            // `e.to_string()` and never the debug form: ureq's `Debug` can carry the request,
            // and a request carries whatever is in the URL.
            reason: e.to_string(),
        }
    }
}

#[cfg(feature = "parquet")]
impl HttpSource {
    fn limits(&self) -> crate::parquet::Limits {
        crate::parquet::Limits {
            max_rows: self.max_rows,
            max_bytes: self.max_bytes,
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
        let (body, _) = self.fetch()?;
        match self.format {
            FileFormat::Csv => {
                let columns =
                    csv::parse_columns_with(&self.text(body)?, &self.csv).map_err(|e| {
                        SourceError::Unreadable {
                            source: self.describe(),
                            reason: e.to_string(),
                        }
                    })?;
                Ok(columns
                    .iter()
                    .map(|c| (c.name.clone(), c.data.column_type()))
                    .collect())
            }
            FileFormat::Parquet => self.parquet_schema(body),
        }
    }

    fn load(&self, into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
        self.load_labelled(into).map(|loaded| loaded.frame)
    }

    /// The rows, and the label the same response's headers gave them.
    fn load_labelled(&self, into: Box<dyn FrameBuilder>) -> Result<Loaded, SourceError> {
        let (body, label) = self.fetch()?;
        let frame =
            match self.format {
                FileFormat::Csv => csv::parse_into_with(&self.text(body)?, into, &self.csv)
                    .map_err(|e| SourceError::Unreadable {
                        source: self.describe(),
                        reason: e.to_string(),
                    })?,
                FileFormat::Parquet => self.parquet_load(body, into)?,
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
    fn version(&self) -> Result<Version, SourceError> {
        let mut request = self.agent().head(&self.url);
        if let Some(value) = self.authorization()? {
            request = request.header("Authorization", value);
        }
        let response = match request.call() {
            Ok(r) => r,
            Err(e) => return Err(self.unreachable(&e)),
        };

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
/// failed.
pub fn redact(url: &str) -> String {
    let (before_query, has_query) = match url.split_once('?') {
        Some((head, _)) => (head, true),
        None => (url, false),
    };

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

    if has_query {
        format!("{redacted}?***")
    } else {
        redacted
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
