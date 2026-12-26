# dagpane-connect — where a source's rows come from

**One trait, an implementation for each place rows come from, and no query engine.** A source
produces a whole frame; the engine's contract with a value is *produce it, digest it, compare
the digest*, and nothing here changes that contract. Predicate pushdown, incremental loading and
streaming are deliberately absent — they change how long a load takes, never what it means. The
nearest thing is a bucket read as `all`, which fetches only the objects it does not hold and
still builds the whole frame from every one.

This is also the only crate in the workspace permitted a network client, and every one it has is
off by default. `ARCHITECTURE.md` §2 states the rule and names what CI actually checks: not that
this manifest says `optional`, which some other crate's default feature could quietly undo, but
that `cargo tree` on a default `dagpane-cli` resolves neither an HTTP stack nor a database
driver.

To connect a dashboard to data you have, read
[`docs/DATA-SOURCES.md`](../../docs/DATA-SOURCES.md); this page is about the crate.

## The two questions, and why they are two

| | what it reads | what it costs |
|---|---|---|
| `version()` | metadata, no rows | one `stat`, one `HEAD`, one `count(*)`, one listing |
| `load()` | the rows | the whole source |

Splitting them is the point of the trait. A scheduled refresh asks the cheap question on
every tick and the expensive one only when the answer moved, so a refresh over an untouched
source costs one `stat` and repaints nothing.

**A `Version` is not a content digest, and confusing the two is the mistake this crate is
arranged to prevent.** It is the source's own claim about its own metadata — a modification
time and a length, an `ETag`, a row count — comparable only against an earlier claim by the
same source. There is deliberately no ordering on it: the only question it answers is "is
this the same one I saw last time?".

It is never the last word either. An unequal version causes a *load*, and the engine's digest
of the loaded frame is what decides whether any cell recomputes. So a version that moves when
the data did not costs one wasted read. The direction it must never be wrong in is the other
one — equal over data that *did* change, because then nothing is read and a viewer sees a
stale number that looks fresh — and each implementation states when that can happen to it.

## Architecture

```mermaid
flowchart TD
    trait["<b>Source</b><br/>describe · schema · load · version"]
    file["<b>file</b> · <b>memory</b><br/>a path on this machine, or bytes in hand"]
    http["<b>http</b> — feature-gated, off by default<br/>one GET of a URL,<br/>or of each page of an API"]
    bucket["<b>bucket</b> — feature-gated, off by default<br/>the objects under an S3 prefix"]
    sql["<b>sql</b> — feature-gated, off by default<br/>one read-only select,<br/>on Postgres, MySQL or MariaDB"]
    push["<b>push</b><br/>a bounded window a program appends to"]
    formats["<b>csv</b> · <b>json</b> · <b>parquet</b><br/>the readers. text is decompressed first,<br/>and typed over every row"]
    changes["<b>changes</b><br/>wraps any of them: a feed of changes<br/>folded to the table it leaves"]
    builder["FrameBuilder<br/>handed in by the caller"]
    frame["Arc&lt;dyn Frame&gt;<br/>digested by the engine, not here"]

    file --> trait
    http --> trait
    bucket --> trait
    sql --> trait
    push --> trait
    changes --> trait
    file -.-> formats
    http -.-> formats
    bucket -.-> formats
    trait -->|"load(into)"| builder
    builder --> frame
```

`load` takes the builder it should fill rather than returning a table. The caller chooses the
representation and the source fills it directly, so nothing in between materialises a copy
for somebody else to convert — which is where the measured memory win on the bundled example
comes from. `BENCHMARKS.md` has the figures.

## Formats

`file`, `http` and `bucket` read the same formats through the same readers, so one export reads
alike wherever it is kept.

| format | feature | |
|---|---|---|
| CSV | always | a header, commas, `"` quoting, UTF-8 |
| JSON | always | an array of objects, one per line, or one after another; `records` for rows held further in; nested objects as dotted columns |
| gzip and zstd, around either | `compressed` | told by the first bytes, whatever the name |
| Parquet | `parquet` | Snappy, zstd or no codec; the columns named, or every one |

CSV and JSON types are decided over every row, and over every object of a bucket's `all`. What a
source reads and holds is bounded, by default to a million rows and 256 MiB (`DEFAULT_MAX_ROWS`,
`DEFAULT_MAX_BYTES`), a compressed text by what it decompresses to. The one format with no
default is an uncompressed CSV, which on disk is read however long it is.

## The sources that read from somewhere

| implementation | feature | how it versions itself | where an equal version can lie |
|---|---|---|---|
| `FileSource` | always | modification time and length | a rewrite inside the filesystem's timestamp granularity that leaves the length identical |
| `HttpSource` | `http` | `ETag`, else `Last-Modified` | a server that sends a wrong validator. With none at all the source reports a version that never repeats, so it reloads every tick rather than risk the stale answer |
| `SqlSource` | `sql` | row count, plus the `max` of a watched column | an `UPDATE` that moves no row count — which is why `watching("updated_at")` is advice and not an option |
| `BucketSource` | `bucket` | the digest of the selected listing: key, ETag, size and time of each object selected, and of the `ready` marker — one `ListObjectsV2`, no object bytes | nowhere a listing is honest (an S3 ETag is derived from the content). The weak direction is the other one: a listing taken mid-publish is a real version of an incomplete prefix. `ready = "_SUCCESS"` closes it when the publisher removes the marker before it changes the prefix and writes it after the objects; one that deletes objects and leaves the marker leaves a marker newer than what remains |
| `PushWindow` | always | a count of the changes made to it, and which window it is | nowhere: every batch that brings or ages out a row moves it |
| `BytesSource` | always | a digest of the bytes it was handed | nowhere |
| `ChangesSource` | always | the version of the source it wraps, since the fold is a function of its rows alone | where that source's can |
| `PublishedSource` | `snapshots` | the digest of the rows last published, and their label — one small object, its status | nowhere about what was published. That the origin moved and nobody published it is not a version's to say: `Source::upstream` is |

**`ChangesSource`** wraps a source whose rows are a feed of changes, as Debezium and AWS DMS
write them, and hands over the table: for each key the row of its latest change, unless that was
a delete. It reads the whole feed each time and remembers nothing between two reads, so the same
feed folds to the same table in any process. A change it cannot place is an error naming the
row.

**`PublishedSource`** reads a store of snapshots (`src/snapshot/`): a directory, or with
`bucket` a prefix of an S3-compatible bucket, that one process puts a source's rows in as
Parquet and any number read them from. `dagpane worker` is the one that puts them there, and `serve`
and `host` with `--snapshots` read them. A source is found by a key made of everything its manifest
says of it but its name and its `refresh_secs`, so a changed query is another source, and two that
say the same share their rows. The engine's digest of the rows loaded is the digest of the rows put
in.

`http`, `sql` and `bucket` are off by default because the invariant they weaken was worth
something: *a data-app runtime that can phone home is not one anybody self-hosts.* What makes
weakening it acceptable is the shape rather than the intention — one crate, every client
`optional`, every feature off, and the resolution checked rather than the manifest. All present
a **blocking** API, so a source that reads a network does not oblige anything below
`crates/serve` to become async. `http` and `bucket` are `ureq` rather than `reqwest`. `sql` is
`tokio-postgres` with `rustls`, on a runtime of its own that lasts for one read: that is what
the synchronous `postgres` crate is inside, with no way to bound a server that accepts a
connection and never answers. MySQL and MariaDB are spoken to by `src/sql/mysql.rs`, which says of their
protocol what one read-only query needs: the crates that say all of it bring more than a hundred others.
`bucket` needs no SDK: a source lists a prefix, asks after an
object and reads one, each request signed here with SigV4 (`hmac` and `sha2`) and checked
against AWS's documented examples. It never writes. The client can write and delete, and only
the store of snapshots does, under the prefix it is given.

## The ordering rule: a version is asked for before the rows

```mermaid
sequenceDiagram
    participant R as a refresh
    participant S as a Source
    participant E as the engine

    R->>S: version()
    S-->>R: a token
    alt equal to the one held
        Note over R,E: no rows read. nothing staged, nothing visited.
    else moved, or the first read, or --force
        R->>S: load(builder)
        S-->>R: a frame, held under the token asked for before it
        R->>E: stage the frame on its source cell, then commit
        E-->>R: the digest decides whether any cell ran
    end
```

**The version recorded beside rows is the one asked for before they were read**, at compile, on
a schedule and under `--force` alike (`SourceReader` in `crates/app/src/source.rs`). A file
rewritten between the two is then new rows under an old version: the next tick sees the version
move and reads them once more, which costs one read. The other order would put old rows under a
new version, and every later tick would compare equal and call them current. A version can be a
little behind its rows, and never ahead of them.

A bucket relies on the order too: `version()` keeps the listing it made, and the `load()` that
follows reads the objects of that listing. It asks for another only when `all` listed more than
one page and holds bytes from before, to be sure they are still the ones listed.

## Quickstart

In a manifest — `csv` is the short form of `file`:

```toml
[[source]]
name = "sales"
csv = "sales.csv"          # relative to the manifest, never to the working directory
refresh_secs = 300

[[source]]
name = "orders"
sql = { dsn_env = "ORDERS_DSN", query = "select id, region, version from orders", watch = "version" }
```

In Rust:

```rust
use dagpane_connect::{FileSource, FileFormat, Source};
use dagpane_core::frame::TableBuilder;

let source = FileSource::new("examples/sales.csv", FileFormat::Csv);
let before = source.version()?;
let frame = source.load(Box::new(TableBuilder::new()))?;

assert_eq!(source.version()?, before);   // nothing touched it, so nothing is re-read
```

```sh
cargo test -p dagpane-connect
cargo test -p dagpane-connect --features http,compressed
cargo test -p dagpane-connect --features bucket,parquet   # against a stand-in for S3 on localhost
cargo test -p dagpane-connect --features snapshots,bucket # a store of snapshots, on both kinds
DAGPANE_TEST_PG_URL=postgres://user@127.0.0.1:5432/postgres \
  cargo test -p dagpane-connect --features sql
DAGPANE_TEST_MYSQL_URL=mysql://root:secret@127.0.0.1:3306/dagpane \
DAGPANE_TEST_MARIADB_URL=mariadb://root:secret@127.0.0.1:3307/dagpane \
  cargo test -p dagpane-connect --features sql --test mysql
```

The SQL tests skip loudly rather than silently when no database is named, and CI sets
`DAGPANE_REQUIRE_PG` and `DAGPANE_REQUIRE_MYSQL` so that a skip there is a failure.

## Errors, and the one question a scheduler has

Four variants, flat rather than a chain of wrapped causes: a person reading one is deciding
whether the problem is theirs or the source's, and three levels of `source()` to reach
"connection refused" is three levels between them and that answer.

`Unreachable` is a source that did not answer and `Unreadable` one whose answer is not rows.
`Refused` is a source that is fine and whose rows are no longer the ones the app was built for:
a column lost, or of another type. `Misconfigured` is the one that nothing at the source can
fix — a URL that is not a URL, a statement that is not one `select`, a format this build was not
compiled with. `SourceError::is_retryable` says which of them waiting alone may cure, and that is
`Unreachable` only; the answer is here once, so that no scheduler has to match on variants to get
it. `dagpane`'s own schedule does not ask: it reads every source again at its next tick, whatever
went wrong, since a file or a table can be put right while it runs.

`Source::describe` is what every one of those errors renders, so **it must never carry a
credential.** A DSN's password, a token in a query string, a bearer header: each
implementation states what it redacts, because this string ends up in a log that ends up in a
bug report.

## Deliberately absent

No async runtime a caller has to supply, no socket this crate listens on, and nothing above
`dagpane-core` in the dependency arrow — `connect` does not know what a pane is.

No reader of a table format, a queue or a database's log. An Iceberg or Delta table is read by
the engine that owns it, a topic by a sink that writes files, a log by a tool such as Debezium
whose feed `ChangesSource` folds.
