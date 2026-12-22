# Customising a dashboard

What a viewer can change, what an author can change, and what nothing yet can. Everything
here was read out of the manifest compiler, the CLI and the embedded client in this
repository, and every command shown was run against the binary built from it.

**The short version.** A dashboard is one TOML file. A viewer moves the controls its author
declared and can send the result to somebody as a link; an author starts from a CSV with
`dagpane new`, edits the file under `dagpane run --watch`, and sees each save in the open page.
The author sets the page's theme and each pane's width, height and accent
(§5c); a viewer can then rearrange, resize, hide and recolour the page for themselves, in
their own browser, without changing anything for anybody else. Fonts, branding and number
formatting beyond a metric's own options are not configurable in this version.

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
defaults — or the viewer's chosen view, below.

**Their views are one click away.** Above the controls, the page lists the app's views (§5e)
and the viewer's own: each is a whole state of the controls under a name, and clicking it sets
every control at once — what it names, and every other control back to its default. The one
that matches what is on screen is highlighted. **Save current view…** keeps the current
filters under a name in this browser (saving under a name already used replaces that view),
**×** deletes one of theirs, and **☆** makes a view the one this page **opens with**: a bare
address then opens straight on it, in the server's first pass rather than after it. A link
that carries filters still opens on exactly those — somebody is showing them something. If
an author's view they open with changes, the page opens on it as it is now; while the server
does not offer it — removed, or an older release mid-rollout — the page opens at the defaults,
and opens with it again if it comes back. The star remembers whose view it is, so a view of
their own keeps its star if the author later adds one of the same name. A view that sets more
than the 4 KB of filters a page can open with can still be chosen, but not starred. Like their
layout, their views never leave their browser.

**Their layout is in their browser.** The **Customize** button opens a drawer where a viewer
can:

* switch the scheme (system, light or dark), the density (comfortable or compact) and the
  accent colour;
* set any pane's width (1 to 12 columns, or the page's own choice), height, and accent;
* hide a pane, and reorder panes — by dragging them on the page or with the list's arrows;
* where the app has sections (§5d): switch between tabs and stacked, collapse a section, or hide
  a whole one. Panes reorder within their own section; which section a pane is in is the
  author's;
* **Copy layout** as JSON and **Load layout** in another browser, to hand an arrangement to a
  colleague. A pasted layout is all or nothing: anything the page would have to drop — an
  unknown key, a colour that is not hex, a width of 13 — refuses the whole paste with the
  reason, and the arrangement on screen is kept;
* **Copy as manifest**: the same choices as TOML for the app's author to paste in, which is how
  one analyst's arrangement becomes everybody's default (§5c);
* **Reset to app's**, back to exactly what the manifest says.

**Sharing what they see.** **Share** in the header copies the page's link — which carries
their filters, so it opens what they are looking at — or, on a phone, opens the phone's own
share sheet; it says which filters the link opens. Where the browser refuses the clipboard (a
page served without TLS on a LAN), the link is shown selected to copy by hand. **Print or save
as PDF** lays the page out for paper: every section, stacked and open, under a line naming the
app, the filters and when it was printed, without the controls, buttons or stats line. Panes and
sections they hid stay hidden. Their layout is not in the link: how a page is arranged stays
theirs.

**On a phone, the panes come first.** Below 760px wide the page is one column: the panes, full
width, under a single **Filters & views** line that says what is applied — the view the screen
shows, or how many filters are set — and opens the views and controls when tapped. Choosing a
view folds them away again to show the result. Nothing about a wide screen changes.

**What moved since they last looked.** Each headline number says how it changed since that
viewer last saw it on an earlier day — `▲ 4.1% since yesterday 17:42` — under the same filters
(§5). It is theirs alone, like their layout: kept in their browser and never sent.

What they choose sits on top of the author's defaults, is kept in that browser's
`localStorage` for that app at that address, and is **never sent to the server**. Two things
follow, and both are deliberate. One viewer widening a table does not rearrange it for anybody
else. And no layout can change what an interaction computes or sends: a hidden pane is still
on the wire when its cell moves, so the stats bar's "panes sent" stays the truth about the
engine rather than about the screen. A page embedded in another site (`?embed=`) shows no
Customize button — the embedding page owns that layout.

Two tabs of the same app share one saved layout and keep each other current, so a change made
in one is never written back over by an older copy in the other. A viewer's change to a pane is
remembered with the cell that pane showed: if an author later reuses the pane's `id` for a
different cell, the old change does not follow it onto the new pane.

What a viewer still **cannot** do:

* add a chart, or change a chart's type;
* save more than one arrangement per app — the browser keeps one, and *Copy layout* is how to
  keep another;
* carry their arrangement to another browser except by copying it: it is not tied to their
  sign-in.

---

## The author

`dagpane run` reads sources at start-up — and again every `refresh_secs`, for a source that
names one — and shares them across every session, which is what makes a hundred viewers a
hundred vectors of values over one allocation per source — the *source*, measured; the frames
a cell computes are per viewer and are not free.

**Start from the data.** `dagpane new <dir> --from data.csv` writes `<dir>/app.toml`, chosen
from the CSV's columns:

* a dropdown for the first text column with 2 to 20 values, and a "minimum" slider for the
  first decimal column (a whole-number one only if there is none; a column named like an id,
  or with every value different, is never a measure);
* headline numbers — the row count and the measure's total;
* a breakdown by the dropdown's column, and a trend when a column holds ISO dates;
* 25 rows of the data — the largest first, when there is a measure to sort by;
* in three sections, with each pane's width set, and the source re-read every 5 minutes.

It is compiled against the CSV before it is written, so what it leaves behind always works, and
it never overwrites an existing manifest. The CSV is **referenced, not copied** — relative to
the manifest where they share a parent directory, absolute where they share nothing but the
root — and by the path you gave, so a `current.csv` symlink a pipeline repoints each morning
stays `current.csv`, and the dashboard shows that morning's file. If the dropdown's column has
a value `all`, "everything" is spelled another way so both stay selectable, and a column whose
name would repeat one of the starter's own (`data`, `total`, `min_amount`…) gets a suffix.
Everything it writes is ordinary TOML, commented, meant to be edited.

**Edit with the page open.** `dagpane run app.toml --watch` reloads on save: the manifest, the
renderer scripts it names, and the local files its sources read. A save that compiles reaches
every open page within about a second — it is the reconnect a page already makes when a
server restarts, so the page keeps its filters and its viewer's layout, including through a
rename of the app. A save that does **not** compile is printed with its line and the last
version that compiled keeps serving; the next save tries again. So does a save that compiles
but cannot read a source the open pages are showing — a database that blinks mid-save does not
empty a pane. A changed **renderer script** reaches open pages too: a page imports its
renderers again when it reconnects. Without `--watch`, a change to the manifest needs a restart.

```console
$ dagpane new dash --from examples/sales.csv
dagpane: wrote dash/app.toml — 5 panes in 3 sections, 9 cells, from examples/sales.csv (600 rows, 6 columns)
  control: Region (region, 4 values)
  control: Minimum amount (amount, 0.0 to 850.0)
next:
  dagpane run dash/app.toml --watch    # edit it; open pages show each save
```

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
| `metric` | `label`, `decimals`, `prefix`, `suffix`, `format`, `better`, `change`, `target` — see below |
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

**How a metric writes its number, and what it says moved.** `format` is `"grouped"` (the
default: `15,418,974` — digits grouped once there are five before the point, so a year stays
`2026`), `"plain"` (`15418974`) or `"compact"` (`15.4M`, three significant digits). A negative
number's sign goes before the prefix: `-$1,250`.

Under the number, each viewer sees how it moved since **they** last looked on an earlier day —
`▲ 4.1% since yesterday 17:42`, with the old value on hover. Nothing about it reaches the
server: what a viewer saw is kept in their browser, per app, pane and filter, and a filter they
have not looked at before has nothing to compare with yet. An embed draws no change line, and
is sent each metric exactly as it is shown — never the raw number behind a `compact` one. It is drawn in a neutral colour,
because the page cannot tell revenue from cost; `better = "up"` or `"down"` says which way is
good news and colours it. `change = false` turns it off for a number where "since yesterday"
means nothing — a control's own value, or a fixed target.

**A target says how far there is to go.** `target = 150000` puts "88% of $150,000 target" and a
bar to it under the number, the target written the way the metric is. With `better`, reaching
it is green and falling short is red — for `better = "down"` the target is a budget, met by
staying at or under it, so `target = 0` with `better = "down"` is "no errors"; without `better`
the bar is neutral, since 112% of a cost budget is not good news. What the page is sent is what
it draws — the target's text, a whole percent and a bar's fill — so an embed is told no more
than it shows.

```toml
[[pane]]
cell = "revenue_qtd"
metric = { label = "Revenue this quarter", prefix = "$", format = "compact", target = 4500000, better = "up" }

[[pane]]
cell = "p99_ms"
metric = { label = "p99 latency", suffix = " ms", decimals = 0, better = "down" }

[[pane]]
cell = "arr"
metric = { label = "ARR", prefix = "$", format = "compact", better = "up" }
```

Tables and bar charts group digits by the same rule, except in a column named like an id
(`id`, `order_id`, `customerId`), where `10234` is a name rather than a quantity. A decimal
column with any fraction in it writes every value to two places, so its values line up.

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
manifest edit needs one (`--watch` restarts for you). A page imports its renderers again each
time it connects, so after a restart or a deploy an open page draws with the new code; keep a
script to its `dagpane.renderer(...)` call and functions, because anything else it does at the
top level runs again on every reconnect. A renderer path must be relative, must not climb out of the app's
directory, and must not be a URL: a renderer is served with the app, never fetched from
somewhere else.

### 5c. How the page looks

Two optional pieces of the manifest set the page a viewer opens. Neither changes what any
cell computes or what goes on the wire — that is tested, not promised: the same interaction on
the plain and the styled example visits, runs and sends exactly the same things.

```toml
[app.theme]
scheme  = "dark"        # "auto" (the default: follow the viewer's system), "light", "dark"
density = "compact"     # "comfortable" (the default) or "compact"
accent  = "#b4532a"     # bars, lines, emphasis and the repaint flash

[[pane]]
cell   = "revenue"
metric = { label = "Revenue", prefix = "$", decimals = 2 }
layout = { columns = 6, accent = "#2f6f4f" }

[[pane]]
cell   = "region_totals"
title  = "Revenue by region"
bar    = { label_column = "region", value_column = "revenue" }
layout = { columns = 8, height = 320 }
```

| key | values | without it |
|---|---|---|
| `[app.theme] scheme` | `auto`, `light`, `dark` | `auto` |
| `[app.theme] density` | `comfortable`, `compact` | `comfortable` |
| `[app.theme] accent` | `#rgb` or `#rrggbb` | the page's own green, chosen to read in both schemes |
| `layout.columns` | 1 to 12, of a twelve-column grid | 12 for a table, line or custom pane (a renderer may opt out with `options.wide = false`); 4 for the rest |
| `layout.height` | 80 to 2000, in pixels; taller content scrolls inside the pane | as tall as its content |
| `layout.accent` | `#rgb` or `#rrggbb`; marks the pane's top edge too | the theme's |

**Colours are hex and nothing else.** A colour lands in a CSS custom property, and a property
that took any string would take `url(https://…)` — a page that loads from wherever the string
pointed. So `red`, `rgb(…)` and `var(…)` are refused at `check` time with the line number, the
server refuses them in a frame, and the page refuses them in a pasted layout. A colour picked
for a light page can vanish on a dark one, which is why the default accent is not a single
colour and why leaving `accent` out is often the right choice.

Every other value is checked the same way: `columns = 13`, `height = 20000` or an unknown key
fails `dagpane check` rather than being clamped or ignored. An empty `[app.theme]` or
`layout = {}` is the same as leaving it out, and an app that sets neither sends the opening
frame it always sent.

Panes are drawn in the order their `[[pane]]` blocks are written, so there is no `order` key:
reordering the blocks is reordering the page. A viewer's **Copy as manifest** writes the order
they chose as a comment, for exactly that reason.

### 5d. Sections and tabs

A page with many panes can group them. Each `[[section]]` names its panes, in the order it
draws them; `[app.layout]` says whether the sections are stacked down the page or shown one at
a time as tabs.

```toml
[app.layout]
sections = "tabs"        # "stacked" (the default) or "tabs"

[[section]]
title = "Headline"
panes = ["revenue", "order_count", "channel_count"]

[[section]]
id = "by-region"         # optional: derived from the title when left out
title = "By region"
panes = ["region_totals"]
collapsed = true         # stacked only: opens with its heading folded
```

| key | values | without it |
|---|---|---|
| `[app.layout] sections` | `stacked`, `tabs` | `stacked` |
| `[[section]] title` | the heading, or the tab's label; required | — |
| `[[section]] id` | `a-z`, `0-9`, `-`, `_`, 1 to 64 of them | the title, lower-cased, with every other run of characters as one `-`: "Revenue & Orders" is `revenue-orders` |
| `[[section]] panes` | pane ids, at least one | — |
| `[[section]] collapsed` | `true` | open |

**A pane no section lists is still drawn**, after the last section under **Other** — so a pane
added to the manifest and forgotten in the lists does not disappear. A pane listed in two
sections, an id that names no pane, two sections with one id, a section with no panes, and
`sections = "tabs"` with no `[[section]]` to make tabs from are each refused by `dagpane check`,
naming the section.

The section id is what a viewer's choices about it are kept under. A title with nothing to
derive an id from — one written entirely outside ASCII — needs an explicit `id`, and `check`
says so.

Sections change nothing an interaction computes or sends: a pane in a collapsed section or an
unchosen tab is still sent when its cell moves, and still counted in "panes sent". That is
tested — the same interaction on the plain and the sectioned example produces the same trace
and the same patch.

### 5e. Views

A `[[view]]` is a name and the control values it sets, offered above the controls as one
click. It is how an author says "these are the slices people come here for":

```toml
[[view]]
name = "North, this quarter"
set = { region = "north", since = "2026-10-01" }

[[view]]
name = "Everything"            # a view of the defaults is a view: one click back
```

Choosing a view sends exactly the `set` moving those controls by hand would have — the server
checks it the same way, so a view can show nothing the controls could not, and an embed's
locks hold against one. A control a view does not name goes back to its default, so choosing
one view after another never keeps half of the first.

Each view is checked when the app compiles, against the controls it sets, with the same rule
the server applies to a value from a browser: a view naming an input that is not there, an
option that does not exist, or a number outside its slider fails `dagpane check` naming the
view, rather than failing the first viewer who clicks it. A slider takes `400` or `400.0`
alike, and refuses `nan` and `inf`. Names are unique (ignoring case), at most 60 characters; an app may declare up to 24.
`dagpane new` writes one, for the first value of its dropdown, so there is one to copy.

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

**Layout, beyond width, height, order and sections.** Panes sit on a twelve-column grid (§5c),
can be grouped into sections shown stacked or as tabs (§5d), and a viewer can reorder and hide
them. What there is not: a section inside a section, moving a pane to another section from the
page (that is the author's), placing two panes side by side regardless of the order they come
in, or moving the controls — the controls column is a fixed 260px on the left. Below 760px
every pane is full width, whatever its `columns` say, and the controls fold into one line above
the panes.

**Fonts and branding.** A theme is a scheme, a density and one accent colour, and a pane may
have its own accent; that is the whole vocabulary. There is no font setting, no logo and no
stylesheet to override — on purpose, because an arbitrary stylesheet value is a way to make
the page load something (§5c). Beyond the theme, changing the look still means editing
`crates/serve/src/client.html` and rebuilding — or a `custom` pane, whose renderer owns its
own appearance and can inject a stylesheet for itself, which is what
`examples/renderers/heatmap.js` does.

**Number formatting beyond a metric's own options.** A `metric` takes `decimals`, `prefix`,
`suffix` and `format` (§5); nothing else does. Tables and bar charts print non-integers to two
decimal places and group large numbers with commas — there is no per-column format, no other
separator for other locales, and no percentage or currency type a column can be declared as.

**Charts, out of the box.** The five built-in panes take no series colours, axis titles,
stacked or multi-series options, and there is no pie chart. What there *is* instead of a
growing list of options is §5b: a `custom` pane hands the drawing to a script you write, so a
stacked bar with your own palette is a file rather than a feature request. That is a real
answer and not a deflection — but it is JavaScript, and if what you wanted was one more TOML
key then this version does not have it.

**Per-viewer state on the server.** A viewer's saved views and layout live in their browser and
do not follow their sign-in. Sign-in, where an operator has configured it, decides *whether*
someone may open an app — not what they see inside it. [SECURITY.md](../SECURITY.md) has what is and is not protected.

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
