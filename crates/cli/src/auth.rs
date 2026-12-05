//! Turning command-line flags into a front door, or refusing to start.
//!
//! Every refusal here happens **before the socket binds**. A server that starts with an
//! unusable policy and then turns every viewer away looks, from outside, exactly like a
//! server whose viewers all have bad tokens — and it is the operator who has to tell the
//! difference at the worst possible moment.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use dagpane_auth::{Access, Algorithm, EmbedPolicy, Jwks, Policy};
use dagpane_serve::{Auth, Embed, Login};

use crate::args::AuthArgs;

/// Build the front door the flags describe. `hosting` says whether the command serves a fleet,
/// the only place embeds are: a command that does not refuses `--embed-*` rather than ignoring
/// it.
///
/// `Ok(None)` means the operator asked for no authentication. That is a legitimate choice —
/// loopback, or something already in front — and the caller warns about it rather than this
/// function refusing.
///
/// # Errors
///
/// A message for the operator, naming the flag that is missing or wrong.
pub fn front_door(args: &AuthArgs, hosting: bool) -> Result<Option<Arc<Auth>>, String> {
    let embed_flags = [
        ("--embed-jwks", args.embed_jwks.is_some()),
        ("--embed-issuer", args.embed_issuer.is_some()),
        ("--embed-audience", args.embed_audience.is_some()),
        ("--embed-alg", args.embed_alg.is_some()),
        (
            "--embed-max-lifetime-secs",
            args.embed_max_lifetime_secs.is_some(),
        ),
    ];
    let embed_named: Vec<&str> = embed_flags
        .iter()
        .filter(|(_, set)| *set)
        .map(|(n, _)| *n)
        .collect();
    if !hosting && !embed_named.is_empty() {
        return Err(format!(
            "{} is for `dagpane host`: an embed frames one of a fleet's apps inside another \
             site's page, and this command serves a single app",
            embed_named.join(", ")
        ));
    }
    if args.embed_jwks.is_none() && !embed_named.is_empty() {
        return Err(format!(
            "{} was given without --embed-jwks, so no embed token can be checked. Point \
             --embed-jwks at the minting service's JWKS to turn embedding on.",
            embed_named.join(", ")
        ));
    }
    let Some(jwks_path) = &args.auth_jwks else {
        if args.embed_jwks.is_some() {
            return Err(
                "--embed-jwks needs the sign-in door too (--auth-jwks): an app framed with its \
                 inputs locked must not open unlocked to anyone who reaches it without a token"
                    .into(),
            );
        }
        // Every other flag is meaningless without keys. Silently ignoring them would let an
        // operator believe they had configured authentication when they had configured
        // nothing, which is the worst of the three possible outcomes.
        let stray = [
            ("--auth-issuer", args.auth_issuer.is_some()),
            ("--auth-audience", args.auth_audience.is_some()),
            ("--auth-apps-claim", args.auth_apps_claim.is_some()),
            ("--auth-any-app", args.auth_any_app),
            ("--auth-client-id", args.auth_client_id.is_some()),
        ];
        let named: Vec<&str> = stray
            .iter()
            .filter(|(_, set)| *set)
            .map(|(n, _)| *n)
            .collect();
        if !named.is_empty() {
            return Err(format!(
                "{} was given without --auth-jwks, so nothing is authenticated. Point \
                 --auth-jwks at the provider's JWKS document to turn the front door on.",
                named.join(", ")
            ));
        }
        return Ok(None);
    };

    let issuer = args.auth_issuer.clone().ok_or(
        "--auth-jwks needs --auth-issuer: a token from another provider is still a \
                valid token, and it is not one of yours",
    )?;
    let audience = args.auth_audience.clone().ok_or(
        "--auth-jwks needs --auth-audience: your provider mints tokens for every service \
         you run, and without this any of them opens this one",
    )?;

    let mut algorithms = BTreeSet::new();
    for name in args
        .auth_alg
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        algorithms.insert(Algorithm::parse(name)?);
    }
    if algorithms.is_empty() {
        return Err("--auth-alg is empty, so every token would be refused".into());
    }

    // The one decision with no safe default. Requiring a claim nobody mints refuses everyone
    // on the first day and looks broken; letting any valid token open any app is an access
    // control nobody notices is missing. So the operator says which, in the open.
    let access = match (&args.auth_apps_claim, args.auth_any_app) {
        (Some(_), true) => {
            return Err("--auth-apps-claim and --auth-any-app contradict each other".into())
        }
        (Some(claim), false) => Access::Claim(claim.clone()),
        (None, true) => Access::AnyApp,
        (None, false) => {
            return Err(
                "choose how a token says which apps it may open: --auth-apps-claim <name> \
                 for a claim listing app ids (`*` for all), or --auth-any-app to let any \
                 valid token open anything this process serves. There is no default because \
                 both wrong answers are silent ones."
                    .into(),
            )
        }
    };

    let policy = Policy {
        issuer,
        audience,
        algorithms,
        leeway_seconds: args.auth_leeway_secs,
        access,
    };
    policy.check()?;

    let jwks = Jwks::from_file(Path::new(jwks_path)).map_err(|e| e.to_string())?;

    // A browser flow needs all three or none. Two of them is a sign-in button that fails
    // after the redirect, which is the worst place to find out.
    let login = match (
        &args.auth_authorize_url,
        &args.auth_token_url,
        &args.auth_client_id,
    ) {
        (Some(authorize), Some(token), Some(client)) => Some(Login {
            authorize_endpoint: authorize.clone(),
            token_endpoint: token.clone(),
            client_id: client.clone(),
            scope: args.auth_scope.clone(),
        }),
        (None, None, None) => None,
        _ => {
            return Err(
                "a browser sign-in needs all three of --auth-authorize-url, \
                 --auth-token-url and --auth-client-id, or none of them. With none, the \
                 page says a token has to arrive another way — which is right when \
                 something in front already issues one."
                    .into(),
            )
        }
    };

    let embed = match &args.embed_jwks {
        None => None,
        Some(path) => Some(embed_door(args, path)?),
    };

    Ok(Some(Arc::new(Auth {
        jwks,
        policy,
        login,
        embed,
    })))
}

/// What `--embed-alg` is when it is not given: the one algorithm a control plane signs with.
const DEFAULT_EMBED_ALG: &str = "ES256";

/// What `--embed-max-lifetime-secs` is when it is not given: fifteen minutes.
const DEFAULT_EMBED_MAX_LIFETIME_SECS: u64 = 900;

/// The embed door `--embed-*` describe, with its JWKS at `path`.
fn embed_door(args: &AuthArgs, path: &str) -> Result<Embed, String> {
    let issuer = args.embed_issuer.clone().ok_or(
        "--embed-jwks needs --embed-issuer: the service that mints embed tokens, by its `iss`",
    )?;
    let audience = args.embed_audience.clone().ok_or(
        "--embed-jwks needs --embed-audience: an `aud` no sign-in token carries, so neither \
         kind of token is ever taken for the other",
    )?;
    if Some(&audience) == args.auth_audience.as_ref() {
        return Err(
            "--embed-audience is the sign-in audience too, so a sign-in token could be taken \
             for an embed token: give embeds an audience of their own"
                .into(),
        );
    }
    let mut algorithms = BTreeSet::new();
    for name in args
        .embed_alg
        .as_deref()
        .unwrap_or(DEFAULT_EMBED_ALG)
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        algorithms.insert(Algorithm::parse(name)?);
    }
    let policy = EmbedPolicy {
        issuer,
        audience,
        algorithms,
        leeway_seconds: args.auth_leeway_secs,
        max_lifetime_seconds: args
            .embed_max_lifetime_secs
            .unwrap_or(DEFAULT_EMBED_MAX_LIFETIME_SECS),
    };
    policy.check()?;
    let jwks = Jwks::from_file(Path::new(path)).map_err(|e| e.to_string())?;
    Ok(Embed { jwks, policy })
}

/// What to print at start-up about the front door: the policy that loaded, which is the only
/// confirmation that it is the policy meant. Printed with the other settings, before anything is
/// bound; with no front door there is nothing to say until the address is, and
/// [`open_warning`] says it.
pub fn describe(auth: Option<&Auth>) {
    let Some(auth) = auth else {
        return;
    };
    let access = match &auth.policy.access {
        Access::AnyApp => "any valid token opens it".to_string(),
        Access::Claim(name) => format!("a token's `{name}` must list it"),
        Access::Zone { claim, parent } => {
            format!(
                "a token's `{claim}` must list the zone it is under, in {parent}: one label, \
                 its owner's"
            )
        }
    };
    println!(
        "dagpane: authenticated — {} key(s), issuer {}, audience {}; {access}",
        auth.jwks.len(),
        auth.policy.issuer,
        auth.policy.audience,
    );
    if auth.login.is_none() {
        println!(
            "         no browser sign-in configured: a token has to arrive from something in \
             front"
        );
    }
    if let Some(embed) = &auth.embed {
        println!(
            "dagpane: embeds on — {} key(s), issuer {}, audience {}, tokens good for {}s at most",
            embed.jwks.len(),
            embed.policy.issuer,
            embed.policy.audience,
            embed.policy.max_lifetime_seconds,
        );
    }
}

/// The warning for a listener others can reach with no front door, naming the address it
/// bound — so asked for port 0 it names the port the kernel picked — or nothing.
///
/// It is not dropped when a front door exists so much as **replaced** by [`describe`]'s line,
/// because binding a public address is still a thing an operator should see confirmed, and
/// because "there is a door" and "the door is the one you meant" are different claims.
pub fn open_warning(
    bound: std::net::SocketAddr,
    auth: Option<&Auth>,
    apps: &str,
) -> Option<String> {
    (auth.is_none() && !bound.ip().is_loopback()).then(|| {
        format!(
            "dagpane: warning — binding {bound}, which is reachable from outside this \
             machine,\n         with no authentication. Anyone who can reach that address can \
             read every\n         pane of {apps}. Pass --auth-jwks to put a front door on it, \
             or put one in\n         front. See SECURITY.md."
        )
    })
}
