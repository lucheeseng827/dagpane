//! A bucket source's credentials: read from the environment variables it names, at each
//! request, and never anywhere a person could read them back.
//!
//! One test, in a binary of its own, because it changes the environment (see
//! `http_bearer.rs` for why that has to be alone).

#![cfg(feature = "bucket")]

#[path = "support/fake_s3.rs"]
mod fake_s3;

use dagpane_connect::bucket::{BucketSource, CredentialsEnv};
use dagpane_connect::{Source, SourceError};
use fake_s3::FakeS3;

#[test]
fn credentials_are_read_per_request_signed_and_never_rendered() {
    let s3 = FakeS3::start();
    s3.put("m/part-0.csv", "n\n1\n");
    let names = CredentialsEnv {
        access_key: "DAGPANE_TEST_S3_KEY".into(),
        secret_key: "DAGPANE_TEST_S3_SECRET".into(),
        session_token: None,
    };
    let src = BucketSource::new("s3://lake/m/")
        .unwrap()
        .with_endpoint(s3.endpoint())
        .unwrap()
        .with_region("eu-west-1")
        .with_credentials_env(names)
        .unwrap();

    // Unset: refused by name, not retried, and no request is sent unsigned in its place.
    match src.version() {
        Err(SourceError::Misconfigured { reason, .. }) => {
            assert!(reason.contains("`DAGPANE_TEST_S3_KEY`"), "{reason}")
        }
        other => panic!("{other:?}"),
    }
    assert!(s3.requests().is_empty());

    std::env::set_var("DAGPANE_TEST_S3_KEY", "AKIDEXAMPLE");
    std::env::set_var("DAGPANE_TEST_S3_SECRET", "very-secret-value");
    assert_eq!(
        src.load(Box::new(dagpane_core::frame::TableBuilder::new()))
            .unwrap()
            .rows(),
        1
    );
    let seen = s3.requests();
    assert!(!seen.is_empty());
    for r in &seen {
        let auth = r.authorization.as_deref().unwrap_or_default();
        assert!(
            auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/")
                && auth.contains("/eu-west-1/s3/aws4_request"),
            "{auth}"
        );
        assert!(!auth.contains("very-secret-value"));
    }
    // Rotated: the next request signs with the new key.
    std::env::set_var("DAGPANE_TEST_S3_KEY", "AKIDROTATED");
    src.version().unwrap();
    assert!(s3
        .requests()
        .last()
        .and_then(|r| r.authorization.clone())
        .is_some_and(|a| a.contains("Credential=AKIDROTATED/")));

    for rendered in [src.describe(), format!("{src:?}")] {
        assert!(
            !rendered.contains("very-secret-value") && !rendered.contains("AKID"),
            "{rendered}"
        );
    }
    std::env::remove_var("DAGPANE_TEST_S3_KEY");
    std::env::remove_var("DAGPANE_TEST_S3_SECRET");
}
