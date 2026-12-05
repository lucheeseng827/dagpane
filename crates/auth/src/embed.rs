//! Embed tokens: what a page inside somebody else's application opens an app with.
//!
//! A sign-in token ([`crate::Policy`]) says who a person is and which apps they may open. An
//! embed token says something narrower, and it is minted by a service rather than by an
//! identity provider: **this app, framed by pages of this one origin, with these inputs fixed,
//! until this time.** Its holder is whoever the embedding page is showing the app to, and the
//! fixed inputs — its locks — are what keep that viewer to their own rows. So the checks here
//! are [`crate::Policy`]'s, through the same code, and then three of its own:
//!
//! * **`app`** must name the app being opened. A token for one app opens no other.
//! * **`origin`** must be one origin, `scheme://host[:port]` and nothing else. It is what the
//!   page's `frame-ancestors` is set to, so a token stolen off one site does not render
//!   framed on another — and since it is written into a header, anything that is not exactly
//!   an origin is refused rather than escaped.
//! * **`lock`** must be present, and an object: the inputs it fixes and their values, as the
//!   wire writes a value. An absent claim is refused rather than read as "no locks", for the
//!   reason [`crate::Access::Claim`] refuses an absent claim — it is far more likely an issuer
//!   that forgot than one that meant to lock nothing.
//!
//! **And it must be short-lived.** [`EmbedPolicy::max_lifetime_seconds`] bounds how far from
//! now its `exp` may be. Measured from now and not from `iat`, so an issuer that sets `iat`
//! late, to make a long-lived token look short, cannot stretch it: a token that would still be
//! good further out than the bound is refused, whoever minted it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::error::AuthError;
use crate::jwks::Jwks;
use crate::policy::{verify, Algorithm, Apps, Checks, Viewer};

/// The `Sec-WebSocket-Protocol` entry an embed token rides in: `dagpane.embed.<jwt>`, beside
/// the constant `dagpane` the server selects. Apart from [`crate::AUTH_SUBPROTOCOL_PREFIX`]
/// so a server knows which kind of token it was handed, and verifies it as that kind only.
pub const EMBED_SUBPROTOCOL_PREFIX: &str = "dagpane.embed.";

/// The embed token in a `Sec-WebSocket-Protocol` value, if one rides there.
pub fn embedded(protocols: Option<&str>) -> Option<&str> {
    protocols?
        .split(',')
        .find_map(|entry| entry.trim().strip_prefix(EMBED_SUBPROTOCOL_PREFIX))
        .filter(|token| !token.is_empty())
}

/// Everything that has to be true for an embed token to open an app.
///
/// No `Default`, as [`crate::Policy`] has none, for the same reason.
#[derive(Clone, Debug)]
pub struct EmbedPolicy {
    /// The `iss` a token must carry, exactly: the service that mints them.
    pub issuer: String,
    /// The `aud` a token must carry. Distinct from any sign-in audience, so a sign-in token
    /// is never taken for an embed token or the other way round.
    pub audience: String,
    /// The algorithms that may verify it. Empty is refused by [`EmbedPolicy::check`].
    pub algorithms: BTreeSet<Algorithm>,
    /// Seconds of clock skew allowed on `exp` and `nbf`.
    pub leeway_seconds: u64,
    /// How far from now a token's `exp` may be, in seconds. A token good for longer is
    /// refused: one stolen should not stay useful for long.
    pub max_lifetime_seconds: u64,
}

impl EmbedPolicy {
    /// Check a policy before anything depends on it, so a server given an unusable one
    /// refuses to start rather than every embed.
    ///
    /// # Errors
    ///
    /// A message naming what is missing.
    pub fn check(&self) -> Result<(), String> {
        if self.issuer.trim().is_empty() {
            return Err("the embed policy has no issuer".into());
        }
        if self.audience.trim().is_empty() {
            return Err("the embed policy has no audience".into());
        }
        if self.algorithms.is_empty() {
            return Err(
                "the embed policy allowlists no algorithm, so it refuses every token".into(),
            );
        }
        if self.max_lifetime_seconds == 0 {
            return Err("the embed policy lets no token live, so it refuses every one".into());
        }
        Ok(())
    }

    /// Verify an embed token and decide whether it opens `app`, at `now`.
    ///
    /// # Errors
    ///
    /// [`AuthError`], with the detail for a log: [`AuthError::Forbidden`] for a valid token
    /// for another app, and [`AuthError::Rejected`] for any other claim it fails.
    pub fn admit(
        &self,
        jwks: &Jwks,
        token: &str,
        app: &str,
        now: SystemTime,
    ) -> Result<Embedded, AuthError> {
        let claims: EmbedClaims = verify(
            Checks {
                issuer: &self.issuer,
                audience: &self.audience,
                algorithms: &self.algorithms,
                leeway_seconds: self.leeway_seconds,
            },
            jwks,
            token,
        )?;
        let now = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let latest = now
            .saturating_add(self.max_lifetime_seconds)
            .saturating_add(self.leeway_seconds);
        if claims.exp > latest {
            return Err(AuthError::Rejected(format!(
                "the embed token is good for {}s, longer than the {}s an embed token may be",
                claims.exp.saturating_sub(now),
                self.max_lifetime_seconds
            )));
        }
        let subject = claims.sub.unwrap_or_default();
        if claims.app != app {
            return Err(AuthError::Forbidden {
                subject,
                app: app.to_string(),
            });
        }
        let origin = origin(&claims.origin).ok_or_else(|| {
            AuthError::Rejected(format!(
                "the embed token's origin {:?} is not one origin, `scheme://host[:port]`",
                claims.origin
            ))
        })?;
        Ok(Embedded {
            subject,
            app: claims.app,
            origin,
            locks: claims.lock.into_iter().collect(),
            until: claims.exp.saturating_add(self.leeway_seconds),
        })
    }
}

/// What an embed token lets in, and on what terms.
#[derive(Clone, PartialEq)]
pub struct Embedded {
    /// The `sub` claim — whom the embedding page is showing the app to — or empty when the
    /// issuer gave none.
    pub subject: String,
    /// The app it opens.
    pub app: String,
    /// The one origin whose pages may frame the app with it, as `scheme://host[:port]`.
    pub origin: String,
    /// The inputs it fixes, and their values as the wire writes a value.
    pub locks: BTreeMap<String, serde_json::Value>,
    /// The last second, since the epoch, that the token would still be admitted in.
    until: u64,
}

impl Embedded {
    /// Whether the token would be refused at `at` — see [`Viewer::expired`].
    pub fn expired(&self, at: SystemTime) -> bool {
        let now = at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        now > self.until
    }

    /// The viewer this token lets in, for whatever keeps a connection's admission: it may open
    /// this one app, until the token runs out.
    pub fn viewer(&self) -> Viewer {
        Viewer {
            subject: if self.subject.is_empty() {
                "an embed".to_string()
            } else {
                self.subject.clone()
            },
            name: None,
            email: None,
            apps: Apps::Only(BTreeSet::from([self.app.clone()])),
            until: self.until,
        }
    }
}

impl fmt::Debug for Embedded {
    /// The subject, the app and the origin. The locks are left out: their values are the
    /// viewer's own — a customer id, say — and a `{:?}` is no way for them to reach a log.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Embedded")
            .field("subject", &self.subject)
            .field("app", &self.app)
            .field("origin", &self.origin)
            .field("locks", &self.locks.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// The claims an embed token must carry, past `exp`, `iss` and `aud`.
#[derive(Deserialize)]
struct EmbedClaims {
    #[serde(default)]
    sub: Option<String>,
    app: String,
    origin: String,
    lock: serde_json::Map<String, serde_json::Value>,
    exp: u64,
}

/// `text` as one origin — `http` or `https`, a host, and a port only if it says one — or
/// `None`.
///
/// Strict, because it is written into a `Content-Security-Policy` header: a space or a `;`
/// there would add a source or a directive. So nothing but an origin passes: no path, no
/// query, no user, no wildcard, no trailing slash, and a host of letters, digits, `-` and `.`
/// alone — or `[` … `]` around an IPv6 address of hex digits and `:`. Lower case is required
/// rather than folded, so the origin a token names is the one a browser sends.
pub fn origin(text: &str) -> Option<String> {
    let (scheme, rest) = text.split_once("://")?;
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let port = if let Some(v6) = rest.strip_prefix('[') {
        let (address, after) = v6.split_once(']')?;
        // Lower-case hex, as a browser serialises an IPv6 origin.
        let fits = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b':';
        if address.is_empty() || !address.bytes().all(fits) {
            return None;
        }
        after
    } else {
        let end = rest.find(':').unwrap_or(rest.len());
        let host = &rest[..end];
        let fits = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.';
        if host.is_empty()
            || !host.bytes().all(fits)
            || host.starts_with(['.', '-'])
            || host.ends_with(['.', '-'])
        {
            return None;
        }
        &rest[end..]
    };
    match port.strip_prefix(':') {
        None if port.is_empty() => {}
        // Digits with no leading zero, as a browser writes a port: `:08` is never sent.
        Some(digits)
            if !digits.is_empty()
                && digits.len() <= 5
                && !digits.starts_with('0')
                && digits.bytes().all(|b| b.is_ascii_digit())
                && digits.parse::<u16>().is_ok() => {}
        _ => return None,
    }
    Some(text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_origin_is_an_origin() {
        for good in [
            "https://customer.example",
            "https://app.customer.example:8443",
            "http://localhost:3000",
            "http://127.0.0.1",
            "https://[::1]:8443",
        ] {
            assert_eq!(origin(good).as_deref(), Some(good), "{good}");
        }
        for bad in [
            "https://customer.example/",
            "https://customer.example/path",
            "https://customer.example?x=1",
            "https://customer.example; script-src *",
            "https://customer.example https://evil.example",
            "https://*.customer.example",
            "https://user@customer.example",
            "https://Customer.example",
            "ftp://customer.example",
            "customer.example",
            "https://",
            "https://customer.example:",
            "https://customer.example:0",
            "https://customer.example:65536",
            "https://customer.example:80a",
            "https://.customer.example",
            "https://customer.example.",
            "https://[]:443",
            "https://[::1",
            "https://[::ABCD]",
            "https://customer.example:08",
            "https://customer.example:0443",
            "'self'",
            "*",
        ] {
            assert_eq!(origin(bad), None, "{bad}");
        }
    }

    #[test]
    fn an_embed_token_rides_in_its_own_subprotocol() {
        assert_eq!(
            embedded(Some("dagpane, dagpane.embed.abc.def.ghi")),
            Some("abc.def.ghi")
        );
        assert_eq!(embedded(Some("dagpane, dagpane.auth.abc.def.ghi")), None);
        assert_eq!(embedded(Some("dagpane.embed.")), None);
        assert_eq!(embedded(None), None);
    }
}
