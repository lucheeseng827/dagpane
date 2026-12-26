//! A token fetched rather than given: OAuth 2.0's client credentials grant (RFC 6749 §4.4).
//!
//! ```text
//!   source ── client id, secret ──→ token_url
//!          ←─ access_token, expires_in ─
//!          ── Authorization: Bearer … ──→ url      again, until it is about to expire
//! ```
//!
//! The client's secret is read from the environment when a token is asked for and dropped after it.
//! The token is held in memory, by every clone of the source together, so that a refresh each
//! minute is one token an hour and not sixty. It is never in the source's `Debug` or an error.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine;
use ureq::http::header;

use super::{is_loopback, is_variable};

/// The most of a token endpoint's answer that is read.
const MAX_ANSWER: u64 = 1024 * 1024;

/// How long before it expires a token is replaced: long enough for the clocks to differ and for
/// the request it is sent with to arrive.
const EARLY: Duration = Duration::from_secs(60);

/// What a token endpoint may say went wrong: the codes OAuth registers that a client can meet here,
/// and the ones of the authorization endpoint that some servers send from this one.
const CODES: [&str; 13] = [
    "invalid_request",
    "invalid_client",
    "invalid_grant",
    "unauthorized_client",
    "unsupported_grant_type",
    "invalid_scope",
    "invalid_target",
    "access_denied",
    "server_error",
    "temporarily_unavailable",
    "invalid_dpop_proof",
    "use_dpop_nonce",
    "slow_down",
];

/// How a client says who it is to the token endpoint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SignIn {
    /// In an `Authorization: Basic` header, which every server must take.
    #[default]
    Basic,
    /// In the form it posts, which some take instead.
    Body,
}

/// How a source gets its token.
#[derive(Clone, Debug)]
pub struct ClientCredentials {
    /// The endpoint that gives tokens.
    pub token_url: String,
    /// Which client this is. Not a secret.
    pub client_id: String,
    /// The **name** of the environment variable holding the client's secret.
    pub client_secret_env: String,
    /// What the token is for, in the API's own words: `reports.read`.
    pub scope: Option<String>,
    /// Which API the token is for, where the endpoint gives them for several.
    pub audience: Option<String>,
    /// How the client signs in.
    pub sign_in: SignIn,
}

/// The credentials, and the token they got last.
#[derive(Clone)]
pub(super) struct Tokens {
    of: ClientCredentials,
    held: Arc<Mutex<Option<Held>>>,
}

struct Held {
    token: String,
    /// When to replace it; `None` when the endpoint did not say how long it lasts.
    until: Option<Instant>,
}

/// Why there is no token.
pub(super) enum NoToken {
    /// Asking again may well mend it.
    Later(String),
    /// Somebody has to change something.
    Wrong(String),
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.of.fmt(f)
    }
}

impl Tokens {
    pub(super) fn new(of: ClientCredentials) -> Result<Tokens, String> {
        let url = of.token_url.to_ascii_lowercase();
        if !(url.starts_with("https://") || url.starts_with("http://") && is_loopback(&url)) {
            return Err(
                "`oauth.token_url` is an https:// address, or http:// on this machine: the \
                 client's secret is sent to it"
                    .to_string(),
            );
        }
        if of.client_id.trim().is_empty() {
            return Err("`oauth.client_id` is empty".to_string());
        }
        if !is_variable(&of.client_secret_env) {
            return Err(
                "`oauth.client_secret_env` is not an environment variable name (letters, digits \
                 and `_`, not starting with a digit); it names the variable that holds the \
                 secret, and is never the secret"
                    .to_string(),
            );
        }
        Ok(Tokens {
            of,
            held: Arc::default(),
        })
    }

    /// Whether tokens are asked for over TLS.
    pub(super) fn over_https(&self) -> bool {
        super::is_https(&self.of.token_url)
    }

    /// The token to send now, and whether it was fetched for this. Whoever else wants one
    /// meanwhile waits for the same.
    pub(super) fn token(
        &self,
        agent: impl FnOnce() -> ureq::Agent,
    ) -> Result<(String, bool), NoToken> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(have) = &*held {
            if have.until.is_none_or(|until| Instant::now() < until) {
                return Ok((have.token.clone(), false));
            }
        }
        *held = None;
        let got = self.fetch(&agent())?;
        let token = got.token.clone();
        *held = Some(got);
        Ok((token, true))
    }

    /// `token` was refused: the next one asked for is a new one.
    pub(super) fn refused(&self, token: &str) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        // Unless somebody has replaced it already.
        if held.as_ref().is_some_and(|have| have.token == token) {
            *held = None;
        }
    }

    fn fetch(&self, agent: &ureq::Agent) -> Result<Held, NoToken> {
        let of = &self.of;
        let secret = std::env::var(&of.client_secret_env).unwrap_or_default();
        // A line end is how a file or a mounted secret ends, and no secret has one (RFC 6749 §A.2).
        // A space may be part of one.
        let secret = secret.trim_matches(['\r', '\n']);
        if secret.trim().is_empty() {
            return Err(NoToken::Wrong(format!(
                "`oauth.client_secret_env` names the environment variable `{}`, and it is not set \
                 (or is empty) in this process",
                of.client_secret_env
            )));
        }
        let mut form = vec![("grant_type", "client_credentials")];
        let optional = [("scope", &of.scope), ("audience", &of.audience)];
        form.extend(
            optional
                .iter()
                .filter_map(|(k, v)| Some((*k, v.as_deref()?))),
        );
        let mut request = agent
            .post(&of.token_url)
            .config()
            // The secret is never sent anywhere the manifest did not name.
            .max_redirects(0)
            .build()
            .header(header::ACCEPT, "application/json");
        match of.sign_in {
            SignIn::Body => {
                form.push(("client_id", &of.client_id));
                form.push(("client_secret", secret));
            }
            SignIn::Basic => {
                // Each is written as a form would have it first (RFC 6749 §2.3.1), so that a
                // colon in the id is not where the secret begins.
                let pair = format!("{}:{}", form_escaped(&of.client_id), form_escaped(secret));
                let pair = base64::engine::general_purpose::STANDARD.encode(pair);
                request = request.header(header::AUTHORIZATION, format!("Basic {pair}"));
            }
        }
        let asked = Instant::now();
        let mut response = request.send_form(form).map_err(|e| {
            match (
                crate::network::refusal(&e),
                matches!(e, ureq::Error::BadUri(_)),
            ) {
                (Some(why), _) => {
                    NoToken::Wrong(format!("this host does not ask for its token there: {why}"))
                }
                // The message quotes the address.
                (_, true) => NoToken::Wrong("`oauth.token_url` is not a URL".to_string()),
                _ => NoToken::Later(format!("no answer from `oauth.token_url`: {e}")),
            }
        })?;
        let status = response.status().as_u16();
        let answer = response
            .body_mut()
            .with_config()
            .limit(MAX_ANSWER)
            .read_to_vec()
            .map_err(|e| {
                NoToken::Later(format!(
                    "the answer from `oauth.token_url` was cut short: {e}"
                ))
            })?;
        // What is in an answer that is not understood is not quoted: it may be a token.
        let answer: serde_json::Value = serde_json::from_slice(&answer).unwrap_or_default();
        let said = |name: &str| answer.get(name).and_then(serde_json::Value::as_str);
        if !(200..300).contains(&status) {
            let why = match said("error") {
                Some(code) if CODES.contains(&code) => format!(": {code}"),
                // Not quoted: a server may repeat in one what it was sent.
                Some(_) => ", with an `error` that is none of OAuth's".to_string(),
                None => String::new(),
            };
            let reason = format!("`oauth.token_url` gave no token, HTTP {status}{why}");
            return Err(match status >= 500 || status == 429 {
                true => NoToken::Later(reason),
                false => NoToken::Wrong(reason),
            });
        }
        let bearer = said("token_type").is_none_or(|kind| kind.eq_ignore_ascii_case("bearer"));
        let token = match said("access_token").map(str::trim) {
            Some(token) if bearer && header_safe(token) => token.to_string(),
            Some(_) if !bearer => {
                return Err(NoToken::Wrong(
                    "`oauth.token_url` gave a token that is not a bearer token".to_string(),
                ))
            }
            _ => {
                return Err(NoToken::Wrong(
                    "`oauth.token_url` answered with no `access_token`".to_string(),
                ))
            }
        };
        // Some send it as text.
        let lasts = answer.get("expires_in").and_then(|v| match v {
            serde_json::Value::String(text) => text.trim().parse().ok(),
            v => v.as_f64(),
        });
        let until = lasts
            .filter(|secs: &f64| secs.is_finite())
            // Further than a day is no use, and further than a clock counts is no time at all.
            .map(|secs| Duration::from_secs_f64(secs.clamp(0.0, 86_400.0)))
            // One that lasts no longer than a minute is used for half of it.
            .map(|lasts| asked + lasts.saturating_sub(EARLY).max(lasts / 2));
        Ok(Held { token, until })
    }
}

fn header_safe(token: &str) -> bool {
    !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic())
}

/// `text` as `application/x-www-form-urlencoded` writes it.
fn form_escaped(text: &str) -> String {
    super::pages::escaped(text).replace("%20", "+")
}
