//! `SqlSource`, against a real MySQL and a real MariaDB.
//!
//! **Skipped unless a variable names a database**, and skipped loudly, as `tests/sql.rs` is and
//! for its reasons. The two are two servers and answer differently, so each has a variable, and
//! every test runs against whichever there are:
//!
//! ```sh
//! DAGPANE_TEST_MYSQL_URL=mysql://root:secret@127.0.0.1:3306/dagpane \
//! DAGPANE_TEST_MARIADB_URL=mariadb://root:secret@127.0.0.1:3307/dagpane \
//!   cargo test -p dagpane-connect --features sql --test mysql
//! ```
//!
//! The tables are made with the `mysql` program, never with the source under test, which only
//! reads (`DAGPANE_TEST_MYSQL_CLIENT` where it has another name). It is also what makes a
//! `caching_sha2_password` user known to a server that is spoken to in the clear.
//!
//! An encrypted connection wants a certificate for `localhost` from an authority of the server's
//! own, so its tests have variables of their own, `DAGPANE_TEST_MYSQL_TLS_URL` and
//! `DAGPANE_TEST_MYSQL_CA`.

#![cfg(feature = "sql")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::time::{Duration, Instant};

use dagpane_connect::{Source, SourceError, SqlSource};
use dagpane_core::frame::{FrameBuilder, TableBuilder};
use dagpane_core::ColumnType;

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

fn named(var: &str) -> Option<String> {
    std::env::var(var)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

/// The databases to test against. `DAGPANE_REQUIRE_MYSQL=1` turns having neither, or one, into a
/// failure: a skip reads as a pass.
fn databases() -> Vec<String> {
    let found: Vec<String> = ["DAGPANE_TEST_MYSQL_URL", "DAGPANE_TEST_MARIADB_URL"]
        .into_iter()
        .filter_map(named)
        .collect();
    assert!(
        found.len() == 2 || named("DAGPANE_REQUIRE_MYSQL").is_none(),
        "DAGPANE_REQUIRE_MYSQL is set and DAGPANE_TEST_MYSQL_URL and DAGPANE_TEST_MARIADB_URL are \
         not both: these tests would have skipped and reported success"
    );
    if found.is_empty() {
        eprintln!("SKIPPED: set DAGPANE_TEST_MYSQL_URL or DAGPANE_TEST_MARIADB_URL");
    }
    // Whichever test is first, and whether or not it makes a table.
    static KNOWN: std::sync::Once = std::sync::Once::new();
    KNOWN.call_once(|| found.iter().for_each(|url| run(url, "select 1")));
    found
}

/// Run statements with the database's own client.
fn run(url: &str, sql: &str) {
    let (_, rest) = url.split_once("://").unwrap();
    let (who, rest) = rest.split_once('@').unwrap();
    let (user, password) = who.split_once(':').unwrap_or((who, ""));
    let (at, database) = rest.split_once('/').unwrap();
    let (host, port) = at.split_once(':').unwrap_or((at, "3306"));
    let client = named("DAGPANE_TEST_MYSQL_CLIENT").unwrap_or_else(|| "mysql".to_string());
    let done = Command::new(&client)
        .args(["--protocol=tcp", "-h", host, "-P", port, "-u", user])
        // Said to the server too, which may not know the number a newer client gives for it.
        .args([
            "--default-character-set=utf8mb4",
            "--init-command=set names utf8mb4",
        ])
        // For a function, whose body has statements of its own.
        .args(sql.contains("//").then_some("--delimiter=//"))
        .args(["-D", database.split('?').next().unwrap(), "-e", sql])
        .env("MYSQL_PWD", percent_decoded(password))
        .output()
        .unwrap_or_else(|e| panic!("`{client}` makes the tables for these tests: {e}"));
    assert!(
        done.status.success(),
        "{}",
        String::from_utf8_lossy(&done.stderr)
    );
}

fn percent_decoded(text: &str) -> String {
    let mut parts = text.split('%');
    let mut out = parts.next().unwrap_or_default().as_bytes().to_vec();
    for part in parts {
        out.push(u8::from_str_radix(&part[..2], 16).unwrap());
        out.extend_from_slice(&part.as_bytes()[2..]);
    }
    String::from_utf8(out).unwrap()
}

#[test]
fn a_query_loads_with_every_type_this_runtime_maps() {
    for url in databases() {
        run(
            &url,
            "drop table if exists my_types;
             create table my_types (
                id int not null primary key, big bigint, small smallint, flag boolean, made year,
                huge bigint unsigned, amount double, ratio float, price decimal(10,2),
                region varchar(20) character set utf8mb4, code char(4), kind enum('a','b'),
                note text character set utf8mb4, day date, seen datetime, at timestamp null,
                took time);
             insert into my_types values
                (1, -9223372036854775808, 7, true, 2026, 12, 10.5, 0.5, 9.99, 'north', 'n1', 'a',
                 'a \"b\", ☃ 😀', '2026-08-19', '2026-08-19 10:00:00', '2026-08-19 10:00:00',
                 '01:02:03'),
                (2, 9223372036854775807, 8, false, 1999, 0, 1e300, -1.5, 0, '', '', 'b', '',
                 '1000-01-01', '2026-08-20 10:00:00', '2026-08-20 10:00:00', '00:00:00'),
                (3, null, null, null, null, null, null, null, null, null, null, null, null, null,
                 null, null, null);",
        );
        let source = SqlSource::new(
            &url,
            "select id, big, small, flag, made, huge, amount, ratio, region, code, kind, note,
                    day, seen, at, took, price as cost, cast(price as char) as written,
                    null as nothing
             from my_types order by id",
        )
        .unwrap();
        use ColumnType::{Float, Int, Text};
        let frame = source.load(builder()).unwrap();
        let schema: Vec<(String, ColumnType)> = source.schema().unwrap();
        let types: Vec<ColumnType> = schema.iter().map(|(_, ty)| *ty).collect();
        assert_eq!(
            types,
            [
                Int, Int, Int, Int, Int, Int, Float, Float, Text, Text, Text, Text, Text, Text,
                Text, Text, Float, Text, Text
            ],
            "{url}"
        );
        // Asked without running the query, and the same as what running it gives.
        for (at, (name, ty)) in schema.iter().enumerate() {
            assert_eq!(frame.column_index(name), Some(at), "{url}: {name}");
            assert_eq!(frame.column_type(at), Some(*ty), "{url}: {name}");
        }

        let cell = |row: usize, name: &str| frame.value_at(row, frame.column_index(name).unwrap());
        assert_eq!(frame.rows(), 3);
        assert_eq!(cell(0, "big").as_int(), Some(i64::MIN));
        assert_eq!(cell(1, "big").as_int(), Some(i64::MAX));
        assert_eq!(cell(0, "flag").as_int(), Some(1), "a boolean is a tinyint");
        assert_eq!(cell(0, "made").as_int(), Some(2026));
        assert_eq!(cell(1, "amount").as_float(), Some(1e300));
        assert_eq!(cell(1, "ratio").as_float(), Some(-1.5));
        assert_eq!(cell(0, "cost").as_float(), Some(9.99));
        for (name, text) in [
            ("region", "north"),
            ("code", "n1"),
            ("kind", "a"),
            ("note", "a \"b\", ☃ 😀"),
            ("day", "2026-08-19"),
            ("seen", "2026-08-19 10:00:00"),
            ("took", "01:02:03"),
            ("written", "9.99"),
        ] {
            assert_eq!(cell(0, name).as_text(), Some(text), "{url}: {name}");
        }
        assert_eq!(cell(1, "region").as_text(), Some(""), "empty is not null");
        for (at, (name, _)) in schema.iter().enumerate().skip(1) {
            assert!(frame.is_null(2, at), "{url}: {name}");
        }
    }
}

#[test]
fn a_sum_is_an_int_and_a_timestamp_is_in_utc() {
    for url in databases() {
        run(
            &url,
            "drop table if exists my_sums;
             create table my_sums (n int, big bigint unsigned, at timestamp null);
             insert into my_sums values (1, 18446744073709551615, null), (2, 1, null);
             set time_zone = '+08:00';
             update my_sums set at = '2026-08-19 10:00:00';",
        );
        let read = |query: &str| SqlSource::new(&url, query).unwrap().load(builder());
        let frame = read("select sum(n), count(*), max(at) from my_sums").unwrap();
        assert_eq!(frame.value_at(0, 0).as_int(), Some(3), "{url}");
        assert_eq!(frame.value_at(0, 1).as_int(), Some(2));
        assert_eq!(
            frame.value_at(0, 2).as_text(),
            Some("2026-08-19 02:00:00"),
            "{url}: whatever zone wrote it"
        );
        // Past what an int holds is said, and never wrapped or rounded.
        let refused = read("select big from my_sums").unwrap_err().to_string();
        assert!(refused.contains("18446744073709551615"), "{url}: {refused}");
        let mean = read("select avg(n) from my_sums").unwrap();
        assert_eq!(mean.value_at(0, 0).as_float(), Some(1.5), "{url}");
        let refused = read("select cast('9007199254740993.5' as decimal(20,1)) as it");
        let refused = refused.unwrap_err().to_string();
        assert!(refused.contains("`it + 0e0`"), "{url}: {refused}");
    }
}

#[test]
fn an_empty_answer_keeps_its_columns() {
    for url in databases() {
        let frame = SqlSource::new(&url, "select 1 as id, 'x' as region from dual where 1 = 0")
            .unwrap()
            .load(builder())
            .unwrap();
        assert_eq!((frame.rows(), frame.column_names().len()), (0, 2), "{url}");
        assert_eq!(frame.column_type(1), Some(ColumnType::Text));
    }
}

#[test]
fn a_version_moves_when_the_rows_do() {
    for url in databases() {
        run(
            &url,
            "drop table if exists my_versions;
             create table my_versions (id int, `odd``name` int);
             insert into my_versions values (1, 1), (2, 2);",
        );
        let plain = SqlSource::new(&url, "select * from my_versions;").unwrap();
        let watching = plain.clone().watching("odd`name");
        let (count, watched) = (plain.version().unwrap(), watching.version().unwrap());
        assert_eq!(watching.version().unwrap(), watched, "{url}: nothing moved");

        run(&url, "update my_versions set `odd``name` = 9 where id = 1");
        assert_eq!(plain.version().unwrap(), count, "a count sees no update");
        assert_ne!(watching.version().unwrap(), watched, "{url}: a watch does");
        run(&url, "insert into my_versions values (3, 3)");
        assert_ne!(plain.version().unwrap(), count, "{url}: a row more");
    }
}

#[test]
fn a_query_that_writes_is_refused_by_the_database() {
    for url in databases() {
        run(
            &url,
            "drop table if exists my_writes // create table my_writes (id int) //
             drop function if exists my_writer //
             create function my_writer() returns int deterministic modifies sql data
               begin insert into my_writes values (1); return 1; end",
        );
        // Nothing before the database can tell that this one writes.
        let source = SqlSource::new(&url, "select my_writer() as n").unwrap();
        let refused = source.load(builder()).unwrap_err();
        assert!(
            matches!(refused, SourceError::Misconfigured { .. }),
            "{url}: {refused:?}"
        );
        assert!(refused.to_string().contains("only reads"), "{refused}");
        let left = SqlSource::new(&url, "select * from my_writes").unwrap();
        assert_eq!(left.load(builder()).unwrap().rows(), 0, "{url}");
    }
}

#[test]
fn a_query_is_stopped_by_the_database_at_its_timeout() {
    for url in databases() {
        run(
            &url,
            "drop table if exists my_slow; create table my_slow (n int);
             insert into my_slow values (1),(2),(3),(4),(5),(6),(7),(8),(9),(10),(11),(12)",
        );
        let slow = SqlSource::new(
            &url,
            "select count(*) from my_slow a, my_slow b, my_slow c, my_slow d, my_slow e, my_slow f,
                    my_slow g, my_slow h, my_slow i, my_slow j
             where sin(a.n + b.n + c.n + d.n + e.n + f.n + g.n + h.n + i.n + j.n) > 0.5",
        )
        .unwrap()
        .with_timeout(Duration::from_millis(700));
        let sent = Instant::now();
        let refused = slow.load(builder()).unwrap_err();
        assert!(
            matches!(refused, SourceError::Unreachable { .. }),
            "{url}: {refused:?}"
        );
        let said = refused.to_string();
        assert!(
            said.contains("stopped the query after 0.7 s"),
            "{url}: {said}"
        );
        assert!(sent.elapsed() < Duration::from_secs(4), "{url}");
    }
}

#[test]
fn a_result_past_max_rows_is_refused_and_one_at_it_is_not() {
    for url in databases() {
        let query = "select 1 as n union all select 2 union all select 3";
        let source = SqlSource::new(&url, query).unwrap();
        assert_eq!(
            source
                .clone()
                .with_max_rows(3)
                .load(builder())
                .unwrap()
                .rows(),
            3
        );
        let refused = source.with_max_rows(2).load(builder()).unwrap_err();
        assert!(refused.to_string().contains("more than 2 rows"), "{url}");
    }
}

/// A value longer than the longest packet comes in two, and a statement that is wrong, or that is
/// two, is the database's to refuse.
#[test]
fn long_values_and_wrong_queries() {
    for url in databases() {
        let long = SqlSource::new(
            &url,
            "select repeat('x', 1000) as a, 1 as n union all select repeat('y', 70000), 2",
        )
        .unwrap()
        .load(builder())
        .unwrap();
        let lengths: Vec<usize> = (0..2)
            .map(|row| long.value_at(row, 0).as_text().unwrap().len())
            .collect();
        assert_eq!(lengths, [1000, 70000], "{url}");

        let said = |query: &str| {
            let refused = SqlSource::new(&url, query).unwrap().load(builder());
            let refused = refused.unwrap_err();
            assert!(!refused.to_string().contains("secret"), "{refused}");
            refused
        };
        let missing = said("select * from my_no_such_table");
        assert!(matches!(missing, SourceError::Unreadable { .. }));
        assert!(missing.to_string().contains("1146"), "{missing}");
        let parameter = SqlSource::new(&url, "select ? as n").unwrap().schema();
        let parameter = parameter.unwrap_err().to_string();
        assert!(
            parameter.contains("nothing gives it a value"),
            "{parameter}"
        );
    }
}

#[test]
fn a_wrong_password_is_said_without_it() {
    for url in databases() {
        let (before, after) = url.split_once('@').unwrap();
        let (who, _) = before.rsplit_once(':').unwrap();
        let wrong = SqlSource::new(format!("{who}:hunter2@{after}"), "select 1").unwrap();
        let refused = wrong.version().unwrap_err();
        assert!(!refused.to_string().contains("hunter2"), "{refused}");
        assert!(!format!("{wrong:?}").contains("hunter2"));
    }
}

/// The same rows over an encrypted connection, and none over one whose certificate is not
/// vouched for.
#[test]
fn an_encrypted_connection_is_verified() {
    let (Some(url), Some(ca)) = (
        named("DAGPANE_TEST_MYSQL_TLS_URL"),
        named("DAGPANE_TEST_MYSQL_CA"),
    ) else {
        eprintln!("SKIPPED: set DAGPANE_TEST_MYSQL_TLS_URL and DAGPANE_TEST_MYSQL_CA");
        return;
    };
    for url in url.split(' ') {
        let query = "show status like 'Ssl_cipher'";
        assert!(SqlSource::new(url, query).is_err(), "not a select");
        let source = SqlSource::new(url, "select 41 + 1 as n").unwrap();
        let refused = source.load(builder()).unwrap_err();
        assert!(
            matches!(refused, SourceError::Misconfigured { .. }),
            "{refused:?}"
        );
        assert!(refused.to_string().contains("ca_file"), "{refused}");
        let source = source.with_ca_file(&ca).unwrap();
        assert_eq!(
            source.load(builder()).unwrap().value_at(0, 0).as_int(),
            Some(42),
            "{url}"
        );
        // The same server at an address its certificate does not have, which does answer.
        let (before, after) = url.split_once("@localhost:").unwrap();
        let (port, rest) = after.split_once('/').unwrap();
        let at = forwarded_to(port.parse().unwrap());
        let refused = SqlSource::new(format!("{before}@{at}/{rest}"), "select 1")
            .unwrap()
            .with_ca_file(&ca)
            .unwrap()
            .load(builder())
            .unwrap_err();
        assert!(refused.to_string().contains("certificate"), "{refused}");
        // In the clear, a user who may only come encrypted is told what to add.
        let clear = url.split('?').next().unwrap();
        let refused = SqlSource::new(clear, "select 1")
            .unwrap()
            .load(builder())
            .unwrap_err();
        assert!(
            refused.to_string().contains("ssl-mode=REQUIRED"),
            "{refused}"
        );
    }
}

/// Another address of this machine, where one connection is passed on to `port` of `localhost`.
fn forwarded_to(port: u16) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.2:0").unwrap();
    let at = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let (here, _) = listener.accept().unwrap();
        let there = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (mut from, mut to) = (there.try_clone().unwrap(), here.try_clone().unwrap());
        std::thread::spawn(move || std::io::copy(&mut from, &mut to));
        let _ = std::io::copy(&mut { here }, &mut { there });
    });
    at
}

/// A server in one thread that says these packets, each after hearing one.
fn saying(packets: Vec<Vec<u8>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            for (at, packet) in packets.iter().enumerate() {
                if at > 0 {
                    let mut heard = [0; 4096];
                    if stream.read(&mut heard).unwrap_or(0) == 0 {
                        break;
                    }
                }
                if stream.write_all(packet).is_err() {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    format!("mysql://app:hunter2@127.0.0.1:{port}/sales")
}

fn packet(seq: u8, body: &[u8]) -> Vec<u8> {
    let mut out = (body.len() as u32).to_le_bytes()[..3].to_vec();
    out.push(seq);
    out.extend_from_slice(body);
    out
}

fn greeting(plugin: &str) -> Vec<u8> {
    let mut body = b"\x0a8.0.46\0\x01\0\0\0abcdefgh\0\xff\xf7\x2d\x02\0\xff\xff\x15".to_vec();
    body.extend_from_slice(&[0; 10]);
    body.extend_from_slice(b"ijklmnopqrst\0");
    body.extend_from_slice(plugin.as_bytes());
    body.push(0);
    packet(0, &body)
}

/// What a server that is not what it says it is gets out of a source: no file, no password.
#[test]
fn a_hostile_server_is_given_neither_a_file_nor_the_password() {
    let ok = |seq| packet(seq, &[0, 0, 0, 2, 0, 0, 0]);
    let native = "mysql_native_password";
    for (packets, says) in [
        (
            vec![
                greeting(native),
                ok(2),
                ok(1),
                ok(1),
                packet(1, b"\xfb/etc/passwd"),
            ],
            "asked for a file",
        ),
        (
            vec![greeting(native), packet(2, b"\xfemysql_clear_password\0")],
            "not encrypted",
        ),
        (
            vec![greeting("caching_sha2_password"), packet(2, &[1, 4])],
            "not encrypted",
        ),
        (
            vec![greeting(native), packet(2, b"\xfedialog\0")],
            "`dialog`",
        ),
        (vec![b"HTTP/1.1 400 Bad Request\r\n\r\n".to_vec()], ""),
        (vec![packet(0, &[10, 1, 2])], "protocol"),
    ] {
        let source = SqlSource::new(saying(packets), "select 1 as n").unwrap();
        let sent = Instant::now();
        let refused = source.load(builder()).unwrap_err().to_string();
        assert!(refused.contains(says), "{says}: {refused}");
        assert!(!refused.contains("hunter2"), "{refused}");
        assert!(sent.elapsed() < Duration::from_secs(12), "{says}");
    }
}

/// A connection taken and never answered is given up on.
#[test]
fn a_server_that_says_nothing_is_not_waited_for() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = format!("mysql://app@127.0.0.1:{port}/sales?connect_timeout=1");
    let sent = Instant::now();
    let refused = SqlSource::new(url, "select 1")
        .unwrap()
        .version()
        .unwrap_err();
    assert!(matches!(refused, SourceError::Unreachable { .. }));
    assert!(refused.to_string().contains("within 1 s"), "{refused}");
    assert!(sent.elapsed() < Duration::from_secs(4));
}
