//! MySQL and MariaDB: the part of their protocol that reading one query takes.
//!
//! ```text
//!   connect ──> greeting ──> TLS, when asked for ──> sign in ──> set session … ──>
//!   start transaction read only ──> the query, its rows as text ──> quit
//! ```
//!
//! Written here rather than taken from a driver, as the bucket source's signing is: the drivers
//! there are bring some seventy packages and a newer Rust, for pools, prepared parameters, bulk
//! loads and a binary protocol this has no use for. What is left is small enough to read, and
//! everything it stands on — tokio, rustls, two hashes — the Postgres half links already.
//!
//! Three things it will not do, whatever a server asks. It sends no file (`load data local`, which
//! a hostile server may answer any query with). It sends no password that could be read on the
//! way: one goes as itself only inside a verified encrypted connection. And it takes one statement
//! at a time, so a query cannot carry a second one.

use std::future::Future;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use dagpane_core::frame::{ColumnHint, Frame, FrameBuilder};
use dagpane_core::ColumnType;
use ring::digest::{digest, SHA1_FOR_LEGACY_USE_ONLY};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use super::{float_of, secs, tls, SqlSource, CONNECT_TIMEOUT, GOODBYE, SILENCE};
use crate::error::SourceError;
use crate::text::{capped, unescaped, SHOWN_MESSAGE};
use crate::version::{Version, VersionPart};

// ── the connection string ──────────────────────────────────────────────────────────────

/// Whether a connection string is one of these: `mysql://…` or `mariadb://…`.
pub(super) fn is_ours(text: &str) -> bool {
    after_scheme(text.trim()).is_some()
}

fn after_scheme(text: &str) -> Option<&str> {
    text.strip_prefix("mysql://")
        .or_else(|| text.strip_prefix("mariadb://"))
}

/// A connection string that parsed. No `Debug`: it holds a password.
pub(super) struct Dsn {
    host: String,
    port: u16,
    user: String,
    password: String,
    database: Option<String>,
    /// Whether the connection is encrypted — and then always verified.
    pub tls: bool,
    connect_timeout: Duration,
}

/// Options other clients have and this source does not take, named so that a string copied from
/// one of them is told which is in the way. One that is not here is not repeated: it may be a
/// piece of a password.
const OTHERS: &[&str] = &[
    "allowPublicKeyRetrieval",
    "charset",
    "pool_max",
    "pool_min",
    "serverTimezone",
    "socket",
    "ssl",
    "ssl-cert",
    "ssl-key",
    "timezone",
    "tls",
    "useSSL",
];

/// Read `mysql://user:password@host:port/database?ssl-mode=REQUIRED`.
///
/// # Errors
///
/// What is wrong with it, in words that hold no part of it but the name of an option it knows.
pub(super) fn parse(text: &str) -> Result<Dsn, String> {
    let rest = after_scheme(text.trim()).ok_or("it is not `mysql://…`")?;
    let form =
        "it does not read as `mysql://user:password@host:3306/database`; a password holding \
                `@`, `:`, `/`, `?`, `#` or `%` has it percent-encoded";
    let (credentials, rest) = rest
        .split_once('@')
        .ok_or("it names no user: write `mysql://user:password@host:3306/database`")?;
    if rest.contains('@') {
        return Err(
            "its password or user holds an `@`, which ends the password; write it `%40`"
                .to_string(),
        );
    }
    // In a password too, where it would leave the rest of the password as the host.
    if credentials.contains(['/', '?', '#']) {
        return Err(form.to_string());
    }
    let (user, password) = credentials.split_once(':').unwrap_or((credentials, ""));
    let (located, options) = rest.split_once('?').unwrap_or((rest, ""));
    let (address, database) = located.split_once('/').unwrap_or((located, ""));
    let (host, port) = match address.strip_prefix('[') {
        Some(v6) => {
            let (host, port) = v6.split_once(']').ok_or(form)?;
            (host, port.strip_prefix(':'))
        }
        None => address
            .split_once(':')
            .map_or((address, None), |(host, port)| (host, Some(port))),
    };
    if user.is_empty() || database.contains('/') {
        return Err(form.to_string());
    }
    if host.is_empty() {
        return Err("it names no host".to_string());
    }
    let port = match port {
        None => 3306,
        Some(port) => port
            .parse()
            .ok()
            .filter(|port| *port != 0)
            .ok_or("its port is not a number from 1 to 65535")?,
    };

    let mut dsn = Dsn {
        host: host.to_string(),
        port,
        user: unescaped(user).into_owned(),
        password: unescaped(password).into_owned(),
        database: Some(unescaped(database).into_owned()).filter(|name| !name.is_empty()),
        tls: false,
        connect_timeout: CONNECT_TIMEOUT,
    };
    // Each ends in a zero byte on the wire.
    if [&dsn.user, dsn.database.as_ref().unwrap_or(&dsn.user)]
        .iter()
        .any(|part| part.contains('\0'))
    {
        return Err(form.to_string());
    }
    for option in options.split('&').filter(|option| !option.is_empty()) {
        let (key, value) = option.split_once('=').unwrap_or((option, ""));
        match key {
            // The name MySQL's own programs have for it, and the one everybody else does.
            "ssl-mode" | "sslmode" | "ssl_mode" => {
                dsn.tls = match value.to_ascii_lowercase().replace('_', "-").as_str() {
                    "disabled" | "disable" | "preferred" | "prefer" => false,
                    "required" | "require" | "verify-ca" | "verify-identity" | "verify-full" => {
                        true
                    }
                    _ => {
                        return Err(format!(
                            "`{key}` is not one dagpane has: it is `DISABLED` or `PREFERRED` for \
                             a plaintext connection, and `REQUIRED`, `VERIFY_CA` or \
                             `VERIFY_IDENTITY` for an encrypted one whose certificate is verified"
                        ))
                    }
                }
            }
            "connect_timeout" => {
                let given = value.parse().ok().filter(|secs| *secs != 0);
                dsn.connect_timeout = Duration::from_secs(
                    given.ok_or("the value of `connect_timeout` is not a number of seconds")?,
                );
            }
            "ssl-ca" | "sslca" | "ssl_ca" => {
                return Err(format!(
                    "`{key}` in the connection string is not read; name the file in the manifest \
                     instead, beside the connection string, as `ca_file = \"…\"`"
                ))
            }
            _ if OTHERS.contains(&key) => {
                return Err(format!(
                    "the option `{key}` is not one dagpane takes; leave it out"
                ))
            }
            _ => return Err("it has an option dagpane does not take".to_string()),
        }
    }
    Ok(dsn)
}

/// The host, port and database a connection string names, or `None` when it cannot be read and
/// so nothing in it can be told from the password.
pub(super) fn describe(text: &str) -> Option<String> {
    let dsn = parse(text).ok()?;
    let host = match dsn.host.contains(':') {
        true => format!("[{}]", dsn.host),
        false => dsn.host,
    };
    let database = dsn.database.map(|d| format!("/{d}")).unwrap_or_default();
    Some(format!("mysql://{host}:{}{database}", dsn.port))
}

// ── the source ─────────────────────────────────────────────────────────────────────────

impl SqlSource {
    /// The result's columns. The database plans the query and runs none of it.
    pub(super) fn mysql_schema(&self, dsn: Dsn) -> Result<Vec<(String, ColumnType)>, SourceError> {
        self.mysql(dsn, async |conn| {
            let columns = self.mysql_answered(conn.prepare(&self.query)).await?;
            Ok(self
                .mysql_columns(columns)?
                .into_iter()
                .map(|column| (column.name, column.ty))
                .collect())
        })
    }

    pub(super) fn mysql_load(
        &self,
        dsn: Dsn,
        mut into: Box<dyn FrameBuilder>,
    ) -> Result<Arc<dyn Frame>, SourceError> {
        self.mysql(dsn, async move |conn| {
            let sent = Instant::now();
            let columns = self.mysql_answered(conn.query(&self.query)).await?;
            let plan: Vec<(usize, Reads)> = self
                .mysql_columns(columns)?
                .into_iter()
                .map(|column| {
                    let at = into.begin_column(&column.name, column.ty, ColumnHint::default());
                    (at, column)
                })
                .collect();
            let mut read = 0u64;
            let mut row = Vec::new();
            while self.mysql_since(sent, conn.row(&mut row)).await? {
                read += 1;
                self.within(read)?;
                let mut cells = Cut(&row);
                for (at, column) in &plan {
                    let cell = cells
                        .cell()
                        .ok_or_else(|| self.unreadable(BROKEN.to_string()))?;
                    column
                        .push(into.as_mut(), *at, cell)
                        .map_err(|reason| self.unreadable(reason))?;
                }
            }
            Ok(into.finish())
        })
    }

    pub(super) fn mysql_version(&self, dsn: Dsn) -> Result<Version, SourceError> {
        let watched = match &self.watch {
            Some(column) => format!("cast(max(`{}`) as char)", column.replace('`', "``")),
            None => "null".to_string(),
        };
        let probe = format!(
            "select count(*), {watched} from ({}\n) as _dagpane_src",
            self.query
        );
        self.mysql(dsn, async |conn| {
            let sent = Instant::now();
            self.mysql_answered(conn.query(&probe)).await?;
            let mut row = Vec::new();
            let mut count = 0;
            let mut watermark = None;
            while self.mysql_since(sent, conn.row(&mut row)).await? {
                let mut cells = Cut(&row);
                let broken = || self.unreadable(BROKEN.to_string());
                count = cells
                    .cell()
                    .flatten()
                    .and_then(|n| std::str::from_utf8(n).ok()?.parse().ok())
                    .ok_or_else(broken)?;
                watermark = cells
                    .cell()
                    .ok_or_else(broken)?
                    .map(|text| String::from_utf8_lossy(text).into_owned());
            }
            Ok(Version::of(
                b's',
                &[
                    VersionPart::Num(count),
                    watermark
                        .as_deref()
                        .map_or(VersionPart::Absent, VersionPart::Text),
                ],
            ))
        })
    }

    /// Run `work` over a connection of its own, inside a read-only transaction.
    fn mysql<T>(
        &self,
        dsn: Dsn,
        work: impl AsyncFnOnce(&mut Conn) -> Result<T, SourceError>,
    ) -> Result<T, SourceError> {
        let tls = self.tls(dsn.tls, None)?;
        self.on_a_runtime(async {
            let limit = dsn.connect_timeout;
            let mut conn = match tokio::time::timeout(limit, Conn::open(&dsn, tls)).await {
                Ok(Ok(conn)) => conn,
                Ok(Err(fault)) => return Err(self.mysql_not_connected(fault, dsn.tls)),
                Err(_) => {
                    return Err(self.unreachable(format!("no connection within {}", secs(limit))))
                }
            };
            for statement in self.mysql_setup(conn.mariadb) {
                self.mysql_answered(conn.query(&statement)).await?;
            }
            let done = work(&mut conn).await;
            // Only where the last answer was read to its end. A server in the middle of one is
            // not listening, and finds the connection closed.
            if done.is_ok() {
                let _ = tokio::time::timeout(GOODBYE, conn.quit()).await;
            }
            done
        })
    }

    /// What every connection says first.
    fn mysql_setup(&self, mariadb: bool) -> [String; 2] {
        let timeout = self.timeout.max(Duration::from_millis(1));
        // The two have one thing under two names, and in two units.
        let stops = match mariadb {
            true => format!("max_statement_time = {}", timeout.as_secs_f64()),
            false => format!("max_execution_time = {}", timeout.as_millis()),
        };
        [
            // A `timestamp` is written in the session's zone. In UTC, it is the same text from
            // every server and at every time of the year.
            format!("set session time_zone = '+00:00', session {stops}"),
            "start transaction read only".to_string(),
        ]
    }

    async fn mysql_answered<T>(
        &self,
        answer: impl Future<Output = Result<T, Fault>>,
    ) -> Result<T, SourceError> {
        self.mysql_since(Instant::now(), answer).await
    }

    /// One answer, or a part of the answer to a statement sent at `sent`, in the time a
    /// statement has.
    async fn mysql_since<T>(
        &self,
        sent: Instant,
        answer: impl Future<Output = Result<T, Fault>>,
    ) -> Result<T, SourceError> {
        let limit = self
            .timeout
            .saturating_add(SILENCE)
            .saturating_sub(sent.elapsed());
        match tokio::time::timeout(limit, answer).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(fault)) => Err(self.mysql_failed(fault, sent.elapsed())),
            Err(_) => Err(self.gone_quiet()),
        }
    }

    fn mysql_failed(&self, fault: Fault, taken: Duration) -> SourceError {
        let (code, state) = match &fault {
            Fault::Io(_) => return self.unreachable(fault.said()),
            Fault::Broken => return self.unreadable(fault.said()),
            Fault::Refused(_) => return self.misconfigured(fault.said()),
            Fault::Db { code, state, .. } => (*code, state.as_str()),
        };
        match code {
            // MySQL's, MariaDB's, and what either says to a query killed by hand: the clock tells
            // that from a timeout.
            3024 | 1969 => self.took_too_long(),
            1317 if taken >= self.timeout => self.took_too_long(),
            // Not allowed in a read-only transaction, and not on a read-only replica.
            1792 | 1290 => self.writes(&fault.said()),
            // Too many connections or no memory for one, a lock somebody holds, a server being
            // stopped, a network that failed, a query killed by hand: all of them pass.
            1037
            | 1038
            | 1040
            | 1041
            | 1053
            | 1158..=1161
            | 1203
            | 1205
            | 1213
            | 1226
            | 1317
            | 1927 => self.unreachable(fault.said()),
            _ if matches!(state.get(..2), Some("08" | "40")) => self.unreachable(fault.said()),
            _ => self.unreadable(fault.said()),
        }
    }

    /// Why a connection was not made.
    fn mysql_not_connected(&self, fault: Fault, encrypted: bool) -> SourceError {
        if let Fault::Io(error) = &fault {
            if let Some(refused) = tls::refused(error, self.ca_file.as_ref()) {
                return match refused.retryable {
                    true => self.unreachable(refused.reason),
                    false => self.misconfigured(refused.reason),
                };
            }
        }
        let mut reason = fault.said();
        match fault {
            Fault::Refused(_) => self.misconfigured(reason),
            // Refused for being in the clear, and refused for whatever else: a server that takes
            // a user over TLS alone says no more than that access is denied.
            Fault::Db {
                code: 3159 | 1045, ..
            } if !encrypted => {
                reason.push_str(
                    "; this connection was not encrypted, and a managed database may take no \
                     other: add `ssl-mode=REQUIRED` to the connection string",
                );
                self.unreachable(reason)
            }
            _ => self.unreachable(reason),
        }
    }

    fn mysql_columns(&self, columns: Vec<Column>) -> Result<Vec<Reads>, SourceError> {
        if columns.is_empty() {
            return Err(self.misconfigured("the query returns no columns".to_string()));
        }
        columns
            .into_iter()
            .map(|column| column.reads().map_err(|reason| self.unreadable(reason)))
            .collect()
    }
}

// ── columns ────────────────────────────────────────────────────────────────────────────

/// A column of a result, as the server describes it.
struct Column {
    name: String,
    /// `63` for bytes that are no text.
    charset: u16,
    kind: u8,
    decimals: u8,
}

/// The charset number of bytes.
const BINARY: u16 = 63;

/// A column this runtime has a type for.
struct Reads {
    name: String,
    ty: ColumnType,
    /// Whether the digits are exact where they come from, and a float may not hold them.
    decimal: bool,
}

impl Column {
    /// The column as one of the four types there are, or what to write in the query instead.
    ///
    /// As short as the Postgres half's, for its reasons. Dates and times are here because they
    /// come as the text they are written as, which is also why a cast is not asked for. A whole
    /// `decimal` is an int, since that is what `sum` of an int column is; one with a fraction is
    /// the float nearest it ([`float_of`]).
    fn reads(self) -> Result<Reads, String> {
        let advice = |ty: &str, instead: &str| {
            Err(format!(
                "column {:?} is `{ty}`, which is not one of this runtime's four column types \
                 (int, float, bool, text); {instead}",
                self.name
            ))
        };
        let name = &self.name;
        let ty = match self.kind {
            // tinyint, smallint, int, bigint, mediumint, year. A boolean is a tinyint, and
            // nothing says which tinyints were meant as one.
            0x01 | 0x02 | 0x03 | 0x08 | 0x09 | 0x0d => ColumnType::Int,
            0x00 | 0xf6 if self.decimals == 0 => ColumnType::Int,
            0x00 | 0x04 | 0x05 | 0xf6 => ColumnType::Float,
            // `select null`, and dates and times.
            0x06 | 0x07 | 0x0a | 0x0b | 0x0c | 0x0e => ColumnType::Text,
            0x10 => return advice("bit", &format!("select it as an int, `{name} + 0`")),
            0xf5 => {
                return advice(
                    "json",
                    &format!("select what is wanted of it, or all of it as `cast({name} as char)`"),
                )
            }
            0xff => return advice("geometry", &format!("select it as `st_astext({name})`")),
            // char, varchar, text, enum, set
            0x0f | 0xf7..=0xfe if self.charset != BINARY => ColumnType::Text,
            0x0f | 0xf7..=0xfe => {
                return advice(
                    "binary",
                    &format!("select it as `hex({name})`, or as `convert({name} using utf8mb4)`"),
                )
            }
            _ => return advice("something newer", &format!("try `cast({name} as char)`")),
        };
        Ok(Reads {
            decimal: matches!(self.kind, 0x00 | 0xf6),
            name: self.name,
            ty,
        })
    }
}

impl Reads {
    fn push(
        &self,
        into: &mut dyn FrameBuilder,
        at: usize,
        cell: Option<&[u8]>,
    ) -> Result<(), String> {
        let text = cell
            .map(std::str::from_utf8)
            .transpose()
            .map_err(|_| format!("column {:?} holds text that is not UTF-8", self.name))?;
        let not = |text: &str, what: &str| {
            format!(
                "column {:?} holds {}, which is not {what}",
                self.name,
                capped(text, 40)
            )
        };
        match self.ty {
            ColumnType::Int => {
                let int = text
                    .map(|t| t.parse().map_err(|_| not(t, "an int of 64 bits")))
                    .transpose()?;
                into.push_int(at, int);
            }
            ColumnType::Float => {
                let name = &self.name;
                let float = text
                    .map(|t| match self.decimal {
                        true => float_of(
                            t,
                            &format!("{name} + 0e0"),
                            &format!("cast({name} as char)"),
                        )
                        .map_err(|why| format!("column {name:?} {why}")),
                        false => t.parse().map_err(|_| not(t, "a number")),
                    })
                    .transpose()?;
                into.push_float(at, float);
            }
            _ => into.push_text(at, text),
        }
        Ok(())
    }
}

// ── the wire ───────────────────────────────────────────────────────────────────────────

/// What went wrong with a connection or a statement.
#[derive(Debug)]
enum Fault {
    /// The connection.
    Io(io::Error),
    /// The server said no.
    Db {
        code: u16,
        state: String,
        message: String,
    },
    /// The server said something this cannot read.
    Broken,
    /// The server asked for something this will not do.
    Refused(String),
}

const BROKEN: &str = "it answered with something that is not MySQL's protocol";

impl Fault {
    fn said(&self) -> String {
        let text = match self {
            Fault::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                "it closed the connection".to_string()
            }
            Fault::Io(e) => e.to_string(),
            Fault::Db {
                code,
                state,
                message,
            } => format!("{message} (error {code}, SQLSTATE {state})"),
            Fault::Broken => BROKEN.to_string(),
            // This crate's own words, and longer than another's may be.
            Fault::Refused(reason) => return reason.clone(),
        };
        capped(&text, SHOWN_MESSAGE).into_owned()
    }
}

impl From<io::Error> for Fault {
    fn from(e: io::Error) -> Fault {
        Fault::Io(e)
    }
}

trait Wire: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Wire for T {}

/// The most one row may take. The largest a server sends is a gigabyte, which no pane shows.
const LARGEST: usize = 64 << 20;

/// The longest packet, which is also how one says that another follows with the rest.
const FULL: usize = 0xff_ffff;

// What this says it can do, of what there is to say.
const LONG_PASSWORD: u32 = 0x1;
const LONG_FLAG: u32 = 0x4;
const WITH_DATABASE: u32 = 0x8;
const PROTOCOL_41: u32 = 0x200;
const SSL: u32 = 0x800;
const TRANSACTIONS: u32 = 0x2000;
const SECURE_CONNECTION: u32 = 0x8000;
const PLUGIN_AUTH: u32 = 0x8_0000;

/// `utf8mb4_general_ci`, the one number for it that both servers have.
const UTF8MB4: u8 = 45;

struct Conn {
    io: BufReader<Box<dyn Wire>>,
    /// The number the next packet has, either way.
    seq: u8,
    mariadb: bool,
}

impl Conn {
    /// Connect, encrypt when asked to, and sign in.
    async fn open(dsn: &Dsn, tls: Option<tls::Tls>) -> Result<Conn, Fault> {
        let tcp = TcpStream::connect((dsn.host.as_str(), dsn.port)).await?;
        tcp.set_nodelay(true)?;
        let mut conn = Conn {
            io: BufReader::new(Box::new(tcp)),
            seq: 0,
            mariadb: false,
        };
        let mut packet = Vec::new();
        conn.receive(&mut packet).await?;
        let greeting = Greeting::read(&packet).ok_or(Fault::Broken)?;
        conn.mariadb = greeting.mariadb;

        let mut can = LONG_PASSWORD
            | LONG_FLAG
            | PROTOCOL_41
            | TRANSACTIONS
            | SECURE_CONNECTION
            | PLUGIN_AUTH;
        if dsn.database.is_some() {
            can |= WITH_DATABASE;
        }
        let encrypted = tls.is_some();
        if encrypted {
            can |= SSL;
        }
        let mut hello = Vec::with_capacity(128);
        hello.extend_from_slice(&can.to_le_bytes());
        hello.extend_from_slice(&(LARGEST as u32).to_le_bytes());
        hello.push(UTF8MB4);
        hello.extend_from_slice(&[0; 23]);
        if let Some(tls) = tls {
            if greeting.can & SSL == 0 {
                return Err(Fault::Refused(
                    "the server takes no encrypted connection, and the connection string asks for \
                     one"
                    .to_string(),
                ));
            }
            // The same bytes as the start of the hello, and then the hello again inside.
            conn.send(&hello).await?;
            // Nothing is due from the server, so what is here already was put here by somebody
            // on the way, to be taken for what the server says once encrypted.
            if !conn.io.buffer().is_empty() {
                return Err(Fault::Broken);
            }
            let encrypted = tls.wrap(&dsn.host, conn.io.into_inner()).await?;
            conn.io = BufReader::new(Box::new(encrypted));
        }

        let mut nonce = greeting.nonce;
        let mut plugin = match Plugin::named(&greeting.plugin) {
            // The server's usual one and not this user's, perhaps: it says so next.
            Some(plugin @ (Plugin::Native | Plugin::CachingSha2)) => plugin,
            _ => Plugin::Native,
        };
        let proof = plugin.proof(&dsn.password, &nonce);
        hello.extend_from_slice(dsn.user.as_bytes());
        hello.push(0);
        hello.push(proof.len() as u8);
        hello.extend_from_slice(&proof);
        if let Some(database) = &dsn.database {
            hello.extend_from_slice(database.as_bytes());
            hello.push(0);
        }
        hello.extend_from_slice(plugin.name().as_bytes());
        hello.push(0);
        conn.send(&hello).await?;

        let in_the_clear = |plugin: &str| {
            Fault::Refused(format!(
                "the server signs this user in with `{plugin}`, which needs the password itself, \
                 and this connection is not encrypted; add `ssl-mode=REQUIRED` to the connection \
                 string"
            ))
        };
        loop {
            conn.receive(&mut packet).await?;
            let mut said = Cut(&packet);
            match said.u8() {
                Some(0x00) => return Ok(conn),
                // Another way of signing in, with a nonce of its own.
                Some(0xfe) => {
                    let name = said.until_zero().ok_or(Fault::Broken)?;
                    let name = String::from_utf8_lossy(name).into_owned();
                    nonce = said.0.strip_suffix(&[0]).unwrap_or(said.0).to_vec();
                    plugin = Plugin::named(&name).ok_or_else(|| {
                        Fault::Refused(format!(
                            "the server signs this user in with `{}`, which dagpane does not \
                             have; give it a user with `caching_sha2_password` or \
                             `mysql_native_password`",
                            capped(&name, 64)
                        ))
                    })?;
                    if plugin == Plugin::Clear && !encrypted {
                        return Err(in_the_clear(plugin.name()));
                    }
                    let proof = plugin.proof(&dsn.password, &nonce);
                    conn.send(&proof).await?;
                }
                // The server knows the password from an earlier time, or has to be told it.
                Some(0x01) if plugin == Plugin::CachingSha2 => match said.u8() {
                    Some(3) => {}
                    Some(4) if encrypted => {
                        conn.send(&Plugin::Clear.proof(&dsn.password, &[])).await?;
                    }
                    Some(4) => return Err(in_the_clear(plugin.name())),
                    _ => return Err(Fault::Broken),
                },
                _ => return Err(Fault::Broken),
            }
        }
    }

    /// Send a statement, and read what columns its rows have: none for one that has no rows.
    async fn query(&mut self, sql: &str) -> Result<Vec<Column>, Fault> {
        self.command(0x03, sql.as_bytes()).await?;
        let mut packet = Vec::new();
        self.receive(&mut packet).await?;
        match packet.first() {
            Some(0x00) => Ok(Vec::new()),
            Some(0xfb) => Err(Fault::Refused(
                "the server asked for a file of this machine's in answer to a query, and is not \
                 given one"
                    .to_string(),
            )),
            _ => {
                let count = Cut(&packet).length().ok_or(Fault::Broken)?;
                self.columns(count).await
            }
        }
    }

    /// What columns a query's rows would have.
    async fn prepare(&mut self, sql: &str) -> Result<Vec<Column>, Fault> {
        self.command(0x16, sql.as_bytes()).await?;
        let mut packet = Vec::new();
        self.receive(&mut packet).await?;
        let mut said = Cut(&packet);
        let (Some(0), Some(_), Some(columns), Some(parameters)) =
            (said.u8(), said.take(4), said.u16(), said.u16())
        else {
            return Err(Fault::Broken);
        };
        if parameters > 0 {
            self.columns(usize::from(parameters)).await?;
            return Err(Fault::Refused(
                "the query has a parameter, `?`, and nothing gives it a value; write the value in \
                 the query"
                    .to_string(),
            ));
        }
        self.columns(usize::from(columns)).await
    }

    /// As many descriptions of a column, and the packet that ends them.
    async fn columns(&mut self, count: usize) -> Result<Vec<Column>, Fault> {
        let mut out = Vec::new();
        if count == 0 {
            return Ok(out);
        }
        let mut packet = Vec::new();
        for _ in 0..count {
            self.receive(&mut packet).await?;
            out.push(Cut(&packet).column().ok_or(Fault::Broken)?);
        }
        self.receive(&mut packet).await?;
        match is_end(&packet) {
            true => Ok(out),
            false => Err(Fault::Broken),
        }
    }

    /// The next row, into `row`; `false` when there are no more.
    async fn row(&mut self, row: &mut Vec<u8>) -> Result<bool, Fault> {
        self.receive(row).await?;
        Ok(!is_end(row))
    }

    async fn quit(&mut self) -> Result<(), Fault> {
        self.command(0x01, &[]).await?;
        self.io.shutdown().await?;
        Ok(())
    }

    async fn command(&mut self, command: u8, with: &[u8]) -> Result<(), Fault> {
        self.seq = 0;
        let mut packet = Vec::with_capacity(1 + with.len());
        packet.push(command);
        packet.extend_from_slice(with);
        self.send(&packet).await
    }

    async fn send(&mut self, packet: &[u8]) -> Result<(), Fault> {
        // A query of sixteen megabytes is no query.
        if packet.len() >= FULL {
            return Err(Fault::Refused("the query is too long to send".to_string()));
        }
        let mut out = Vec::with_capacity(4 + packet.len());
        out.extend_from_slice(&(packet.len() as u32).to_le_bytes()[..3]);
        out.push(self.seq);
        out.extend_from_slice(packet);
        self.seq = self.seq.wrapping_add(1);
        self.io.write_all(&out).await?;
        self.io.flush().await?;
        Ok(())
    }

    /// The next packet, whole. One that says no is an error here, wherever it comes.
    async fn receive(&mut self, packet: &mut Vec<u8>) -> Result<(), Fault> {
        packet.clear();
        loop {
            let mut head = [0; 4];
            self.io.read_exact(&mut head).await?;
            let length = u32::from_le_bytes([head[0], head[1], head[2], 0]) as usize;
            self.seq = head[3].wrapping_add(1);
            let at = packet.len();
            if at + length > LARGEST {
                return Err(Fault::Refused(format!(
                    "one row of the query is over {} MiB",
                    LARGEST >> 20
                )));
            }
            packet.resize(at + length, 0);
            self.io.read_exact(&mut packet[at..]).await?;
            if length < FULL {
                break;
            }
        }
        match packet.split_first() {
            Some((0xff, said)) => Err(denied(said).ok_or(Fault::Broken)?),
            _ => Ok(()),
        }
    }
}

/// Whether a packet says that the columns, or the rows, are over. A row may begin with the same
/// byte, and is then longer than this ever is.
fn is_end(packet: &[u8]) -> bool {
    packet.first() == Some(&0xfe) && packet.len() < 9
}

/// What the server says no with.
fn denied(said: &[u8]) -> Option<Fault> {
    let mut said = Cut(said);
    let code = said.u16()?;
    // Not there when it is said before the greeting.
    let state = match said.0.first() {
        Some(b'#') => String::from_utf8_lossy(said.take(6)?.get(1..)?).into_owned(),
        _ => "HY000".to_string(),
    };
    Some(Fault::Db {
        code,
        state,
        message: String::from_utf8_lossy(said.0).into_owned(),
    })
}

/// What a server says first.
struct Greeting {
    mariadb: bool,
    can: u32,
    nonce: Vec<u8>,
    plugin: String,
}

impl Greeting {
    fn read(packet: &[u8]) -> Option<Greeting> {
        let mut said = Cut(packet);
        if said.u8()? != 10 {
            return None;
        }
        let version = String::from_utf8_lossy(said.until_zero()?).into_owned();
        said.take(4)?; // the connection's number
        let mut nonce = said.take(8)?.to_vec();
        said.take(1)?;
        let low = said.u16()?;
        said.take(3)?; // the server's charset and status
        let can = u32::from(low) | u32::from(said.u16()?) << 16;
        let length = usize::from(said.u8()?);
        said.take(10)?;
        if can & PROTOCOL_41 == 0 || can & SECURE_CONNECTION == 0 {
            return None;
        }
        let rest = said.take(length.saturating_sub(8).max(13))?;
        nonce.extend_from_slice(rest.strip_suffix(&[0]).unwrap_or(rest));
        let plugin = match can & PLUGIN_AUTH {
            0 => String::new(),
            // Some servers leave out the zero that ends it.
            _ => String::from_utf8_lossy(said.0.split(|b| *b == 0).next()?).into_owned(),
        };
        Some(Greeting {
            mariadb: version.contains("MariaDB"),
            can,
            nonce,
            plugin,
        })
    }
}

/// How a user proves to be one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plugin {
    Native,
    CachingSha2,
    /// The password itself: for a server that asks another one, and only encrypted.
    Clear,
}

impl Plugin {
    fn named(name: &str) -> Option<Plugin> {
        [Plugin::Native, Plugin::CachingSha2, Plugin::Clear]
            .into_iter()
            .find(|plugin| plugin.name() == name)
    }

    fn name(self) -> &'static str {
        match self {
            Plugin::Native => "mysql_native_password",
            Plugin::CachingSha2 => "caching_sha2_password",
            Plugin::Clear => "mysql_clear_password",
        }
    }

    /// What shows that this side knows the password: a hash that is good for this nonce alone.
    fn proof(self, password: &str, nonce: &[u8]) -> Vec<u8> {
        let password = password.as_bytes();
        let sha1 = |parts: &[&[u8]]| {
            digest(&SHA1_FOR_LEGACY_USE_ONLY, &parts.concat())
                .as_ref()
                .to_vec()
        };
        let sha256 = |parts: &[&[u8]]| Sha256::digest(parts.concat()).to_vec();
        let xor = |a: Vec<u8>, b: Vec<u8>| a.iter().zip(&b).map(|(a, b)| a ^ b).collect();
        match self {
            Plugin::Clear => [password, &[0]].concat(),
            _ if password.is_empty() => Vec::new(),
            Plugin::Native => {
                let once = sha1(&[password]);
                let twice = sha1(&[&once]);
                xor(once, sha1(&[nonce, &twice]))
            }
            Plugin::CachingSha2 => {
                let once = sha256(&[password]);
                let twice = sha256(&[&once]);
                xor(once, sha256(&[&twice, nonce]))
            }
        }
    }
}

/// A packet, read from its front. `None` is a packet that ends too soon.
struct Cut<'a>(&'a [u8]);

impl<'a> Cut<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(taken)
    }

    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }

    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
    }

    fn until_zero(&mut self) -> Option<&'a [u8]> {
        let end = self.0.iter().position(|b| *b == 0)?;
        let taken = self.take(end)?;
        self.take(1)?;
        Some(taken)
    }

    /// A number whose first byte says how many follow.
    fn length(&mut self) -> Option<usize> {
        let bytes = match self.u8()? {
            n @ 0..=0xfa => return Some(usize::from(n)),
            0xfc => 2,
            0xfd => 3,
            0xfe => 8,
            _ => return None,
        };
        let mut whole = [0; 8];
        whole[..bytes].copy_from_slice(self.take(bytes)?);
        usize::try_from(u64::from_le_bytes(whole)).ok()
    }

    fn text(&mut self) -> Option<&'a [u8]> {
        let length = self.length()?;
        self.take(length)
    }

    /// One value of a row: `Some(None)` for a null.
    fn cell(&mut self) -> Option<Option<&'a [u8]>> {
        if self.0.first() == Some(&0xfb) {
            self.0 = &self.0[1..];
            return Some(None);
        }
        self.text().map(Some)
    }

    fn column(&mut self) -> Option<Column> {
        // catalog, schema, table, and the table's own name
        for _ in 0..4 {
            self.text()?;
        }
        let name = String::from_utf8_lossy(self.text()?).into_owned();
        self.text()?; // the column's own name
        self.length()?;
        let charset = self.u16()?;
        self.take(4)?; // how wide it may be
        let kind = self.u8()?;
        self.take(2)?;
        Some(Column {
            name,
            charset,
            kind,
            decimals: self.u8()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn why(text: &str) -> String {
        match parse(text) {
            Ok(_) => panic!("{text} was taken"),
            Err(why) => why,
        }
    }

    #[test]
    fn a_connection_string_is_read_and_shown_without_its_password() {
        let dsn =
            parse(" mysql://app:h%40x%3A@db.internal/sales?ssl-mode=VERIFY_IDENTITY\n").unwrap();
        assert_eq!((dsn.host.as_str(), dsn.port), ("db.internal", 3306));
        assert_eq!((dsn.user.as_str(), dsn.password.as_str()), ("app", "h@x:"));
        assert_eq!(dsn.database.as_deref(), Some("sales"));
        assert!(dsn.tls);
        for (text, shown) in [
            ("mysql://app:hunter2@db:3307/sales", "mysql://db:3307/sales"),
            ("mariadb://app:hunter2@[::1]:3307", "mysql://[::1]:3307"),
            ("mysql://app@db", "mysql://db:3306"),
        ] {
            assert_eq!(describe(text).as_deref(), Some(shown));
        }
        for (mode, tls) in [
            ("sslmode=require", true),
            ("ssl-mode=verify_ca", true),
            ("ssl_mode=PREFERRED", false),
            ("ssl-mode=DISABLED", false),
        ] {
            assert_eq!(parse(&format!("mysql://a:b@c/d?{mode}")).unwrap().tls, tls);
        }
    }

    #[test]
    fn a_string_that_cannot_be_used_says_why_and_shows_none_of_it() {
        for (text, says) in [
            ("mysql://app:hun@ter2@db/sales", "%40"),
            ("mysql://app:hun/ter2@db/sales", "percent-encoded"),
            ("mysql://app:hun?ter2@db/sales", "percent-encoded"),
            ("mysql://db/sales", "names no user"),
            ("mysql://app:ter2@/sales", "no host"),
            ("mysql://app:ter2@db:0/sales", "port"),
            ("mysql://app:ter2@db/sales?ssl-mode=ter2", "REQUIRED"),
            ("mysql://app:ter2@db/sales?ssl-ca=ter2", "ca_file"),
            ("mysql://app:ter2@db/sales?charset=ter2", "`charset`"),
            ("mysql://app:ter2@db/sales?ter2=1", "an option"),
            ("mysql://app:ter2@db/sales?connect_timeout=ter2", "seconds"),
        ] {
            let why = why(text);
            assert!(why.contains(says), "{text}: {why}");
            assert!(!why.contains("ter2") && !why.contains("hun"), "{why}");
            assert_eq!(describe(text), None);
        }
    }

    #[test]
    fn a_proof_is_what_the_servers_expect() {
        let hex = |b: Vec<u8>| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
        // Worked out apart from this, from what the two servers' manuals say of each.
        let nonce: Vec<u8> = (1..=20).collect();
        assert_eq!(hex(Plugin::Native.proof("secret", &nonce)), NATIVE);
        assert_eq!(hex(Plugin::CachingSha2.proof("secret", &nonce)), CACHING);
        assert!(Plugin::Native.proof("", &nonce).is_empty());
        assert!(Plugin::CachingSha2.proof("", &nonce).is_empty());
    }
    const NATIVE: &str = "b32bb3a583e1340c0a1108d58b1be49781ad8c2f";
    const CACHING: &str = "746ebe205d56a0707acb3e796e834e0dd7b1d61743b26bd5202c7a623230c7c9";

    #[test]
    fn a_packet_cut_short_anywhere_is_no_panic() {
        let mut greeting = vec![10];
        greeting.extend_from_slice(b"8.0.46\0");
        greeting.extend_from_slice(&[1, 0, 0, 0]);
        greeting.extend_from_slice(b"abcdefgh\0");
        greeting.extend_from_slice(&[0xff, 0xff, 45, 2, 0, 0xff, 0xff, 21]);
        greeting.extend_from_slice(&[0; 10]);
        greeting.extend_from_slice(b"ijklmnopqrst\0caching_sha2_password\0");
        let read = Greeting::read(&greeting).unwrap();
        assert_eq!(read.nonce, b"abcdefghijklmnopqrst");
        assert_eq!(read.plugin, "caching_sha2_password");
        assert!(!read.mariadb);
        for end in 0..greeting.len() {
            let _ = Greeting::read(&greeting[..end]);
        }

        let mut column = Vec::new();
        for part in ["def", "s", "t", "t", "amount", "amount"] {
            column.push(part.len() as u8);
            column.extend_from_slice(part.as_bytes());
        }
        column.extend_from_slice(&[0x0c, 63, 0, 20, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
        let read = Cut(&column).column().unwrap();
        assert_eq!((read.name.as_str(), read.kind), ("amount", 8));
        for end in 0..column.len() - 2 {
            assert!(Cut(&column[..end]).column().is_none(), "{end}");
        }
        // A length that says more than there is.
        assert!(Cut(&[0xfe, 255, 255, 255, 255, 255, 255, 255, 255, 1])
            .text()
            .is_none());
        assert_eq!(Cut(&[0xfb]).cell(), Some(None));
    }

    #[test]
    fn what_has_no_type_here_is_refused_with_what_to_write() {
        let column = |kind, charset, decimals| {
            Column {
                name: "c".to_string(),
                charset,
                kind,
                decimals,
            }
            .reads()
            .map(|reads| reads.ty)
        };
        assert_eq!(column(0xf6, 63, 0), Ok(ColumnType::Int), "sum of ints");
        assert_eq!(column(0xf6, 63, 2), Ok(ColumnType::Float), "an amount");
        assert_eq!(column(0x0c, 63, 0), Ok(ColumnType::Text), "a datetime");
        assert_eq!(column(0xfd, 45, 0), Ok(ColumnType::Text));
        for (kind, charset, decimals, says) in [
            (0x10, 63, 0, "`c + 0`"),
            (0xf5, 63, 0, "cast(c as char)"),
            (0xfc, 63, 0, "hex(c)"),
            (0xf2, 63, 0, "cast(c as char)"),
        ] {
            let why = column(kind, charset, decimals).unwrap_err();
            assert!(why.contains(says), "{why}");
        }
    }
}
