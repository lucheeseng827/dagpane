//! `SqlSource`, against a real Postgres.
//!
//! **Skipped unless `DAGPANE_TEST_PG_URL` names a database**, and skipped loudly — a test
//! that silently passes when its subject is absent is worse than no test, because the green
//! tick is the thing people read. CI supplies a service container; a developer supplies
//! whatever they have:
//!
//! ```sh
//! DAGPANE_TEST_PG_URL=postgres://user@127.0.0.1:5432/postgres \
//!   cargo test -p dagpane-connect --features sql --test sql
//! ```
//!
//! The tests of an encrypted connection want a database set up the way a managed one is: it
//! takes nothing else (`hostssl` lines alone for the user, in `pg_hba.conf`), and its
//! certificate is signed by an authority of its own, for `localhost`. They are gated by
//! variables of their own, since a plain service container is not that:
//!
//! ```sh
//! DAGPANE_TEST_PG_TLS_URL=postgres://user:password@localhost:5432/postgres \
//! DAGPANE_TEST_PG_CA=/path/to/ca.crt \
//!   cargo test -p dagpane-connect --features sql --test sql
//! ```

#![cfg(feature = "sql")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

use dagpane_connect::{Source, SourceError, SqlSource};
use dagpane_core::frame::{FrameBuilder, TableBuilder};
use dagpane_core::ColumnType;

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

const SKIP_NOTE: &str = "SKIPPED: set DAGPANE_TEST_PG_URL to run the sql source's tests \
     against a real database";

/// The database to test against, or `None`.
///
/// **`DAGPANE_REQUIRE_PG=1` turns the skip into a failure.** CI sets it alongside the URL,
/// and the reason is the one this repository keeps coming back to: a skip reads as a pass. A
/// green tick over a test that never ran is worse than a red one, because nobody looks
/// again — so in the one environment where the database is guaranteed to be there, not
/// finding it is a build failure rather than a line in a log nobody reads.
fn dsn() -> Option<String> {
    match std::env::var("DAGPANE_TEST_PG_URL") {
        Ok(url) if !url.trim().is_empty() => Some(url),
        _ => {
            assert!(
                std::env::var("DAGPANE_REQUIRE_PG").is_err(),
                "DAGPANE_REQUIRE_PG is set but DAGPANE_TEST_PG_URL is not: this environment \
                 promised a database and there is none, so these tests would have skipped \
                 and reported success"
            );
            eprintln!("{SKIP_NOTE}");
            None
        }
    }
}

/// A table with one row per type this source maps, plus a null in every column.
fn seed(dsn: &str, table: &str) {
    let mut client = postgres::Client::connect(dsn, postgres::NoTls).unwrap();
    client
        .batch_execute(&format!(
            "drop table if exists {table};
             create table {table} (
                 id        int4    not null,
                 big       int8,
                 small     int2,
                 amount    float8,
                 ratio     float4,
                 ok        bool,
                 region    text,
                 code      varchar(8),
                 day       date,
                 seen      timestamptz,
                 updated   int8    not null
             );
             insert into {table} values
                 (1, 100, 7, 10.5, 0.5, true,  'north', 'n1', '2026-08-19', '2026-08-19T10:00:00Z', 1),
                 (2, 200, 8, 20.5, 1.5, false, 'south', 's1', '2026-08-20', '2026-08-20T10:00:00Z', 2),
                 (3, null, null, null, null, null, null, null, null, null, 3);"
        ))
        .unwrap();
}

#[test]
fn a_query_loads_with_every_type_this_runtime_maps() {
    let Some(dsn) = dsn() else { return };
    seed(&dsn, "dagpane_types");

    let source = SqlSource::new(
        &dsn,
        "select id, big, small, amount, ratio, ok, region, code, \
                day, seen, updated \
         from dagpane_types order by id",
    )
    .unwrap();

    let schema = source.schema().unwrap();
    let by_name: std::collections::BTreeMap<_, _> = schema.iter().cloned().collect();
    assert_eq!(by_name["id"], ColumnType::Int);
    assert_eq!(by_name["big"], ColumnType::Int);
    assert_eq!(by_name["small"], ColumnType::Int, "int2 widens to int");
    assert_eq!(by_name["amount"], ColumnType::Float);
    assert_eq!(
        by_name["ratio"],
        ColumnType::Float,
        "float4 widens to float"
    );
    assert_eq!(by_name["ok"], ColumnType::Bool);
    assert_eq!(by_name["region"], ColumnType::Text);
    assert_eq!(by_name["code"], ColumnType::Text);
    assert_eq!(by_name["day"], ColumnType::Text);
    assert_eq!(by_name["seen"], ColumnType::Text);

    let frame = source.load(builder()).unwrap();
    assert_eq!(frame.rows(), 3);

    let col = |name: &str| frame.column_index(name).unwrap();
    assert_eq!(frame.value_at(0, col("small")).as_int(), Some(7));
    assert_eq!(frame.value_at(1, col("ratio")).as_float(), Some(1.5));
    assert_eq!(frame.value_at(0, col("ok")).as_bool(), Some(true));
    assert_eq!(frame.value_at(0, col("region")).as_text(), Some("north"));
    assert_eq!(frame.value_at(0, col("day")).as_text(), Some("2026-08-19"));
    assert_eq!(
        frame.value_at(0, col("seen")).as_text(),
        Some("2026-08-19T10:00:00Z")
    );

    // Every nullable column's third row is null, and a null is never a zero — the
    // distinction every aggregate in this runtime depends on.
    for name in [
        "big", "small", "amount", "ratio", "ok", "region", "code", "day", "seen",
    ] {
        assert!(frame.is_null(2, col(name)), "{name} row 3 is not null");
    }
}

#[test]
fn an_empty_result_is_an_empty_frame_with_the_right_columns_and_not_an_error() {
    let Some(dsn) = dsn() else { return };
    seed(&dsn, "dagpane_empty");

    let source = SqlSource::new(&dsn, "select id, region from dagpane_empty where id < 0").unwrap();
    let frame = source.load(builder()).unwrap();

    assert_eq!(frame.rows(), 0);
    assert_eq!(
        frame.column_names(),
        vec!["id".to_string(), "region".to_string()],
        "an empty answer lost its schema, so a table pane would render as an error"
    );
}

/// What an application's own tables hold, read as it is.
#[test]
fn an_amount_a_time_an_id_and_a_kind_are_read_without_a_cast() {
    let Some(dsn) = dsn() else { return };
    postgres::Client::connect(&dsn, postgres::NoTls)
        .unwrap()
        .batch_execute(
            "drop table if exists dagpane_plain; drop domain if exists dagpane_cents;
             drop type if exists dagpane_state;
             create type dagpane_state as enum ('open', 'shut');
             create domain dagpane_cents as numeric(12,2) check (value >= 0);
             create table dagpane_plain (state dagpane_state, paid dagpane_cents);
             insert into dagpane_plain values ('shut', 12.34);",
        )
        .unwrap();
    // Each beside what the database itself says it is, where that is written the same way.
    for (expression, ty, says) in [
        ("9.99::numeric(10,2)", ColumnType::Float, "9.99"),
        ("-0.0001::numeric", ColumnType::Float, "-0.0001"),
        ("100000000::numeric(12,0)", ColumnType::Int, "100000000"),
        (
            "(select sum(n) from (values (1::int8), (2)) as t(n))",
            ColumnType::Float,
            "3",
        ),
        (
            "(select avg(n) from (values (1), (1), (2)) as t(n))",
            ColumnType::Float,
            "1.3333333333333333",
        ),
        ("date '2026-02-28' + 1", ColumnType::Text, "2026-03-01"),
        ("date '1999-12-31'", ColumnType::Text, "1999-12-31"),
        ("date 'infinity'", ColumnType::Text, "infinity"),
        ("time '09:05:07'", ColumnType::Text, "09:05:07"),
        (
            "timestamp '2026-08-19 10:00:00.25'",
            ColumnType::Text,
            "2026-08-19T10:00:00.250000",
        ),
        (
            "timestamp '1969-12-31 23:59:59'",
            ColumnType::Text,
            "1969-12-31T23:59:59",
        ),
        (
            "timestamptz '2026-08-19 10:00:00+08'",
            ColumnType::Text,
            "2026-08-19T02:00:00Z",
        ),
        ("timestamptz '-infinity'", ColumnType::Text, "-infinity"),
        (
            "'A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11'::uuid",
            ColumnType::Text,
            "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11",
        ),
        (
            "(select state from dagpane_plain)",
            ColumnType::Text,
            "shut",
        ),
        (
            "(select paid from dagpane_plain)",
            ColumnType::Float,
            "12.34",
        ),
    ] {
        let source =
            SqlSource::new(&dsn, format!("select {expression} as it, null::uuid as no")).unwrap();
        assert_eq!(source.schema().unwrap()[0].1, ty, "{expression}");
        let frame = source.load(builder()).unwrap();
        assert_eq!(frame.column_type(0), Some(ty), "{expression}");
        let cell = frame.value_at(0, 0);
        let said = match ty {
            ColumnType::Int => cell.as_int().unwrap().to_string(),
            ColumnType::Float => cell.as_float().unwrap().to_string(),
            _ => cell.as_text().unwrap().to_string(),
        };
        assert_eq!(said, says, "{expression}");
        assert!(frame.is_null(0, 1));
    }
}

/// Every power of ten and both signs, against the database's own rounding of the same number.
#[test]
fn a_numeric_is_the_float_the_database_would_make_of_it() {
    let Some(dsn) = dsn() else { return };
    let source = SqlSource::new(
        &dsn,
        "select v, v::float8 as f from (
            select sign * digits * power(10::numeric, e) as v
            from generate_series(-30, 9) as e, (values (1), (-1)) as s(sign),
                 (values (0::numeric), (1), (9999), (10000), (123456.7), (0.1), (1.05)) as d(digits)
         ) as t",
    )
    .unwrap();
    let frame = source.load(builder()).unwrap();
    assert_eq!(frame.rows(), 40 * 2 * 7);
    for row in 0..frame.rows() {
        assert_eq!(
            frame.value_at(row, 0).as_float(),
            frame.value_at(row, 1).as_float(),
            "row {row}"
        );
    }
}

#[test]
fn an_amount_too_large_for_its_type_here_is_refused_and_never_rounded_to_another() {
    let Some(dsn) = dsn() else { return };
    for (expression, writes) in [
        ("9007199254740993::numeric", "it::float8"),
        ("-12345678901234567.89::numeric(20,2)", "it::text"),
        ("99999999999999999999::numeric(20,0)", "it::text"),
    ] {
        let source = SqlSource::new(&dsn, format!("select {expression} as it")).unwrap();
        let refused = source.load(builder()).unwrap_err();
        assert!(
            matches!(refused, SourceError::Unreadable { .. }),
            "{refused:?}"
        );
        assert!(refused.to_string().contains(writes), "{refused}");
    }
}

#[test]
fn a_type_this_runtime_has_no_column_for_says_so_and_says_what_to_write() {
    let Some(dsn) = dsn() else { return };

    for (expression, column) in [
        ("'{}'::jsonb as doc", "doc"),
        ("array[1, 2] as many", "many"),
        ("interval '1 day' as took", "took"),
        ("'10.0.0.1'::inet as host", "host"),
    ] {
        let source = SqlSource::new(&dsn, format!("select {expression}")).unwrap();

        // Both halves of the trait refuse, and refuse identically: a `schema` that accepted
        // a column `load` then choked on would make `dagpane check` pass and the app fail.
        for err in [
            source.schema().unwrap_err(),
            source.load(builder()).unwrap_err(),
        ] {
            assert!(
                matches!(err, SourceError::Unreadable { .. }),
                "{expression}: {err:?}"
            );
            assert!(
                err.to_string().contains(&format!("{column}::text")),
                "the message should paste back into the query: {err}"
            );
            assert!(!err.is_retryable(), "{expression}");
        }
    }
}

#[test]
fn the_version_is_of_the_query_and_not_of_a_table_it_mentions() {
    let Some(dsn) = dsn() else { return };
    seed(&dsn, "dagpane_version");

    let all = SqlSource::new(&dsn, "select * from dagpane_version").unwrap();
    let some = SqlSource::new(&dsn, "select * from dagpane_version where id < 3").unwrap();

    assert_eq!(all.version().unwrap(), all.version().unwrap());
    assert_ne!(
        all.version().unwrap(),
        some.version().unwrap(),
        "two queries over one table produced one version"
    );

    // Captured before the insert. Comparing the two queries to *each other* afterwards is
    // what this used to do, and it cannot fail: they already differ, so the assertion held
    // whatever the insert did and the message under it was describing a test that was not
    // running. A version only means anything against its own earlier value.
    let all_before = all.version().unwrap();
    let some_before = some.version().unwrap();

    let mut client = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    client
        .execute(
            "insert into dagpane_version values (4,1,1,1,1,true,'e','e1',null,null,4)",
            &[],
        )
        .unwrap();

    assert_eq!(
        some.version().unwrap(),
        some_before,
        "`id < 3` excludes the new row, so the filtered query's version must not have moved"
    );
    assert_ne!(
        all.version().unwrap(),
        all_before,
        "the unfiltered query gained a row and its version did not move"
    );
}

#[test]
fn a_trailing_semicolon_is_accepted_and_then_actually_works() {
    let Some(dsn) = dsn() else { return };
    seed(&dsn, "dagpane_semi");

    // `is_read_only` strips a trailing `;` before it judges, so this is accepted. Everything
    // after that has to work too: `version` wraps the stored query in a subquery, and a
    // semicolon in the middle of one is a syntax error rather than a source that reloads.
    let source = SqlSource::new(&dsn, "select id, region, amount from dagpane_semi;").unwrap();
    let version = source.version().expect("a version, not a syntax error");
    assert_eq!(version, source.version().unwrap());
    assert_eq!(source.schema().unwrap().len(), 3);
    assert_eq!(source.load(builder()).unwrap().rows(), 3);

    // One terminator is a habit. A run of them is the typo the check exists for, and
    // `trim_end_matches` used to swallow the lot.
    assert!(SqlSource::new(&dsn, "select 1;;;").is_err());
    assert!(SqlSource::new(&dsn, "select 1; delete from dagpane_semi").is_err());
}

/// The version is asked of the query in brackets, and a comment would take the closing one.
#[test]
fn a_query_that_ends_in_a_comment_is_read_and_versioned() {
    let Some(dsn) = dsn() else { return };
    for query in [
        "select 1::int8 as n -- the only one",
        "select 1::int8 as n /* the only one */",
        "select 1::int8 as n\n-- the only one\n",
    ] {
        let source = SqlSource::new(&dsn, query).unwrap();
        assert_eq!(source.load(builder()).unwrap().rows(), 1, "{query}");
        let unwatched = source.version().unwrap_or_else(|e| panic!("{query}: {e}"));
        let watched = source.watching("n").version();
        let watched = watched.unwrap_or_else(|e| panic!("{query}: {e}"));
        assert_ne!(watched, unwatched, "{query}");
    }
}

#[test]
fn a_row_count_alone_misses_an_update_and_a_watched_column_catches_it() {
    let Some(dsn) = dsn() else { return };
    seed(&dsn, "dagpane_watch");

    let blind = SqlSource::new(&dsn, "select id, updated from dagpane_watch").unwrap();
    let watching = SqlSource::new(&dsn, "select id, updated from dagpane_watch")
        .unwrap()
        .watching("updated");

    let blind_before = blind.version().unwrap();
    let watching_before = watching.version().unwrap();

    // An UPDATE: the row count does not move.
    let mut client = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    client
        .execute("update dagpane_watch set updated = 99 where id = 1", &[])
        .unwrap();

    // The documented hole, asserted rather than described — this is what `watching` is for.
    assert_eq!(
        blind_before,
        blind.version().unwrap(),
        "a row count alone should NOT notice an update; if this now fails the docs are wrong"
    );
    assert_ne!(
        watching_before,
        watching.version().unwrap(),
        "a watched column did not notice an update"
    );
}

/// What the guides say of an update that commits after one with a later time: asserted, because
/// more updates as late as it do not show it.
#[test]
fn an_update_behind_the_greatest_watched_value_waits_for_a_change_that_moves_it_or_the_count() {
    let Some(dsn) = dsn() else { return };
    let mut client = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    client
        .batch_execute(
            "drop table if exists dagpane_late;
             create table dagpane_late (id int4, amount int4, updated int4);
             insert into dagpane_late values (1, 1, 100), (2, 1, 10), (3, 1, 10)",
        )
        .unwrap();
    let source = SqlSource::new(&dsn, "select id, amount, updated from dagpane_late")
        .unwrap()
        .watching("updated");
    let mut version = source.version().unwrap();
    for (change, seen) in [
        (
            "update dagpane_late set amount = 2, updated = 50 where id = 2",
            false,
        ),
        (
            "update dagpane_late set amount = 2, updated = 60 where id = 3",
            false,
        ),
        (
            "update dagpane_late set amount = 3, updated = 100 where id = 3",
            false,
        ),
        (
            "update dagpane_late set amount = 4, updated = 101 where id = 3",
            true,
        ),
        ("insert into dagpane_late values (4, 1, 20)", true),
        ("delete from dagpane_late where id = 3", true),
        // As late as the first, and seen: this row alone held the greatest value, which is gone.
        (
            "update dagpane_late set amount = 5, updated = 50 where id = 1",
            true,
        ),
    ] {
        client.batch_execute(change).unwrap();
        let now = source.version().unwrap();
        assert_eq!(now != version, seen, "{change}");
        version = now;
    }
    client.batch_execute("drop table dagpane_late").unwrap();
}

#[test]
fn a_statement_that_is_not_one_read_is_refused_before_a_connection_is_opened() {
    // No DSN needed and none used: the guard runs at construction, so a manifest with a typo
    // fails `dagpane check` rather than at the first refresh against a live database.
    for bad in [
        "delete from sales",
        "update sales set amount = 0",
        "select 1; drop table sales",
        "",
    ] {
        let err = SqlSource::new("postgres://nobody@127.0.0.1:1/none", bad).unwrap_err();
        assert!(
            matches!(err, SourceError::Misconfigured { .. }),
            "{bad}: {err:?}"
        );
        assert!(!err.is_retryable(), "{bad}");
    }
}

#[test]
fn a_database_that_is_not_there_is_unreachable_and_never_quotes_the_password() {
    let source =
        SqlSource::new("postgres://app:hunter2@127.0.0.1:1/none", "select 1 as n").unwrap();

    let err = source.load(builder()).unwrap_err();
    assert!(matches!(err, SourceError::Unreachable { .. }), "{err:?}");
    assert!(err.is_retryable());
    assert!(!err.to_string().contains("hunter2"), "{err}");
    assert!(err.to_string().contains("127.0.0.1:1/none"), "{err}");
}

#[test]
fn a_query_past_its_timeout_is_stopped_by_the_database_and_can_be_tried_again() {
    let Some(dsn) = dsn() else { return };
    let source = SqlSource::new(&dsn, "select pg_sleep(60)::text as slept, 1 as n")
        .unwrap()
        .with_timeout(Duration::from_secs(1));

    let started = Instant::now();
    for err in [
        source.load(builder()).unwrap_err(),
        source.version().unwrap_err(),
    ] {
        assert!(matches!(err, SourceError::Unreachable { .. }), "{err:?}");
        assert!(err.is_retryable());
        assert!(err.to_string().contains("after 1 s"), "{err}");
        assert!(err.to_string().contains("`timeout_secs`"), "{err}");
    }
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[test]
fn a_query_somebody_cancelled_is_not_blamed_on_the_timeout() {
    let Some(dsn) = dsn() else { return };
    // The same SQLSTATE as a timeout, from a query that cancels itself at once.
    let err = SqlSource::new(
        &dsn,
        "select pg_cancel_backend(pg_backend_pid()) as c, pg_sleep(20)::text as slept",
    )
    .unwrap()
    .load(builder())
    .unwrap_err();
    assert!(matches!(err, SourceError::Unreachable { .. }), "{err:?}");
    assert!(!err.to_string().contains("timeout_secs"), "{err}");
}

#[test]
fn a_query_that_writes_is_refused_by_the_database_and_changes_nothing() {
    let Some(dsn) = dsn() else { return };
    seed(&dsn, "dagpane_writes");
    let mut client = postgres::Client::connect(&dsn, postgres::NoTls).unwrap();
    client
        .batch_execute(
            "create or replace function dagpane_bump() returns int language sql as
             'update dagpane_writes set updated = updated + 1; select 1'",
        )
        .unwrap();

    // Neither is caught by the typo guard: both begin with a word a read begins with.
    let deletes = SqlSource::new(
        &dsn,
        "with gone as (delete from dagpane_writes returning id) select id from gone",
    )
    .unwrap();
    let bumps = SqlSource::new(&dsn, "select dagpane_bump() as n").unwrap();
    for err in [
        deletes.load(builder()).unwrap_err(),
        bumps.load(builder()).unwrap_err(),
        bumps.version().unwrap_err(),
    ] {
        assert!(matches!(err, SourceError::Misconfigured { .. }), "{err:?}");
        assert!(!err.is_retryable());
        assert!(err.to_string().contains("only reads"), "{err}");
    }

    let row = client
        .query_one(
            "select count(*)::int8, sum(updated)::int8 from dagpane_writes",
            &[],
        )
        .unwrap();
    assert_eq!((row.get::<_, i64>(0), row.get::<_, i64>(1)), (3, 6));
}

#[test]
fn a_read_past_max_rows_stops_there_and_one_at_it_does_not() {
    let Some(dsn) = dsn() else { return };
    let rows = |n: u64, max: u64| {
        SqlSource::new(
            &dsn,
            format!("select g as id, repeat('x', 100) as pad from generate_series(1, {n}) g"),
        )
        .unwrap()
        .with_max_rows(max)
        .load(builder())
    };
    assert_eq!(rows(1000, 1000).unwrap().rows(), 1000);

    // Two gigabytes of rows, were they read before being counted.
    let started = Instant::now();
    let err = rows(20_000_000, 1000).unwrap_err();
    assert!(matches!(err, SourceError::Unreadable { .. }), "{err:?}");
    assert!(
        err.to_string().contains("more than 1000 rows") && err.to_string().contains("`max_rows`"),
        "{err}"
    );
    assert!(started.elapsed() < Duration::from_secs(25));
}

/// Nothing here fills one, so asking again never helps, whatever the driver calls it.
#[test]
fn a_query_with_a_parameter_is_refused_as_a_mistake_and_not_as_an_outage() {
    let Some(dsn) = dsn() else { return };
    let source = SqlSource::new(&dsn, "select 1 as n where 1 = $1").unwrap();
    for err in [
        source.schema().unwrap_err(),
        source.load(builder()).unwrap_err(),
        source.version().unwrap_err(),
    ] {
        assert!(matches!(err, SourceError::Misconfigured { .. }), "{err:?}");
        assert!(err.to_string().contains("`$1`"), "{err}");
    }
}

#[test]
fn a_mistake_in_the_query_is_said_in_the_databases_words() {
    let Some(dsn) = dsn() else { return };
    let source = SqlSource::new(&dsn, "select regoin from pg_catalog.pg_class").unwrap();
    for err in [
        source.schema().unwrap_err(),
        source.load(builder()).unwrap_err(),
        source.version().unwrap_err(),
    ] {
        assert!(matches!(err, SourceError::Unreadable { .. }), "{err:?}");
        assert!(err.to_string().contains("regoin"), "{err}");
        assert!(err.to_string().contains("42703"), "{err}");
    }
}

#[test]
fn a_ca_file_nothing_would_read_is_refused() {
    let err = SqlSource::new("postgres://app:hunter2@db.internal/sales", "select 1 as n")
        .unwrap()
        .with_ca_file("rds-ca.pem")
        .unwrap_err();
    assert!(matches!(err, SourceError::Misconfigured { .. }), "{err:?}");
    assert!(
        err.to_string().contains("`ca_file`") && err.to_string().contains("`sslmode=require`"),
        "{err}"
    );
    assert!(!err.to_string().contains("hunter2"), "{err}");
}

#[test]
fn a_server_that_accepts_and_says_nothing_is_given_up_on() {
    // What a load balancer with nothing behind it does. The connection is made, so a limit on
    // making one never fires.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let started = Instant::now();
    let err = SqlSource::new(
        format!("host=127.0.0.1 port={port} user=app connect_timeout=1"),
        "select 1 as n",
    )
    .unwrap()
    .load(builder())
    .unwrap_err();
    assert!(matches!(err, SourceError::Unreachable { .. }), "{err:?}");
    assert!(err.to_string().contains("within 1 s"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(8));
}

#[test]
fn a_database_that_goes_quiet_after_connecting_is_given_up_on() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let served = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut startup = [0; 1024];
        assert!(socket.read(&mut startup).unwrap() > 0);
        // AuthenticationOk, then ReadyForQuery — and not a word to any query after it.
        socket
            .write_all(&[b'R', 0, 0, 0, 8, 0, 0, 0, 0, b'Z', 0, 0, 0, 5, b'I'])
            .unwrap();
        let _ = socket.read_to_end(&mut Vec::new());
    });
    let started = Instant::now();
    let err = SqlSource::new(
        format!("host=127.0.0.1 port={port} user=app"),
        "select 1 as n",
    )
    .unwrap()
    .with_timeout(Duration::from_millis(100))
    .load(builder())
    .unwrap_err();
    assert!(matches!(err, SourceError::Unreachable { .. }), "{err:?}");
    assert!(err.to_string().contains("said nothing"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(20));
    served.join().unwrap();
}

/// The managed kind of database, and the file of the authority that signed its certificate; or
/// `None`, said out loud. One variable without the other is a mistake, never a skip.
fn managed() -> Option<(String, String)> {
    let set = |var| {
        std::env::var(var)
            .ok()
            .filter(|value| !value.trim().is_empty())
    };
    match (set("DAGPANE_TEST_PG_TLS_URL"), set("DAGPANE_TEST_PG_CA")) {
        (Some(url), Some(ca)) => Some((url, ca)),
        (None, None) => {
            eprintln!(
                "SKIPPED: set DAGPANE_TEST_PG_TLS_URL and DAGPANE_TEST_PG_CA to run the sql \
                 source's tests against a database that takes only encrypted connections"
            );
            None
        }
        _ => panic!("DAGPANE_TEST_PG_TLS_URL and DAGPANE_TEST_PG_CA are set together or not"),
    }
}

/// The query that asks the database whether this very connection is encrypted.
const ENCRYPTED: &str = "select ssl from pg_stat_ssl where pid = pg_backend_pid()";

#[test]
fn a_managed_database_is_read_over_an_encrypted_and_verified_connection() {
    let Some((url, ca)) = managed() else { return };
    for options in [
        "sslmode=require",
        "sslmode=verify-ca",
        "sslmode=verify-full",
        // The password exchange bound to the certificate, and refused if it could not be.
        "sslmode=require&channel_binding=require",
        "sslmode=require&channel_binding=disable",
    ] {
        let source = SqlSource::new(format!("{url}?{options}"), ENCRYPTED)
            .unwrap()
            .with_ca_file(&ca)
            .unwrap();
        let frame = source
            .load(builder())
            .unwrap_or_else(|e| panic!("{options}: {e}"));
        assert_eq!(frame.value_at(0, 0).as_bool(), Some(true), "{options}");
        source.schema().unwrap();
        source.version().unwrap();
    }
}

#[test]
fn a_managed_database_without_its_ca_file_says_to_name_one() {
    let Some((url, _)) = managed() else { return };
    let err = SqlSource::new(format!("{url}?sslmode=require"), ENCRYPTED)
        .unwrap()
        .load(builder())
        .unwrap_err();
    assert!(matches!(err, SourceError::Misconfigured { .. }), "{err:?}");
    assert!(err.to_string().contains("`ca_file = \"…\"`"), "{err}");
}

#[test]
fn a_managed_database_by_another_name_is_refused() {
    let Some((url, ca)) = managed() else { return };
    let elsewhere = url.replace("localhost", "127.0.0.1");
    assert_ne!(url, elsewhere, "the URL names `localhost`");
    let err = SqlSource::new(format!("{elsewhere}?sslmode=verify-ca"), ENCRYPTED)
        .unwrap()
        .with_ca_file(&ca)
        .unwrap()
        .load(builder())
        .unwrap_err();
    assert!(matches!(err, SourceError::Misconfigured { .. }), "{err:?}");
    assert!(err.to_string().contains("another host"), "{err}");
}

#[test]
fn a_managed_database_refuses_plaintext_and_the_message_says_what_to_add() {
    let Some((url, _)) = managed() else { return };
    // No mode, and the two that mean plaintext here.
    for options in ["", "?sslmode=disable", "?sslmode=prefer"] {
        let err = SqlSource::new(format!("{url}{options}"), ENCRYPTED)
            .unwrap()
            .load(builder())
            .unwrap_err();
        assert!(matches!(err, SourceError::Unreachable { .. }), "{err:?}");
        assert!(err.to_string().contains("`sslmode=require`"), "{err}");
    }
}
