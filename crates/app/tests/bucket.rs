//! A `[[source]]` that reads a bucket prefix (USER-JOURNEY B5), against the stand-in for S3 the
//! connect crate's tests use, and the manifest's refusals of a bucket source that cannot work.

#![cfg(feature = "bucket")]

#[path = "../../connect/tests/support/fake_s3.rs"]
mod fake_s3;

use fake_s3::FakeS3;

fn manifest(source: &str) -> String {
    format!(
        r#"
[app]
title = "Orders"

[[source]]
name = "orders"
{source}

[[cell]]
name = "total"
from = "orders"
[[cell.step]]
count = true

[[pane]]
cell = "total"
metric = {{ label = "Orders" }}
"#
    )
}

fn compile(dir: &std::path::Path, source: &str) -> Result<dagpane_app::App, String> {
    let path = dir.join("app.toml");
    std::fs::write(&path, manifest(source)).unwrap();
    dagpane_app::load(&path).map_err(|e| e.to_string())
}

#[test]
fn an_app_reads_the_newest_published_object_under_a_prefix() {
    let s3 = FakeS3::start();
    s3.put_at("marts/orders/dt=1/part-0.csv", "n\n1\n2\n3\n4\n5\n", 10);
    s3.put_at("marts/orders/dt=2/part-0.csv", "n\n6\n7\n8\n", 20);
    s3.put_at("marts/orders/_SUCCESS", "", 30);
    let dir = tempfile::tempdir().unwrap();
    let source = format!(
        "bucket = {{ uri = \"s3://lake/marts/orders/\", endpoint = \"{}\", match = \"*.csv\", \
         ready = \"_SUCCESS\" }}",
        s3.endpoint()
    );
    let app = compile(dir.path(), &source).unwrap();
    let (mut session, _) = dagpane_app::AppSession::open(std::sync::Arc::new(app));
    let views = serde_json::to_string(&session.full_views()).unwrap();
    assert!(
        views.contains('3') && !views.contains('5'),
        "the newest object's three rows: {views}"
    );

    // Mid-publish, the app does not compile: there is no version of the prefix to read yet.
    s3.put_at("marts/orders/dt=3/part-0.csv", "n\n5\n", 40);
    let err = compile(dir.path(), &source).unwrap_err();
    assert!(err.contains("not ready"), "{err}");
}

#[test]
fn a_bucket_source_that_cannot_work_is_refused_when_the_app_compiles() {
    let dir = tempfile::tempdir().unwrap();
    let refused = |source: &str| compile(dir.path(), source).unwrap_err();
    let bucket = |rest: &str| format!("bucket = {{ uri = \"s3://lake/m/\"{rest} }}");

    assert!(refused(&bucket(", select = \"latest\"")).contains("`newest`, `all` or `key`"));
    assert!(refused(
        "bucket = { uri = \"s3://lake/m/a.csv\", select = \"key\", match = \"*.csv\" }"
    )
    .contains("reads the one object"));
    assert!(refused(&bucket(", access_key_env = \"K\"")).contains("named together"));
    assert!(refused(&bucket(", format = \"csv\", columns = [\"n\"]")).contains("parsed whole"));
    assert!(refused(&bucket(
        ", endpoint = \"http://10.0.0.5:9000\", access_key_env = \"K\", \
                             secret_key_env = \"S\""
    ))
    .contains("plain http"));
    assert!(refused(&bucket(", max_bytes = 0")).contains("`max_bytes = 0`"));
    assert!(refused("bucket = { uri = \"https://lake/m/\" }").contains("s3://"));
    assert!(refused("bucket = { uri = \"s3://lake/m/\" }\ncsv = \"x.csv\"").contains("bucket"));
}

/// The bucket example in `docs/CUSTOMISING.md` is a manifest that parses, with the fields it
/// shows where the source reads them — a reader copies it.
#[test]
fn the_documented_bucket_example_parses() {
    let doc = include_str!("../../../docs/CUSTOMISING.md");
    let example = doc
        .split("```toml")
        .map(|block| block.split("```").next().unwrap_or(""))
        .find(|block| block.contains("[source.bucket]"))
        .expect("CUSTOMISING.md shows a bucket source");
    let text = format!("[app]\ntitle = \"x\"\n{example}");
    let manifest = dagpane_app::manifest::parse(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
    let bucket = manifest.source[0].bucket.as_ref().expect("a bucket source");
    assert_eq!(bucket.uri, "s3://acme-lake/marts/orders_daily/");
    assert_eq!(bucket.pattern.as_deref(), Some("*.parquet"));
    assert_eq!(bucket.ready.as_deref(), Some("_SUCCESS"));
    assert_eq!(bucket.secret_key_env.as_deref(), Some("LAKE_SECRET"));
    assert_eq!(manifest.source[0].refresh_secs, Some(900));
}
