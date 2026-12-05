# Customising a dashboard

What a viewer can change, what an author can change, and what nothing yet can. Everything
here was read out of the manifest compiler, the CLI and the embedded client in this
repository, and every command shown was run against the binary built from it.

**The short version.** A dashboard is one TOML file. A viewer moves the controls its author
declared and can send the result to somebody as a link; an author changes the file and
restarts. Layout, colours and number formatting beyond a metric's own options are not
configurable in this version.

---

## The viewer

A viewer can move any control the author declared — sliders, dropdowns, number boxes,
checkboxes and text boxes — and read the result.

**Their filters are in the address bar.** The client keeps the viewer's own input values in
the URL fragment and rewrites it as they go, so a filtered dashboard is a link they can send
to somebody. Two consequences worth knowing:

* It uses `replaceState`, so dragging a slider does not fill the back button with every value
  it passed through.
* It is the fragment, never a query string, so the values are not sent to the server on the
  request line and do not land in a proxy log.

Reloading the page restores whatever is in the URL, and a bare URL restores the manifest's
defaults.

What a viewer still **cannot** do:

* rearrange, resize or hide panes;
* add a chart, or change a chart's type;
* choose a colour scheme — the page follows the operating system's light or dark setting and
  offers no toggle;
* save a named view. The link is the only thing they can keep.

---

## The author

The author edits the manifest and restarts. `dagpane run` reads sources at start-up — and again
every `refresh_secs`, for a source that names one — and shares them across every session,
which is what makes a hundred viewers a hundred vectors of values over one allocation per
source — the *source*, measured; the frames a cell computes are per viewer and are not free.
There is no hot reload of the manifest.

```console
$ cd examples
$ dagpane check apps/13-weekly-review.toml     # compile it; errors name the cell and the step
$ dagpane graph apps/13-weekly-review.toml     # the shape, before anything runs
$ dagpane explain apps/13-weekly-review.toml --set region=north   # what one change costs
$ dagpane run   apps/13-weekly-review.toml     # serve it
$ rustup target add wasm32-unknown-unknown                               # once
$ cargo build -p dagpane-wasm --target wasm32-unknown-unknown --release   # …or build the engine
$ dagpane export apps/13-weekly-review.toml --out dist \
    --wasm ../target/wasm32-unknown-unknown/release/dagpane_wasm.wasm   # and ship it with no server
```

Unknown keys are rejected rather than ignored, so a misspelt option is an error at `check`
time and never a setting that silently does nothing.

`dagpane host <dir>` serves every manifest in a directory from one process, routed by the
`Host` header, and recompiles an app when its file changes — so in that mode editing a
manifest is the deploy.

`dagpane export` writes the same page with the engine compiled into it and the rows inlined:
a folder for any static host, with the same controls and the same counts. It has to be
**served over `http://`** — a browser refuses to load modules and WebAssembly from a
`file://` origin, and the page tells you so if you try. `python3 -m http.server` in the folder
is enough. What it does not have is what a server was doing — no sign-in, no scheduled
refresh, no HTTP or SQL sources — and it is as big as its data, which the command prints.

The engine is not inside the `dagpane` binary, which is why the `cargo build` comes first —
from the same source as the binary, because the page's glue comes from the binary and the
module from that build, and the two have to agree. `export` looks for the module at
`target/wasm32-unknown-unknown/release/dagpane_wasm.wasm` relative to the directory it runs
in, which finds one only at the workspace root; from `examples/`, as above, or from an
installed `dagpane` anywhere else, pass `--wasm`.

---

## 1. The heading

```toml
[app]
title = "Weekly business review"
subtitle = "26 weeks, four regions, three segments"   # optional
```

## 2. The controls

Five kinds. Each sets a cell of the same name; `label` is what the viewer reads.

| kind | options | notes |
|---|---|---|
| `slider` | `min`, `max`, `step`, `default` | all four required |
| `number` | `default`, optional `min`, `max` | a typed box rather than a track |
| `select` | `options`, `default` | `default` must be one of `options` |
| `checkbox` | `default` | sets a boolean cell |
| `text` | `default`, `placeholder` | free text; pairs with the `contains` filter |

```toml
[[input]]
name = "region"
label = "Region"
select = { options = ["all", "north", "south", "east", "west"], default = "all" }

[[input]]
name = "min_amount"
label = "Minimum order value"
slider = { min = 0.0, max = 800.0, step = 25.0, default = 0.0 }
```

## 3. Where the data comes from

```toml
[[source]]
name = "sales"
csv = "sales.csv"              # short form of file = { path = "sales.csv", format = "csv" }
```

Paths are relative to the manifest's own directory, never to the directory you started the
process from, so an app behaves the same wherever it is launched. Six forms:

| form | needs |
|---|---|
| `csv = "…"` or `file = { path, format, max_rows, max_bytes, columns }` | nothing; `format` is `csv` or `parquet`, defaulting to the extension (Parquet needs the `parquet` feature, on in a released binary); `max_rows` and `max_bytes` bound a Parquet file, and `columns` names the ones it reads (see below) |
| `http = { url = "…", format = "…", bearer_env = "…", max_rows, max_bytes, columns }` | a binary built with the `http` feature; `format` is `csv` (the default) or `parquet`; `bearer_env` is optional; `max_bytes` caps the body, `max_rows` and `columns` a Parquet body |
| `sql = { dsn, query, watch }` | a binary built with the `sql` feature |
| `bucket = { uri = "s3://…/prefix/", select, match, ready, … }` | a binary built with the `bucket` feature; the objects under a prefix of an S3-compatible store (see below) |
| `push = { window, max_rows, coalesce }` | a program that embeds dagpane to append batches to it, and a `[[source.column]]` declaration; rows an application sends rather than rows read from somewhere, held for a `window` of 7 days at most (see below) |
| `refresh_secs = N` on any source | nothing: a running `run`, `serve` or `host` re-reads it every N seconds while anybody is viewing the app, puts the rows in the shape the app holds (a column added upstream is dropped and named, a reorder absorbed) and refuses rows that lost or retyped a column it holds; the page labels each pane with the age of what it shows, and says when a refresh is failing (see below). `dagpane refresh` re-reads regardless |
| `[[source.column]]` entries on any source | nothing: the columns it declares, which every read is held to (see below) |
| `order_by = ["…", …]` on any source but `push` | nothing: every read is sorted by these columns, ascending, nulls last, before anything weighs it, so the same rows exported in another order are the same data and nothing reruns. Opt-in, since it is a sort per read (one pass over the key when the rows already arrive in order). On a declared source it names declared columns. `dagpane check` warns when the key leaves rows tied, since those keep the file's order |

A server that wants a token gets one from the environment, never from the manifest or the URL.
`bearer_env` names the variable; each request reads it and sends `Authorization: Bearer <value>`,
so a rotated token is picked up by the next refresh:

```toml
[[source]]
name = "revenue"
http = { url = "https://data.example.com/v1/export?path=/marts/revenue.parquet&fmt=csv", bearer_env = "DATA_TOKEN" }
```

```console
$ DATA_TOKEN=… dagpane run app.toml
```

An unset variable is an error that names it, and nothing is sent in its place. A bearer token
is sent over `https://`, or over `http://` only to this machine (`localhost`, `127.0.0.1`,
`[::1]`); `http://` to anywhere else is refused when the app compiles. Such a request also
ignores `HTTP_PROXY` and `ALL_PROXY`, which would otherwise carry the token in clear text to the
proxy; over `https://` a proxy only tunnels encrypted bytes and is still used. A redirect never
carries the token on.

A mart is usually Parquet, and dagpane reads it directly — from disk, or from an export
endpoint that serves Parquet. `format` is named for a URL, never guessed: one endpoint answers
both at one path.

```toml
[[source]]
name = "revenue"
file = { path = "marts/revenue.parquet" }   # or format = "parquet" for another extension

[[source]]
name = "channels"
http = { url = "https://data.example.com/v1/export?path=/marts/channels.parquet&fmt=parquet", format = "parquet", bearer_env = "DATA_TOKEN" }
```

What a Parquet source maps, and what it refuses (by the column's name, before reading a row):

| in the file | in dagpane |
|---|---|
| integers, including unsigned (a `uint64` past `i64::MAX` is refused, never wrapped) | `int` |
| floats, and decimals up to 128 bits (a stated precision trade-off) | `float` |
| booleans | `bool` |
| strings | `text`, kept dictionary-encoded where the file and the backend allow |
| dates; timestamps | `text`: `2026-11-12`; `2026-11-12T12:00:00Z` (`Z` when UTC-adjusted), which a `line` pane's date axis plots |
| nested columns, binary, times of day, durations, intervals | refused |
| codecs other than Snappy, zstd or none; the `DELTA_BYTE_ARRAY` encoding | refused |

A Parquet source is **bounded**: by default a million rows and 256 MiB, both for the file and
for what reading it takes. A source sets its own with `max_rows` and `max_bytes` (bytes, as an
integer: `max_bytes = 536_870_912` for 512 MiB). On a CSV `file` both are an error, because a
CSV is read whole and nothing would keep them. On an `http` source `max_bytes` caps the body of
either format, CSV included, and `max_rows` is for Parquet only.

A file larger than `max_bytes` is refused before it is read, unless the source names its
`columns` (below). Otherwise it is read once, whole,
and what parsing and decoding it then take is checked before it is allocated:
- the footer and every page header, against the bytes that hold them;
- the row count;
- the pages decoding holds at once;
- an estimate of the frame.

Text that a file stores compactly but that would expand once decoded — one long string
repeated on every row, for example — is counted the way it will be held, and refused by name
when it would not fit. Where a header cannot say how far text expands, its keys are counted
first. A footer or page header whose numbers do not add up is refused as malformed, never
believed. A dashboard is meant to read an aggregated table; the raw events belong in the
explorer.

A Parquet source can **read only the columns it names**, in the order the app should see them:

```toml
[[source]]
name = "orders"
file = { path = "marts/orders_daily.parquet", columns = ["day", "region", "revenue"] }
```

The other columns are never read off disk, never decoded, never counted against `max_bytes`,
and never a reason to refuse the file — a nested column, a codec dagpane does not take or a
page too large for the limit only matter in a column that is read. A file refused for a column
dagpane does not map says so and suggests `columns`. dagpane reads the file's footer, then only
the named columns' bytes, and `max_bytes` holds those: a file far larger than `max_bytes`
loads when the columns named are small. An `http` source still fetches the whole body, which
`max_bytes` must hold. A name the file does not have is refused when the app compiles, with the
closest name it does have; so is an empty list, a name given twice, and `columns` on a CSV,
which is parsed whole. A cell that reads a column the list leaves out fails the same way it
would for any missing column, naming it.

A **bucket prefix** is many objects, and a source is one table, so it says which:

```toml
[[source]]
name = "orders"
refresh_secs = 900

[source.bucket]
uri = "s3://acme-lake/marts/orders_daily/"
match = "*.parquet"
ready = "_SUCCESS"
region = "eu-west-1"
access_key_env = "LAKE_KEY_ID"
secret_key_env = "LAKE_SECRET"
```

| field | |
|---|---|
| `select` | `newest` (the default): the newest object matching `match`. `all`: every one, in key order, concatenated — of one format and one set of columns and types, or refused naming the object and the column. `key`: the one object the URI names |
| `match` | objects by the last part of their key, `*` any run and `?` any one character. Omitted: every object whose name does not start with `_` or `.` |
| `ready` | a marker beside the prefix that must be present and no older than what is read. Until it is, the prefix is mid-publish: the app does not compile against it, and a refresh keeps the rows it has and looks again next time. It is only as good as the publisher's half of it: remove the marker before changing the prefix, write it after the objects |
| `access_key_env`, `secret_key_env`, `session_token_env` | the **names** of the environment variables holding the credentials, read at each request. Neither named: requests go unsigned, for a public bucket |
| `region`, `endpoint` | the store's region (`us-east-1` by default), and an origin for a store other than AWS's (MinIO, R2), addressed path-style. Credentials never go over plain `http` to another machine |
| `format`, `max_rows`, `max_bytes`, `columns` | as a file's. `max_bytes` holds what is read of every object selected; with `columns`, a Parquet object's footer and those columns' chunks are fetched by ranged requests |

A poll costs one listing: the source's version is the digest of the objects it selects and
the marker, so a prefix that publishes daily moves its bytes once a day however often it is
checked. Every read names the ETag the listing gave (`If-Match`), so an object replaced while
it is read is refused and read again at the next refresh, never read half old and half new. A
store that gives an object no ETag has it read whole, in one response; reading it by its
`columns` would take ranges no ETag pins to one version, and is refused.

**A bucket source reads files, not tables.** It has no Iceberg reader, so it does not apply an
Iceberg table's row deletes, and the data files under such a table's prefix are not the table.
Read an Iceberg table that has deletes through an export that applies them (for example
Lakeleto's `/v1/export`, as an `http` source), not as raw files.

A source can **declare its columns**, and every read of it is then held to the declaration:

```toml
[[source]]
name = "orders"
csv = "orders.csv"

[[source.column]]
name = "region"
type = "text"

[[source.column]]
name = "revenue"
type = "float"
```

The app is checked against the declared columns, in the declared order, so they are the only
ones a cell can name. Each read is held to them, both when the app compiles and at every refresh:

| a read that | |
|---|---|
| is missing a declared column, or has it as another type | refused, naming the column, the declared type and the columns the read has. `dagpane check` fails; a refresh keeps the rows the app had and says why |
| has a column the declaration does not name | read without it; `dagpane check` and the refresh say which were dropped. A Parquet source that names no `columns` reads only the declared ones, so an undeclared column is never read at all, one dagpane does not map (a nested one, say) included |
| has the declared columns in another order | read, in the declared order |
| has `int` where `float` is declared, or a column with no value in any row | read as the declared type. A CSV column of whole numbers is inferred as `int`, and an empty one as `text`, whatever the column means |
| has a column of numbers, or of `true`/`false`, where `text` is declared | from a CSV, read as written: the reader is told before it parses, so a zip code keeps its leading zero. From a source whose types are its own (Parquet, SQL), refused |

```console
$ dagpane check app.toml
dagpane: Orders — 2 cells (0 inputs, 1 computed), 1 panes
  1 data source(s) loaded at start-up and shared by every session
  orders: declares 2 column(s); a read missing one, or holding one as another type, is refused
  orders: dropped 2 undeclared column(s): day, channel
  ok

$ dagpane check app.toml        # after the producer dropped `revenue`
dagpane: app.toml: source `orders`: what it read is not what it declares: column `revenue` is missing — declared float; the source has 3 columns: day: text, region: text, units: int
```

`type` is `int`, `float`, `text` or `bool`. A declaration is checked on the rows, after the
reader, so it works the same on every kind of source once the reader has taken them. It also
tells the reader two things first: a CSV reads its `text` columns as written, and a Parquet
source that names no `columns` reads only the declared columns. One that names `columns` must
name every declared column, and may name more, which are read and dropped. What a reader refuses
first is still refused: a Parquet column dagpane does not map that `columns` names, and, for a
bucket with `select = "all"`, any object whose columns as read differ from the first object's —
every column of a CSV object, the declared ones of a Parquet object. Without a declaration a
source is read as it is, and a refresh refuses any change to its columns, an added one included:
a producer that adds columns is the reason to declare.

**A page says how old its numbers are.** Under `run`, `serve` and `host`, in an app with a
`refresh_secs` on any source, each pane over a source is labelled with the age of the rows it
shows — *as of 14:02*, with the date when it is not today — and a pane over two sources takes the
older. The age is the view's: when the rows it rests on were first read. New rows that change
none of a viewer's panes still move their view onto them, so the age moves and nothing is
repainted; a refresh that reads the same rows again moves neither — unless they come back as
another version of their table, which moves the age and the label below and still repaints
nothing. When a refresh fails, the panes
keep the last good value, dimmed, and say *refresh failing*. The page is told when a source starts
failing, when it fails for a different reason, and when it stops — and nothing more while it goes
on failing for the same reason, however many ticks that is. A failing pane reads *showing the rows from 14:02 · refresh failing since 14:05:* and why.
What the page is told is a code — *could not be reached*, *its answer could not be read*,
*sent rows missing a column this page reads, or with one changed* — never the error itself, which names hosts, paths and queries;
the whole error goes to the server's log, as it always has.

**And which table it reads, when the rows say.** A source whose rows say what they are labels
its panes with the table, its version and when it was made, under the age: *marts/revenue ·
v20261130T040000Z · made 30 Nov 04:00*. Two kinds of source say it today, both of tables
Lakeleto wrote: an `http` source of Lakeleto's `/v1/export`, from the `lakeleto-provenance` and
`lakeleto-mart` headers of the read that brought the rows, and a Parquet `file`, from its
footer. A dashboard of `<mart>@latest` says which version each refresh brought it, and a
version promoted with exactly the rows of the one before moves the label and repaints nothing.
A version withdrawn from its mart and read by its name is marked *(withdrawn)*.

- **The label is the rows' own.** It comes from the read that brought them, never a second
  request, so it cannot name rows the page does not hold. It is what the source says of them,
  not a proof: any server an `http` source reads can send the same headers, and is trusted to
  name its tables as far as it is trusted for the rows. One that will not parse, is too long
  (a table over 256 characters, a version over 64) or holds a control character is left out,
  and the rows load as they always did.
- **It names no address.** Where a source lives, and the query that reaches it, are the
  server's to know; a page is told the table's name and not where to find it.
- **An embed is not told it.** A page embedded on somebody else's site is told how old its rows
  are and whether a refresh is failing, and nothing of the names of the tables behind it: those
  are the dashboard author's to put on another site, not this server's.
- **`dagpane refresh --json`** reports it per source, as `label`.

**A source that declares its columns and has a `refresh_secs` can start without its rows.** If
its first read fails because it could not be reached or its answer could not be read, the app
compiles against the declaration instead, `run` says so on stderr, and its panes read *never
loaded · could not be reached · retrying every 60 s* — no value and no zero — until a scheduled
read succeeds. `dagpane check` and `dagpane export` still fail on it, naming the source: a
check is the one place that has to read every source, and a bundle has no schedule to read it
later. A source with no declaration, or no schedule to read it again,
fails the compile as before, and so does one configured in a way no retry can fix.

**A `push` source is written to, not read.** It is a window an application appends batches of
rows to, and the app reads it like any other source:

```toml
[[source]]
name = "orders"
push = { window = "24h", max_rows = 100000, coalesce = "5s" }

[[source.column]]
name = "region"
type = "text"

[[source.column]]
name = "amount"
type = "float"
```

- **It is bounded, and both bounds are required.** A batch that would take the window over
  `max_rows` is refused, naming the source, and nothing in it is kept: aggregate before pushing, or
  shorten the window. Batches that arrived more than `window` before a new one leave the window as
  it arrives; a batch stamped before one the window was already given counts as arriving with it,
  so batches leave in the order they came. A window no batch reaches keeps its last rows. Spans
  are a whole number followed by `s`, `m`, `h` or `d`, and `window` is 7 days (`"7d"`) at most:
  a longer one is refused when the app compiles. A window is what a live page shows, not a
  history: to keep the events, also land them with a writer such as shapeshift.
- **Its age is when its rows were read, not when they arrived.** A pane over a pushed source is
  labelled with the time the app last read new rows from the window. Batches that land while
  somebody is viewing are read within `coalesce`, so the two are close. Batches that land while
  nobody is viewing are read when the first viewer arrives, and labelled then.
- **It declares its columns.** A batch in any other columns is refused, naming both sets. Until a
  batch lands, the source is a table of no rows in those columns: an empty table, not *never
  loaded*.
- **A batch is applied once.** Each one carries an id its sender chose. Sent again with the same
  rows, as a retry is, it is dropped. Sent again with different rows, it is refused, naming the id.
  The window remembers the ids of the batches it holds; a batch that has left it can land again.
  An empty batch holds nothing, so it is acknowledged and not held, and its id is not remembered.
- **`coalesce` is its schedule** (5 s when not given, a day at most): while anybody is viewing
  the app, their page is brought up to date with the batches that landed, once per `coalesce` at
  most. `refresh_secs` does not apply. With nobody viewing, batches wait in the window, and **the first viewer back
  opens on them**, not on what the last viewer saw.
- **Nothing in `dagpane run` or `serve` appends to it**, and `dagpane check` says so. A program that
  embeds dagpane does: `app.push("orders")` is the window, and `append(batch_id, rows, arrived)`
  lands a batch. The hosted ingest API — a key, a data contract, a `POST` per batch — is not part of
  this repository.

A table Lakeleto wrote carries its provenance in the footer (`lakeleto.provenance`: which
table, created when, how many rows); `dagpane_connect::parquet::provenance_file` reads it
without touching a row, and a load labels its panes from the footer it read (see *And which
table it reads*, above).

The browser build (`dagpane export`'s static page, `dagpane-wasm`) reads CSV: it is handed
text, and Parquet is binary.

The published container image is built without `http`, `sql` and `bucket`, and says so rather
than failing at run time:

```console
$ dagpane check http.toml
dagpane: http.toml: source `s`: this build cannot read https://example.com/a.csv:
         it was compiled without the `http` feature (`cargo build --features http`)
```

## 4. What the data does

A cell starts `from` a source or another cell and applies steps **in the order written** —
`limit` before `sort` and `sort` before `limit` mean different things, as they should.

| step | what it does |
|---|---|
| `filter` | keep rows where `column op (value \| param)` holds |
| `derive` | add a column computed per row: `{ name, expr }` |
| `join` | join another cell's table: `{ with, on \| left_on + right_on, how, suffix }` |
| `select` | keep these columns, in this order |
| `sort` | `{ column, descending }` |
| `limit` | keep the first n rows |
| `group_by` | `{ by = [...], agg = [...] }` — `count`, `sum`, `mean`, `min`, `max` |
| `scalar` | pull one value out: `{ column, row }`. Ends the pipeline |
| `count` | the row count as a number. Also ends the pipeline |

Filter operators are `eq`, `ne`, `lt`, `le`, `gt`, `ge` and `contains` (substring, text
columns only, case-sensitive). A null is equal to nothing, itself included, so no comparison
keeps a null row.

**Three of these write edges, and only these three** ([ADR-0001](adr/0001-declared-edges.md)). A filter's `param`, an expression's
`$control` reference and a join's `with` are where a dependency is declared, which is why a
misspelling in them is a compile error rather than a silently empty table.

```toml
[[cell]]
name = "filtered"
from = "sales"

[[cell.step]]
filter = { column = "amount", op = "ge", param = "min_amount" }

# `skip_when` is how a dropdown gets an "everything" option without a conditional: when the
# control holds this value the step does nothing, so the cell produces the value it already
# had — and the panes below it are not repainted.
[[cell.step]]
filter = { column = "region", op = "eq", param = "region", skip_when = "all" }
```

Derived columns are ordinary arithmetic over the row, and they stack:

```toml
[[cell.step]]
derive = { name = "margin", expr = "monthly_revenue - support_cost - infra_cost" }
[[cell.step]]
derive = { name = "margin_pct", expr = "margin / monthly_revenue * 100" }
```

An expression reads a control by writing `$name`, and that `$` is the edge:

```toml
derive = { name = "verdict", expr = "if(margin_pct >= $target_margin, 'clears', 'below')" }
```

A `derive` with no `$` in it depends on no control, so no control can make it recompute.
Expressions are not SQL and do not become SQL: [ADR-0005](adr/0005-sql-lowers-to-the-verbs.md)
has the argument for lowering a query to these verbs rather than inferring edges from text.

A join names the cell it joins with, and `how` is required with no default — `inner` is
SQL's default and choosing it silently is how a page loses rows nobody asked it to lose.
`inner`, `left`, `semi` and `anti` are the four.

## 5. What the page shows

Panes appear **in the order they are written**. Every pane names a `cell` and may take an
`id` and a `title`; two panes may show the same cell.

| pane | options |
|---|---|
| `metric` | `label`, `decimals`, `prefix`, `suffix` |
| `table` | `max_rows` (50 by default — a wire cap; a truncated table says so) |
| `bar` | `label_column`, `value_column` |
| `line` | `x_column`, `y_column` — the `sort` step decides the line's direction. `x_column` is numeric, or text holding ISO-8601 dates (`2026-11-09`, `2026-11`, `2026-11-09T12:00:00Z`), spaced by time so a missing month is a gap |
| `text` | none |
| `custom` | `renderer`, `columns`, `max_rows` (500), `options` — see below |

```toml
[[pane]]
cell = "revenue"
metric = { label = "Revenue in view", prefix = "$", decimals = 0 }

[[pane]]
cell = "per_week"
title = "Revenue by week"
line = { x_column = "week", y_column = "revenue" }
```

### 5b. A drawing the runtime does not have

Those five are the ones the runtime knows about. Anything else — a heatmap, a treemap, a
sankey, a map — is a `custom` pane and a JavaScript file, and **no Rust and no rebuilt binary**.

```toml
[app]
title = "Fleet"
renderers = ["renderers/heatmap.js"]      # relative to this manifest

[[pane]]
cell = "latency_by_hour"
title = "p99 by hour"
custom = { renderer = "heatmap", columns = ["day", "hour", "p99"],
           options = { low = "#f7f4ea", high = "#2f6f4f" } }
```

```js
// renderers/heatmap.js
window.dagpane.renderer("heatmap", (view, options, el) => {
  // view.data === "table"  -> view.head [{name, type}], view.rows [[value, …]], view.total_rows
  // view.data === "scalar" -> view.value {kind, v}
  // options                -> this pane's `options` table, verbatim
  // el                     -> an empty <div> to fill
});
```

`examples/renderers/heatmap.js` is a complete working one, written to be read.

Four things to know, because they are the difference between an extension point and a hole:

* **`columns` is a wire economy, not a compute one.** It decides how much of the answer
  crosses the socket — worth setting on anything wide — but the cell still computes every
  column it was written to compute. To narrow the *computation*, put a `select` in the cell;
  that is what sub-node invalidation reads.
* **`options` is opaque.** Write whatever TOML your renderer wants; it arrives as JSON with
  nothing in between giving it a meaning. It rides the pane, which the client is sent once,
  so it never appears in a patch.
* **A column you name that is gone is an error, not a missing series.** The pane says so. A
  chart quietly drawing three of its four series is the failure this whole project is
  arranged not to have.
* **The engine still decides what goes on the wire.** A renderer is handed the answer and an
  element; it is never on the path that produces one. So a custom pane whose view did not
  change is still absent from the patch, and a renderer that throws takes out its own pane
  and nothing else.

Scripts are read when the app is compiled, so `dagpane check` fails on one that is missing
rather than a page loading with a blank card — and a restart picks up an edit, the same way a
manifest edit needs one. A renderer path must be relative, must not climb out of the app's
directory, and must not be a URL: a renderer is served with the app, never fetched from
somewhere else.

---

## A worked change

Add a pane to the weekly review showing the worst week in the current slice.

```toml
# 1. a cell: the smallest weekly revenue in view
[[cell]]
name = "worst_week"
from = "per_week"
[[cell.step]]
sort = { column = "revenue", descending = false }
[[cell.step]]
scalar = { column = "revenue", row = 0 }

# 2. a pane for it, placed where you want it read
[[pane]]
cell = "worst_week"
metric = { label = "Worst week in view", prefix = "$", decimals = 0 }
```

```console
$ dagpane check apps/13-weekly-review.toml
dagpane: Weekly business review — 15 cells (3 inputs, 11 computed), 10 panes
  1 data source(s) loaded at start-up and shared by every session
  ok

$ dagpane explain apps/13-weekly-review.toml --set region=north
  epoch 2 — looked at 10 of 15 cells
    ran      worst_week           changed
  5 cell(s) never looked at: weekly, segment, from_week, company_revenue, company_new_accounts
  patch: 8 of 10 panes — ... , worst_week
```

`worst_week` reads `per_week`, which is downstream of the region control, so it recomputes
and its pane is sent. Had it read the source directly it would never have been looked at —
which is how the two company totals on that page stay still while everything around them
moves. **Where you attach a cell is the whole decision**, and `explain` is how you check it
before anyone else sees the page.

---

## What is not customisable in this version

Each of these is a question somebody asks on the first day.

**Layout.** The controls column is a fixed 260px and panes flow into an automatic grid. A
table or line pane always spans the full width; a metric or bar pane takes one column. Pane
width, height, position and grouping are not settable.

**Colours, fonts and branding.** The whole front end is one HTML file compiled into the
binary. There is no stylesheet to override, no CSS injection and no theme setting. Changing
the look means editing `crates/serve/src/client.html` and rebuilding — with one exception:
a `custom` pane's renderer owns its own appearance and can inject a stylesheet for itself,
which is what `examples/renderers/heatmap.js` does.

**Number formatting beyond a metric's own options.** A `metric` takes `decimals`, `prefix`
and `suffix`; nothing else does. Tables and bar charts print non-integers to two decimal
places, and there are no thousands separators anywhere — a large metric renders as
`$15418974`, not `$15,418,974`.

**Charts, out of the box.** The five built-in panes take no series colours, axis titles,
stacked or multi-series options, and there is no pie chart. What there *is* instead of a
growing list of options is §5b: a `custom` pane hands the drawing to a script you write, so a
stacked bar with your own palette is a file rather than a feature request. That is a real
answer and not a deflection — but it is JavaScript, and if what you wanted was one more TOML
key then this version does not have it.

**Per-viewer state beyond the link.** No saved views and no per-user defaults. Sign-in, where
an operator has configured it, decides *whether* someone may open an app — not what they see
inside it. [SECURITY.md](../SECURITY.md) has what is and is not protected.

**Where a cell runs — written, checked, not yet served.** A `[[cell]]` or `[[input]]` takes
`place = "client"`, and `dagpane check` reports the cut it makes:

```
  placement: 4 cell(s) in the page, 2 on the server
  frontier: 1 cell(s) cross the wire — sales
  1 of 1 control(s) would be answered without the network — min_amount
```

The rule is that placement is **monotone**: a cell on the server may not read a cell in the
page, and a manifest that breaks it is refused by edge name. `examples/apps/20-placed.toml`
is the worked example.

What the conditional mood is hiding: **`dagpane run` and `dagpane export` do not serve a split
yet.** They compile the cut, check it, report it, and then evaluate every cell on their own
side — so today `place` is a manifest you can validate rather than a deployment you can make.
`ROADMAP.md` §4 lists what is left.

---

## Generating the manifest instead of writing it

Both of these produce the same TOML, so everything above still applies.

* **From a notebook.** `examples/notebook/` shapes data in Python with pandas, polars or
  plain rows, declares a `Panel`, and writes one CSV per source plus an `app.toml`. It proves
  an interaction is cheap with `.explain()` before anyone opens a browser, and after that the
  kernel is not in the loop.
* **From object storage.** `examples/bucket/` follows a bucket: sync, compile, and swap the
  snapshot only if it changed *and* it compiles. A half-finished upload never reaches a
  viewer, and an unchanged bucket causes no restart.

Nineteen worked apps live in [`examples/`](../examples/README.md), grouped by who asks the
question, and `examples/tools/verify.py` runs one real interaction on every one of them.
