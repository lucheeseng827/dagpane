//! A read-only query of a Postgres, MySQL or MariaDB database. **Behind the `sql` feature; off by
//! default.**
//!
//! A whole-result `SELECT` and nothing else. No pushdown and no incremental read: the engine's
//! contract with a value is *produce it, digest it, compare the digest*, and a source that
//! produced half a table would be producing a different value each time it was asked. The row cap
//! this runtime is honest about — roughly a hundred thousand — is the reason aggregating
//! upstream is the advice rather than a limitation to work around, and the query is where a
//! person does that.
//!
//! # What a read costs the database, and what bounds it
//!
//! ```text
//!   connect ──> begin read only ──> set local statement_timeout ──> the query ──> commit
//!   └ 10 s a host ┘                                                 └ timeout_secs ┘
//! ```
//!
//! One connection a read, closed after it. The transaction is `READ ONLY`, so a query that writes
//! — a `with x as (insert …)`, a function that updates — is refused by the database whatever the
//! role may do. The database stops the query at the timeout, so a dashboard cannot leave one
//! running that nobody is waiting for; and because a server that has gone quiet stops nothing,
//! this side stops waiting shortly after.
//!
//! # Encrypted, when the connection string says so
//!
//! `sslmode=require`, `verify-ca` and `verify-full` are one thing here: an encrypted connection
//! whose certificate is verified (the `tls` module says why there is no weaker kind). Without one
//! of them the connection is plaintext, which a managed Postgres refuses — with a message this
//! source adds the fix to.
//!
//! # Which database
//!
//! The connection string says: `mysql://` and `mariadb://` are read by the `mysql` module, and
//! everything else by the Postgres driver. What is bounded, refused and verified is the same for
//! both, and so is what a version is made of.

mod dsn;
mod mysql;
mod pg_types;
mod tls;

use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dagpane_core::frame::{ColumnHint, Frame, FrameBuilder};
use dagpane_core::ColumnType;
use futures_util::TryStreamExt;
use tokio::task::JoinHandle;
use tokio_postgres::error::SqlState;
use tokio_postgres::tls::{MakeTlsConnect, TlsConnect};
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, Config, NoTls, Socket, Statement};

use crate::error::SourceError;
use crate::version::{Version, VersionPart};
use crate::Source;
use pg_types::Reads;

/// How long the database may work on one statement unless told otherwise.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long one host may take to give a connection — the socket, the TLS handshake and the
/// password together — unless the connection string has a `connect_timeout`.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long past the timeout to wait for a database that should have stopped the statement and
/// has said nothing: a server that is gone, or a network that dropped the connection silently.
const SILENCE: Duration = Duration::from_secs(5);

/// How long to spend ending a connection properly. A server that does not see one end logs it.
const GOODBYE: Duration = Duration::from_secs(1);

/// A read-only query against a Postgres, MySQL or MariaDB database.
///
/// The connection string is **never** printed: [`Source::describe`] renders the host, port
/// and database from it and nothing else, because a DSN carries a password and every error
/// this type produces ends up somewhere a person can read. `Debug` prints what `describe` does.
#[derive(Clone, Debug)]
pub struct SqlSource {
    at: At,
    query: String,
    /// A column whose maximum is watched by [`Source::version`], if the operator named one.
    watch: Option<String>,
    /// Authorities an encrypted connection trusts beside the public ones.
    ca_file: Option<PathBuf>,
    /// How long the database may work on one statement.
    timeout: Duration,
    /// The most rows a read may bring, when there is a most.
    max_rows: Option<u64>,
}

/// Where the connection string is.
#[derive(Clone)]
enum At {
    /// Here, as the manifest gives it.
    Given(String),
    /// In this environment variable, read at each connection.
    Env(String),
}

impl fmt::Debug for At {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.shown())
    }
}

impl At {
    /// The database it names, without its password; the variable's name when there is nothing
    /// readable in it to show.
    fn shown(&self) -> String {
        match self {
            At::Given(dsn) => describe(dsn).unwrap_or_else(|| "a database".into()),
            At::Env(var) => std::env::var(var)
                .ok()
                .and_then(|dsn| describe(&dsn))
                .unwrap_or_else(|| format!("the database `{var}` names")),
        }
    }
}

/// The database a connection string names, or `None` when that cannot be told from its password.
fn describe(text: &str) -> Option<String> {
    match mysql::is_ours(text) {
        true => mysql::describe(text),
        false => dsn::describe(text),
    }
}

/// A connection string that parsed, for the database it is for.
enum Dsn {
    Postgres(dsn::Dsn),
    MySql(mysql::Dsn),
}

impl SqlSource {
    /// A query against the database this connection string names: `postgres://…`,
    /// `host=… dbname=…`, `mysql://…` or `mariadb://…`.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a connection string that does not parse, and for a
    /// statement that is not a single read. See [`is_read_only`] for exactly what that check does
    /// and — more importantly — what it does not.
    pub fn new(dsn: impl Into<String>, query: impl Into<String>) -> Result<SqlSource, SourceError> {
        let source = SqlSource::reading(At::Given(dsn.into()), query.into())?;
        source.connection()?;
        Ok(source)
    }

    /// A query against the database whose connection string is in the environment variable `var`,
    /// read at each connection: a manifest that names a variable holds nothing to keep secret.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] for a name no environment variable has, and for a statement
    /// that is not a single read. What the variable holds is looked at when it is used.
    pub fn from_env(
        var: impl Into<String>,
        query: impl Into<String>,
    ) -> Result<SqlSource, SourceError> {
        let var = var.into();
        let valid = !var.is_empty()
            && !var.starts_with(|c: char| c.is_ascii_digit())
            && var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            // Not repeated: a connection string put here by mistake is not a variable's name.
            return Err(SourceError::Misconfigured {
                source: "a database".to_string(),
                reason: "`dsn_env` is not an environment variable name (letters, digits and `_`, \
                         not starting with a digit); it names the variable that holds the \
                         connection string, and `dsn` is where the string itself goes"
                    .to_string(),
            });
        }
        SqlSource::reading(At::Env(var), query.into())
    }

    fn reading(at: At, raw: String) -> Result<SqlSource, SourceError> {
        if !is_read_only(&raw) {
            return Err(SourceError::Misconfigured {
                source: at.shown(),
                reason: "a source's query is one `select` (or `with`, `table` or `values`), and \
                         carries no `;` — this is a guard against a typo, never against a \
                         hostile manifest"
                    .to_string(),
            });
        }
        // Stored WITHOUT the trailing `;` the check above tolerates. Every other method wraps
        // this string in a subquery — `select count(*) from (<query>) as _dagpane_src` — and a
        // semicolon in the middle of one is a syntax error, so keeping it made a source that
        // validated cleanly and then failed on every read with a bare "db error".
        let query = query_without_terminator(&raw).to_string();
        Ok(SqlSource {
            at,
            query,
            watch: None,
            ca_file: None,
            timeout: DEFAULT_TIMEOUT,
            max_rows: None,
        })
    }

    /// Watch this column's maximum in [`Source::version`], alongside the row count.
    ///
    /// **Name one.** Without it the version is the row count alone, and a row count is
    /// unchanged by every `UPDATE` — which is the stale-but-equal case [`Version`] warns
    /// about, and the common one for a table of orders whose statuses change. An
    /// `updated_at` or a monotonic id closes it.
    pub fn watching(mut self, column: impl Into<String>) -> SqlSource {
        self.watch = Some(column.into());
        self
    }

    /// Trust the authorities in this PEM file, beside the public ones, for an encrypted
    /// connection: a managed Postgres's certificate is signed by its provider's own. Read at each
    /// connection.
    ///
    /// # Errors
    ///
    /// [`SourceError::Misconfigured`] when the connection string is at hand and asks for no
    /// encryption, so the file would be read by nothing. One that is in an environment variable
    /// is held to the same when it is used.
    pub fn with_ca_file(mut self, path: impl Into<PathBuf>) -> Result<SqlSource, SourceError> {
        self.ca_file = Some(path.into());
        if matches!(self.at, At::Given(_)) {
            self.connection()?;
        }
        Ok(self)
    }

    /// Let the database work on one statement for this long instead of [`DEFAULT_TIMEOUT`].
    pub fn with_timeout(mut self, timeout: Duration) -> SqlSource {
        self.timeout = timeout;
        self
    }

    /// Refuse a read of more than `max_rows` rows, stopping at the first row past them rather
    /// than holding them all to count them.
    pub fn with_max_rows(mut self, max_rows: u64) -> SqlSource {
        self.max_rows = Some(max_rows);
        self
    }

    /// The query, as given.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// The connection string as it is now, parsed and held to what this source needs of it.
    fn connection(&self) -> Result<Dsn, SourceError> {
        let (text, whose) = match &self.at {
            At::Given(dsn) => (dsn.clone(), "its connection string".to_string()),
            At::Env(var) => match std::env::var(var) {
                Ok(dsn) if !dsn.trim().is_empty() => {
                    (dsn, format!("the connection string in `{var}`"))
                }
                // Not retryable: a variable does not set itself between two refreshes.
                _ => {
                    return Err(self.misconfigured(format!(
                        "`dsn_env` names the environment variable `{var}`, and it is not set (or \
                         is empty) in this process"
                    )))
                }
            },
        };
        let (dsn, tls, encrypted) = match mysql::is_ours(&text) {
            true => mysql::parse(&text).map(|d| (d.tls, "ssl-mode=REQUIRED", Dsn::MySql(d))),
            false => dsn::parse(&text).map(|d| (d.tls, "sslmode=require", Dsn::Postgres(d))),
        }
        .map(|(tls, encrypted, dsn)| (dsn, tls, encrypted))
        .map_err(|why| self.misconfigured(format!("{whose} cannot be used: {why}")))?;
        if self.ca_file.is_some() && !tls {
            return Err(self.misconfigured(format!(
                "`ca_file` names who an encrypted connection trusts, and {whose} asks for a \
                 plaintext one; add `{encrypted}` to it, or leave `ca_file` out"
            )));
        }
        Ok(dsn)
    }

    /// What an encrypted connection is made with, when one is asked for.
    fn tls(&self, asked: bool, speaks: Option<&[u8]>) -> Result<Option<tls::Tls>, SourceError> {
        asked
            .then(|| tls::Tls::trusting(self.ca_file.as_deref(), speaks))
            .transpose()
            .map_err(|reason| self.misconfigured(reason))
    }

    /// Run `work` over a connection of its own, inside a read-only transaction.
    fn read<T>(
        &self,
        dsn: dsn::Dsn,
        work: impl AsyncFnOnce(&Client) -> Result<T, SourceError>,
    ) -> Result<T, SourceError> {
        // What libpq sends. A server asked to start encrypted (`sslnegotiation=direct`) requires
        // it, and every other ignores it.
        let tls = self.tls(dsn.tls, Some(b"postgresql"))?;
        self.on_a_runtime(async {
            let (client, connection) = self.open(dsn.config, tls).await?;
            let done = match self.begin(&client).await {
                Ok(()) => work(&client).await,
                Err(e) => Err(e),
            };
            close(client, connection).await;
            done
        })
    }

    fn on_a_runtime<T>(
        &self,
        work: impl Future<Output = Result<T, SourceError>>,
    ) -> Result<T, SourceError> {
        // A runtime a read, on this thread and gone with it: the driver needs one, and nothing
        // above this crate has to know.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| self.unreachable(e.to_string()))?;
        let done = runtime.block_on(work);
        // Not dropped, which would wait for a name lookup that has no timeout of its own.
        runtime.shutdown_background();
        done
    }

    /// Connect, in bounded time.
    async fn open(
        &self,
        mut config: Config,
        tls: Option<tls::Tls>,
    ) -> Result<(Client, JoinHandle<()>), SourceError> {
        let encrypted = tls.is_some();
        let each = *config.get_connect_timeout().unwrap_or(&CONNECT_TIMEOUT);
        // The driver's own limit is on the socket alone. A server that accepts one and says
        // nothing — a load balancer with nothing behind it — is held by the limit around it all.
        config.connect_timeout(each);
        let hosts = config.get_hosts().len().max(config.get_hostaddrs().len());
        let limit = each.saturating_mul(u32::try_from(hosts).unwrap_or(u32::MAX));
        let dialled = tokio::time::timeout(limit, async {
            match tls {
                Some(tls) => dial(&config, tls).await,
                None => dial(&config, NoTls).await,
            }
        });
        match dialled.await {
            Ok(Ok(open)) => Ok(open),
            Ok(Err(e)) => Err(self.not_connected(&e, encrypted)),
            Err(_) => Err(self.unreachable(format!("no connection within {}", secs(limit)))),
        }
    }

    /// Why a connection was not made.
    fn not_connected(&self, error: &tokio_postgres::Error, encrypted: bool) -> SourceError {
        if let Some(refused) = tls::refused(error, self.ca_file.as_ref()) {
            return match refused.retryable {
                true => self.unreachable(refused.reason),
                false => self.misconfigured(refused.reason),
            };
        }
        let mut reason = said(error);
        // What a server that takes only encrypted connections answers a plaintext one with, and
        // also what it answers a host or a user it does not know: so the fix is offered, not
        // asserted.
        if !encrypted && error.code() == Some(&SqlState::INVALID_AUTHORIZATION_SPECIFICATION) {
            reason.push_str(
                "; this connection was not encrypted, and a managed Postgres takes no other: add \
                 `sslmode=require` to the connection string",
            );
        }
        self.unreachable(reason)
    }

    /// Start the transaction every statement of this read runs in.
    async fn begin(&self, client: &Client) -> Result<(), SourceError> {
        // In one message, so one round trip. `set local` rather than a connection option: a
        // connection pooler hands the same server connection to somebody else afterwards, and
        // most refuse the option.
        let begin = format!(
            "begin read only; set local statement_timeout = {}",
            // Zero is "no limit" to the database, which nobody asks for by asking for less than
            // a millisecond.
            self.timeout.as_millis().max(1)
        );
        self.answered(client.batch_execute(&begin)).await
    }

    /// `query`, ready to run. The database plans it and says what columns it returns, and runs
    /// none of it.
    async fn prepared(&self, client: &Client, query: &str) -> Result<Statement, SourceError> {
        let statement = self.answered(client.prepare(query)).await?;
        if !statement.params().is_empty() {
            return Err(self.misconfigured(
                "the query has a parameter, `$1`, and nothing gives it a value; write the value \
                 in the query"
                    .to_string(),
            ));
        }
        Ok(statement)
    }

    /// The columns a statement returns, as this runtime has them.
    fn columns(&self, statement: &Statement) -> Result<Vec<(String, Reads)>, SourceError> {
        statement
            .columns()
            .iter()
            .map(|c| match Reads::of(c) {
                Some(reads) => Ok((c.name().to_string(), reads)),
                None => Err(self.unreadable(pg_types::unmapped(c.name(), c.type_()))),
            })
            .collect()
    }

    /// One answer from the database, in the time a statement has.
    async fn answered<T>(
        &self,
        answer: impl Future<Output = Result<T, tokio_postgres::Error>>,
    ) -> Result<T, SourceError> {
        self.answered_since(Instant::now(), answer).await
    }

    /// [`SqlSource::answered`], for a part of an answer to a statement sent at `sent`.
    async fn answered_since<T>(
        &self,
        sent: Instant,
        answer: impl Future<Output = Result<T, tokio_postgres::Error>>,
    ) -> Result<T, SourceError> {
        let limit = self.timeout.saturating_add(SILENCE);
        match tokio::time::timeout(limit, answer).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(e)) => Err(self.failed(&e, sent.elapsed())),
            Err(_) => Err(self.gone_quiet()),
        }
    }

    // What both databases' answers come to, in one set of words.

    fn gone_quiet(&self) -> SourceError {
        self.unreachable(format!(
            "the database said nothing for {}, and should have stopped the query after {}",
            secs(self.timeout.saturating_add(SILENCE)),
            secs(self.timeout)
        ))
    }

    fn took_too_long(&self) -> SourceError {
        self.unreachable(format!(
            "the database stopped the query after {}, the source's `timeout_secs`; make the \
             query cheaper, or raise `timeout_secs`",
            secs(self.timeout)
        ))
    }

    fn writes(&self, said: &str) -> SourceError {
        self.misconfigured(format!(
            "the query writes, and a source only reads: it runs in a read-only transaction \
             ({said})"
        ))
    }

    /// Whether the row that is the `read`th may still be one of them.
    fn within(&self, read: u64) -> Result<(), SourceError> {
        match self.max_rows {
            Some(max) if read > max => Err(self.unreadable(format!(
                "the query returns more than {max} rows, the source's `max_rows`; aggregate or \
                 narrow it in the query, or raise `max_rows`"
            ))),
            _ => Ok(()),
        }
    }

    /// Why a statement failed, `taken` after it was sent.
    fn failed(&self, error: &tokio_postgres::Error, taken: Duration) -> SourceError {
        let Some(code) = error.code() else {
            // Not the database's answer but the lack of one: the connection broke.
            return self.unreachable(said(error));
        };
        match code.code() {
            // The same code whether it was the timeout or somebody cancelling the query by hand,
            // and the message is in the server's own language. The clock tells them apart.
            "57014" if taken >= self.timeout => self.took_too_long(),
            "25006" => self.writes(&said(error)),
            // The connection (08), a conflict with other work (40), a server out of something
            // (53), one being stopped or a query cancelled (57), a fault of the machine's (58),
            // and a lock somebody holds: all of them pass.
            code if matches!(code.get(..2), Some("08" | "40" | "53" | "57" | "58"))
                || code == "55P03" =>
            {
                self.unreachable(said(error))
            }
            _ => self.unreadable(said(error)),
        }
    }

    fn unreachable(&self, reason: String) -> SourceError {
        SourceError::Unreachable {
            source: self.describe(),
            reason,
        }
    }

    fn unreadable(&self, reason: String) -> SourceError {
        SourceError::Unreadable {
            source: self.describe(),
            reason,
        }
    }

    fn misconfigured(&self, reason: String) -> SourceError {
        SourceError::Misconfigured {
            source: self.describe(),
            reason,
        }
    }
}

/// Connect, and leave the driver's side of the connection running beside the client.
async fn dial<T>(config: &Config, tls: T) -> Result<(Client, JoinHandle<()>), tokio_postgres::Error>
where
    T: MakeTlsConnect<Socket>,
    T::Stream: Send + 'static,
    <T::TlsConnect as TlsConnect<Socket>>::Future: Send,
{
    let (client, connection) = config.connect(tls).await?;
    // Its error is the client's too, which is where it is reported.
    let running = tokio::spawn(async move {
        let _ = connection.await;
    });
    Ok((client, running))
}

/// End the transaction and the connection the way a client should. A pooler gives the server's
/// side of it to somebody else, and drops one left in a transaction; a server logs every one that
/// simply vanishes. Neither is worth waiting for: what was read is read.
async fn close(client: Client, connection: JoinHandle<()>) {
    let _ = tokio::time::timeout(GOODBYE, async {
        let _ = client.batch_execute("commit").await;
        drop(client);
        let _ = connection.await;
    })
    .await;
}

/// What the driver or the database said, in one line: the database's own message, its code and
/// its hint, or the chain of what went wrong below it. The driver's `Display` is "db error".
fn said(error: &tokio_postgres::Error) -> String {
    let mut out = match error.as_db_error() {
        Some(db) => {
            let hint = db.hint().map(|h| format!("; {h}")).unwrap_or_default();
            format!("{} (SQLSTATE {}){hint}", db.message(), db.code().code())
        }
        None => error.to_string(),
    };
    if error.as_db_error().is_none() {
        let mut cause = std::error::Error::source(error);
        while let Some(e) = cause {
            out.push_str(": ");
            out.push_str(&e.to_string());
            cause = e.source();
        }
    }
    crate::text::capped(&out, crate::text::SHOWN_MESSAGE).into_owned()
}

/// `30 s`, or `1.5 s`.
fn secs(d: Duration) -> String {
    format!("{} s", d.as_secs_f64())
}

impl Source for SqlSource {
    fn describe(&self) -> String {
        format!("query on {}", self.at.shown())
    }

    fn schema(&self) -> Result<Vec<(String, ColumnType)>, SourceError> {
        // Preparing asks the server for the result's column types without running the query,
        // which is the one place in this crate where `schema` is genuinely cheaper than
        // `load` — so it is used rather than reading a row and looking at it.
        let dsn = match self.connection()? {
            Dsn::Postgres(dsn) => dsn,
            Dsn::MySql(dsn) => return self.mysql_schema(dsn),
        };
        let columns = self.read(dsn, async |client| {
            self.columns(&self.prepared(client, &self.query).await?)
        })?;
        Ok(columns
            .into_iter()
            .map(|(name, reads)| (name, reads.column_type()))
            .collect())
    }

    /// Rows go into the builder as they arrive, so what is held is the frame and one row, and a
    /// result past `max_rows` is stopped at the row that passes it.
    fn load(&self, mut into: Box<dyn FrameBuilder>) -> Result<Arc<dyn Frame>, SourceError> {
        let dsn = match self.connection()? {
            Dsn::Postgres(dsn) => dsn,
            Dsn::MySql(dsn) => return self.mysql_load(dsn, into),
        };
        self.read(dsn, async move |client| {
            // The columns come from the prepared statement and not from the first row, so an
            // empty answer still builds a frame with the right schema rather than a zero-column
            // one — which is what makes an empty table render as an empty table and not as an
            // error.
            let statement = self.prepared(client, &self.query).await?;
            let plan: Vec<(usize, String, Reads)> = self
                .columns(&statement)?
                .into_iter()
                .map(|(name, reads)| {
                    // No hint: neither the rows nor what is in them is known until the last has
                    // arrived.
                    let hint = ColumnHint::default();
                    let col = into.begin_column(&name, reads.column_type(), hint);
                    (col, name, reads)
                })
                .collect();

            let sent = Instant::now();
            let no_parameters = std::iter::empty::<&(dyn ToSql + Sync)>();
            let rows = self
                .answered(client.query_raw(&statement, no_parameters))
                .await?;
            let mut rows = std::pin::pin!(rows);
            let mut read = 0u64;
            let mut scratch = String::new();
            while let Some(row) = self.answered_since(sent, rows.try_next()).await? {
                read += 1;
                self.within(read)?;
                for (i, (col, name, reads)) in plan.iter().enumerate() {
                    reads
                        .push(into.as_mut(), *col, &row, i, &mut scratch)
                        .map_err(|why| self.unreadable(format!("column {name:?} {why}")))?;
                }
            }
            Ok(into.finish())
        })
    }

    /// The row count, and the maximum of a watched column if one was named.
    ///
    /// Both come from one query wrapped around the source's own, so the version is of
    /// *exactly* what the source would load — not of a table the query happens to mention.
    /// A query with a `limit`, a join or a `where` is versioned by what it returns.
    fn version(&self) -> Result<Version, SourceError> {
        let dsn = match self.connection()? {
            Dsn::Postgres(dsn) => dsn,
            Dsn::MySql(dsn) => return self.mysql_version(dsn),
        };
        let probe = match &self.watch {
            Some(column) => format!(
                "select count(*)::int8, max({})::text from ({}\n) as _dagpane_src",
                quote_ident(column),
                self.query
            ),
            None => format!(
                "select count(*)::int8, null::text from ({}\n) as _dagpane_src",
                self.query
            ),
        };
        let row = self.read(dsn, async |client| {
            let statement = self.prepared(client, &probe).await?;
            self.answered(client.query_one(&statement, &[])).await
        })?;
        let count: i64 = row.get(0);
        let watermark: Option<String> = row.get(1);

        Ok(Version::of(
            b's',
            &[
                VersionPart::Num(count.max(0) as u64),
                watermark
                    .as_deref()
                    .map_or(VersionPart::Absent, VersionPart::Text),
            ],
        ))
    }
}

/// The whole numbers a float holds every one of: up to 2^53. Past it, one float is several of them.
const FLOAT_IS_EXACT_TO: f64 = 9_007_199_254_740_992.0;

/// A decimal a database wrote out, as the float nearest to it, or why not.
///
/// The nearest, because an average has more digits than any float and is right to the fifteenth.
/// But an amount so large that the float is off by a whole unit is a wrong total that looks like a
/// right one, and it is refused; `as_float` and `as_text` are what to write to have it anyway.
fn float_of(text: &str, as_float: &str, as_text: &str) -> Result<f64, String> {
    let float: f64 = text.parse().map_err(|_| {
        format!(
            "holds {}, which is not a number",
            crate::text::capped(text, 40)
        )
    })?;
    // `Infinity` is a value a database has; digits that come to it are a number no float reaches.
    if float.is_infinite() && text.contains(|c: char| c.is_ascii_digit()) {
        return Err(format!(
            "holds {}, which is larger than any float; select it as `{as_text}`",
            crate::text::capped(text, 40)
        ));
    }
    if float.is_finite() && float.abs() >= FLOAT_IS_EXACT_TO {
        return Err(format!(
            "holds {}, which a float is not exact to the unit for; select it as `{as_float}` to \
             have it rounded, or as `{as_text}` for every digit",
            crate::text::capped(text, 40)
        ));
    }
    Ok(float)
}

/// One statement with at most one trailing `;` removed, and the surrounding space with it.
///
/// `trim_end_matches(';')` would take several, which would let `select 1;;;` through as one
/// statement. One terminator is a habit; a run of them is the typo this is guarding against.
fn query_without_terminator(query: &str) -> &str {
    let trimmed = query.trim();
    trimmed.strip_suffix(';').unwrap_or(trimmed).trim_end()
}

/// Is this one read-only statement?
///
/// **What this is.** A guard against a typo — a manifest that says `delete from` where it
/// meant `select from`, or two statements where one was intended.
///
/// **What this is not, and the distinction matters.** It is *not* a security boundary. A
/// `select` can call a volatile function that writes; a comment can hide a keyword from a
/// prefix check; and anyone who can edit the manifest could just as easily change the DSN.
/// A read-only transaction refuses the writes (every read runs in one), and the boundary that
/// holds for everything else — which tables, what a function may do — is the **database role**:
/// connect as a role with `select` and nothing else, which the documentation says and this
/// function cannot enforce. Writing the check to look like a boundary it is not would be worse
/// than not having it.
pub fn is_read_only(query: &str) -> bool {
    let trimmed = query_without_terminator(query);
    if trimmed.contains(';') {
        return false;
    }
    let head = trimmed
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(head.as_str(), "select" | "with" | "table" | "values")
}

/// A SQL identifier, quoted. The only value this crate interpolates into a statement, and it
/// is an operator-supplied column name rather than anything a viewer can reach.
fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decimal_too_large_for_a_float_is_refused_and_infinity_is_itself() {
        let float = |text: &str| float_of(text, "x::float8", "x::text");
        let huge = format!("1{}", "0".repeat(400));
        for text in [&*huge, &format!("-{huge}"), "1e1000", "-1e1000"] {
            let why = float(text).unwrap_err();
            assert!(why.contains("larger than any float"), "{why}");
            assert!(why.contains("`x::text`"), "{why}");
        }
        assert_eq!(float("Infinity"), Ok(f64::INFINITY));
        assert_eq!(float("-Infinity"), Ok(f64::NEG_INFINITY));
        assert!(float("NaN").unwrap().is_nan());
        assert_eq!(float("771.40"), Ok(771.4));
        assert!(float("9007199254740993").unwrap_err().contains("rounded"));
    }

    #[test]
    fn the_typo_guard_accepts_reads_and_refuses_the_obvious_mistakes() {
        assert!(is_read_only("select * from sales"));
        assert!(is_read_only("  SELECT 1  "));
        assert!(is_read_only("with t as (select 1) select * from t"));
        assert!(is_read_only("select * from sales;"));

        assert!(!is_read_only("delete from sales"));
        assert!(!is_read_only("update sales set amount = 0"));
        assert!(!is_read_only("select 1; drop table sales"));
        assert!(!is_read_only(""));
    }

    #[test]
    fn an_identifier_with_a_quote_in_it_cannot_close_its_own_quoting() {
        assert_eq!(quote_ident("updated_at"), "\"updated_at\"");
        assert_eq!(quote_ident("a\"b"), "\"a\"\"b\"");
    }
}
