//! Embed tokens, against the ones the door exists to refuse. Every keypair is made at run
//! time, as in `tests/verify.rs`: this repository commits no keys.

use std::collections::BTreeSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use dagpane_auth::{Algorithm, AuthError, EmbedPolicy, Jwks};
use jsonwebtoken::{encode, EncodingKey, Header};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};

const B64: base64::engine::general_purpose::GeneralPurpose =
    base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// A throwaway P-256 keypair: what mints the tokens, and the JWKS a host is given.
struct Issuer {
    pkcs8: Vec<u8>,
    jwks: Jwks,
}

impl Issuer {
    fn new() -> Issuer {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
            .unwrap();
        let point = pair.public_key().as_ref().to_vec();
        let jwks = Jwks::parse(&format!(
            r#"{{"keys":[{{"kty":"EC","crv":"P-256","use":"sig","kid":"e1","x":"{}","y":"{}"}}]}}"#,
            B64.encode(&point[1..33]),
            B64.encode(&point[33..65]),
        ))
        .unwrap();
        Issuer {
            pkcs8: pkcs8.as_ref().to_vec(),
            jwks,
        }
    }

    fn sign(&self, claims: serde_json::Value) -> String {
        let mut header = Header::new(jsonwebtoken::Algorithm::ES256);
        header.kid = Some("e1".to_string());
        encode(&header, &claims, &EncodingKey::from_ec_der(&self.pkcs8)).unwrap()
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn claims() -> serde_json::Value {
    serde_json::json!({
        "sub": "user-42",
        "iss": "https://control.test",
        "aud": "dagpane-embed",
        "exp": now() + 300,
        "iat": now(),
        "app": "sales",
        "origin": "https://customer.example",
        "lock": { "region": { "kind": "text", "v": "south" } },
    })
}

fn policy() -> EmbedPolicy {
    EmbedPolicy {
        issuer: "https://control.test".into(),
        audience: "dagpane-embed".into(),
        algorithms: BTreeSet::from([Algorithm::ES256]),
        leeway_seconds: 5,
        max_lifetime_seconds: 900,
    }
}

#[test]
fn a_good_embed_token_opens_its_app_with_its_origin_and_locks() {
    let issuer = Issuer::new();
    let embedded = policy()
        .admit(
            &issuer.jwks,
            &issuer.sign(claims()),
            "sales",
            SystemTime::now(),
        )
        .unwrap();
    assert_eq!(embedded.subject, "user-42");
    assert_eq!(embedded.app, "sales");
    assert_eq!(embedded.origin, "https://customer.example");
    assert_eq!(
        embedded.locks.get("region"),
        Some(&serde_json::json!({ "kind": "text", "v": "south" }))
    );
    // The viewer it lets in may open this app and no other, until the token runs out.
    let viewer = embedded.viewer();
    assert!(viewer.may_open("sales"));
    assert!(!viewer.may_open("ops"));
    assert!(!embedded.expired(SystemTime::now()));
    assert!(embedded.expired(SystemTime::now() + Duration::from_secs(400)));
    // Its locks' values are the viewer's own, and stay out of a log.
    let printed = format!("{embedded:?}");
    assert!(
        printed.contains("region") && !printed.contains("south"),
        "{printed}"
    );
}

#[test]
fn an_embed_token_opens_no_other_app() {
    let issuer = Issuer::new();
    let refused = policy().admit(
        &issuer.jwks,
        &issuer.sign(claims()),
        "ops",
        SystemTime::now(),
    );
    assert!(
        matches!(&refused, Err(AuthError::Forbidden { app, .. }) if app == "ops"),
        "{refused:?}"
    );
}

#[test]
fn an_embed_token_good_for_longer_than_the_bound_is_refused_whatever_its_iat_says() {
    let issuer = Issuer::new();
    let mut long = claims();
    long["exp"] = serde_json::json!(now() + 3_600);
    // An `iat` set late, so `exp - iat` looks short, changes nothing: the bound is measured
    // from now.
    long["iat"] = serde_json::json!(now() + 3_000);
    let refused = policy().admit(&issuer.jwks, &issuer.sign(long), "sales", SystemTime::now());
    assert!(
        matches!(&refused, Err(AuthError::Rejected(why)) if why.contains("longer than")),
        "{refused:?}"
    );
}

#[test]
fn an_embed_token_without_an_origin_or_locks_or_with_a_bad_origin_is_refused() {
    let issuer = Issuer::new();
    for (field, value) in [
        ("origin", serde_json::Value::Null),
        ("lock", serde_json::Value::Null),
        ("app", serde_json::Value::Null),
        (
            "origin",
            serde_json::json!("https://customer.example; frame-ancestors *"),
        ),
        ("origin", serde_json::json!("https://customer.example/")),
        ("lock", serde_json::json!(["region"])),
    ] {
        let mut bad = claims();
        if value.is_null() {
            bad.as_object_mut().unwrap().remove(field);
        } else {
            bad[field] = value.clone();
        }
        let refused = policy().admit(&issuer.jwks, &issuer.sign(bad), "sales", SystemTime::now());
        assert!(
            matches!(&refused, Err(AuthError::Rejected(_))),
            "{field} = {value}: {refused:?}"
        );
    }
}

#[test]
fn an_embed_token_is_held_to_the_sign_in_checks_too() {
    let issuer = Issuer::new();
    // Another audience — a sign-in token, say — is not an embed token.
    let mut other = claims();
    other["aud"] = serde_json::json!("dagpane");
    assert!(matches!(
        policy().admit(
            &issuer.jwks,
            &issuer.sign(other),
            "sales",
            SystemTime::now()
        ),
        Err(AuthError::Rejected(_))
    ));
    // Expired.
    let mut stale = claims();
    stale["exp"] = serde_json::json!(now() - 60);
    assert!(matches!(
        policy().admit(
            &issuer.jwks,
            &issuer.sign(stale),
            "sales",
            SystemTime::now()
        ),
        Err(AuthError::Rejected(_))
    ));
    // Signed by a key the host was not given.
    let stranger = Issuer::new();
    assert!(matches!(
        policy().admit(
            &issuer.jwks,
            &stranger.sign(claims()),
            "sales",
            SystemTime::now()
        ),
        Err(AuthError::Rejected(_))
    ));
}

#[test]
fn an_unusable_embed_policy_is_refused_before_it_refuses_everyone() {
    assert!(policy().check().is_ok());
    let mut none = policy();
    none.max_lifetime_seconds = 0;
    assert!(none.check().is_err());
    let mut empty = policy();
    empty.algorithms.clear();
    assert!(empty.check().is_err());
}
