//! `sql = { … }` in a manifest: which database, and what a read of it is held to. The reading is
//! tested in `dagpane-connect`; this is that every key reaches it, and that one which could not
//! be kept is refused when the app compiles, by name and before anything is connected to.

#![cfg(feature = "sql")]

use dagpane_app::manifest;

/// `[[source]]` with this in its `sql`, compiled: what it says. The database is a port nothing
/// listens on, so a manifest that is right is one that could not reach it.
fn said(sql: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let text = format!(
        "[app]\ntitle = \"Orders\"\n\n[[source]]\nname = \"orders\"\n\
         sql = {{ query = \"select 1 as n\", {sql} }}\n"
    );
    std::fs::write(dir.path().join("app.toml"), text).unwrap();
    std::fs::write(dir.path().join("empty.pem"), "").unwrap();
    let said = dagpane_app::load(&dir.path().join("app.toml"))
        .unwrap_err()
        .to_string();
    assert!(said.starts_with("source `orders`: "), "{said}");
    assert!(!said.contains("hunter2"), "{said}");
    said
}

const DSN: &str = "dsn = \"postgres://app:hunter2@127.0.0.1:1/shop\"";
const TLS: &str = "dsn = \"postgres://app:hunter2@127.0.0.1:1/shop?sslmode=verify-full\"";

#[test]
fn a_setting_that_could_not_be_kept_is_refused_by_name() {
    for (sql, says) in [
        (
            format!("{DSN}, dsn_env = \"DATABASE_URL\""),
            "both `dsn` and `dsn_env`",
        ),
        ("watch = \"n\"".to_string(), "`dsn_env = \"DATABASE_URL\"`"),
        (
            "dsn_env = \"postgres://app:hunter2@db/shop\"".to_string(),
            "`dsn_env` is not an environment variable name",
        ),
        (
            "dsn_env = \"DAGPANE_TEST_NEVER_SET\"".to_string(),
            "`DAGPANE_TEST_NEVER_SET`, and it is not set",
        ),
        (
            format!("{DSN}, timeout_secs = 0"),
            "`timeout_secs = 0` would refuse every load; leave it out for the default of 30",
        ),
        (
            format!("{DSN}, timeout_secs = 9999999"),
            "the most is 2147483",
        ),
        (
            format!("{DSN}, max_rows = 0"),
            "`max_rows = 0` would refuse every load",
        ),
        (
            format!("{DSN}, ca_file = \"empty.pem\""),
            "add `sslmode=require`",
        ),
        (
            "dsn = \"postgres://app:hunter2@db/shop?sslrootcert=ca.pem\"".to_string(),
            "`ca_file = \"…\"`",
        ),
    ] {
        let said = said(&sql);
        assert!(said.contains(says), "{sql}: {said}");
        assert!(!said.contains("could not be reached"), "{sql}: {said}");
    }
}

/// The scheme says which database, and everything else is said in the same words.
#[test]
fn a_mysql_is_a_database_too() {
    let mysql = |options: &str| {
        format!("dsn = \"mysql://app:hunter2@127.0.0.1:1/shop{options}\", watch = \"n\"")
    };
    let said_of = said(&mysql(""));
    assert!(said_of.contains("could not be reached"), "{said_of}");
    let said_of = said(&format!("{}, ca_file = \"empty.pem\"", mysql("")));
    assert!(said_of.contains("ssl-mode=REQUIRED"), "{said_of}");
    let held = said(&format!(
        "{}, ca_file = \"empty.pem\"",
        mysql("?ssl-mode=REQUIRED")
    ));
    assert!(held.contains("empty.pem"), "{held}");
}

#[test]
fn a_ca_file_is_found_beside_the_manifest() {
    let held = said(&format!("{TLS}, ca_file = \"empty.pem\""));
    assert!(
        held.contains("empty.pem: it holds no certificate"),
        "{held}"
    );
    let gone = said(&format!("{TLS}, ca_file = \"gone.pem\""));
    assert!(gone.contains("gone.pem: No such file"), "{gone}");
    let tried = said(TLS);
    assert!(
        tried.contains("127.0.0.1:1/shop could not be reached"),
        "{tried}"
    );
}

/// A manifest is re-emitted to a page as it was written, so one that uses none of the new keys
/// says nothing of them.
#[test]
fn a_sql_source_that_names_only_the_old_keys_is_written_as_it_was() {
    let text = format!(
        "[app]\ntitle = \"t\"\n[[source]]\nname = \"o\"\nsql = {{ {DSN}, query = \"select 1\" }}\n"
    );
    let written = toml::to_string(&manifest::parse(&text).unwrap()).unwrap();
    assert!(written.contains("dsn = "), "{written}");
    for new in ["dsn_env", "ca_file", "timeout_secs", "max_rows"] {
        assert!(!written.contains(new), "{written}");
    }
}
