//! Credentials from where the workload runs, rather than from variables a manifest names: what
//! an AWS SDK calls its default chain, as much of it as a workload in a cloud needs and by hand,
//! because it is five small HTTP requests and an SDK is a runtime.
//!
//! # Where they are looked for
//!
//! 1. **The environment**: `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` and, for temporary ones,
//!    `AWS_SESSION_TOKEN`.
//! 2. **Web identity**: the token in the file `AWS_WEB_IDENTITY_TOKEN_FILE` names, exchanged at
//!    STS for the role `AWS_ROLE_ARN` names. What EKS sets for a service account with a role.
//! 3. **The container**: `AWS_CONTAINER_CREDENTIALS_RELATIVE_URI` (ECS) or
//!    `AWS_CONTAINER_CREDENTIALS_FULL_URI` (EKS Pod Identity), with the authorization token in
//!    `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE` or `AWS_CONTAINER_AUTHORIZATION_TOKEN`.
//! 4. **Instance metadata**: an EC2 instance's role, by IMDSv2 only. A laptop has no metadata
//!    service, so it gets one second to answer.
//!
//! **The first that is set up here is the one used, and when it fails the request fails.** A
//! service account whose role STS refuses is not then quietly the node it runs on: that reads
//! as somebody else, and fails later as a permission nobody can explain.
//!
//! # How long they are held
//!
//! One [`Ambient`] serves the process, so ten sources ask once. What it found is held until five
//! minutes before it expires and then found again, by one request at a time: the others go on
//! with the credentials they have while those are good, and wait only when there are none. A
//! failure is remembered for [`RETRY_AFTER`], so a metadata service that is down is asked every
//! ten seconds and not once a request; while the old credentials last, it is not an error at
//! all. Files are read again at every refresh, because the tokens in them rotate.
//!
//! # What is never said
//!
//! A failure names each place looked in and why it did not answer, and never a value: not a
//! key, not a token, not what a file held.

use std::fmt;
use std::net::IpAddr;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ureq::http::{Method, Uri};

pub(super) use super::kept::{Failure, Kind};
use super::kept::{Held, Kept, RETRY_AFTER};
use super::listing;
use super::sigv4::{canonical_query, Credentials};
use crate::http::redact;
use crate::text::{capped, SHOWN_MESSAGE};

/// How long credentials that do not say when they expire are held.
const UNDATED: Duration = Duration::from_secs(15 * 60);

/// How long STS, a public endpoint, has to answer.
const STS_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the container's endpoint, on the same machine, has to answer.
const CONTAINER_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the metadata service has to answer each request. It is one hop away or not there.
const METADATA_TIMEOUT: Duration = Duration::from_secs(1);

/// The most bytes of an answer read. A session token is a kilobyte or two.
const MAX_ANSWER: u64 = 64 * 1024;

/// The hosts besides this machine that the container's endpoint may be at over plain http: the
/// link-local addresses AWS serves it from (ECS, then EKS Pod Identity), as its SDKs allow.
const CONTAINER_HOSTS: [&str; 3] = ["169.254.170.2", "169.254.170.23", "fd00:ec2::23"];

/// The process's environment, or a test's.
pub(super) type Environment = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Where the providers that answer over HTTP are. A test points each at a server of its own.
struct Places {
    /// STS, when it is not the region's own endpoint.
    sts: Option<String>,
    /// What `AWS_CONTAINER_CREDENTIALS_RELATIVE_URI` is relative to.
    container: String,
    metadata: String,
}

/// Why one provider gave no credentials.
pub(super) enum Passed {
    /// It is not set up here: the next one is asked.
    Absent(String),
    /// It is, and it failed.
    Failed(Kind, String),
}

/// One place credentials may come from, asked.
type Provider<'a> = &'a dyn Fn() -> Result<Held<Credentials>, Passed>;

/// The credentials of where this process runs. See the module's documentation.
pub(super) struct Ambient {
    environment: Environment,
    places: Places,
    kept: Kept<Credentials>,
}

/// Nothing of what is held, not even whether anything is.
impl fmt::Debug for Ambient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Ambient { .. }")
    }
}

impl Ambient {
    /// The one every source in this process shares.
    pub(super) fn of_this_process() -> Arc<Ambient> {
        static SHARED: OnceLock<Arc<Ambient>> = OnceLock::new();
        Arc::clone(SHARED.get_or_init(|| {
            Arc::new(Ambient::looking_in(
                Box::new(|name| std::env::var(name).ok()),
                Places {
                    sts: None,
                    container: "http://169.254.170.2".to_string(),
                    metadata: "http://169.254.169.254".to_string(),
                },
                RETRY_AFTER,
            ))
        }))
    }

    fn looking_in(environment: Environment, places: Places, retry_after: Duration) -> Ambient {
        Ambient {
            environment,
            places,
            kept: Kept::retrying_after(retry_after),
        }
    }

    /// What to sign a request with now. `region` is the one asking's, where STS is asked when
    /// the environment names no region.
    pub(super) fn credentials(&self, region: &str) -> Result<Credentials, Failure> {
        // Read each time: it costs nothing, and holding it would only add a way to be stale.
        let unset = match self.set_in_environment() {
            Ok(credentials) => return Ok(credentials),
            Err(Passed::Absent(why)) => format!("the environment: {why}"),
            Err(Passed::Failed(kind, why)) => {
                return Err(none(kind, &[format!("the environment: {why}")]))
            }
        };
        self.kept.get(|| self.find(region, unset))
    }

    /// Ask each provider after the environment, which is `unset`, until one is set up here.
    fn find(&self, region: &str, unset: String) -> Result<Held<Credentials>, Failure> {
        let mut tried = vec![unset];
        let providers: [(&str, Provider<'_>); 3] = [
            ("web identity", &|| self.web_identity(region)),
            ("the container", &|| self.container()),
            ("instance metadata", &|| self.instance()),
        ];
        for (name, ask) in providers {
            match ask() {
                Ok(held) => return Ok(held),
                Err(Passed::Absent(why)) => tried.push(format!("{name}: {why}")),
                Err(Passed::Failed(kind, why)) => {
                    tried.push(format!("{name}: {why}"));
                    return Err(none(kind, &tried));
                }
            }
        }
        Err(none(Kind::Misconfigured, &tried))
    }

    /// A variable's value, or `None` when it is not set or is empty.
    fn variable(&self, name: &str) -> Option<String> {
        (self.environment)(name)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    /// The two variables a provider needs. The first is what sets it up: with only that one the
    /// provider is set up wrongly, which is a mistake to report and not a reason to go on.
    fn both(&self, first: &str, second: &str) -> Result<(String, String), Passed> {
        let one = self
            .variable(first)
            .ok_or_else(|| Passed::Absent(format!("`{first}` is not set")))?;
        let two = self.variable(second).ok_or_else(|| {
            Passed::Failed(
                Kind::Misconfigured,
                format!("`{first}` is set and `{second}` is not"),
            )
        })?;
        Ok((one, two))
    }

    fn set_in_environment(&self) -> Result<Credentials, Passed> {
        let (access_key, secret_key) = self.both("AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY")?;
        Ok(Credentials {
            access_key,
            secret_key,
            session_token: self.variable("AWS_SESSION_TOKEN"),
        })
    }

    /// The role a service account's token is exchanged for.
    fn web_identity(&self, region: &str) -> Result<Held<Credentials>, Passed> {
        let (file, role) = self.both("AWS_WEB_IDENTITY_TOKEN_FILE", "AWS_ROLE_ARN")?;
        let token = secret_file("AWS_WEB_IDENTITY_TOKEN_FILE", &file)?;
        let endpoint = match &self.places.sts {
            Some(endpoint) => endpoint.clone(),
            None => sts_endpoint(
                self.variable("AWS_REGION")
                    .or_else(|| self.variable("AWS_DEFAULT_REGION"))
                    .as_deref()
                    .unwrap_or(region),
            )?,
        };
        let session = self
            .variable("AWS_ROLE_SESSION_NAME")
            .unwrap_or_else(|| "dagpane".to_string());
        // In the body, so the token is in no URL a proxy or a server might log.
        let form = canonical_query(&[
            ("Action", "AssumeRoleWithWebIdentity"),
            ("Version", "2011-06-15"),
            ("RoleArn", &role),
            ("RoleSessionName", &session),
            ("WebIdentityToken", &token),
        ]);
        let (status, body) = exchange(
            Method::POST,
            &format!("{endpoint}/"),
            &[("content-type", "application/x-www-form-urlencoded")],
            Some(&form),
            STS_TIMEOUT,
        )
        .map_err(|why| Passed::Failed(Kind::Later, format!("STS at {endpoint}: {why}")))?;
        if status != 200 {
            let said = listing::children(&body, b"Error").unwrap_or_default();
            return Err(refused(
                &format!("STS at {endpoint}"),
                status,
                field(&said, "Code"),
                field(&said, "Message"),
            ));
        }
        let unreadable =
            |why: String| Passed::Failed(Kind::Refused, format!("STS at {endpoint}: {why}"));
        let given = listing::children(&body, b"Credentials").map_err(unreadable)?;
        held(
            field(&given, "AccessKeyId"),
            field(&given, "SecretAccessKey"),
            field(&given, "SessionToken"),
            field(&given, "Expiration"),
        )
        .map_err(unreadable)
    }

    /// The task's or pod's role, from the endpoint its platform runs beside it.
    fn container(&self) -> Result<Held<Credentials>, Passed> {
        const RELATIVE: &str = "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI";
        const FULL: &str = "AWS_CONTAINER_CREDENTIALS_FULL_URI";
        const TOKEN_FILE: &str = "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE";
        let url = match (self.variable(RELATIVE), self.variable(FULL)) {
            (Some(path), _) if path.starts_with('/') => {
                format!("{}{path}", self.places.container)
            }
            (Some(_), _) => {
                return Err(Passed::Failed(
                    Kind::Misconfigured,
                    format!("`{RELATIVE}` does not start with `/`"),
                ))
            }
            // The endpoint is sent a token and answers with credentials, so over plain http it
            // may only be this machine or an address no network routes.
            (None, Some(url)) if private_or_https(&url) => url,
            (None, Some(url)) => {
                return Err(Passed::Failed(
                    Kind::Misconfigured,
                    format!(
                        "`{FULL}` is {}, and credentials are asked for only over https, from \
                         this machine, or from the link-local addresses AWS serves them at",
                        capped(&redact(&url), SHOWN_MESSAGE)
                    ),
                ))
            }
            (None, None) => {
                return Err(Passed::Absent(format!(
                    "neither `{FULL}` nor `{RELATIVE}` is set"
                )))
            }
        };
        let token = match self.variable(TOKEN_FILE) {
            Some(file) => Some(secret_file(TOKEN_FILE, &file)?),
            None => self.variable("AWS_CONTAINER_AUTHORIZATION_TOKEN"),
        };
        let headers: Vec<(&str, &str)> = token
            .iter()
            .map(|token| ("authorization", token.as_str()))
            .collect();
        let shown = redact(&url);
        let (status, body) = exchange(Method::GET, &url, &headers, None, CONTAINER_TIMEOUT)
            .map_err(|why| Passed::Failed(Kind::Later, format!("{shown}: {why}")))?;
        if status != 200 {
            let said = json(&body).unwrap_or_default();
            return Err(refused(
                &shown,
                status,
                field(&said, "code"),
                field(&said, "message"),
            ));
        }
        from_json(&body).map_err(|why| Passed::Failed(Kind::Refused, format!("{shown}: {why}")))
    }

    /// The instance's role, by IMDSv2: a token first, which a request a server was tricked into
    /// making cannot get, and everything else with it.
    fn instance(&self) -> Result<Held<Credentials>, Passed> {
        if self
            .variable("AWS_EC2_METADATA_DISABLED")
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
        {
            return Err(Passed::Absent(
                "turned off by `AWS_EC2_METADATA_DISABLED`".to_string(),
            ));
        }
        let at = &self.places.metadata;
        let ask = |method: Method, path: &str, header: (&str, &str)| {
            exchange(
                method,
                &format!("{at}/latest/{path}"),
                &[header],
                None,
                METADATA_TIMEOUT,
            )
            .map_err(|why| Passed::Failed(Kind::Later, format!("{at}: {why}")))
        };
        let garbled = |what: &str| {
            Passed::Failed(
                Kind::Refused,
                format!("{at} gave no {what} that can be read"),
            )
        };
        let (status, token) = ask(
            Method::PUT,
            "api/token",
            ("x-aws-ec2-metadata-token-ttl-seconds", "60"),
        )?;
        if status != 200 {
            return Err(refused(at, status, None, None));
        }
        let token = String::from_utf8(token).map_err(|_| garbled("token"))?;
        let token = ("x-aws-ec2-metadata-token", token.trim());
        const ROLES: &str = "meta-data/iam/security-credentials/";
        let (status, roles) = ask(Method::GET, ROLES, token)?;
        if status == 404 {
            return Err(Passed::Failed(
                Kind::Refused,
                format!("{at} says this machine has no role"),
            ));
        }
        if status != 200 {
            return Err(refused(at, status, None, None));
        }
        let role = std::str::from_utf8(&roles)
            .ok()
            .and_then(|roles| roles.lines().next())
            .map(str::trim)
            // The characters a role's name may have: it goes in a path as it is.
            .filter(|role| {
                !role.is_empty()
                    && role
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"+=,.@_-".contains(&b))
            })
            .ok_or_else(|| garbled("role"))?;
        let (status, body) = ask(Method::GET, &format!("{ROLES}{role}"), token)?;
        if status != 200 {
            return Err(refused(at, status, None, None));
        }
        from_json(&body).map_err(|why| Passed::Failed(Kind::Refused, format!("{at}: {why}")))
    }
}

/// The failure of a request that found no credentials, having `tried` these.
pub(super) fn none(kind: Kind, tried: &[String]) -> Failure {
    Failure {
        kind,
        why: format!("no credentials from where this runs: {}", tried.join("; ")),
    }
}

/// One request, and what it was answered with. The error is the client's own words, which name
/// neither a header nor a body.
pub(super) fn exchange(
    method: Method,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
    timeout: Duration,
) -> Result<(u16, Vec<u8>), String> {
    let builder = ureq::Agent::config_builder();
    // Every plain-http address here is this machine or link-local: a proxy could not reach it,
    // and would be handed a token to try.
    let builder = if url.starts_with("https://") {
        builder
    } else {
        builder.proxy(None)
    };
    let agent: ureq::Agent = builder
        .timeout_global(Some(timeout))
        .max_redirects(0)
        .http_status_as_error(false)
        .build()
        .into();
    let mut request = ureq::http::Request::builder().method(&method).uri(url);
    for (name, value) in headers.iter().copied() {
        request = request.header(name, value);
    }
    // An empty body and not none, for a `PUT`: a server may insist on being told its length.
    let has_body = method == Method::POST || method == Method::PUT;
    let answer = if has_body {
        request
            .body(body.unwrap_or_default())
            .map_err(ureq::Error::from)
            .and_then(|r| agent.run(r))
    } else {
        request
            .body(())
            .map_err(ureq::Error::from)
            .and_then(|r| agent.run(r))
    };
    let answer = answer.map_err(|e| e.to_string())?;
    let status = answer.status().as_u16();
    let body = answer
        .into_body()
        .into_with_config()
        .limit(MAX_ANSWER)
        .read_to_vec()
        .map_err(|e| e.to_string())?;
    Ok((status, body))
}

/// An answer that is not success: worth waiting for when it is the server's trouble, and not
/// when it is a refusal.
pub(super) fn refused(who: &str, status: u16, code: Option<&str>, message: Option<&str>) -> Passed {
    let said: Vec<&str> = [code, message].into_iter().flatten().collect();
    let said = match said.join(": ") {
        said if said.is_empty() => said,
        said => format!(", {}", capped(&said, SHOWN_MESSAGE)),
    };
    let kind = if status >= 500 || status == 429 {
        Kind::Later
    } else {
        Kind::Refused
    };
    Passed::Failed(kind, format!("{who} answered HTTP {status}{said}"))
}

/// What a file a variable names holds, on one line: a token, which goes in a header or a form.
pub(super) fn secret_file(variable: &str, path: &str) -> Result<String, Passed> {
    one_token(variable, &whole_file(variable, path)?)
}

/// What the file `variable` names holds.
pub(super) fn whole_file(variable: &str, path: &str) -> Result<String, Passed> {
    std::fs::read_to_string(path).map_err(|e| of_file(variable, format!("could not be read: {e}")))
}

/// `text`, from the file `variable` names, when it is one token.
pub(super) fn one_token(variable: &str, text: &str) -> Result<String, Passed> {
    let token = text.trim();
    if token.is_empty() || token.chars().any(char::is_control) {
        return Err(of_file(variable, "does not hold one token".to_string()));
    }
    Ok(token.to_string())
}

fn of_file(variable: &str, why: String) -> Passed {
    Passed::Failed(
        Kind::Misconfigured,
        format!("the file `{variable}` names {why}"),
    )
}

/// STS in `region`, which is part of the host a token is sent to: anything that is not a
/// region's name is refused.
fn sts_endpoint(region: &str) -> Result<String, Passed> {
    if region.is_empty()
        || !region
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(Passed::Failed(
            Kind::Misconfigured,
            format!(
                "`{}` is not a region, so there is no STS to ask in it",
                crate::text::shown(region)
            ),
        ));
    }
    let suffix = if region.starts_with("cn-") { ".cn" } else { "" };
    Ok(format!("https://sts.{region}.amazonaws.com{suffix}"))
}

/// Whether the container's endpoint may be `url`: anywhere over https, and over plain http only
/// this machine and [`CONTAINER_HOSTS`].
fn private_or_https(url: &str) -> bool {
    let Ok(uri) = url.parse::<Uri>() else {
        return false;
    };
    let host = uri
        .host()
        .unwrap_or_default()
        .trim_start_matches('[')
        .trim_end_matches(']');
    match uri.scheme_str() {
        Some("https") => !host.is_empty(),
        Some("http") => {
            host.eq_ignore_ascii_case("localhost")
                || CONTAINER_HOSTS.contains(&host)
                || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
        }
        _ => false,
    }
}

/// The value of the first of `fields` called `name`.
fn field<'a>(fields: &'a [(String, String)], name: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

/// The text fields of a JSON object.
fn json(body: &[u8]) -> Option<Vec<(String, String)>> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    Some(
        value
            .as_object()?
            .iter()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
            .collect(),
    )
}

/// Credentials as the container's endpoint and the metadata service give them.
fn from_json(body: &[u8]) -> Result<Held<Credentials>, String> {
    let given = json(body).ok_or("the answer is not a JSON object")?;
    // The metadata service answers 200 with a code of its own when it could not assume the role.
    if let Some(code) = field(&given, "Code").filter(|code| *code != "Success") {
        return Err(format!("the answer is {}", capped(code, SHOWN_MESSAGE)));
    }
    held(
        field(&given, "AccessKeyId"),
        field(&given, "SecretAccessKey"),
        field(&given, "Token"),
        field(&given, "Expiration"),
    )
}

/// Credentials put together from an answer's fields, or which of them is missing or wrong.
fn held(
    access_key: Option<&str>,
    secret_key: Option<&str>,
    token: Option<&str>,
    expiration: Option<&str>,
) -> Result<Held<Credentials>, String> {
    let present = |name: &str, value: Option<&str>| {
        value
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("the answer has no `{name}`"))
    };
    let credentials = Credentials {
        access_key: present("AccessKeyId", access_key)?,
        secret_key: present("SecretAccessKey", secret_key)?,
        session_token: token.filter(|t| !t.is_empty()).map(str::to_string),
    };
    let until = match expiration {
        None => SystemTime::now() + UNDATED,
        Some(text) => {
            time(text).ok_or("the answer's `Expiration` is not a time that can be read")?
        }
    };
    let held = Held {
        what: credentials,
        until,
    };
    if !held.outlasts(Duration::ZERO) {
        return Err(format!(
            "the credentials given had expired already, at {}; check this machine's clock",
            expiration.unwrap_or_default()
        ));
    }
    Ok(held)
}

/// An ISO 8601 time, as an answer dates its credentials' end.
fn time(text: &str) -> Option<SystemTime> {
    let ms = crate::calendar::unix_ms(text)?;
    Some(UNIX_EPOCH + Duration::from_millis(ms))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use std::time::Instant;

    /// A request as it arrived.
    #[derive(Clone, Debug)]
    pub(in crate::bucket) struct Asked {
        /// `GET /path`.
        pub(in crate::bucket) line: String,
        pub(in crate::bucket) headers: BTreeMap<String, String>,
        pub(in crate::bucket) body: String,
    }

    type Answers = Arc<Mutex<Box<dyn Fn(&Asked) -> (u16, String) + Send>>>;

    /// A server on this machine that stands in for STS, a container's endpoint or the metadata
    /// service. No test here asks a real one: every address an [`Ambient`] is given is one of
    /// these, or a port nothing listens on.
    pub(in crate::bucket) struct Server {
        pub(in crate::bucket) url: String,
        asked: Arc<Mutex<Vec<Asked>>>,
        answers: Answers,
    }

    impl Server {
        pub(in crate::bucket) fn start(
            answers: impl Fn(&Asked) -> (u16, String) + Send + 'static,
        ) -> Server {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let asked = Arc::new(Mutex::new(Vec::new()));
            let answers: Answers = Arc::new(Mutex::new(Box::new(answers)));
            let (seen, say) = (Arc::clone(&asked), Arc::clone(&answers));
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut read = || {
                        let mut line = String::new();
                        reader.read_line(&mut line).unwrap_or_default();
                        line.trim_end().to_string()
                    };
                    let line = read()
                        .rsplit_once(' ')
                        .map_or(String::new(), |l| l.0.into());
                    let mut headers = BTreeMap::new();
                    while let Some((name, value)) = read().split_once(": ") {
                        headers.insert(name.to_ascii_lowercase(), value.to_string());
                    }
                    let length = headers.get("content-length").map_or("0", String::as_str);
                    let mut body = vec![0; length.parse().unwrap()];
                    reader.read_exact(&mut body).unwrap();
                    let ask = Asked {
                        line,
                        headers,
                        body: String::from_utf8(body).unwrap(),
                    };
                    seen.lock().unwrap().push(ask.clone());
                    let (status, body) = say.lock().unwrap()(&ask);
                    let mut stream = stream;
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
            Server {
                url,
                asked,
                answers,
            }
        }

        pub(in crate::bucket) fn answer(
            &self,
            answers: impl Fn(&Asked) -> (u16, String) + Send + 'static,
        ) {
            *self.answers.lock().unwrap() = Box::new(answers);
        }

        pub(in crate::bucket) fn asked(&self) -> Vec<Asked> {
            self.asked.lock().unwrap().clone()
        }

        pub(in crate::bucket) fn lines(&self) -> Vec<String> {
            self.asked().into_iter().map(|a| a.line).collect()
        }
    }

    /// An address on this machine that nothing listens on.
    pub(in crate::bucket) fn nobody() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    }

    /// `seconds` from now, as AWS writes a time.
    pub(in crate::bucket) fn ending_in(seconds: u64) -> String {
        let at = crate::bucket::sigv4::amz_date(SystemTime::now() + Duration::from_secs(seconds));
        format!(
            "{}-{}-{}T{}:{}:{}Z",
            &at[..4],
            &at[4..6],
            &at[6..8],
            &at[9..11],
            &at[11..13],
            &at[13..15]
        )
    }

    fn answer(key: &str, seconds: u64) -> String {
        format!(
            r#"{{"AccessKeyId":"{key}","SecretAccessKey":"s3cret","Token":"t0ken","Expiration":"{}"}}"#,
            ending_in(seconds)
        )
    }

    /// Looking in `environment`, with each server at `at` and nobody at the others.
    fn ambient(
        environment: &[(&str, &str)],
        sts: &str,
        container: &str,
        metadata: &str,
    ) -> Ambient {
        let environment: BTreeMap<String, String> = environment
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Ambient::looking_in(
            Box::new(move |name| environment.get(name).cloned()),
            Places {
                sts: Some(sts.to_string()),
                container: container.to_string(),
                metadata: metadata.to_string(),
            },
            Duration::from_secs(60),
        )
    }

    fn failure(ambient: &Ambient) -> Failure {
        match ambient.credentials("eu-west-1") {
            Err(failure) => failure,
            Ok(found) => panic!("found {}", found.access_key),
        }
    }

    #[test]
    fn the_environments_own_variables_come_first_and_nothing_is_asked() {
        let server = Server::start(|_| (200, answer("OTHER", 3600)));
        let at = &server.url;
        let found = ambient(
            &[
                ("AWS_ACCESS_KEY_ID", " KEY "),
                ("AWS_SECRET_ACCESS_KEY", "s3cret"),
                ("AWS_SESSION_TOKEN", "t0ken"),
                ("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", "/v2/creds"),
            ],
            at,
            at,
            at,
        )
        .credentials("eu-west-1")
        .unwrap();
        assert_eq!(found.access_key, "KEY");
        assert_eq!(found.secret_key, "s3cret");
        assert_eq!(found.session_token.as_deref(), Some("t0ken"));
        assert!(server.asked().is_empty());
    }

    const STS: &str = r#"<AssumeRoleWithWebIdentityResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/">
  <AssumeRoleWithWebIdentityResult>
    <SubjectFromWebIdentityToken>system:serviceaccount:data:dagpane</SubjectFromWebIdentityToken>
    <Credentials>
      <SessionToken>t0ken/+=</SessionToken>
      <SecretAccessKey>s3cret</SecretAccessKey>
      <Expiration>UNTIL</Expiration>
      <AccessKeyId>ROLE</AccessKeyId>
    </Credentials>
  </AssumeRoleWithWebIdentityResult>
</AssumeRoleWithWebIdentityResponse>"#;

    #[test]
    fn a_service_accounts_token_is_exchanged_for_its_role_and_read_again_when_it_rotates() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("token");
        std::fs::write(&file, "first.web/token\n").unwrap();
        // Due for a refresh as soon as they are given, so that the next request asks again.
        let sts = Server::start(|_| (200, STS.replace("UNTIL", &ending_in(120))));
        let nobody = nobody();
        let mut ambient = ambient(
            &[
                ("AWS_WEB_IDENTITY_TOKEN_FILE", file.to_str().unwrap()),
                ("AWS_ROLE_ARN", "arn:aws:iam::111122223333:role/reader"),
            ],
            &sts.url,
            &nobody,
            &nobody,
        );
        ambient.kept.retry_after = Duration::ZERO;
        let found = ambient.credentials("eu-west-1").unwrap();
        assert_eq!(found.access_key, "ROLE");
        assert_eq!(found.secret_key, "s3cret");
        assert_eq!(found.session_token.as_deref(), Some("t0ken/+="));

        std::fs::write(&file, "second.token").unwrap();
        ambient.credentials("eu-west-1").unwrap();
        let asked = sts.asked();
        // In the body, never the URL.
        assert_eq!(sts.lines(), ["POST /", "POST /"]);
        assert_eq!(
            asked[0].body,
            "Action=AssumeRoleWithWebIdentity\
             &RoleArn=arn%3Aaws%3Aiam%3A%3A111122223333%3Arole%2Freader\
             &RoleSessionName=dagpane&Version=2011-06-15&WebIdentityToken=first.web%2Ftoken"
        );
        assert!(asked[1].body.ends_with("&WebIdentityToken=second.token"));
    }

    /// A role STS refuses is the answer. Going on to the instance's would read as another
    /// identity, which here is there to be found.
    #[test]
    fn a_provider_that_is_set_up_and_fails_is_not_passed_over() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("token");
        std::fs::write(&file, "web.token").unwrap();
        let sts = Server::start(|_| {
            let body = "<ErrorResponse><Error><Type>Sender</Type><Code>AccessDenied</Code>\
                        <Message>Not authorized to perform sts:AssumeRoleWithWebIdentity</Message>\
                        </Error></ErrorResponse>";
            (403, body.to_string())
        });
        let node = Server::start(|_| (200, answer("NODE", 3600)));
        let environment = [
            ("AWS_WEB_IDENTITY_TOKEN_FILE", file.to_str().unwrap()),
            ("AWS_ROLE_ARN", "arn:aws:iam::111122223333:role/reader"),
        ];
        let refused = failure(&ambient(&environment, &sts.url, &node.url, &node.url));
        assert_eq!(
            refused,
            Failure {
                kind: Kind::Refused,
                why: format!(
                    "no credentials from where this runs: the environment: `AWS_ACCESS_KEY_ID` \
                     is not set; web identity: STS at {} answered HTTP 403, AccessDenied: Not \
                     authorized to perform sts:AssumeRoleWithWebIdentity",
                    sts.url
                ),
            }
        );
        assert!(node.asked().is_empty());

        // Down is not refused: it is worth asking again.
        sts.answer(|_| (503, String::new()));
        let down = failure(&ambient(&environment, &sts.url, &node.url, &node.url));
        assert_eq!(down.kind, Kind::Later);
        assert!(down.why.ends_with("answered HTTP 503"), "{}", down.why);
        let gone = failure(&ambient(&environment, &nobody(), &node.url, &node.url));
        assert_eq!(gone.kind, Kind::Later);

        // A file that is not there, or holds something else.
        for held in [None, Some(""), Some("two\nlines")] {
            match held {
                None => std::fs::remove_file(&file).unwrap(),
                Some(text) => std::fs::write(&file, text).unwrap(),
            }
            let bad = failure(&ambient(&environment, &sts.url, &node.url, &node.url));
            assert_eq!(bad.kind, Kind::Misconfigured, "{held:?}");
            assert!(
                bad.why
                    .contains("the file `AWS_WEB_IDENTITY_TOKEN_FILE` names"),
                "{}",
                bad.why
            );
        }
        assert!(node.asked().is_empty());
    }

    #[test]
    fn a_provider_set_up_by_half_is_a_mistake_and_not_an_absence() {
        let node = Server::start(|_| (200, answer("NODE", 3600)));
        for (environment, says) in [
            (
                ("AWS_ACCESS_KEY_ID", "KEY"),
                "the environment: `AWS_ACCESS_KEY_ID` is set and `AWS_SECRET_ACCESS_KEY` is not",
            ),
            (
                ("AWS_WEB_IDENTITY_TOKEN_FILE", "/token"),
                "web identity: `AWS_WEB_IDENTITY_TOKEN_FILE` is set and `AWS_ROLE_ARN` is not",
            ),
        ] {
            let half = failure(&ambient(&[environment], &node.url, &node.url, &node.url));
            assert_eq!(half.kind, Kind::Misconfigured);
            assert!(half.why.ends_with(says), "{}", half.why);
        }
        assert!(node.asked().is_empty());
    }

    #[test]
    fn a_container_is_asked_with_its_token_at_either_address() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("token");
        std::fs::write(&file, "from-file\n").unwrap();
        let server = Server::start(|_| (200, answer("TASK", 3600)));
        let full = format!("{}/v1/credentials", server.url);
        let nobody = nobody();
        let find = |environment: &[(&str, &str)]| {
            ambient(environment, &nobody, &server.url, &nobody)
                .credentials("eu-west-1")
                .unwrap()
                .access_key
        };
        // EKS Pod Identity: a full address and a token file, which is preferred to a token.
        assert_eq!(
            find(&[
                ("AWS_CONTAINER_CREDENTIALS_FULL_URI", &full),
                (
                    "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
                    file.to_str().unwrap()
                ),
                ("AWS_CONTAINER_AUTHORIZATION_TOKEN", "not-this"),
            ]),
            "TASK"
        );
        // ECS: a path on its own address, which is preferred to a full one, and no token.
        assert_eq!(
            find(&[
                ("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", "/v2/creds?id=1"),
                ("AWS_CONTAINER_CREDENTIALS_FULL_URI", "http://10.0.0.1/"),
            ]),
            "TASK"
        );
        assert_eq!(
            find(&[
                ("AWS_CONTAINER_CREDENTIALS_FULL_URI", &full),
                ("AWS_CONTAINER_AUTHORIZATION_TOKEN", "from-variable"),
            ]),
            "TASK"
        );
        let asked = server.asked();
        assert_eq!(
            server.lines(),
            [
                "GET /v1/credentials",
                "GET /v2/creds?id=1",
                "GET /v1/credentials"
            ]
        );
        let tokens: Vec<_> = asked
            .iter()
            .map(|a| a.headers.get("authorization").map(String::as_str))
            .collect();
        assert_eq!(tokens, [Some("from-file"), None, Some("from-variable")]);

        server.answer(|_| {
            (
                404,
                r#"{"code":"NoRole","message":"no association"}"#.into(),
            )
        });
        let refused = failure(&ambient(
            &[
                ("AWS_CONTAINER_CREDENTIALS_FULL_URI", &full),
                ("AWS_CONTAINER_AUTHORIZATION_TOKEN", "t0p-secret"),
            ],
            &nobody,
            &nobody,
            &server.url,
        ));
        assert_eq!(refused.kind, Kind::Refused);
        assert!(
            refused
                .why
                .ends_with("answered HTTP 404, NoRole: no association"),
            "{}",
            refused.why
        );
        assert!(!refused.why.contains("t0p-secret"));
    }

    /// The endpoint is sent a token and trusted for credentials: over plain http only where the
    /// SDKs allow it, and never where a URL only looks like it.
    #[test]
    fn a_containers_endpoint_is_https_or_on_this_machine_or_link_local() {
        for allowed in [
            "https://credentials.example.com/v1",
            "http://localhost:51679/v1",
            "http://127.0.0.1/",
            "http://127.9.9.9:80/",
            "http://[::1]:9/",
            "http://169.254.170.2/v2",
            "http://169.254.170.23/v1/credentials",
            "http://[fd00:ec2::23]/v1/credentials",
        ] {
            assert!(private_or_https(allowed), "{allowed}");
        }
        for refused in [
            "http://credentials.example.com/v1",
            "http://169.254.169.254/latest",
            "http://169.254.170.2.example.com/",
            "http://169.254.170.23@example.com/",
            "http://localhost.example.com/",
            "http://10.0.0.1/",
            "ftp://127.0.0.1/",
            "/v1/credentials",
            "",
        ] {
            assert!(!private_or_https(refused), "{refused}");
        }
        let nobody = nobody();
        let away = failure(&ambient(
            &[(
                "AWS_CONTAINER_CREDENTIALS_FULL_URI",
                "http://user:hunter2@10.0.0.1/v1?key=hunter3",
            )],
            &nobody,
            &nobody,
            &nobody,
        ));
        assert_eq!(away.kind, Kind::Misconfigured);
        assert!(away.why.contains("only over https"), "{}", away.why);
        assert!(!away.why.contains("hunter"), "{}", away.why);
        let relative = failure(&ambient(
            &[("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", "@example.com/")],
            &nobody,
            &nobody,
            &nobody,
        ));
        assert_eq!(relative.kind, Kind::Misconfigured);
    }

    /// An instance's metadata service, whose role is `reader+1`.
    fn metadata(ask: &Asked) -> (u16, String) {
        let role = "/latest/meta-data/iam/security-credentials/";
        let token = ask.headers.get("x-aws-ec2-metadata-token");
        match ask.line.split_once(' ').unwrap() {
            ("PUT", "/latest/api/token")
                if ask
                    .headers
                    .contains_key("x-aws-ec2-metadata-token-ttl-seconds") =>
            {
                (200, "imds-token\n".into())
            }
            ("GET", _) if token.map(String::as_str) != Some("imds-token") => (401, "".into()),
            ("GET", path) if path == role => (200, "reader+1\n".into()),
            ("GET", path) if path == format!("{role}reader+1") => {
                let given = answer("NODE", 3600);
                (
                    200,
                    given.replace('{', r#"{"Code":"Success","Type":"AWS-HMAC","#),
                )
            }
            _ => (404, "".into()),
        }
    }

    #[test]
    fn an_instances_role_is_asked_for_with_a_session_token() {
        let nobody = nobody();
        let server = Server::start(metadata);
        let ask = || ambient(&[], &nobody, &nobody, &server.url);
        let found = ask().credentials("eu-west-1").unwrap();
        assert_eq!(found.access_key, "NODE");
        assert_eq!(found.session_token.as_deref(), Some("t0ken"));
        assert_eq!(
            server.lines(),
            [
                "PUT /latest/api/token",
                "GET /latest/meta-data/iam/security-credentials/",
                "GET /latest/meta-data/iam/security-credentials/reader+1"
            ]
        );
        assert_eq!(
            server.asked()[0]
                .headers
                .get("content-length")
                .map(String::as_str),
            Some("0")
        );

        for (path, status, body, says) in [
            ("credentials/", 404, "", "says this machine has no role"),
            ("credentials/", 200, "../../user-data", "gave no role"),
            ("reader+1", 200, "<html>", "not a JSON object"),
            (
                "reader+1",
                200,
                r#"{"Code":"AssumeRoleUnauthorizedAccess"}"#,
                "the answer is AssumeRoleUnauthorizedAccess",
            ),
            (
                "reader+1",
                200,
                r#"{"AccessKeyId":"K"}"#,
                "has no `SecretAccessKey`",
            ),
            (
                "reader+1",
                200,
                r#"{"AccessKeyId":"K","SecretAccessKey":"s3cret","Expiration":"soon"}"#,
                "`Expiration` is not a time",
            ),
            (
                "reader+1",
                200,
                r#"{"AccessKeyId":"K","SecretAccessKey":"s3cret","Expiration":"2020-01-01T00:00:00Z"}"#,
                "had expired already, at 2020-01-01T00:00:00Z",
            ),
            ("api/token", 403, "", "answered HTTP 403"),
        ] {
            server.answer(move |ask| {
                if ask.line.ends_with(path) {
                    (status, body.to_string())
                } else {
                    metadata(ask)
                }
            });
            let failure = failure(&ask());
            assert_eq!(failure.kind, Kind::Refused, "{says}");
            assert!(failure.why.contains(says), "{}", failure.why);
            assert!(!failure.why.contains("s3cret"), "{}", failure.why);
        }

        let before = server.asked().len();
        let off = failure(&ambient(
            &[("AWS_EC2_METADATA_DISABLED", "true")],
            &nobody,
            &nobody,
            &server.url,
        ));
        assert_eq!(off.kind, Kind::Misconfigured);
        assert_eq!(server.asked().len(), before);
    }

    #[test]
    fn a_machine_with_nothing_set_up_is_told_everywhere_that_was_looked() {
        let nobody = nobody();
        let nothing = failure(&ambient(&[], &nobody, &nobody, &nobody));
        assert_eq!(nothing.kind, Kind::Later);
        let why = &nothing.why;
        assert!(
            why.starts_with(
                "no credentials from where this runs: the environment: `AWS_ACCESS_KEY_ID` is \
                 not set; web identity: `AWS_WEB_IDENTITY_TOKEN_FILE` is not set; the container: \
                 neither `AWS_CONTAINER_CREDENTIALS_FULL_URI` nor \
                 `AWS_CONTAINER_CREDENTIALS_RELATIVE_URI` is set; instance metadata: http://127."
            ),
            "{why}"
        );
        // A server that takes the connection and never answers is given up on.
        let silent = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", silent.local_addr().unwrap());
        let began = Instant::now();
        assert_eq!(
            failure(&ambient(&[], &nobody, &nobody, &url)).kind,
            Kind::Later
        );
        assert!(began.elapsed() < Duration::from_secs(4), "{began:?}");
    }

    #[test]
    fn many_requests_at_once_ask_once() {
        let server = Server::start(|_| {
            std::thread::sleep(Duration::from_millis(50));
            (200, answer("TASK", 3600))
        });
        let nobody = nobody();
        let ambient = ambient(
            &[("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", "/")],
            &nobody,
            &server.url,
            &nobody,
        );
        std::thread::scope(|scope| {
            for _ in 0..16 {
                scope.spawn(|| assert!(ambient.credentials("eu-west-1").is_ok()));
            }
        });
        assert_eq!(server.asked().len(), 1);
        assert_eq!(format!("{ambient:?}"), "Ambient { .. }");
    }

    /// Two minutes from their end they are due for a refresh, and good: a refresh that fails is
    /// not an error, is not tried again by every request, and does not lose them. Past their
    /// end it is one.
    #[test]
    fn credentials_still_good_outlive_a_refresh_that_fails() {
        let server = Server::start(|_| (200, answer("FIRST", 120)));
        let nobody = nobody();
        let mut ambient = ambient(
            &[("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", "/")],
            &nobody,
            &server.url,
            &nobody,
        );
        let key = |ambient: &Ambient| ambient.credentials("eu-west-1").map(|c| c.access_key);
        assert_eq!(key(&ambient).as_deref(), Ok("FIRST"));
        // Due already, and only just asked about.
        assert_eq!(key(&ambient).as_deref(), Ok("FIRST"));
        assert_eq!(server.asked().len(), 1);

        server.answer(|_| (500, "".into()));
        ambient.kept.state().again = None;
        assert_eq!(key(&ambient).as_deref(), Ok("FIRST"));
        assert_eq!(key(&ambient).as_deref(), Ok("FIRST"));
        assert_eq!(server.asked().len(), 2, "a failure is remembered");

        // They end while the endpoint is down: an error, remembered too.
        ambient.kept.state().held.as_mut().unwrap().until = SystemTime::now();
        assert_eq!(key(&ambient).unwrap_err().kind, Kind::Later);
        assert_eq!(server.asked().len(), 2);
        ambient.kept.state().again = None;
        assert!(key(&ambient).is_err());
        assert_eq!(server.asked().len(), 3);

        // And it comes back.
        ambient.kept.retry_after = Duration::ZERO;
        ambient.kept.state().again = None;
        server.answer(|_| (200, answer("SECOND", 3600)));
        assert_eq!(key(&ambient).as_deref(), Ok("SECOND"));
        assert_eq!(key(&ambient).as_deref(), Ok("SECOND"));
        assert_eq!(server.asked().len(), 4, "good for an hour: not asked again");
    }

    /// While one request refreshes them, others go on with credentials that are still good
    /// rather than wait for it.
    #[test]
    fn a_refresh_under_way_holds_nobody_up_while_the_old_ones_last() {
        let server = Server::start(|_| (200, answer("FIRST", 120)));
        let nobody = nobody();
        let ambient = ambient(
            &[("AWS_CONTAINER_CREDENTIALS_RELATIVE_URI", "/")],
            &nobody,
            &server.url,
            &nobody,
        );
        ambient.credentials("eu-west-1").unwrap();
        ambient.kept.state().again = None;
        server.answer(|_| {
            std::thread::sleep(Duration::from_millis(400));
            (200, answer("SECOND", 3600))
        });
        std::thread::scope(|scope| {
            let refresh = scope.spawn(|| ambient.credentials("eu-west-1").unwrap().access_key);
            while !ambient.kept.state().refreshing {
                std::thread::yield_now();
            }
            let began = Instant::now();
            let found = ambient.credentials("eu-west-1").unwrap();
            assert_eq!(found.access_key, "FIRST");
            assert!(began.elapsed() < Duration::from_millis(200));
            assert_eq!(refresh.join().unwrap(), "SECOND");
        });
    }

    /// The thread refreshing them panics, and nobody waits for it for good.
    #[test]
    fn a_refresh_that_panics_is_over() {
        let broken = Arc::new(AtomicBool::new(true));
        let breaks = Arc::clone(&broken);
        let nobody = nobody();
        let ambient = Ambient::looking_in(
            Box::new(move |name| {
                let refreshing = name == "AWS_WEB_IDENTITY_TOKEN_FILE";
                assert!(!(refreshing && breaks.load(Ordering::SeqCst)));
                None
            }),
            Places {
                sts: Some(nobody.clone()),
                container: nobody.clone(),
                metadata: nobody,
            },
            RETRY_AFTER,
        );
        std::thread::scope(|scope| {
            assert!(scope
                .spawn(|| ambient.credentials("eu-west-1").is_ok())
                .join()
                .is_err());
        });
        broken.store(false, Ordering::SeqCst);
        assert_eq!(failure(&ambient).kind, Kind::Later);
    }

    #[test]
    fn sts_is_the_regions_own_and_a_region_is_only_a_name() {
        let at = |region: &str| sts_endpoint(region).ok();
        assert_eq!(
            at("eu-west-1").as_deref(),
            Some("https://sts.eu-west-1.amazonaws.com")
        );
        assert_eq!(
            at("cn-north-1").as_deref(),
            Some("https://sts.cn-north-1.amazonaws.com.cn")
        );
        for bad in ["", "example.com/", "EU", "a b", "x@example.com"] {
            assert_eq!(at(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_expiry_is_read_in_every_form_aws_writes_it() {
        let seconds =
            |text: &str| time(text).map(|t| t.duration_since(UNIX_EPOCH).unwrap().as_secs());
        let at = Some(1_792_882_823);
        assert_eq!(seconds("2026-10-24T23:00:23Z"), at);
        assert_eq!(seconds("2026-10-24T23:00:23.123456789Z"), at);
        assert_eq!(seconds("2026-10-24T23:00:23+00:00"), at);
        assert_eq!(seconds("2026-10-25T04:30:23+05:30"), at);
        assert_eq!(seconds("2026-10-24T20:00:23.5-03:00"), at);
        for bad in [
            "",
            "soon",
            "2026-10-24 23:00:23Z",
            "2026-10-24T23:00:23",
            "2026-13-24T23:00:23Z",
            "2026-10-24T24:00:23Z",
            "2026-10-24T23:00:23Zjunk",
            "2026-10-24T23:00:23+5",
            "1026-10-24T23:00:23Z",
            "+026-10-24T23:00:23Z",
            "2026-10-2\u{e9}T23:00:23Z",
        ] {
            assert_eq!(seconds(bad), None, "{bad}");
        }
    }
}
