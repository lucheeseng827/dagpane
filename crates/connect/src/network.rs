//! How a source's requests reach the network, when its caller decides rather than the system:
//! which addresses a request may connect to ([`Resolve`]), and the credential it carries
//! ([`Credential`]).
//!
//! Both are seams and nothing more. This crate ships no policy: a self-hosted binary resolves
//! with the system and reads a token from the environment, as it always has. A host that
//! fetches URLs *other people* name is the case these exist for — it must decide which
//! addresses those requests may reach, and keep the credentials somewhere better than its own
//! environment — and it implements them without this crate learning who it is.
//!
//! # What a resolver is promised
//!
//! **What [`Resolve::resolve`] returns is what the request connects to.** Nothing resolves the
//! name a second time between the answer and the connection, so a resolver that inspects the
//! addresses it returns has inspected the addresses that are dialled — the property a check
//! made on one lookup and a connection made on another does not have. The URL's own host still
//! goes in the `Host` header and the TLS server name, so a by-address connection verifies the
//! certificate for the name and reaches the right virtual host. A redirect is a new request to
//! a new URL, and is resolved through it again from its `Location`.
//!
//! A source given a resolver uses no proxy: a proxy resolves the name itself, and what it
//! connects to is then not what the resolver returned.
//!
//! **A resolver bounds its own lookups.** The HTTP client's timeout covers the connection and the
//! exchange, not a resolver it was handed: a lookup that never answers blocks the request — and
//! whatever is waiting on it — for as long as it does not.
//!
//! Built on ureq's `unversioned` resolver API, which ureq does not hold to semver: the
//! dependency is `~3.4`, so a minor release that changes it is not taken until this has been
//! built against it.

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

/// Where a source's requests find a host's addresses.
pub trait Resolve: Send + Sync + fmt::Debug {
    /// The addresses to connect to for `host` on `port`, at least one. `host` is a name or an
    /// IP literal, without brackets. It must return in bounded time: nothing else times it out.
    ///
    /// # Errors
    ///
    /// A [`ResolveError`]: a refusal, which waiting will not change, or a failure, which it may.
    fn resolve(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, ResolveError>;
}

/// Why a resolver gave no address, each in a sentence an error message can carry.
///
/// The two are kept apart because a schedule treats them oppositely: a refusal is reported as
/// misconfigured and slows the schedule down, a failure as unreachable and is retried soon. A
/// DNS server that does not answer for a minute must not be filed as a URL nobody may fetch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    /// The request may not be made: every address is one the caller does not reach.
    Refused(String),
    /// The name could not be resolved now: no answer in time, or a lookup that failed.
    Failed(String),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResolveError::Refused(why) | ResolveError::Failed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for ResolveError {}

/// A credential a source reads at each request from wherever its caller keeps it.
///
/// Read for every request and dropped after it, so a rotation reaches the next request without
/// a redeploy. An implementation's `Debug` must not print the value, and neither may the reason
/// it gives for not having one: both end up in logs.
pub trait Credential: Send + Sync + fmt::Debug {
    /// The value now.
    ///
    /// # Errors
    ///
    /// Why there is none, without the value in it.
    fn value(&self) -> Result<String, String>;
}

/// A resolver's refusal, carried through the HTTP client to the source that reports it.
#[derive(Debug)]
struct Refused(String);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// A [`Resolve`], as the HTTP client's resolver.
#[derive(Debug)]
struct Through(Arc<dyn Resolve>);

impl ureq::unversioned::resolver::Resolver for Through {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        _config: &ureq::config::Config,
        _timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let authority = uri.authority().ok_or(ureq::Error::HostNotFound)?;
        let host = authority
            .host()
            .trim_start_matches('[')
            .trim_end_matches(']');
        let port = authority
            .port_u16()
            .unwrap_or(if uri.scheme_str() == Some("https") {
                443
            } else {
                80
            });
        // A refusal is marked, so the source reports it as one; a failure is an ordinary I/O
        // error, which the source reports as unreachable — the same as a lookup of its own that
        // failed.
        let addresses = self.0.resolve(host, port).map_err(|e| match e {
            ResolveError::Refused(why) => ureq::Error::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                Refused(why),
            )),
            ResolveError::Failed(why) => ureq::Error::Io(io::Error::other(why)),
        })?;
        let mut out = self.empty();
        for address in addresses {
            // Past the client's capacity the rest are dropped, as its own resolver drops them.
            if out.try_push(address).is_err() {
                break;
            }
        }
        if out.is_empty() {
            return Err(ureq::Error::Io(io::Error::other(format!(
                "`{host}` resolved to no address"
            ))));
        }
        Ok(out)
    }
}

/// An agent for `config`, resolving through `resolver` when there is one.
pub(crate) fn agent(
    config: ureq::config::Config,
    resolver: Option<&Arc<dyn Resolve>>,
) -> ureq::Agent {
    match resolver {
        None => config.into(),
        Some(resolver) => ureq::Agent::with_parts(
            config,
            ureq::unversioned::transport::DefaultConnector::new(),
            Through(Arc::clone(resolver)),
        ),
    }
}

/// The resolver's reason, when `e` is a resolver refusing a request.
pub(crate) fn refusal(e: &ureq::Error) -> Option<String> {
    match e {
        ureq::Error::Io(e) => e
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<Refused>())
            .map(|r| r.0.clone()),
        _ => None,
    }
}
