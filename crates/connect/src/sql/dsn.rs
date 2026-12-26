//! A Postgres connection string, read the way libpq's users write one and shown without its
//! password.
//!
//! The driver parses connection strings itself, and does it well; this module is what stands
//! between that parser and two things it does not do. It knows `sslmode=require` and neither
//! `verify-ca` nor `verify-full`, which every managed Postgres's documentation tells people to
//! write. And its errors quote the string: *unknown option `ter2`* is a piece of the password
//! `hun ter2`, written without the quotes it needed. So the string is walked here once, its
//! options found where the driver will find them, and every message below names an option only
//! when the option is one Postgres has.

use tokio_postgres::config::{Host, SslMode, SslNegotiation};
use tokio_postgres::Config;

use crate::dsn_text::{options, word};
use crate::text::unescaped;

/// A connection string that parsed.
#[derive(Debug)]
pub(super) struct Dsn {
    /// What the driver connects with. Its `Debug` prints no password.
    pub config: Config,
    /// Whether the connection is encrypted — and then always verified.
    pub tls: bool,
    /// The host, port and database it names, and nothing else.
    pub shown: String,
}

/// Options libpq has and this source does not take. Named so that a string copied from another
/// tool is told which of its options is in the way; an option that is in neither this list nor
/// the driver's is not repeated, because it may be a piece of a password.
const LIBPQ_ONLY: &[&str] = &[
    "client_encoding",
    "fallback_application_name",
    "gssdelegation",
    "gssencmode",
    "gsslib",
    "krbsrvname",
    "max_protocol_version",
    "min_protocol_version",
    "passfile",
    "replication",
    "require_auth",
    "requirepeer",
    "service",
    "ssl_max_protocol_version",
    "ssl_min_protocol_version",
    "sslcert",
    "sslcertmode",
    "sslcompression",
    "sslcrl",
    "sslcrldir",
    "sslkey",
    "sslpassword",
    "sslsni",
];

/// Read a connection string: `postgres://…`, or `host=… dbname=…`.
///
/// # Errors
///
/// What is wrong with it, in words that hold no part of it but the name of an option Postgres
/// has: the string carries a password, and the message goes to a terminal and a log.
pub(super) fn parse(text: &str) -> Result<Dsn, String> {
    // A variable filled from a file ends in the file's newline, which a URL would take for the
    // end of its database's name.
    let text = text.trim();
    let mut rewritten = String::with_capacity(text.len());
    let mut copied = 0;
    for (key, value) in options(text) {
        match &*key {
            "sslrootcert" => {
                return Err(
                    "`sslrootcert` in the connection string is not read; name the file in \
                     the manifest instead, beside the connection string, as \
                     `ca_file = \"…\"`"
                        .to_string(),
                )
            }
            // What each asks for is what an encrypted connection here always is: a certificate
            // checked against the authorities trusted and against the host's name. So they
            // become the one spelling the driver has.
            "sslmode" if matches!(&*word(text, value.clone()), "verify-ca" | "verify-full") => {
                rewritten.push_str(&text[copied..value.start]);
                rewritten.push_str("require");
                copied = value.end;
            }
            _ => {}
        }
    }
    rewritten.push_str(&text[copied..]);

    let config: Config = rewritten.parse().map_err(|e| refusal(&e))?;
    // Asked of what the driver parsed, never of the text: with `sslmode` written twice the
    // driver takes the last, and this must not think the connection encrypted when it is not.
    let tls = config.get_ssl_mode() == SslMode::Require;
    if config.get_hosts().is_empty() && config.get_hostaddrs().is_empty() {
        return Err("it names no `host`".to_string());
    }
    // `@` is in no host's name, nor is what joins two options. One here is the end of a password
    // that held an `@`, and the host would be what followed the first — with the rest of the
    // password in front of it.
    if cut_in_its_password(text)
        || config
            .get_hosts()
            .iter()
            .any(|host| matches!(host, Host::Tcp(name) if name.contains(['@', '&', '='])))
    {
        return Err(
            "its password or user holds an `@`, which ends the password; write it `%40`"
                .to_string(),
        );
    }
    if config.get_ssl_negotiation() == SslNegotiation::Direct && !tls {
        return Err(
            "`sslnegotiation=direct` starts with an encrypted connection, which this string does \
             not ask for; add `sslmode=require`"
                .to_string(),
        );
    }
    let shown = show(&config);
    Ok(Dsn { config, tls, shown })
}

/// Whether a URL's host begins inside its password, at an `@` nobody escaped. What follows would
/// be looked up as a host and shown as one, and is the rest of the password: up to a `/` in it,
/// with the real host in the database's name, or all of it, when the password is an option.
fn cut_in_its_password(text: &str) -> bool {
    let Some((_, rest)) = text
        .split_once("://")
        .filter(|(scheme, _)| matches!(*scheme, "postgres" | "postgresql"))
    else {
        return false;
    };
    let Some((credentials, rest)) = rest.split_once('@') else {
        return false;
    };
    let located = rest.split('?').next().unwrap_or_default();
    let options = credentials
        .split_once('?')
        .map_or("", |(_, options)| options);
    let is_password = |part: &str| {
        part.strip_suffix('=')
            .is_some_and(|key| unescaped(key).ends_with("password"))
    };
    located.contains('@') || options.split_inclusive(['=', '&']).any(is_password)
}

/// The connection string as a source is described: the host, port and database it names, or
/// `None` when it cannot be read and so nothing in it can be told from the password.
pub(super) fn describe(text: &str) -> Option<String> {
    parse(text).ok().map(|dsn| dsn.shown)
}

/// `postgres://host:port/database`, whichever way the string spelt them.
fn show(config: &Config) -> String {
    let hosts: Vec<String> = if config.get_hosts().is_empty() {
        config
            .get_hostaddrs()
            .iter()
            .map(ToString::to_string)
            .collect()
    } else {
        config
            .get_hosts()
            .iter()
            .map(|host| match host {
                Host::Tcp(name) => name.clone(),
                #[cfg(unix)]
                Host::Unix(path) => path.display().to_string(),
            })
            .collect()
    };
    let ports = config.get_ports();
    let shown: Vec<String> = hosts
        .iter()
        .enumerate()
        .map(|(i, host)| {
            // An IPv6 address, whose own colons a port would be lost among.
            let host = if host.contains(':') && !host.starts_with('/') {
                format!("[{host}]")
            } else {
                host.clone()
            };
            match ports.get(i).or_else(|| ports.first()) {
                Some(port) => format!("{host}:{port}"),
                None => host,
            }
        })
        .collect();
    let mut out = format!("postgres://{}", shown.join(","));
    // A database with an `@` in its name is more likely a password with a `/` in it, cut there
    // by the parser. Not worth the chance: the host already says which source this is.
    if let Some(name) = config.get_dbname().filter(|name| !name.contains('@')) {
        out.push('/');
        out.push_str(name);
    }
    out
}

/// Why the driver would not take a string, without what it quoted from it.
fn refusal(error: &tokio_postgres::Error) -> String {
    let cause = std::error::Error::source(error)
        .map(ToString::to_string)
        .unwrap_or_default();
    let named = |prefix: &str| {
        cause
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix('`'))
            .and_then(|rest| rest.strip_suffix('`'))
    };
    // The driver's own names for its own options: never a piece of the string.
    if let Some(option) = named("invalid value for option ") {
        return match option {
            "sslmode" => "`sslmode` is not one dagpane has: it is `disable` or `prefer` for a \
                          plaintext connection, and `require`, `verify-ca` or `verify-full` for \
                          an encrypted one whose certificate is verified"
                .to_string(),
            _ => format!("the value of `{option}` is not one it takes"),
        };
    }
    if let Some(option) = named("unknown option ").filter(|name| LIBPQ_ONLY.contains(name)) {
        return format!("the option `{option}` is not one dagpane takes; leave it out");
    }
    "it does not parse as `postgres://user:password@host:port/database` or as \
     `host=… user=… password=… dbname=…`; a password holding a space, a quote or a backslash is \
     quoted in the second form, and one holding `@`, `/`, `?` or `%` is percent-encoded in the \
     first"
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dsn_never_shows_its_password() {
        for (dsn, shown) in [
            (
                "postgres://app:hunter2@db.internal:5432/sales",
                "postgres://db.internal:5432/sales",
            ),
            (
                "postgresql://app:hunter2@db.internal/sales?sslmode=require",
                "postgres://db.internal:5432/sales",
            ),
            (
                "host=db.internal port=6432 dbname=sales user=app password=hunter2",
                "postgres://db.internal:6432/sales",
            ),
            // A password holding what looks like another option.
            (
                "host=db.internal dbname=sales user=app password='x host=hunter2'",
                "postgres://db.internal/sales",
            ),
            // `?` and `#` in a password are the driver's to take literally, and a description
            // that cut the string at the first of them showed what came before it.
            (
                "postgres://app:hunter2?#x@db.internal/sales",
                "postgres://db.internal:5432/sales",
            ),
            (
                "postgres://app:x@a.internal:1,b.internal:2/sales",
                "postgres://a.internal:1,b.internal:2/sales",
            ),
            ("postgres://app:x@[::1]:5433/s", "postgres://[::1]:5433/s"),
        ] {
            assert_eq!(describe(dsn).as_deref(), Some(shown), "{dsn}");
        }
        // Unreadable: echo nothing rather than echo the half that might be the secret.
        assert_eq!(describe("something opaque"), None);
        // A password with an `@` and a `/` in it, cut at both: `hun` would be the host.
        assert_eq!(describe("postgres://app:pw@hun/ter2@db.internal/x"), None);
        // One that is an option, and ends in what would be the host.
        for dsn in [
            "postgres://db.internal/x?user=app&password=pw@hunter2",
            "postgres://db.internal/x?application_name=a@b&password=hunter2",
            "postgres://db.internal/x?user=app&pass%77ord=pw@hunter2",
            "postgres://db.internal:5432/x?application_name=%FF&%70assword=pw@hunter2",
        ] {
            assert_eq!(describe(dsn), None, "{dsn}");
        }
        // Escaped, an `@` is taken wherever it stands.
        assert_eq!(
            describe("postgres://app:p%40w@db.internal/x%40y?application_name=a@b").as_deref(),
            Some("postgres://db.internal:5432")
        );
    }

    /// What names a source in a store is the string without its password, and that must be the one
    /// the driver would have sent.
    #[cfg(feature = "snapshots")]
    #[test]
    fn wherever_the_driver_finds_a_password_it_is_taken_out() {
        for dsn in [
            "postgres://app:hunter2@db/x",
            " \n postgresql://app:hunter2@db/x\n",
            "postgres://app@db/x?password=hunter2",
            "postgres://app:old@db/x?pass%77ord=older&%70%61ssword=hunter2&sslmode=require",
            "host=db password=hunter2",
            "\thost = db password\u{a0}= 'hunter2'dbname=x",
        ] {
            let read = parse(dsn).unwrap_or_else(|e| panic!("{dsn}: {e}"));
            assert_eq!(read.config.get_password(), Some(&b"hunter2"[..]), "{dsn}");
            let without = crate::dsn_text::without_password(dsn);
            for password in ["hunter2", "old"] {
                assert!(!without.contains(password), "{without}");
            }
        }
    }

    #[test]
    fn no_refusal_repeats_any_of_the_string() {
        for dsn in [
            "host=db user=app password=hunter2 SECRET dbname=x",
            "host=db user=app password=hun SECRET=2",
            "host=db user=app password='hunter2SECRET",
            "host=db password=hunter2 SECRET",
            "postgres://app:hun@SECRET@db/x",
            "postgres://app:hun@SECRET/x@db/x",
            "postgres://db/x?password=hun@SECRET",
            "postgres://app:hun@db/x?SECRET=1",
            "postgres://app:hun@db/x?SECRET",
            "postgres://app:hun@db:SECRET/x",
            "postgres://app:hun@[SECRET/x",
            "postgres://app:hun@db/x?sslmode=SECRET",
            "SECRET",
            "postgres:///SECRET",
        ] {
            let said = parse(dsn).unwrap_err();
            assert!(!said.contains("SECRET"), "{dsn}: {said}");
            assert!(!said.contains("hun"), "{dsn}: {said}");
        }
    }

    #[test]
    fn every_libpq_spelling_of_an_encrypted_connection_is_one() {
        for mode in ["require", "verify-ca", "verify-full"] {
            for dsn in [
                format!("postgres://app:pw@db/x?sslmode={mode}"),
                format!("postgres://app:pw@db/x?application_name=a@b&sslmode={mode}&options=-c"),
                format!("host=db sslmode={mode} user=app"),
                format!("host=db sslmode = '{mode}'"),
                format!("  sslmode={mode}  host=db\n"),
                // Escaped, as whatever joins a URL out of its parts may leave it.
                format!(
                    "postgres://app:pw@db/x?ssl%6Dode={}",
                    mode.replace('e', "%65")
                ),
            ] {
                let read = parse(&dsn).unwrap_or_else(|e| panic!("{dsn}: {e}"));
                assert!(read.tls, "{dsn}");
            }
        }
        for dsn in [
            "postgres://app:pw@db/x",
            "postgres://app:pw@db/x?sslmode=prefer",
            "host=db sslmode=disable",
            "postgres://app:pw@db/x?sslmode=%70refer",
            // In a value, not an option.
            "host=db password='sslmode=verify-full'",
            "host=db application_name=\\'sslmode password=x",
            "postgres://app:?sslmode=verify-full@db/x",
            // Written twice, the driver takes the last.
            "host=db sslmode=verify-full sslmode=disable",
        ] {
            let read = parse(dsn).unwrap_or_else(|e| panic!("{dsn}: {e}"));
            assert!(!read.tls, "{dsn}");
        }
    }

    #[test]
    fn rewriting_the_mode_leaves_the_rest_of_the_string_as_it_was() {
        let read =
            parse("user=app password='a \\' sslmode=verify-ca' sslmode='verify-ca' host=db port=7")
                .unwrap();
        assert_eq!(
            read.config.get_password(),
            Some(&b"a ' sslmode=verify-ca"[..])
        );
        assert_eq!(read.config.get_ports(), [7]);
        assert_eq!(read.shown, "postgres://db:7");
        assert!(read.tls);

        let read = parse("postgres://ü:pä%20ss@db/x?sslmode=verify-full").unwrap();
        assert_eq!(read.config.get_password(), Some("pä ss".as_bytes()));
        assert_eq!(read.config.get_dbname(), Some("x"));
    }

    #[test]
    fn an_option_dagpane_does_not_take_is_named_with_what_to_do() {
        for (dsn, says) in [
            (
                "postgres://app:pw@db/x?sslmode=verify-full&sslrootcert=/etc/ca.pem",
                "`ca_file = \"…\"`",
            ),
            ("host=db sslrootcert=system", "`ca_file = \"…\"`"),
            ("postgres://db/x?sslroot%63ert=system", "`ca_file = \"…\"`"),
            // Only a URL has escapes: here it is what was meant to be the mode.
            ("host=db sslmode=%76erify-full", "`sslmode` is not one"),
            ("host=db sslcert=me.crt", "`sslcert`"),
            ("host=db sslmode=allow", "`sslmode` is not one"),
            ("host=db port=x", "`port`"),
            ("host=db sslnegotiation=direct", "`sslmode=require`"),
            ("user=app", "no `host`"),
            ("postgres://a:p@w@db/x", "`%40`"),
        ] {
            let said = parse(dsn).unwrap_err();
            assert!(said.contains(says), "{dsn}: {said}");
        }
    }
}
