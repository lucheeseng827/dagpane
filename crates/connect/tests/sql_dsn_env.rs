//! A connection string kept in an environment variable. One test in a binary of its own: the
//! environment is the whole process's, and setting it under another thread's name lookup is a
//! race the C library loses.

#![cfg(feature = "sql")]

use dagpane_connect::{Source, SourceError, SqlSource};
use dagpane_core::frame::{FrameBuilder, TableBuilder};

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

#[test]
fn a_dsn_in_the_environment_is_read_at_each_connection_and_never_shown() {
    let var = "DAGPANE_TEST_SQL_DSN_ENV";
    std::env::remove_var(var);
    let source = SqlSource::from_env(var, "select 1 as n").unwrap();
    assert!(source.describe().contains(var), "{}", source.describe());
    for empty in [None, Some("  ")] {
        if let Some(value) = empty {
            std::env::set_var(var, value);
        }
        let err = source.load(builder()).unwrap_err();
        assert!(matches!(err, SourceError::Misconfigured { .. }), "{err:?}");
        assert!(
            err.to_string().contains(var) && err.to_string().contains("not set"),
            "{err}"
        );
    }

    std::env::set_var(var, "postgres://app:hunter2@127.0.0.1:1/none\n");
    let err = source.load(builder()).unwrap_err();
    assert!(matches!(err, SourceError::Unreachable { .. }), "{err:?}");
    assert!(err.to_string().contains("127.0.0.1:1/none"), "{err}");
    assert!(!format!("{err} {source:?}").contains("hunter2"), "{err}");

    std::env::set_var(var, "host=db password=hunter2 secret");
    let err = source.load(builder()).unwrap_err();
    assert!(matches!(err, SourceError::Misconfigured { .. }), "{err:?}");
    assert!(err.to_string().contains(var), "{err}");
    assert!(
        !err.to_string().contains("hunter2") && !err.to_string().contains("secret"),
        "{err}"
    );

    // A `ca_file` is held to the string that is there now: this one asks for no encryption.
    std::env::set_var(var, "postgres://app:hunter2@db.internal/sales");
    let err = source
        .clone()
        .with_ca_file("rds-ca.pem")
        .unwrap()
        .schema()
        .unwrap_err();
    assert!(matches!(err, SourceError::Misconfigured { .. }), "{err:?}");
    assert!(
        err.to_string().contains("`ca_file`") && err.to_string().contains("`sslmode=require`"),
        "{err}"
    );
    assert!(!err.to_string().contains("hunter2"), "{err}");

    // The same source, after the variable was put right.
    match std::env::var("DAGPANE_TEST_PG_URL") {
        Ok(dsn) if !dsn.trim().is_empty() => {
            std::env::set_var(var, dsn);
            assert_eq!(source.load(builder()).unwrap().rows(), 1);
        }
        _ => assert!(
            std::env::var("DAGPANE_REQUIRE_PG").is_err(),
            "DAGPANE_REQUIRE_PG is set but DAGPANE_TEST_PG_URL is not"
        ),
    }

    for bad in ["", "1DSN", "MY-DSN", "postgres://app:hunter2@db/x"] {
        let err = SqlSource::from_env(bad, "select 1").unwrap_err();
        assert!(matches!(err, SourceError::Misconfigured { .. }), "{bad}");
        assert!(!err.to_string().contains("hunter2"), "{err}");
    }
}
