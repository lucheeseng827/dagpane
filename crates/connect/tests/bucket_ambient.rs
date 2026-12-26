//! `credentials = "ambient"`, whole: the process's own environment, a credentials endpoint like
//! the one EKS runs beside a pod, and a bucket whose every request is signed with what it gave.
//!
//! One test, in a binary of its own, because it changes the environment (see `http_bearer.rs`
//! for why that has to be alone). The endpoint is on this machine and is found before instance
//! metadata would be, so nothing here asks for a real one.

#![cfg(feature = "bucket")]

#[path = "support/fake_s3.rs"]
mod fake_s3;

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use dagpane_connect::bucket::client::{BucketClient, Expect};
use dagpane_connect::bucket::{BucketSource, Select};
use dagpane_connect::{Source, SourceError};
use dagpane_core::frame::TableBuilder;
use fake_s3::FakeS3;
use sha2::{Digest, Sha256};

/// Answers every request with one set of credentials, to whoever brings the token.
fn credentials_endpoint() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1/credentials", listener.local_addr().unwrap());
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let lines: Vec<String> = BufReader::new(stream.try_clone().unwrap())
                .lines()
                .map_while(Result::ok)
                .take_while(|line| !line.is_empty())
                .collect();
            count.fetch_add(1, Ordering::SeqCst);
            assert!(lines.iter().any(|l| l == "authorization: pod-token"));
            let body = r#"{"AccessKeyId":"ASIDPOD","SecretAccessKey":"very-secret-value","Token":"session-token-value","Expiration":"2999-01-01T00:00:00Z"}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    (url, asked)
}

#[test]
fn every_source_in_the_process_signs_with_the_pods_role_and_asks_for_it_once() {
    let s3 = FakeS3::start();
    for n in 0..20 {
        s3.put(&format!("m/part-{n:02}.csv"), format!("n\n{n}\n"));
    }
    let bucket = || {
        BucketSource::new("s3://lake/m/")
            .unwrap()
            .with_endpoint(s3.endpoint())
            .unwrap()
            .with_region("eu-west-1")
            .with_select(Select::All)
            .unwrap()
            .with_ambient_credentials()
            .unwrap()
    };
    let builder = || Box::new(TableBuilder::new());

    // Set up by half: refused naming the variable, and no request is sent unsigned in its place.
    for name in [
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SESSION_TOKEN",
        "AWS_WEB_IDENTITY_TOKEN_FILE",
        "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
    ] {
        std::env::remove_var(name);
    }
    std::env::set_var("AWS_ACCESS_KEY_ID", "AKIDHALF");
    match bucket().version() {
        Err(SourceError::Misconfigured { reason, .. }) => assert_eq!(
            reason,
            "no credentials from where this runs: the environment: `AWS_ACCESS_KEY_ID` is set \
             and `AWS_SECRET_ACCESS_KEY` is not"
        ),
        other => panic!("{other:?}"),
    }
    assert!(s3.requests().is_empty());
    std::env::remove_var("AWS_ACCESS_KEY_ID");

    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, "pod-token\n").unwrap();
    let (url, asked) = credentials_endpoint();
    std::env::set_var("AWS_CONTAINER_CREDENTIALS_FULL_URI", &url);
    std::env::set_var("AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE", &token);

    let (one, two) = (bucket(), bucket());
    std::thread::scope(|scope| {
        for source in [&one, &two] {
            scope.spawn(|| {
                source.version().unwrap();
                assert_eq!(source.load(builder()).unwrap().rows(), 20);
            });
        }
    });
    let store = BucketClient::new("s3://lake/snapshots/")
        .unwrap()
        .with_endpoint(s3.endpoint())
        .unwrap()
        .with_region("eu-west-1")
        .with_ambient_credentials()
        .unwrap();
    store
        .put(
            "snapshots/a b.json",
            b"{}",
            "application/json",
            Expect::Absent,
        )
        .unwrap();
    store.delete("snapshots/a b.json").unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), 1);

    let seen = s3.requests();
    assert!(seen.len() > 60, "{}", seen.len());
    let hash = |body: &[u8]| -> String {
        Sha256::digest(body)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    for r in &seen {
        let auth = r.authorization.as_deref().unwrap_or_default();
        assert!(
            auth.starts_with("AWS4-HMAC-SHA256 Credential=ASIDPOD/")
                && auth.contains("/eu-west-1/s3/aws4_request")
                && auth.contains("x-amz-security-token"),
            "{auth}"
        );
        assert_eq!(r.security_token.as_deref(), Some("session-token-value"));
        // What a write is signed for is what it carries.
        assert_eq!(r.content_sha256, Some(hash(&r.body)));
        if r.method == "PUT" {
            assert_eq!(r.body, b"{}");
            assert!(
                auth.contains("SignedHeaders=content-type;host;if-none-match;x-amz-"),
                "{auth}"
            );
        }
    }

    // The environment's own credentials come first, from the moment they are there.
    std::env::set_var("AWS_ACCESS_KEY_ID", "AKIDENV");
    std::env::set_var("AWS_SECRET_ACCESS_KEY", "another-secret");
    one.version().unwrap();
    let last = s3.requests().pop().unwrap();
    assert!(last.authorization.unwrap().contains("Credential=AKIDENV/"));
    assert_eq!(last.security_token, None);

    for rendered in [
        one.describe(),
        format!("{one:?}"),
        store.describe(),
        format!("{store:?}"),
    ] {
        for secret in [
            "very-secret",
            "session-token",
            "pod-token",
            "ASIDPOD",
            "AKID",
        ] {
            assert!(!rendered.contains(secret), "{rendered}");
        }
    }
}
