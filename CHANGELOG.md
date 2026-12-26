# Changelog

Format: [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Versioning: [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

Every count in this file was produced by `dagpane explain` on the bundled example —
`examples/sales.toml`, 600 rows of synthetic sales, 11 cells, 7 panes — and **a count only
means something against a named app.** "8 of 11 cells" is a fact about that manifest and
about the interaction named beside it; the same slider move over a differently shaped graph
gives a different number, and a number quoted without its app is not a number. Where a
figure appears below, the command that produced it appears with it.

**Timings follow the same rule, and there are some now.** `dagpane-core` is clockless on
purpose — an engine that needs a clock to be tested behaves differently under a test harness
— so wall-clock microseconds are measured by `crates/serve` around a pass and reported per
interaction. Where a millisecond figure appears below it names the app, the interaction and
the bench that produced it, and `BENCHMARKS.md` holds the machine and the command. None of
them is aggregated into a claim about how fast this runtime is; that claim is not made
anywhere and no number here supports it.

## [0.5.0] — 2026-12-26

The data you already have, and a cluster to show it from.

A dashboard could start from a CSV or a Parquet file, and from anything else only in a binary
somebody had built with the feature on. Now a source reads JSON and compressed text too, a managed
Postgres, MySQL or MariaDB over TLS with its password outside the manifest, an API page by page or with a `POST`, a bucket on S3, Google Cloud or Azure as the role its pod runs as, a
folder of files, and the change feeds that Debezium and AWS DMS write, as the tables they describe. The image has the
network sources in it, runs on arm64 as well as amd64 and is not root; there is a Helm chart, a
compose file, and `/metrics` with alerts and a Grafana dashboard to go with it. And with several
replicas, one `dagpane worker` can read each source for all of them, whether or not anybody is
looking.

The page draws more, too. A `chart` pane is any of twenty charts, from a line to a sankey, in one line
of TOML and with no JavaScript. It is finished as it is, and one more word at a time changes how it looks.
And it can be explored: click a bar to filter the rest of the page by it, pick several values or a range of
days, sort and search a table over every row it has, and save what a pane shows as CSV.

**Upgrading from 0.4.1:** a manifest that uses none of the new keys still compiles to the same app.
What behaves differently:

- **A `sql` statement is stopped after 30 seconds**, by the database. A query that needs longer
  says so: `timeout_secs = 300`. It also runs in a read-only transaction, so one that writes is
  refused whatever its role may do.
- **Directories whose names start with `_` or `.` are not read** under a bucket prefix, whether or
  not `match` fits the file: `_temporary/` holds the files of a write that has not finished. A
  prefix that names such a directory itself still reads it, and `_day=1/` is a partition, not one
  of these.
- **An `http` source whose answer is JSON needs `format = "json"`.** Without a `format` the answer
  was read as CSV, and a page of JSON on one line made a table with no rows in it, which `dagpane
  check` called ok. It is refused now, compressed or not, one document or several, with the line to
  add. `format = "csv"` is still taken at its word.
- **A SQL cell's `where` with an `or`, a `not` or two columns in it treats a missing value as SQL does.**
  `where region = 'eu' or amount > 5` keeps a row of 6 with no region, which it dropped. If your data has
  missing values and a cell has such a `where`, its numbers may change, to the right ones.
- **A `.tsv` file has tabs between its fields.** Read with `format = "csv"` it was split on commas. If one
  of yours really has commas, say `separator = ","`.
- **`timeout_secs = 0` on an `http` source is refused**, as it is on a `sql` one. It made every
  request time out.
- **`select = "all"` refuses a prefix that is a Delta Lake or Iceberg table.** Its data files
  include rows the table has since deleted, which were being counted.
- **`select = "all"` reads CSV objects whose columns differ as one table.** That was refused. A
  column one object lacks is null in its rows, and a column's type is decided over all of them.
- **`max_rows` holds for CSV read from a bucket**, one object or all of them, where it was ignored.
  On a CSV `file` it and `max_bytes` were refused, as it was on a CSV `http` body; now they are
  limits there too.
- **`dagpane host --budget-mb` counts the objects a `select = "all"` source keeps**, so an app
  near the budget may be evicted, or refused, where it was not.
- **The image runs as user 65532 and not as root**, so a mounted file has to be readable by it: run
  with `--user "$(id -u):$(id -g)"` for files only you can read. **It can also make network
  requests**, for a source that a manifest names; `docker build --build-arg FEATURES=` builds one
  that cannot.
- **A 0.4.1 binary refuses a manifest that uses a new key**, by name. Upgrade every replica before
  you publish such a manifest, and take the keys out before you roll the binary back.
- **A page that was opened on 0.4.1 has to be reloaded to draw a `chart` pane.** It reconnects by itself
  after the upgrade, as before, and says `this client cannot draw a chart pane` in that one place until
  somebody reloads it. Think of the screen on the wall.

### Changed

- **Text objects under `select = "all"` are one table.** Every object is looked at before any is
  kept, so `7` in one file and `7b` in the next make a text column, and a file from before a column
  was added reads with nulls in it. They are still of one format: a CSV beside a JSON object is
  refused. Parquet objects carry their own types and must still agree on them.

- **A bucket source asks its store for less.** The listing a version was taken from is the one the
  load reads, so a tick that finds nothing new is one listing: a `LIST` for each page the store cuts
  it into, which on S3 is a thousand objects. Under `select = "all"` the objects are kept as they
  were fetched, so one new object under a prefix of many is one `GET`; what has to be fetched is
  fetched up to eight at a time. A prefix of several pages is listed once more before the objects
  kept are used. What is kept is at most `max_bytes` and is counted in the host's budget
  (`Source::held_bytes`; ADR-0010, amended). `crates/connect/tests/bucket_refresh.rs` counts the
  requests.

- **The container image can reach the data.** `http`, `sql` and `bucket` are compiled into it. A
  plain `cargo build` and `cargo install` are as they were, with no HTTP client and no database
  driver. The image is built for `linux/amd64` and `linux/arm64`, each on its own architecture, and
  any other platform fails the build rather than producing an image that cannot start. ADR-0016.

- **A CSV that is not UTF-8 is `unreadable`**, not `unreachable`: reading it again will not help,
  and the page now says so. A byte-order mark at the start of a CSV is no longer part of its first
  column's name.

- **`dagpane export` refuses a Parquet source by name**, where it failed on the bytes. A compressed
  source is carried decompressed, since the page has no decompressor.

- **For a program that embeds the crates:** `SourceSpec`, `FileSpec`, `HttpSpec`, `BucketSpec` and
  `SqlSpec` have new public fields, and `SqlSpec::dsn` is an `Option`. `FileFormat` has a `Json`
  variant, `HostError` an `Unpublished`, `lifecycle::State` a `Starting` and, with the feature
  `snapshots`, `Sources` a `Published`. So a literal or an exhaustive match on one of them needs an
  arm or a field more. `Frame` gains `text_at`, and `Source` gains `held_bytes`, `upstream` and
  `is_copy`, each with a default.

- **`WidgetKind` gains `MultiSelect` and `DateRange`, `Comparison` gains `In` and `Between`: Breaking** for
  an exhaustive `match` on either. `WidgetKind::Select` holds `from` beside its `options`, and `PaneSpec`,
  `Pane`, `AppMeta`, `App` and `HttpSpec` have a public field more, for a literal of one.

- **`PaneKind` and `View` gain `Chart`, and `ManifestError` gains `Pane`: Breaking** for an exhaustive
  `match` on any of the three. `PaneSpec` has a public `chart` field: **Breaking** for a literal of it
  that does not end in `..Default::default()`. A front end of your own meets a view whose tag is
  `chart` only in an app that has such a pane.

- **More of the same kind, Breaking** for a literal or an exhaustive `match`: `PaneKind::Table`, `View::Table`,
  `TableSpec`, `FileSpec`, `HttpSpec` and `BucketSpec` have public fields more, `Agg` has a `List`,
  `ClientMessage` a `Browse`, and a step's `filter` is a comparison or a condition. A table that uses none
  of the new keys has the same bytes on the wire.

### Added

- **Twenty charts: `chart = { kind = "line", x = "day", y = "revenue", by = "region" }`.** A cell makes a
  small table, and a `chart` pane draws it. Changing the one word `kind` changes the picture.

  - **Along time or side by side:** `line`, `area`, `column`, `bar`, and `combo` for columns with a line
    over them. `stack = true` piles an area, a column or a bar up, and `stack = "percent"` draws shares.
  - **Parts of a whole, and progress:** `pie`, `donut`, `treemap`, `radial`, `gauge`.
  - **How numbers are spread and what goes together:** `histogram`, `scatter` (with a `size`, a bubble
    chart), `heatmap`, `calendar`, `radar`.
  - **From one thing to the next:** `waterfall`, `funnel`, `sankey`.

  Several series come from a column that names them (`by`) or from several columns
  (`y = ["cpu", "memory"]`). Dates are spaced by time. What an author can add:

  - `curve`, `fill`, `dots`, `glow`, `highlight` and `labels` change how a chart looks, `provisional` says
    that its last row is not finished, and `series.<name>` gives one series a colour, a label and a look
    of its own.
  - `marks` draws goals, moments and bands; `order` and `top` say what comes first and what is added up as
    "Other (n)"; numbers are written as a `metric` writes them.
  - Eight named colours, each with a light and a dark value, chosen so that neighbours can be told apart by
    colour-blind readers, or any hex. `[app.theme] palette` sets the app's own. A region keeps its colour
    in every chart on the page.
  - `brush = true` puts a strip under a line, an area, a column or a combo, to zoom into a stretch of it.
    A chart arrives with a short movement the first time it is seen; `animate = false` turns that off, and
    so does a system that asks for less motion.

  And what every reader gets, with nothing to turn on: a tooltip, a legend that picks one series out,
  arrow keys that a screen reader speaks, a button that shows the same numbers as a table, a light and a
  dark page, a phone, and paper.

  A chart does not draw what is not true. A missing number is a gap and not a zero, a column starts at
  zero, and no key turns that off. Rows that are not drawn are counted in a sentence under the chart, and
  a line of more than 1,000 points is thinned with every peak kept. Two rows for one place, or a waterfall
  that does not add up, are an error on the pane and not a guess. `dagpane check` refuses a column that is
  not there, a key that does nothing to the kind, and `x` and `y` the wrong way round, and says what to
  write.

  [docs/CHARTS.md](docs/CHARTS.md) is the guide, `examples/apps/24-chart-gallery.toml` is all twenty to
  copy from, and ADR-0017 says where the list ends and a `custom` renderer begins. `bar` and `line` panes
  are as they were: the same keys and the same bytes on the wire.

- **Better filters.** `multi_select` picks several values, for a filter with `op = "in"`; `date_range`
  picks two days, or one of a few ready periods, for `op = "between"`, which counts the whole of the last
  day. The choices of a `select` or a `multi_select` can be read from a column of a source,
  `options_from = { source = "sales", column = "region" }`, and an open page follows them as the data is
  refreshed. An embed with a locked value is not sent choices read from the data, since they would name
  what it is locked away from. `dagpane explain --set regions=north,south --set days=2026-01-01..2026-01-31`
  says what a pick costs.

- **`on_click = "regions"` on a pane.** Clicking a bar, a slice or a point sets that control, and every
  pane that follows it follows; clicking again takes it back. It works from the keyboard, and a mark that
  is not picked is drawn faint. `dagpane check` refuses a chart whose marks stand for no one value, and a
  control that could not hold one.

- **A table a viewer can look through: `table = { max_rows = 25, browse = true }`.** Press a header to sort,
  type to search, turn the pages. The server answers over every row the cell holds and sends one page; no
  cell runs, and one viewer's order is nobody else's. It is off unless asked for, because with it a viewer
  can reach every row of the cell and not the first `max_rows`.

- **What a table's column looks like, one line each**, under `[pane.table.columns]`: `color` fills a cell by
  its value, `bar` draws one behind the number, `trend` draws a small line, `link` makes an address from the
  row, and `hide` leaves a column out. The aggregate `list` makes the numbers of a trend.
  [Tables](docs/CUSTOMISING.md#5a-tables) has them all.

- **A filter can be a condition:** `filter = "region == 'eu' or amount >= $floor"`, with `and`, `or`, `not`,
  brackets and two columns. A SQL cell can say `having`.

- **A CSV button on every pane that shows rows.** It saves the rows the page was sent, under the filters as
  they are. `[app] download = false` takes it away, and an embed has it only with `download = true`. Text
  that a spreadsheet would run as a formula is written so that it is not.

- **The page is larger: 257 KB where it was 135**, and 73 KB where it was 41 when a proxy in front
  compresses it (gzip -9). Every app sends the charts, with one in it or not. The page's own comments are no
  longer sent. The module that `dagpane export` puts beside it is 2.42 MiB, or 642 KiB compressed
  ([BENCHMARKS.md](BENCHMARKS.md#what-the-page-weighs)).

- **`dagpane worker`, and `--snapshots`.** A worker reads the `http`, `sql` and `bucket` sources of
  the manifests it is given, each on its own `refresh_secs`, and writes the rows to a store: a
  prefix of a bucket on S3, Google Cloud Storage or Azure, or a directory. `dagpane serve` and `dagpane host` read them from there,
  and never from the origin, so they need none of its credentials:

  ```sh
  dagpane worker sales.toml --snapshots s3://acme-dash/prod
  dagpane serve  sales.toml --snapshots s3://acme-dash/prod --origin https://sales.example.com
  ```

  - Run as many workers as you like. They share the sources out between them with no leader and no
    lock, and take over from one that stops within about 15 seconds, or that is killed within a
    minute or so. Two that read one source for a moment cost a read, and never a wrong row.
  - A source that fails keeps its last rows on the page, which says since when and why, and a
    replica that starts meanwhile has them too.
  - `serve` waits up to `--snapshots-wait-seconds` (120) for a first snapshot, says what it waits
    for, and then exits with 1; `/readyz` is 503 all the while, so a query that never worked stops a
    rollout. `host` answers 503 for that app alone, with a page that tries again.
  - `--once` reads every source once and exits, 1 if any failed, for a scheduler you already have. A
    replica looks for newer rows only of a source with a `refresh_secs`, so give each one even then.
  - It is no general scheduler: it runs no transformations, and writes to its own store and never to
    a table of yours. Files are read by whoever serves them, and each replica still holds its rows
    in memory. Give each environment a prefix of its own.

  Without `--snapshots`, `serve` and `host` read their sources as they did. ADR-0014.

- **JSON sources.** `format = "json"`, or a `.json`, `.ndjson` or `.jsonl` name, in `file`, `http`
  and `bucket`: an array of objects, one object a line, objects back to back, or one object.
  `records = "data.items"` says where the rows are when they are inside a document. A nested object
  becomes dotted columns (`customer.city`), an array stays its JSON text, and a column's type is
  decided over every row from the text of its numbers: a twenty-digit id makes its column text, and
  keeps its digits. Held to a million rows and 256 MiB unless the source says otherwise.

- **A folder of files as one table**: `file = { path = "data/orders/", select = "all", match = "*.csv" }`, or the
  newest of them, or the `last = 30`.

- **CSV that is not separated by commas.** `separator = ";"`, `"tab"` or any one character, and `decimal = ","`,
  on `file`, `http` and `bucket`.

- **Google Cloud Storage and Azure Blob**, as `gs://bucket/prefix/` and
  `abfss://container@account.dfs.core.windows.net/prefix/`, for a source and for `--snapshots`.
  `credentials = "ambient"` signs in with GKE's or AKS's workload identity, a credentials file or a managed
  identity. Tested against Azure's emulator and against stand-ins written from both clouds' documentation,
  **and not yet against a real Google or Azure account**.

- **An API that is asked with a `POST`**: `body = { … }` on an `http` source, with the pages' parameter set in it.
  **And one that gives a program a token**: `oauth = { token_url = "…", client_id = "…", client_secret_env =
  "NAME" }` fetches one with a client's credentials and renews it. It does not sign a person in.
  Both are tested against a stand-in, **and not yet against a real provider**.

- **gzip and zstd**, for CSV and JSON, told by the first bytes and not by the name, in every source
  that reads text. The limits bound what a file decompresses to. Feature `compressed`, on in the
  binary.

- **A change feed is read as the table it describes.** `changes = { preset = "debezium-postgres",
  key = ["id"] }` on a source: the app sees the row of each key's latest change, unless that was a
  delete. `debezium-mysql` and `dms` are presets too, and any other feed is spelled out with `op`,
  its lists and `order_by`, or with `deleted`. A truncate, an operation nobody listed, a missing
  version and a key a float has rounded are refused rather than guessed at. So is a feed in a bucket
  with no `select`, which would be its newest object alone: write `select = "all"`, or
  `select = "newest"` if each object holds the whole feed. dagpane captures nothing: it reads what
  another tool wrote, the whole of it at each change. ADR-0015.

- **Partitions as columns.** `partitions = ["dt", "region"]` on a bucket source makes a column of
  each `key=value` directory it names. They are never guessed; `__HIVE_DEFAULT_PARTITION__` is a
  null.

- **`last = 30`, with `select = "all"`**, reads only the newest thirty objects: a window over a
  prefix that only grows.

- **`credentials = "ambient"`** signs a bucket's requests as whatever the process runs as: the AWS
  variables, a Kubernetes service account's role, the container's or the instance's. The first of
  them that is set up is the one used, and if it fails the source fails; it never falls through to
  another identity.

- **A managed Postgres.** `dsn_env` names the variable that holds the connection string, so the
  password is not in the manifest. A process keeps the environment it was started with: restart it
  when the password is rotated. `sslmode=require`, `verify-ca` and `verify-full` all encrypt and
  verify the certificate and the host name, against the public authorities and the `ca_file` you
  name; there is no encrypted mode that does not verify. `max_rows` stops a read at the first row
  past it.

- **MySQL and MariaDB.** `sql` reads them as it reads Postgres, with a connection string that begins
  `mysql://` or `mariadb://`: one `select` in a read-only transaction, stopped by the database at
  `timeout_secs`, over a verified connection with `ssl-mode=REQUIRED`. It adds no dependency. Tested against
  MySQL 8.0 and 8.4 and MariaDB 10.11 and 11.4.

- **A database's dates, decimals and uuids need no cast.** On Postgres and MySQL a `numeric` is a float, a date or
  a time is text, a `timestamptz` in UTC, and a `uuid` or an enum is text. A number too large for a float to
  hold to the unit is refused and not rounded.

- **`pages`, for an API that answers a page at a time.** `pages = { next = "links.next" }` on an `http`
  source, or `cursor`, `link`, `number` or `offset`, whichever the API does. All of its pages are one table,
  or the read is refused: a page that fails leaves the app the rows it had, and past 100 pages, or `max`, it
  says so. Each page is asked of the host in the manifest, whatever an answer says.

- **`header_env = { name = "X-Api-Key", env = "ORDERS_KEY" }`** sends one header of an `http`
  source from the environment.

- **`GET /metrics`, in the Prometheus text format**, on the probe listener of `dagpane serve`,
  `dagpane host` and `dagpane worker`, never on the app's port. Connections by how they ended,
  refusals by why, passes and how long they took, cells by outcome, and for each source whether it
  is failing, how many rows it has, when they were read and whether anything is checking it. A
  worker adds how many sources it holds, how many workers there are, what it published and how long
  its reads took. A label is an app, a source or a word from a closed list, and never anything a
  viewer sent. Nothing is pushed anywhere. ADR-0016.

- **`monitoring/`**: Prometheus alerts with their tests, and a Grafana dashboard.

- **`deploy/`**: a Helm chart that runs `serve` or `host` on Kubernetes, with a worker if you ask
  for one, as a Deployment or a CronJob; and a compose file for one machine, with a worker. Values
  that contradict each other, or that would deploy something that cannot work, stop the render with
  a sentence.

- **`dagpane new --from`** starts from anything a `file` source reads, and takes `--records`. The dropdown it
  writes reads its choices from the data.

- **Four example apps.** `examples/apps/22-orders-feed.toml` reads a change feed as the table it leaves,
  `23-support-tickets.toml` the answer of an API, with its rows inside it, and `25-click-through.toml` is
  a page whose every chart is a filter, and `26-account-book.toml` a table to sort, search and page.

### Security

- **A parse error quotes no line of a `[[source]]`.** It gives the line's number and what was
  wrong. The line was printed as it was written, to the terminal and to a build's log, so a misspelt
  key beside a password showed the password.

- **What a source's address holds is not repeated.** A URL's fragment, where a redirect points, and
  the pieces of a connection string that did not parse are left out of errors, logs and the page, as
  a URL's query already was. A build without `http` refuses a URL without quoting it, query and all.
  A Postgres password with an unescaped `@` in it, whose second half used to be looked up as a host,
  is refused with what to write instead: `%40`. That holds for a password given as an option of the
  URL as well, however its name is escaped.

- **The page's half of a split app says nothing about where rows come from.** It holds a source's
  name, columns, order, window and interval. It was the whole manifest, so a `dsn` was in it with
  its password. No `dagpane` command sends a page its half yet; a program that serves one itself,
  with `AppSession::open_side`, did. ADR-0008, amended.

- **The header of `header_env` stays behind at a redirect**, as a `bearer_env` token does.

- **The container is not root**, by number, as Kubernetes' `runAsNonRoot` asks.

### Fixed

- **A `bar` pane draws small numbers and negative ones as they are.** Where every value was under 1,
  the bars were measured against 1, so shares such as `0.04` were slivers. And -5 was drawn just like
  5. The numbers beside the bars were right all along, and nothing the server sends has changed.

- **A SQL cell with `sum()` or `avg()` of nothing says so.** Loading the app panicked. And of
  `sum(a, b)` only `b` was added up; that is refused too.

- **An app with no controls uses the whole width of the page.** Its panes were squeezed into the
  narrow column where the controls would have been.

- **A page in the dark scheme prints in dark ink on white.** It printed in light ink.

- **A drawing of the page's own that fails takes out its own card.** It left every control on the page
  waiting for good, as a renderer script that failed already did not.

- **`dagpane host` on a directory it may not list says so.** It said that the directory held no app,
  and with an image that is not root that is the answer for every mount only root can read. It also
  names each manifest that it cannot open.

- **A log that cannot be written stops nothing.** Where stdout or stderr was closed, the first line
  that a refresh had to say ended the refreshes of that app for good, and its pages went on showing
  the old rows as if they were new. Where it was open and nobody read it, as when a log driver
  stalls, the server stopped answering altogether once the pipe was full. Now a line waits a quarter
  of a second at most, and lines that are lost are counted and reported. A program that embeds
  `dagpane-serve` can say its own the same way: `print_line`, `warn_line`, `record_line` for one
  that other lines must not have lost, and `last_line` for one that it exits after.

- **Nor does a panic, or the reason a server gives for stopping.** While nobody read stderr, a
  thread that panicked waited there: the request it had was never answered, and the refresh it was
  making never ended, with nothing on the page or in `/healthz` to say so. Now the one is a `500` and
  the other a refresh that failed. A `serve` that could not start, or gave up waiting for a worker,
  never exited, so nothing restarted it. It exits 1, within about five seconds. One that had
  something to warn of as it started, such as an address open to anybody, waited there too, and now
  starts. A program that embeds `dagpane-serve` has the same from `log_panics`.

- **Three commands no longer end because whoever read their output has left.** `worker --once` exited
  101 with everything read and published, a `serve --snapshots` that was waiting for a worker ended
  when its rows came, and `run --watch` stopped at the next save that it had something to say of.

- **One `NaN` in a column that is sorted no longer breaks the page.** A CSV with `NaN` among its
  numbers and a `sort` by that column could make `explain` panic, and `serve` drop the
  connection as the page opened. `NaN` now comes after every number, as in Postgres, and before
  them in descending order. Nulls stay last in both.

- **One answer on x86-64, on arm64 and in the browser.** The smallest or largest of `0.0` and
  `-0.0` keeps whichever comes first in the data. A row whose number was computed as not-a-number
  sorts last, where x86-64 and arm64 put it at opposite ends. A `limit`, `row` or `max_rows` past
  4,294,967,295 is taken by the WebAssembly build as it is by the others. And a `join` that is
  refused because a key repeats names the first key that does, not a different one at each run.

- **`dagpane host` prints every eviction.** An app put away because `--budget-mb` was full, or
  because its manifest was redeployed, left without a line; only the idle sweep printed one, though
  `OPERATIONS.md` said all of them did. For a program that embeds `dagpane-host`, `Host::on_evict`
  takes the function to tell.

- **A bucket listing is whole or it is an error.** A page that was not a listing — an error or an
  empty body sent as `200` — read as "no more objects", and `select = "all"` showed part of a
  prefix as the whole of it. Continuation tokens that lead round in a circle are refused instead of
  being followed for good, and an object that a compaction moved between two pages is not read
  twice.

- **A bucket's keys are decoded only when the store says it encoded them**, so `a+b.csv` and
  `50%.csv` are found in stores that ignore the parameter asking for it. An `endpoint` that names
  its scheme's own port (`https://…:443`) is signed as it is sent.

- **An object deleted between the listing and its read is tried again** at the next refresh. It was
  reported as one that could not be read.

- **A `sql` query that ends in a comment has a version**, so it can be on a schedule. A query with
  a parameter nothing fills (`$1`) is reported as a mistake in the manifest, with what to write
  instead, and not as an answer that could not be read.

- **An `http` body of exactly `max_bytes` is read.** It was refused as over the limit.

- **`--bind`, `--host` and `--admin-bind` take an IPv6 address without brackets**: `::1` as well as
  `[::1]`. The first was refused.

- **An `sslmode` written with escapes is read as the driver reads it**, so `sslmode=%76erify-full`
  in a URL is `verify-full`. It was refused.

## [0.4.1] — 2026-12-22

Dependency security updates, and documentation. No change to how an app behaves.

### Changed

- **The README opens on the product**, with screenshots of the released dashboard, and the site
  has a documentation section: https://dagpane.mancube.net/docs/.

### Security

- **serde_json 1.0.154 → 1.0.157** (RUSTSEC-2026-0649, -0650, -0659), and serde off the yanked
  1.0.229. The one that matters here is 0650: a crafted document can overflow the stack when it
  is parsed into a generic `serde_json::Value`. A viewer's messages are parsed into declared
  types, not that one; the generic parse is reached by the claims of a signed token and by the
  metadata of a Parquet file an operator configured.

### Fixed

- **The locked dependencies build on Rust 1.85 again**, the version the workspace promises. The
  lock had moved to `uuid` 1.29.3, reached through parquet, which needs 1.89; it is held at 1.24.0.

## [0.4.0] — 2026-12-22

A dashboard somebody opens every morning.

0.3.0 kept a page right while its data changed; this release is about the person reading it
and the one building it. An author groups panes into sections or tabs, sets a theme, names
the views people come for and gives a metric a target; a viewer rearranges the page, saves
views of their own, sees what moved since they last looked, reads it on a phone, and shares
or prints it. `dagpane new` writes a working app from a CSV, and `run --watch` reloads it on
save.

**Upgrading from 0.3.0:** an existing app's large numbers are written differently — see
*Numbers are written to be read* below; `format = "plain"` keeps a metric's old digits.

### Changed

- **Numbers are written to be read.** A metric groups its digits once there are five before
  the point — `$15,418,974`, where it printed `$15418974`; `2026` stays a year — and a negative
  one puts its sign before the prefix, `-$1,250`, not `$-1,250`. Tables and bar charts group by
  the same rule, except in a column named like an id; and a decimal column with any fraction in
  it writes every value to two places, so `816` and `771.40` line up as `816.00` and `771.40`.
  A metric that wants the old digits sets `format = "plain"`. An existing app's metric text
  changes where its number is that large; nothing else on the wire does.

### Added

- **Targets: are we on track?** A metric takes `target = 150000`, and the page shows "88% of
  $150,000 target" and a bar under the number — green when met and red when not, by `better`
  (for `"down"` a target is a budget, met at or under it), neutral without it. The server sends
  the target already formatted as the metric is, a whole percent and the bar's fill to the
  hundredth: what the page draws and no finer. An embed is not sent the configured target in
  its opening frame's pane definitions either, so it learns nothing it does not show. A missed
  target says so in words and colour even without a bar (`target = 0`). The verdict on an
  integer is exact, with no rounding through `f64`. A `nan` or `inf` target is refused when the
  app compiles. Wire: `View::Metric` gains `target`
  (`TargetView`), omitted for a metric with none.

- **Share what you see, and print it.** A **Share** button copies the page's link (which
  carries the filters) or opens a phone's share sheet, and says which filters the link opens;
  where the clipboard is refused, the link is shown selected. **Print or save as PDF** lays out
  every section stacked and open under a header naming the app, the filters applied and the
  time, without controls, buttons or the stats line; tabs and collapsed sections return as
  they were afterwards, and what the viewer hid stays hidden. Hidden in embeds.

- **A dashboard that reads on a phone.** Below 760px the page is one column, the panes first and
  full width, and the views and controls fold into one **Filters & views** line that says what
  is applied — the view on screen, or how many filters are set — and opens on a tap; choosing a
  view folds it again. The page no longer overflows a phone's width (a 390px screen had been
  laid out 510px wide, with the controls column still beside 250px of panes and headline
  numbers cut off), and the stats line stays on one line. Wide screens are unchanged.

- **Views: the slice you come for, one click away — and the one you open with.** A `[[view]]`
  is a name and the control values it sets (`set = { region = "north" }`), listed above the
  controls; choosing one sets every control at once, sending the same `set` a hand on the
  controls would, so the server checks it the same way. Views are checked when the app
  compiles with `Widget::accepts`, so a renamed option fails `dagpane check` naming the view
  (`crate::preset`). Viewers save their own beside the author's, kept in their browser, and
  can star one to **open with**: a bare address opens straight on it, in the server's first
  pass. A link carrying filters still wins. The view matching the screen is highlighted.
  `dagpane new` writes one. Wire: `ServerMessage::Init` gains `presets`, omitted when empty.

- **"What moved since I last looked", on every metric.** A metric now says how far it has
  come since the viewer last saw it on an earlier day — `▲ 25% since yesterday 17:42`, the
  old value on hover. It is the viewer's own: kept in their browser per app, pane and filter,
  never sent to the server, never compared across filters, and not kept at all in an embed.
  Each reading is recorded under the filters its answer was computed with, not the ones on
  screen when it lands, and two open tabs share their readings as they take them.
  Reloading through the morning keeps comparing with yesterday rather than with ten minutes
  ago. Neutral by default — the page cannot know that a rising cost is bad news — and
  `better = "up"` or `"down"` colours it; `change = false` turns it off and sends nothing
  extra. `format = "compact"` writes `15.4M`. Wire: `View::Metric` gains `number`, present
  only where a change is shown — and never to an embed, which is sent a metric exactly as it
  is shown (`ServerMessage::strip_metric_numbers`, applied where every frame is written).

- **`dagpane new` and `dagpane run --watch`: the builder's loop, shortened.** `new <dir> --from
  data.csv` writes a working `app.toml` chosen from the CSV's columns — a dropdown, a minimum
  slider, headline numbers, a breakdown, a trend when there are dates, the largest rows, in
  sections — compiled against the CSV before it is written and never over an existing
  manifest; the CSV is referenced with a 5-minute refresh, so a file a pipeline rewrites is
  what the page shows. `run --watch` reloads on a save of the manifest, its renderers or a local
  source file: a save that compiles reaches open pages within a second through the reconnect a
  page already makes when its server restarts, keeping filters and layout; one that does not is
  printed and the last good version keeps serving, as is one that cannot read a source the
  open pages hold rows for. A page now imports its renderer scripts again on every reconnect,
  so a changed renderer reaches open pages after a save or a deploy. Tested through the binary: `new` over every
  bundled dataset, each passing `check`, and a watch that takes an open socket through a good
  save, a broken one, a fix, a CSV save and a SIGTERM. A renamed app now keeps a viewer's
  layout in a tab that had one (at least half of the two apps' panes in common); an unrelated
  app on the same address still starts fresh, even when it shares a generated id like `rows`. `dagpane-serve` gains `serve_on_until`, a server stopped by the caller's future.

- **Sections and tabs.** `[[section]]` groups panes under a title, in the order it lists them;
  `[app.layout] sections = "stacked" | "tabs"` shows them down the page or one at a time. A
  section may open `collapsed`; its id is given or derived from the title. `dagpane check`
  refuses a pane in two sections, an unknown pane id, a repeated or malformed section id, an
  empty section, and tabs with no section to make them from — each by name. A pane no section
  lists is drawn under "Other" rather than lost. In the page a viewer can switch tabs and
  stacked, collapse or hide a section and reorder panes within one (arrow keys move between
  tabs); kept with the rest of their look, in their browser. Presentation only, tested as such:
  the same interaction on the plain and a sectioned `sales.toml` gives the same trace and patch.
  Bar charts also stop losing their bars in a narrow pane: the label and value now give way
  first, so a two-column bar pane still draws bars. `docs/CUSTOMISING.md` §5d.

- **A dashboard's look, set by its author and changed by its viewer.** `[app.theme]` (`scheme`,
  `density`, `accent`) and a pane's `layout = { columns, height, accent }` on a twelve-column
  grid, checked at compile time — a colour is `#rgb` or `#rrggbb` and nothing else, since a CSS
  value that took any string would take `url(…)`; `columns` is 1–12 and `height` 80–2000 px.
  The page gains a **Customize** drawer: scheme, density and accent, and per pane width, height,
  accent, visibility and order (drag on the page, or arrows in the list), kept in the browser's
  `localStorage`, exportable as JSON or as a manifest snippet, and never sent to the server.
  Presentation only, and tested as such: `crates/app/tests/look.rs` runs the same interaction
  on the plain and a styled `sales.toml` and asserts the traces and patches are identical, and
  that an app setting neither sends a byte-identical opening frame. Hidden by an `?embed=`.
  `docs/CUSTOMISING.md` §5c.

### Security

- **quick-xml 0.39 → 0.42** (RUSTSEC-2026-0194, RUSTSEC-2026-0195: quadratic duplicate-attribute
  check and unbounded namespace allocation on crafted XML). It parses a `bucket` source's S3
  listing; the port keeps each key's text as the listing has it. A semver-compatible update of
  the lock clears the rest of what `cargo audit` reported since 0.3.0 (`ctutils`, `thrift` via
  parquet 58.4.2, `tokio`, `rustix`, arrow/parquet unsound notices, a yanked
  `pin-project-lite`). `chrono` and `paste`, unmaintained and reached only through arrow and
  parquet, are ignored with their reasons in `deny.toml`. The audit job pins cargo-deny 0.21.0
  and cargo-audit 0.23.0 to the toolchain it runs, after an unpinned cargo-deny release needing
  a newer rustc turned it red for a reason in neither the code nor its dependencies.

## [0.3.0] — 2026-12-05

A page whose data keeps changing.

0.2.0 served an app to other people and followed its sources on a schedule; what it did not
do well was the thing a schedule exists for — data that changes under an open page. A
reordered export reran every cell, a column added upstream stopped the page following its
data with nothing to say so, and nobody could price a change before it landed. 0.3.0 is
ROADMAP item 8: `explain --replace-source` prices an upstream rewrite in a terminal;
`order_by` makes a reorder free; a column added upstream is dropped and named instead of
refused; a refusal is its own code and the page says what it is showing and why; `check` and
the server say where a version check can be wrong; `examples/workshop/` walks all of it in
seven acts, every count asserted in CI; and appends — still the known limit — are measured,
with ADR-0013 deciding what is built next. Everything else below is the work since 0.2.0.

### Changed

- **A new column is not a new shape.** A refresh used to refuse new rows whose columns differed
  from the app's in any way, so an upstream team adding one column stopped the page following
  its data — silently, until a redeploy. New rows are now put in the shape the app holds: its
  columns by name, in its order, each read as it holds them (`declared::project`, the
  declaration's rule with the first read's columns standing in). A column added upstream is
  dropped and named in the refresh's line (`dropped 1 undeclared column(s): channel`) and in
  `explain --replace-source`; a reorder of columns is absorbed; an `int` column where the app
  holds `float` (a CSV whose values all came out whole) is read as floats. A column the app
  holds that is gone, renamed or retyped is still refused, by name, and the app keeps its
  rows. In `crates/app/tests/churn.rs` an added column, or two swapped, now costs 0 cells and
  0 panes; a dropped column, or an amount written as text, is refused. ADR-0011 §3 is amended.
  A Parquet source with `columns = […]` never reads an added column at all, now tested. Unlike
  a declared column, a held column blanked upstream (no value in any row, so read as another
  type) is refused rather than read as nulls — an export bug is kept out, not shown as zeros.

- **A refused refresh is said as one, on the wire and on the page.** `SourceError::Refused` is
  new — the source answered and its rows were refused for their columns — and reaches a page as
  the failure code `refused`, distinct from `unreadable` (an answer that would not parse). A
  failing pane now reads "showing the rows from 14:02 · refresh failing since 14:05: sent rows
  missing a column this page reads, or with one changed" in place of "as of 14:02 · refresh
  failing": what it shows, since when, and why, in a code's words and never the server's error.
  Over sockets (`crates/serve/tests/freshness.rs`) a refused refresh sends a status and no pane;
  in Chromium (`reconnect.mjs`) the page keeps its number, says why, and clears once the source
  sends rows it can read. A `[[source.column]]` declaration a read breaks, which was reported
  as `unreadable`, is now `refused` too.

- **Where a version check can be wrong, it is said.** `dagpane check` warns about a `sql` source
  on a schedule with no `watch` (`manifest::cautions`), before it reads anything, so the warning
  stands where the database is out of reach. A server logs once per source — again each time
  an app is opened under `host` — an `http` source whose server sends no `ETag` or
  `Last-Modified`, read whole every tick. `Version::is_known` tells the second case apart:
  false only for `Version::unknowable`.

- **`BoundSource` gains a public `order_by` field** (see below), so code that builds one by
  hand names it — empty for none. `SourceError` gains `Refused`, so a match on it gains an arm.

### Added

- **What an append costs, measured, and ADR-0013.** `crates/app/tests/appends.rs` (ignored; run
  in release) times a 1- and a 100-row append to app 21's orders at 20 thousand, 200 thousand
  and a million rows, split into read, weigh and pass. The cost is the file, not the tail —
  4.2 s at a million rows on one machine, about half read and half pass, 6% weigh — and is in
  `BENCHMARKS.md`. ADR-0013, accepted with nothing built: read only the tail first (half the
  cost, no change to a pass); fold the tail into mergeable aggregates only once the
  differential oracle can check it; chunked digests declined.

- **A workshop: a page whose data keeps changing, in seven acts** (`examples/workshop/`). One
  manifest over 20,000 orders read every two seconds, and `upstream.py`, the upstream team, with
  a subcommand per act: re-run the export, restamp an unread column, fix one order, rescale the
  ranking column, lose the `ORDER BY` (then add `order_by`), add a column and drop one, land a
  new day. For each, the `explain --replace-source` line that prices it and what the open page
  does — act 7 included, every cell rerunning for a 100-row tail, as the known limit it is.
  `examples/tools/verify.py` walks the acts in order in CI and fails if a count in the README
  moves.

- **`order_by` on a source: the same rows in another order are the same data.** `order_by =
  ["order_id"]` sorts every read of a source — the compile and each refresh — ascending and
  stably, nulls last, after its declaration and before anything weighs it, so an export whose
  row order is not stable no longer reruns every cell and repaints its float totals: in
  `crates/app/tests/churn.rs` a reversed rewrite of the 20,000 orders costs 7 cells and 5 panes
  without it, and a reversed or interleaved one 0 and 0 with it. Rows already in order are not
  copied; a float key is ordered totally, every NaN after every number.
  `dagpane check` says a source is sorted and warns, with a count, when the key ties rows,
  since those keep the file's order. Refused on a `push` source, for a column named twice, and
  on a declared source for a column it does not declare. `dagpane_app::order` holds `sorted`
  and `ties`.

- **`dagpane explain --replace-source CELL=FILE`: what an upstream rewrite costs, before it lands.**
  Reads FILE in place of a csv or file source's own file the way a scheduled refresh reads it
  (the same format, columns read, declaration and shape check) and reports the pass and the
  patch: nothing for the same data, a pass for new rows, the columns it ignored, and "not
  applied" with the reason for a file a refresh would refuse (a column the app holds gone or
  retyped). FILE is relative to the current directory, and one that is not a file fails the
  command. `--json` carries it as `replaced_source`, with `ignored`. Exclusive with
  `--change-column`; `--set` settles the controls first, as there. `Source::at_path` (a source
  reading another file, every other setting kept) and `refresh::read_replaced` are what it
  stands on.

- **What a page costs when its data changes, measured and pinned.** `examples/apps/21-orders-churn.toml`
  reads 20,000 orders (`examples/data/orders.csv`, from `generate_data.py`) through seven cells, each
  through different columns. `crates/app/tests/churn.rs` rewrites the file each way an upstream team
  does and asserts the cells that ran and the panes sent: an identical re-export, a restamped column
  no cell reads, and a rescaled ranking column cost nothing; a fee fixed on a row the filters exclude
  reruns two cells and sends nothing; one appended row reruns all seven and sends nothing; the same
  rows in another order rerun all seven and send five, since a float sum taken in another order is
  not bit-for-bit the same (0 and 0 with `order_by`); a column added or two swapped costs nothing,
  and a dropped column or an amount written as text is refused. A count that moves fails CI.

- **A pane says which table it reads** (the data-to-decision plan's K5). Under its age, the
  bundled page labels each pane over a labelled source with the table, its version and when it
  was made — *marts/revenue · v20261130T040000Z · made 30 Nov 04:00* — and marks *(withdrawn)* a
  version its mart withdrew and that is read by its name.
  - **Where a label comes from: the rows' own read.** The `lakeleto-provenance` and
    `lakeleto-mart` headers of the `GET` that brought an `http` source's rows, or the
    `lakeleto.provenance` footer a Parquet `file` load read. Never a second request, so a label
    cannot name rows the page does not hold. `Source::load_labelled` returns the rows and their
    `Label` (`dagpane-connect`); its default calls `load` and labels nothing, so a source of
    your own needs no change. A label is never a reason to refuse rows: one that does not
    parse, is longer than 256 characters (a table) or 64 (a version), or holds a control
    character is left out, and the rows load.
  - **On the wire: `SourceFreshness::label`** (`SourceLabel`: `table`, `version`, `withdrawn`,
    `made_unix_ms`), left out when there is none, so an app whose sources say nothing sends the
    bytes it sent before, and a page that predates it reads it as before. Beside it,
    `BoundSource::loaded_label` and `SourceRefresh::Reloaded { label, .. }`. **Breaking** for
    code that builds a `SourceFreshness`, `BoundSource` or `SourceRefresh::Reloaded`, or
    destructures one without `..`.
  - **The same rows promoted again move the label.** A mart version promoted with exactly the
    rows of the one before builds no new rows and repaints nothing, and the page is told
    (`source_status`) that its panes now read the new version. A read that finds the same rows
    under the same label still tells nobody anything.
  - **An embed is told no label.** It is still told, in the same frames, that its rows moved,
    how old they are and whether a refresh is failing — a promotion of the same rows reaches it
    as a new age — and nothing of the names of the tables behind it, which are the dashboard
    author's to show on somebody else's site.
  - **No link back.** The plan asked for one. A source's address, and the query that reaches it,
    can hold a token and are the server's to know, so the label names the table and nothing
    says where it lives.
  - `dagpane refresh` names the table and version on a reloaded source's line, and `--json`
    carries `label`.
- `dagpane-host`: **`MemAppSource::withdraw`, which stops routing a name.** The next open of it
  is refused as `HostError::UnknownHost`, as for a name never published, and nothing else moves:
  another app is served as before, and a session already open keeps what it holds until it
  closes. An app a second name still routes at keeps its bytes; with its last name they go, and
  a fetch of its key is `HostError::NotFound`. Additive: for a control plane that deletes an app.
- `dagpane-auth`: **`Access::Zone`, which reads an app's owner from the name it is served at.**
  The named claim lists zones. A zone `acme` under the parent `example.com` opens every app served
  one label or more under `acme.example.com` — `sales.default.acme.example.com` — and nothing
  else: not `sales.default.globex.example.com`, not a name that only ends in the same letters,
  not the zone's own name. It is for a host serving many owners' apps under one domain, where
  `Access::Claim` would have to list every app and would read two owners' `sales` as one app.
  A zone is one label — an owner's — so a claim naming `default.acme` opens nothing, not even
  what is under it; the claim's other entries still count. There is no wildcard: an entry that
  is not one lowercase DNS label opens nothing, `"*"` included, and an absent claim opens
  nothing, as `Access::Claim`'s does. `Policy::check` refuses a zone
  policy with no claim name or with a parent that is not a domain name. `Access::app_at` says
  which name a door checks a token against, and `dagpane-serve`'s sign-in door now asks it: the
  whole host name for zones, and the first label, as before, otherwise. Library only for now:
  `dagpane host` has no flag for it yet. **A new variant of a public enum:** a `match` on
  `Access` outside this crate with no wildcard arm needs an arm for it.

- `dagpane-serve`: **viewing, counted a minute at a time, for a hosted plane to bill**
  (`ee/docs/SAAS-DESIGN.md` §8, C8). `serve_host_metered` serves a fleet as
  `serve_host_on_with` does and counts into a `Usage` who has each app open: a signed-in subject,
  an embed token's `sub` — never the same viewer as a signed-in subject of the same name — or,
  with no subject, each connection on its own. `usage::report` hands a `UsageSink` one `Report` a
  minute: each app viewed, by the name it was opened at, and its distinct viewers. Aggregated in
  the process — a count per app per minute, never a row per viewer — and nothing about what a
  viewer did: a recompute is never counted. Every other entry point is unchanged and meters
  nothing.

- `dagpane-auth`: `Viewer::names(app)`, whether a token's claim lists an app by name rather than
  opening it through `"*"` or a policy that admits any app — for a server whose names are
  tenants, where a grant of all of them is never what a claim should carry.
- **Embeds: an app framed inside another site's page, its inputs locked by a token**
  (`SAAS-DESIGN.md` §4, C6). Under `dagpane host` only, and only beside the sign-in door: an
  app whose embeds lock inputs must not open unlocked to anyone without a token.
  - `dagpane-app`: `AppSession::resume_locked` opens a session with inputs fixed for as long as
    it lasts, each admitted by `embed::admits` and by its control first. A `Set` naming a locked
    input is `Rejected`; the opening frame names the locks and their values in `locked`, which is
    omitted when empty, so every other session's opening frame is byte-identical.
  - `dagpane-auth`: `EmbedPolicy` and `Embedded`, verified through the sign-in token's own
    checks, then held to `app`, one `origin`, a `lock` object and a bounded lifetime.
  - `dagpane-serve`: `Auth::embed`. A page opened with `?embed=<token>` is refused off its
    origin (`Referer`, `Sec-Fetch-Dest`) and served with `frame-ancestors` naming it; its socket,
    offering `dagpane.embed.<token>`, opens with the locks fixed. The page shows locked inputs
    fixed and never saves them.
  - `dagpane host --embed-jwks --embed-issuer --embed-audience [--embed-alg ES256]
    [--embed-max-lifetime-secs 900]`. `run` and `serve` refuse the flags rather than ignore
    them.

- **`PushWindow::clock`** (`dagpane-connect`): the window's clock, the latest time a batch of
  its columns was given at, whether the window took it or refused it. A batch appended now is
  held from this time or later. The control plane takes a batch's time from it, so the time it
  spools and records a batch at is the time the window holds it from.

- **`Digest::to_hex` and `Digest::from_hex`** (`dagpane-core`): a digest's full 128 bits as 32
  lowercase hex digits, and back. `Display` stays the short form for a log line. A digest kept
  to compare later needs every bit, and as text, since no JSON number or database integer
  holds them. `from_hex` takes exactly one spelling.

- **`push` sources: rows an application sends, held in a bounded window** (`SAAS-DESIGN.md` §9's
  B2; its Parquet half landed as decision D2).
  - `push = { window = "24h", max_rows = 100000, coalesce = "5s" }` on a `[[source]]` that
    declares its columns. Both bounds are required. A batch that would take the window over
    `max_rows` is refused, naming the source and the cap, and nothing in it is kept. Batches older
    than `window` leave as later ones arrive, in the order they came. An empty batch is
    acknowledged and not held. `coalesce` is a day at most.
  - A batch carries a `batch_id`. The same id with the same rows is dropped as a replay; with
    different rows it is refused, naming the id. The window keeps each batch's digest beside its
    id for as long as it holds the batch.
  - The window is a `Source` like any other (`dagpane_connect::PushWindow`), read on the
    `coalesce` schedule while anybody is viewing. **No viewers, no work, and no stale first
    view:** batches that land while nobody is viewing are read before the first viewer back is
    sent its opening frame, so it opens on them.
  - `App::push(name)` is the window a program embedding dagpane appends to; every app over new
    rows of the source shares it. Nothing in `run` or `serve` appends, and `dagpane check` says so.
    The hosted ingest API that would (`SAAS-DESIGN.md` C5) is not in this repository.

- **A viewer who stops reading is sent one merged update when they read again** (`SAAS-DESIGN.md`
  §9's B4).
  - After the frames a refresh sends, the server writes a ping as a read receipt, and takes no
    further refresh until it is answered.
  - The channel a connection takes refreshes from keeps only the newest, so the passes that land
    meanwhile wait. When the client has read that far they arrive as one pass: the newest view of
    every pane that moved, and each source's age its own. They never come as every frame in
    between, piled up behind a client that is not reading.
  - A viewer's own interactions are never held back.
  - A client that never answers meets the ping deadline as any other would. With no deadline
    configured, its receipt holds refreshes back for 30 s, and then the next goes out.

- **`dagpane check --embed-lock <input>`: does a locked input keep every pane to its holder's
  rows?** (`SAAS-DESIGN.md` §9's B3.) An embed token fixes an input to one customer's value.
  A pane is protected only if every way a source's rows reach it passes through an `eq` filter
  on that input. This is **dominance**, not reachability: a pane downstream of the lock with
  a second way in fails, naming both paths.
  - A row read (`from`, `join`) is restricted only by an `eq` filter on the lock at a later
    step, so a join after the filter goes around it.
  - A value read (a filter `param`, a derived column's `$name`) is never restricted. A total
    over every row has seen them all.
  - `sql` cells are held to the same rule.
  - A filter that `skip_when`s at some value gets a note and the check still passes: which
    values tokens will carry is not in the manifest. **`dagpane_app::embed::admits(app, lock,
    value)`** refuses a lock to such a value (`LockRefused`), comparing as the filter does, and
    fails closed on a name that is not an input or an app whose edges were not recorded. It
    is the call a token issuer must make at mint, and a runtime when a locked session opens;
    nothing in this repository issues tokens yet, so nothing calls it yet.
  - The compiler records what each cell reads (`App::flow`), and `dagpane_app::embed::check`
    is the check. Repeat the flag for each input a token locks.

- **A page says how old its numbers are, and when a source stops answering**
  (`SAAS-DESIGN.md` §9's B1).
  - **`source_status`**, a new server message, says a source started failing, failed for a
    different reason, or recovered — or that the viewer's view moved onto new rows that changed
    none of its panes, with their age. Sent once per change, so a source failing for an hour for
    one reason costs two frames. It carries no panes and starts no pass. The opening frame carries the same for
    every source (`init.freshness`), so a viewer arriving mid-failure is told by it alone —
    under `host` too, where a schedule nobody watches stops: the next one starts from what the
    last knew.
  - **The reason is a code** (`FailureReason`: `unreachable`, `unreadable`, `misconfigured`,
    `over_budget`, `internal`) and never the error, which names hosts, paths and queries. The
    full error still goes to the server's log.
  - **`reloaded` carries `freshness`**: the version and read time of the rows it repaints. The
    age is the view's, so every viewer of an app is labelled with the same one.
    **Each pane carries `sources`**, the `[[source]]`s whose rows reach it, derived from the
    graph.
  - **The bundled page labels each pane** "as of 14:02" (with the date when it is not today),
    dims a failing pane's last good value
    with "refresh failing", and shows "never loaded · could not be reached · retrying every
    60 s" in place of a value that never arrived.
  - **A scheduled source that declares its columns can start without its rows.** When its first
    read fails as unreachable or unreadable, the app compiles against the declaration, its
    panes say "never loaded", and its schedule reads it until it can (`BoundSource::unread`).
    Without a declaration or a schedule, or for a source no retry can fix, a failed first read
    fails the compile as before. `dagpane check` and `dagpane export` fail on such a source,
    naming it: a check that passed over rows it could not read would pass a deploy whose panes
    open empty, and a bundle has no schedule to read it later.

- **Where a source's requests go, when its caller decides** (`dagpane_connect::network`, behind
  `http`). Two seams for a host that fetches URLs other people name; a self-hosted binary uses
  neither and behaves as before.
  - **`Resolve`.** `HttpSource::with_resolver` and `BucketSource::with_resolver` find a host's
    addresses through the caller's resolver and connect only to what it returns: nothing
    resolves the name a second time, the URL's host still goes in `Host` and the TLS name, and a
    redirect is resolved through it again. A source with a resolver uses no proxy, which would
    resolve the name itself. A resolver answers with addresses or a `ResolveError`: `Refused` (an
    address the caller does not reach) is `SourceError::Misconfigured`, which a schedule does not
    retry; `Failed` (a lookup that failed or timed out) is `Unreachable`, which it does.
  - **`Credential`.** `HttpSource::with_bearer` reads its bearer token from the caller's store
    at each request, so a rotation reaches the next one; it takes the place of `bearer_env`, and
    the same `https://`-or-loopback rule applies.
- **Declared source columns** (USER-JOURNEY B6). `[[source.column]]` entries (`name`, and
  `type` of `int`, `float`, `text` or `bool`) on any source declare the columns its rows must
  have, and every read is held to them: the one the app compiles against and each refresh's.
  - **Refused, by name.** A read missing a declared column, or holding one as another type, is
    refused, naming the column, the declared type and the columns the read has. At compile,
    `dagpane check` fails; at refresh, the rows the app had keep serving, as for any failed read.
  - **Added is not refused.** The app is compiled against the declared columns, in the declared
    order, so a column a producer adds is dropped and reported — by `dagpane check`, and by each
    refresh, in its line and its JSON (`undeclared`) — and a reordered read is put back in
    order. Without a declaration a refresh still refuses any change to a source's columns.
  - **What a CSV infers is not refused.** An `int` column where `float` is declared — whole
    numbers in that export — is read as floats, and a column with no value in any row as nulls
    of the declared type.
  - **The reader is told first.** A CSV reads a column declared `text` as written, so a zip
    code keeps its leading zero — `file`, `http`, `bucket` and the browser export alike
    (`CsvOptions` in `dagpane-connect`). A Parquet source that names no `columns` reads only
    the declared columns, so an undeclared one is never read or refused; one that names
    `columns` must name every declared column. A bucket's declared columns are softer than
    `columns`: a CSV object under the prefix is read whole, and a Parquet object with no ETag is
    fetched whole and decodes only them.
  - Held in `dagpane-app`, on the rows, so `file`, `http`, `sql`, `bucket` and rows a host
    supplies meet the same check — after what their readers refuse first: a Parquet column
    dagpane does not map that `columns` names, and under a bucket's `select = "all"` an object
    whose columns as read differ from the first object's. An `int` column declared `text` from
    a source whose types are its own (Parquet, SQL) is refused. Column names from the data are
    capped in its messages.
    `crates/app/tests/declared.rs` holds one test per exit criterion.

- **Bucket sources** (USER-JOURNEY B5). `bucket = { uri = "s3://acme-lake/marts/orders_daily/" }`
  reads the objects under a prefix of an S3-compatible store, behind a `bucket` feature that is
  off by default like `http`.
  - **Which objects.** `select = "newest"` (the default), `"all"` (concatenated in key order, of
    one format and one set of columns and types — a mismatch is refused naming the object and
    the column), or `"key"` (the one object the URI names, by `HEAD`). `match` picks objects by
    name with `*` and `?`; without one, names starting `_` or `.` are skipped.
  - **`ready = "_SUCCESS"`.** The listing is a version only when the marker is present and no
    older than every object selected; mid-publish, the app does not compile and a refresh keeps
    what it has, as for a source that is unreachable. It closes a half-published prefix when the
    publisher removes the marker before it changes the prefix and writes it after the objects. A
    marker beside a prefix that ends part-way through a name (`m/part-`) is found by `HEAD`.
  - **Versioned by its listing**: the digest of each selected object's key, ETag, size and time,
    and the marker's. One `ListObjectsV2` a poll, no object bytes.
  - **Reads.** Whole objects, or — for a Parquet object with `columns` — its footer and those
    columns' chunks by ranged `GET`s, through the same reader as a file read by its columns.
    Ranges up to 1 MiB apart are read with one request — the smallest gaps first, and only as
    far as the gaps read through still fit `max_bytes` — and the footer is read with one request
    for the object's last 64 KiB (a quarter of `max_bytes`, the footer's share, when that is
    less): two columns over ten row groups are two requests, not ten. Those last bytes count
    against `max_bytes` with the chunks, and a limit under the 8 bytes a Parquet file ends in is
    refused before any request. A column larger than the gap between two named ones is never
    read through.
    Every `GET` sends `If-Match` with the listed ETag, so an object replaced mid-read is refused
    and retried, not misread. An object a store gives no ETag cannot be read by its `columns` —
    its ranges cannot be pinned to one version — so that read is refused, and reading it whole
    means removing `columns`. An object whose `HEAD` gives neither an ETag nor a time has a
    version that never repeats, so every refresh reads it. `max_bytes` is a running budget across the objects
    selected — each may read and hold what the ones before it have not — so a small object
    beside a large one is never starved. A key, a listing and a store's error message are the
    store's text: every error's reason is capped and kept to one line.
  - **Credentials** are the names of environment variables (`access_key_env`,
    `secret_key_env`, `session_token_env`), read at each request; none named means unsigned
    requests, for a public bucket. Signed with SigV4, written here (`hmac`, `sha2`) and checked
    against AWS's documented examples; never sent over plain `http` to another machine; never
    in `describe`, `Debug` or an error.
  - Tests: B5's exit tests against a stand-in for S3 on localhost (an unmoved prefix keeps its
    version and reads no object bytes; a new object moves it; an old marker yields none; `all`
    over two shapes is refused by object and column; `describe` shows the bucket and prefix
    only), plus listing pagination, `key`, an object replaced mid-read, a Parquet object read by
    its columns (ranged and `If-Match` throughout), credentials read per request and rotated,
    and an app compiled over a bucket.
- **Parquet sources** (decision D2, `docs/data-to-decision-D2-dagpane-parquet.md` at the
  repository root). `file = { path = "marts/revenue.parquet" }` — or any path with
  `format = "parquet"` — and `http = { url = "…", format = "parquet" }` read Parquet directly,
  so a dashboard over a mart no longer needs a running Lakeleto to translate it into CSV.
  - **Types.** Integers (an unsigned 64-bit value past `i64::MAX` is refused, never wrapped),
    floats, decimals up to 128 bits (as floats), booleans and strings map as they read. Dates
    and timestamps become ISO-8601 text, which a line pane's date axis plots. Nested, binary,
    time-of-day, duration and interval columns are refused with the column named.
  - **Two codecs.** Snappy and zstd (and none) — what Lakeleto and shapeshift write. Any
    other codec, and the `DELTA_BYTE_ARRAY` encoding, is refused with the column named, before a
    page is read.
  - **Bounded.** A million rows and 256 MiB by default (`dagpane_connect::DEFAULT_MAX_ROWS`,
    `DEFAULT_MAX_BYTES`; the HTTP body cap is now the same constant). The footer's row count,
    the file's size and an estimate of what the frame will hold are checked before anything is
    decoded; the row count is the row groups' sum, and a header that disagrees with it is
    refused as malformed. Rows are then decoded one row group at a time, in batches sized from
    the longest dictionary value, and a running total of what the frame holds is checked after
    every batch. Text is counted the way the Arrow backend stores it: each dictionary a batch
    hands over once when the column stays dictionary-encoded, every copy when it will not. The
    total is counted from what decoding produces, not from the footer, so a footer that
    understates its sizes gets past the estimate and is still stopped.
  - **Provenance from the footer.** `dagpane_connect::parquet::provenance_file` (and
    `FileSource::provenance`) read Lakeleto's `lakeleto.provenance` entry — the table's name,
    when it was made, its row count — without touching a row.
  - **On in a released binary**: a `parquet` feature on `dagpane-connect` (off there, as the
    crate's rule requires), on by default in `dagpane-app` and `dagpane-cli`, bringing the
    Arrow backend with it. It is a file reader with no network reach, so the "no HTTP client, no
    database driver in a default build" invariant is unchanged. A build without it refuses a
    `.parquet` source by naming the feature, at compile time — never as an unknown extension,
    never as CSV.
  - **Not in the browser build.** `dagpane-wasm` reads CSV: it is handed text, its frames use
    the plain `Table` backend (a string a cell, so repetitive text is refused far sooner than
    under Arrow), and zstd's cost in WASM is unmeasured. An in-memory `BytesSource` refuses
    Parquet and says where it is read.
  - **Limits in the manifest.** `max_rows` and `max_bytes` on a `file` or `http` source, e.g.
    `file = { path = "marts/revenue.parquet", max_rows = 2_000_000, max_bytes = 536_870_912 }`.
    On a CSV `file` both are refused, since a CSV is read whole and nothing keeps them. On an
    `http` source `max_bytes` caps the body of either format, CSV included, and `max_rows` is
    Parquet only. Zero is refused as a typo.
  - **Only the columns named** (USER-JOURNEY A3). `columns = ["day", "region", "revenue"]` on
    a Parquet `file` or `http` source reads those, in that order. The rest are never decoded,
    surveyed or counted, so the estimate, the page budget and the batch are the named columns'
    alone, and a column the reader would refuse — nested, binary, gzip, `DELTA_BYTE_ARRAY`, a
    page too large for the limit — no longer refuses the file when it is not named. A file
    refused whole for a column dagpane does not map now says `columns` reads around it. A file
    is read **by its columns**: the footer first, checked and able to refuse the load on its
    own, then only the named columns' chunks, and `max_bytes` holds those, so a file far over
    the limit loads when the columns named are small (an 8 MB file read for one column of it:
    a 45 KB peak under a 1 MiB limit). An `http` body is still fetched whole and held to
    `max_bytes`. A name the file does not have is
    refused when the app compiles, with the nearest name it does have; an empty list, a name
    given twice, and `columns` on a CSV are refused too. In the library:
    `FileSource::with_columns`, `HttpSource::with_columns`, and a `columns` argument on
    `dagpane_connect::parquet::{load_file, load_bytes, schema_file, schema_bytes}` (`None` for
    every column). Measured in `tests/parquet_memory.rs`: three of a 300-column file's columns
    load at a 1.06 MB peak under a 16 MiB limit the whole file is refused against.
  - **Column names in errors are capped.** A refusal that names a column shows at most 64
    characters of it, with control characters replaced: a name is the file's own text, and a
    file should not be able to flood a log line or forge another one. The frame keeps the name
    whole.
  - Tests: every type with nulls; Snappy, zstd and none reading to one digest; each refusal by
    name; a 200-column table refused from its footer; one 16 KiB string × 20,000 rows held
    under 8 MiB as a dictionary; text repeated past the dictionary threshold refused; a chunk
    that falls back from dictionary to PLAIN; several row groups; footers that lie — a header
    row count under its row groups', and text sizes understated past the estimate — refused;
    a Parquet body over HTTP; and
    `crates/app/tests/parquet_parity.rs`, an app over a Parquet file rendering every pane
    exactly as the same rows as CSV do, before and after an interaction.
- **`http` sources can send a bearer token from the environment.**
  `http = { url = "…", bearer_env = "DATA_TOKEN" }` reads the variable at each request and
  sends `Authorization: Bearer <value>`, on the `HEAD` a refresh asks first and on the `GET`.
  - The manifest names the variable and never holds the token, so a manifest can be committed
    and a URL can be pasted.
  - A rotated token is picked up by the next refresh, with nothing recompiled.
  - An unset or empty variable is a `Misconfigured` error naming it, not retried, and no
    unauthenticated request is sent in its place.
  - Refused at compile time over `http://` to anything but this machine: a token in clear
    text across a network is a token given to everyone on the path. Loopback is decided on
    the URL's text, never by DNS.
  - A credentialed `http://` request (to this machine, the only plain-http case allowed) goes
    direct, ignoring `HTTP_PROXY`/`ALL_PROXY`: the proxy would get the token in clear text.
    Over `https://` the environment's proxy is still used, since it only tunnels.
  - A redirect never carries the token on (`RedirectAuthHeaders::Never`, set explicitly).
- **A line pane's `x_column` can hold dates.** A text column whose every value is an ISO-8601
  date or timestamp (`2026-11-09`, `2026-11`, `2026-11-09T12:00:00Z`, with an optional offset)
  is plotted against time, so a missing month is a gap in the line rather than two months
  drawn side by side. One value that is not a date fails the pane and names the row. No date
  type was added to the engine, and the wire format is unchanged: the pane sends seconds
  since 1970-01-01 UTC.

### Changed

- **A page `dagpane host` serves may be framed by its own origin and no other**
  (`Content-Security-Policy: frame-ancestors 'self'`), unless it is opened with an embed token.
  A host's pages were framable by any site; one that frames them on purpose now does it through
  an embed token, which names the site.
- **A pushed source's `window` is at most seven days** (`"7d"`, or `"168h"`, `"10080m"`,
  `"604800s"`). A manifest with a longer window is refused by name when it is loaded, as a
  `coalesce` over a day already is. A window is what a live page shows; a longer history belongs
  in a table that a writer lands and a file or Parquet source reads.

### Fixed

- **A client that read one ping can no longer answer the next without reading it.** A ping's
  payload was its sequence number plus a key fixed per connection, so after reading one a
  client could work out every later one by adding one, and answer a ping deadline or a read
  receipt it had not read. Each ping now carries its number and its HMAC-SHA256 (`ring`, already
  in the tree) under a key drawn per connection from the operating system's random source, and
  an answer whose tag does not verify answers nothing. The payload is 40 bytes.

- **A source that changed while it was being read is read again.** A forced refresh, and the
  compile, asked a source its version *after* loading its rows. A write landing between the
  two stored a version newer than the rows, and every later refresh found nothing changed: the
  pane kept the old rows until the source moved again. Both now ask first, as an ordinary
  refresh always did, so such a write costs one extra read instead.

- **A Parquet source admits every allocation before it is made.** The parquet crate trusts
  what it parses. It reserves room for as many list elements as a footer claims, and for as
  many bytes as a page header says a page decompresses to, before reading either. A 22-byte
  file whose schema claimed 2³¹ elements made it ask for 192 GiB. That allocation failed and
  aborted the process, which through an `http` source was one response away. Now, in order:
  - **The footer is walked first** by a small compact-protocol reader
    (`crates/connect/src/parquet/thrift.rs`). Every list is checked against the bytes that
    would have to hold it, and what the parse will build is counted. Nesting past 32 levels,
    of structs and of lists, sets and maps alike, is refused, so the walk itself cannot
    exhaust the stack. More than a quarter of the byte limit is refused, so
    `provenance_file` and `provenance_bytes` are covered too.
  - **Every page header is read before any page is decompressed**:
    - each chunk must lie inside the file, and its pages inside the chunk;
    - the pages must add up to the row group's rows;
    - each data page's own encoding is checked, since a footer can hide `DELTA_BYTE_ARRAY`;
    - the pages decoding holds at once must fit in a quarter of the limit.

    A negative chunk offset, which made the crate's page reader panic, is malformed.
  - **The estimate counts what the pages hold, not what the footer says.** A plain text
    column whose pages are dictionary-encoded expands by how often each value repeats, which
    no header says. It was assumed from the average dictionary value, and a file could beat
    that average: one 4 KiB value on half the rows among 5,000 short ones. Such a column is
    now measured by a pass over its keys, and refused before the frame exists.
  - **The frame's text buffers are sized once.** `ColumnHint` gains `bytes`, an upper bound on
    a text column's bytes. The Arrow backend uses it instead of twelve bytes a value and
    doubling, which could leave twice the data allocated and copy it at each growth. That
    includes the columns this reader renders as text: a date at its widest, 16 bytes (a year
    outside 0–9999 is written in full); a timestamp at 30, whatever its unit; an all-null
    column at none.
  - **Batches are sized from the page survey**, so plain text is bounded as well as
    dictionary text. Each batch is counted before it is pushed, so the frame never passes the
    limit, even by one batch.

  `tests/parquet_memory.rs` measures the peak with a counting global allocator. Against the
  previous reader:
  - **the 22-byte footer:** a process abort, now 192 bytes;
  - **a page header claiming 120 MiB:** 15.1× the limit, now 2 KB;
  - **the uneven text:** 2.78×, now 0.03×;
  - **12 MiB of plain text that loads:** 1.39×, now 0.94×.

  Every case, admitted or refused, stays under twice the limit.
- **What the bound above left open, closed:**
  - **A Parquet file is read once.** The footer used to be read twice: once to walk it and
    once by the parquet crate. A file rewritten in between could hand the crate a footer the
    walk never saw. It is now parsed from the walked bytes. A file is read whole, capped at its
    limit, before anything is checked — a CSV already was — so what is checked is what is
    decoded.
  - **Text is counted the way the builder stores it.** `FrameBuilder` gains `layout()`: a
    `Layout::Columnar` for the Arrow backend, and a `Layout::PerCell` with its slot sizes for
    `TableBuilder`. The default is the costlier `PerCell`. Into a `TableBuilder`, one 16 KiB
    string on 20,000 rows under an 8 MiB limit had been counted as a dictionary and loaded all
    of it: a 328 MB peak, 39× the limit. It is now refused from its keys at 39 KB, and what a
    `TableBuilder` load admits, its `memory_size` holds within the limit.
  - **At most one page a column chunk may hold no rows** (an index page, an empty data page).
    Millions of them made checking and decoding cost time out of proportion to the rows.
- `crates/core/src/expr.rs`: a redundant borrow in a `format!` argument, flagged by clippy
  0.1.97.
- `crates/app/tests/sql_parity.rs`: a row tuple type named, for clippy 0.1.97's
  `type_complexity` under `--all-features`.

## [0.2.0] — 2026-10-22

An app served to other people, and a manifest that can say more.

0.1.1 had one way to serve an app: `dagpane run`, for a person at a terminal, on loopback.
0.2.0 adds `dagpane serve`, one replica of many — it binds every interface, answers `/healthz`
and `/readyz` on a port of its own, drains before it stops, and takes `--origin` for the
address a browser opens — and `dagpane host`, which serves every manifest in a directory from
one process, routed by the `Host` header, with a byte budget for the source data it loads. Any
of the three can sit behind an optional OIDC front door: `--auth-jwks` and its flags, and a
PKCE sign-in in the bundled page, with keys read from a file so that the door makes no outbound
request. Sources go past a CSV read once at start-up: `dagpane-connect` reads a file, a URL or
a Postgres query, the last two behind cargo features that are off by default; `refresh_secs` is
acted on while anybody is viewing, and `dagpane refresh` re-reads the sources and prints what
that cost. `dagpane export` writes a folder of static files whose page runs the engine as
WebAssembly, with no server behind it. The manifest gains derived columns, joins, SQL cells
that lower to the same steps, custom panes drawn by a JavaScript function, and
`place = "client"`, which is checked and reported and not yet served. The engine invalidates
per column, so a cell sleeps through a change to a column it did not read. And a connection is
kept alive and let go on purpose: a quiet one is pinged every 25 s, and a client that stops
reading is dropped.

**`mancube/dagpane:0.2.0` is the first published image that serves a browser through a
published port**, and `:latest` moves to it. 0.1.1 has only `run`, and a `run` bound to
`0.0.0.0` in a container allows a browser's socket only from `http(s)://0.0.0.0:8787`, so a
browser at `http://localhost:8787` got the page and dead controls. In a 0.2.0 container,
`serve … --origin http://localhost:8787` answers that browser and stops gracefully on
`SIGTERM` as PID 1, and CI asks every image a browser's question before it is published
(*Fixed*, below).

### Upgrading from 0.1.1

Eleven changes can stop something that worked on 0.1.1. Three reach a manifest, a client or a
script around the binary; the other eight reach only Rust code built against these crates.
The entries below that describe them say **Breaking**.

- **`check` refuses two kinds of manifest that 0.1.1 compiled, and so does every command that
  compiles one.** A step that cannot work on the table it is handed — a column that is not
  there at that point, or an aggregate over a type it has no meaning for — and a cell with
  steps whose `from` is not a table: a control, or a cell that ends in `count` or `scalar`.
  `check`, `graph`, `explain` and `run` now exit `1` naming the cell; 0.1.1's `check` printed
  `ok`, and the cell failed at run time instead. So these manifests were already broken, with
  two exceptions that worked well enough to miss: a `filter` with `skip_when` on a misspelled
  column showed nothing wrong while its control sat on the skip value, and a broken cell that
  no pane shows and no cell reads failed silently while everything else was served. Both now
  stop the app at start-up. **To upgrade:** run 0.2.0's `dagpane check` on every manifest
  first, fix the column it names (it suggests the nearest one), delete a cell nothing reads,
  and take the steps off a cell that reads a control — with none, such a cell is now an alias
  of the control.

- **A WebSocket client that stops reading is dropped.** The server pings a quiet connection
  every 25 s (`--heartbeat-seconds`), and drops one whose ping goes unanswered for 30 s
  (`--ping-timeout-seconds`) or whose frame cannot be written within 30 s
  (`--write-timeout-seconds`), each deadline plus the time a 128 kbit/s link needs. All three
  are on by default under `run`, as under `serve` and `host`; 0.1.1 sent no pings and had no
  deadlines. A browser answers pings in the transport and is unaffected. A script that holds
  `/ws` open without reading it, or whose library answers a ping only while it reads, is let
  go. **To upgrade:** keep reading the socket, so that the library answers each ping; or pass
  `--ping-timeout-seconds 0 --write-timeout-seconds 0` to keep the pings and turn both
  deadlines off, adding `--heartbeat-seconds 0` for no pings at all, as in 0.1.1. Keep any
  proxy's idle timeout above the heartbeat.

- **`run` prints more before its URL.** Its liveness settings — `dagpane: heartbeat 25s …`,
  `dagpane: writes …` and `dagpane: answers …` — now come between the title and the URL, so
  the URL is no longer the second line of stdout, and under `--auth-jwks` an `authenticated —`
  line comes first. The URL is printed once its port is bound, with the port the kernel picked
  under `--port 0`; a bind that fails names the address; and the warning for a non-loopback
  bind, still on stderr, is reworded and comes after the bind. **To upgrade:** find the URL by
  matching `^dagpane: http://`, not by line number, and stop matching 0.1.1's *There is no
  authentication in this version*.

- **`dagpane_core::frame::Frame` has a required method, `memory_size`**, and a defaulted one,
  `allocations`, so a `Frame` implemented against 0.1.1 does not compile. **To upgrade:** add
  `memory_size`, reporting the bytes the frame's buffers hold; a backend whose frames share
  buffers should override `allocations` as well.

- **`ArrowFrame::memory_size` is the `Frame` trait's method now, not an inherent one**, so a
  call needs the trait in scope. It also reports less for a CSV source's dictionary columns,
  which are no longer built at Arrow's default capacity (*Fixed*, below). **To upgrade:** add
  `use dagpane_core::frame::Frame;` where you call it.

- **`dagpane_app::App` has five more public fields** — `sources`, `renderers`, `cut`, `split`
  and `client_half` — so a struct literal written against 0.1.1 does not compile. **To
  upgrade:** build an `App` with `dagpane_app::compile` or `load`; by hand, take
  `let cut = dagpane_core::Cut::whole(&graph);` before the literal — it borrows the graph the
  literal moves — and add `sources: vec![], renderers: vec![], cut, split: None,
  client_half: None`.

- **Public enums have new variants, and none of them is `#[non_exhaustive]`:**
  `SessionError::OtherGraph`; `ManifestError::{Renderer, Placement, Step, NotATable, Sql}`;
  `PaneKind::Custom` and `View::Custom`; `ServerMessage::Reloaded`. An exhaustive `match` on
  any of them does not compile. **To upgrade:** add the arms, or a wildcard arm.

- **`dagpane_core::Inputs` is no longer `Send` or `Sync`.** It carries the cell's read log —
  the record of which columns a compute looked at, which is what per-column invalidation runs
  on — and that log is a `RefCell`. A compute that moved `inputs` into another thread, or
  shared it with one (`std::thread::scope`, rayon), compiled against 0.1.1 and does not now.
  **To upgrade:** take what each thread needs out of `inputs` first — `inputs.get(i)` and
  `inputs.by_name(..)` return a `&Value` that outlives the borrow of `inputs` — and share
  those.

- **`ServerMessage::Init` has four more fields — `renderers`, `client_half`, `frontier` and
  `dropped` — and `ServerMessage::Patch` one, `frontier`.** Rust that builds either variant,
  or destructures one without `..`, does not compile. Each new field is left out of the JSON
  when empty and defaults when absent, so for an app 0.1.1 could run, and a client that sends
  no saved state, the messages carry the fields they did. **To upgrade:** add `..` to
  patterns, build `init` with `AppSession::init_message`, and give a hand-built `Patch` an
  empty `frontier`.

- **The manifest's Rust types changed shape, though every TOML key 0.1.1 read is read the same
  way.** `SourceSpec.csv` is an `Option<PathBuf>` and `CellSpec.from` an `Option<String>`,
  because a source may now be `file`, `http` or `sql` and a cell may be `sql`; and `AppMeta`,
  `SourceSpec`, `InputSpec`, `CellSpec`, `StepSpec` and `PaneSpec` have new public fields.
  **To upgrade:** use `Some(..)` where you build `csv` or `from` and match on it where you read
  it; end a literal of `InputSpec`, `StepSpec` or `PaneSpec` with `..Default::default()`, and
  name the new fields in one of `AppMeta`, `SourceSpec` or `CellSpec`, which have no
  `Default`.

- **`dagpane_serve::serve` and `serve_on` keep their signatures and change behaviour.** They
  stop on `SIGTERM` as well as Ctrl-C, so the future returns `Ok(())` where under 0.1.1 the
  signal ended the process, or was ignored by it as PID 1; they apply the default liveness
  settings above; they close every socket with `1001` and wait up to 2 s for it; and they
  answer `GET /auth` and a declared renderer's path beside `/` and `/ws`. Only a program that
  embeds the server sees this. **To upgrade:** expect the future to resolve on `SIGTERM`, and
  for no pings and no deadlines, as in 0.1.1, call `serve_with` or `serve_on_with` with
  `Options { heartbeat: None, write_timeout: None, ping_timeout: None, ..Default::default() }`.

Outside these eleven, the command line and the manifest keep everything 0.1.1 had. Every 0.1.1
command line is still accepted — `check`, `graph --format`, `explain --set` and `--json`,
`run --port` and `--host` — with the same defaults, so `run` still binds `127.0.0.1:8787`, and
with the same exit codes: `0`, `1` with `dagpane: <message>` on stderr, and `2` for a usage
error. Every manifest key 0.1.1 read means what it meant, `csv = "…"` and `from = "…"`
included, and an unknown key is still refused. `explain --json` gains one key,
`interaction.changed_column`, which is `null` under `--set`.

### Added

- **`dagpane run` takes `--heartbeat-seconds`, like `serve` and `host`, and a test now shows
  each liveness flag reaching the server.** 0.1.1's `run` sent no pings at all; on `main`,
  once the heartbeat landed, `run` pinged every 25 s with no way to change it. The three
  flags — `--heartbeat-seconds`, `--write-timeout-seconds` and
  `--ping-timeout-seconds` — are now one group that all three commands share, defaulting to the
  server's own `HEARTBEAT`, `WRITE_TIMEOUT` and `PING_TIMEOUT` rather than copies of them. One
  function turns the group into the server's `Liveness`, so the three commands cannot disagree
  about a name, a default or what `0` means, and `run` prints the heartbeat line `serve` and
  `host` print. Nothing tested that a flag got past parsing: what each setting does was tested
  from `Options` inward, and the step from the command line to `Options` was not.
  `crates/cli/tests/liveness.rs` starts `run`, `serve` and `host` for real, with the three flags
  at three different numbers, and checks each over real sockets by something only its own
  number produces: how often a client that reads is pinged, and the allowance the server
  reports when it drops a client that stopped reading on a quiet connection, and one that asked
  for more than it read. Unit tests hold the rest: each flag parsed into its own setting, every
  field of `Options` passed on, the front door included, and every start-up line in each of
  its states. Eighteen mutations of the wiring and the start-up lines, all but one caught; six
  are caught by the socket tests alone, among them each command serving the defaults in place
  of what it was given, and `run` pinging at 25 s again. The one that survives turns a `0` back
  into the default on its way to the server. What `0` does is checked as far as the start-up
  line and the `Liveness` it parses to, because telling "off" from a 30 s default over a socket
  takes more than 30 s per command.

- **A ping that goes unanswered drops its connection, so a client that stopped reading on a
  quiet connection, or went, no longer keeps it for good.** The write deadline catches a
  connection stuck sending. On a quiet one — an idle dashboard with no scheduled source — no
  write ever waits, the heartbeat's pings keep the proxy's idle timeout from firing, and TCP
  gives up on a client only once it stops acknowledging, after a quarter of an hour, and never
  on one whose kernel still does: measured against a Linux client, that kernel grew its buffer
  to fit the pings and compacted them at its ceiling, a month's worth with none refused. Every
  ping now carries a sequence number and must be answered — by a Pong echoing it, which a
  client can send only after reading everything before it — within `--ping-timeout-seconds` on
  `run`, `serve` and `host`, 30 s by default and `0` for none, **plus the time a 128 kbit/s link
  needs for everything written since the last answer**, so a client reading a large frame
  slowly is not taken for one that stopped. A ping that misses it drops the connection, with a
  line on stderr naming the app — but not before whatever the client has sent is read, so an
  answer that landed while the server was busy writing to it or computing, or short of workers,
  still counts. The deadline and the heartbeat are asked of the clock before every frame, their
  timers only waited on: a client that never reads but keeps sending never lets the connection
  wait, and a loop that never waits leaves the runtime's timers behind — measured, an overdue
  ping went unseen through hundreds of thousands more frames, another second on an idle machine
  and four on a busy one. The clock can be ahead of what the runtime has read of the socket, so
  the runtime takes a turn before an overdue ping is believed. After a ping a connection waits on
  its socket and its timers together, rather than pinging again at once, and a heartbeat under a
  millisecond is a millisecond, so one due again before its ping is written cannot crowd the
  socket out. Each ping's payload is offset by a key drawn per connection, so a client that has
  stopped reading cannot answer by counting. A desktop browser answers pings with no JavaScript
  involved: measured in Chromium, a busy script, a frozen page and a background tab all kept
  answering, and only stopping the browser's processes drew a drop. **Breaking** for a client
  that holds `/ws` open without reading it, which 0.1.1 neither pinged nor dropped.
  `crates/serve/tests/unanswered.rs` stalls a real client on a quiet connection and requires the
  server to let it go under `run` and `host` while a client that reads is kept; refuses
  unsolicited pongs and pongs that count the pings; drops a client that never reads within half a
  second of its deadline, and not before it, while it is still flooding the server, on each of
  five connections in turn, and pings one that floods and reads on time; reads an 8.7 MB opening
  frame at about 1.5 MB/s under a one-second deadline, checks that thirty pings queued behind it,
  and requires the connection kept; keeps four clients whose answers land while the server is
  busy writing them megabytes, and one whose answer lands, twice, behind a Pong that answers
  nothing, while a pass holds the server's only thread; and waits out the stall with the deadline
  off as the control. Unit tests hold the ledger, including the case the slow reader found —
  pings written behind a backlog keep their time when an earlier one is answered. Eight
  mutations, each caught. A ninth, lifting the cap on how many frames are read for an overdue
  answer, survived while the deadline waited on its timer, the flood having outpaced the server
  unseen; with the clock asked, it is caught, and so are seventeen more of the loop around it.
  Six survive: the wait after a ping, needed only when a ping takes longer than the heartbeat to
  write; a turn of the runtime before every look rather than the first, which only costs time; a
  yield in its place, the same on the one-thread runtimes the tests use and weaker on the
  many-thread one production runs; and three that change nothing a client can see.
  `OPERATIONS.md` *A connection that stops reading*, `docs/RUNBOOK.md` §14.

- **A connection stuck sending to a client that has stopped reading is dropped.** A connection
  is a sequential loop, so a frame it cannot write stops everything behind it, and nothing
  bounded how long it could wait: a wedged tab, a proxy that stopped forwarding, or a client
  doing it on purpose held its session for as long as it liked — and, since scheduled
  refreshes, the rows it had when it stopped, which every other viewer had moved off. Every
  frame the server sends (opening frame, answers, `reloaded`, pings, closes) now has an
  allowance — `--write-timeout-seconds` on `run`, `serve` and `host`, 30 s by default and `0`
  for none, **plus the time a 128 kbit/s link needs for the frame's bytes**, so a client reading
  a large frame slowly is not taken for one that stopped — and a frame that misses it drops the
  connection, with a line on stderr naming the app. A client sent more than its link carries
  can still fall far enough behind to be dropped the same way, and reconnects onto the newest
  state. A client that stops reading and is sent nothing never makes a write wait, so it is
  not caught here; the ping deadline above is what catches it. **Breaking** for a client that
  stops reading what it is sent, which 0.1.1 waited on with no deadline.
  `crates/serve/tests/deadline.rs` stalls a real client and requires the server to let it go
  under `run` and `host` while a client that reads is answered throughout, reads an 8.7 MB
  frame at about 1.5 MB/s and requires it whole, and waits out the same stall with the
  deadline off as the control; a unit test holds the allowance itself, up to a deadline of
  `Duration::MAX`. Five mutations, each caught. `OPERATIONS.md` *A connection that stops
  reading*, `docs/RUNBOOK.md` §13.

- **`refresh_secs` is acted on: a running server keeps its data current, and every viewer sees
  the change.** On `main` a manifest could say `refresh_secs = 300` on a source — 0.1.1
  refused the key — and nothing read it again until the process restarted. Now `dagpane run`,
  `serve` and `host` check a scheduled source on its interval while anybody is viewing the
  app, read it when its version moved, and move every live viewer onto the new rows. ADR-0011
  is the record; `OPERATIONS.md` *Refreshing the data* is how to run it.

  **Read once, weighed once, held once.** The rows are read once per tick however many viewers
  there are, and become a new graph — `Graph::with_sources` — which weighs them once and shares
  everything else. Each viewer's session moves onto it with `Session::rebase`, so the rows from
  before the refresh are freed when the last viewer has moved. The obvious implementation —
  staging the table on each session — passes every value test and hashes the table once per
  viewer while every page keeps the graph it opened on, and with it the data from when it opened.

  **Each viewer recomputes only what reads the source, at their own filter**, and is sent a
  `reloaded` frame holding only the panes that moved — or nothing: identical rows build no
  graph and tell nobody, and a viewer whose panes the new rows do not move is sent nothing. The
  page paints it unasked, leaves a `set` in flight waiting for its own reply, and says
  *new data in sales* rather than claiming an interaction.

  **A refresh changes rows, never their shape.** Rows whose columns differ from the app's are
  refused and logged, and the app keeps what it had — the app was checked against those columns,
  and a change of shape is a deploy. Every refresh, failure and refusal is a console line.

  **Behind a front door, new rows go only to a token that still holds.** A token is checked when
  a socket opens. Before this, a connection that outlived its token could only go on seeing what
  it had — new data meant a restart, and a restart meant coming back through the door. Now a
  connection whose token has expired is closed with WebSocket code `4401` when new rows arrive
  for it, instead of being sent them, and the bundled page asks the viewer to sign in again
  rather than retrying a door that token cannot open. `crates/serve/tests/door.rs` checks both
  front doors over real sockets; `crates/serve/tests/reconnect.mjs` checks the page in Chromium.

  **Under `host`**, a schedule runs per admission while it is viewed, `Host::reload` replaces the
  resident slot so the next viewer opens on the new rows and the budget counts them, and
  `SessionLease::rebase` keeps each viewer from being billed for the refreshed table. `dagpane
  check` prints each scheduled source. The plan's exit criterion — with two viewers open, a
  change repaints both and no change repaints neither — is `crates/serve/tests/refresh.rs`, over
  real sockets; `crates/core/tests/oracle.rs` adds 480 refreshes over random graphs checked
  against a viewer who opened afterwards.

- **The process now knows what its viewers hold, and reports it beside the budget rather than
  in it.** `ROADMAP.md` §7's `--budget-mb` box, which called this a design question. The design
  could not be answered until the term was a number the process knew, so first it is one.

  `Frame::allocations` reports a frame's storage allocation by allocation, and `FrameLedger`
  counts each address once — so a projection of a source costs nothing, a filtered dictionary
  column is billed for its keys and not its dictionary, and two slices of one buffer are one
  buffer. `Host::session` and the new `Host::open_session` hand back a `SessionLease` with every
  session; the host keeps a `Weak` to it, so a viewer is counted exactly as long as their
  connection lives, and the connection records what its session holds after each pass with an
  atomic store and no lock. Under `dagpane host`, `/healthz` gains each app's `sessions` and
  `session_bytes`, their totals, and `held_after_eviction`.

  **Checked against the kernel, by a rig that could have said otherwise.**
  `benches/sessions/ledger.sh` ramps the held rig's three apps under `dagpane host` and reads
  both figures at every rung. What the ledger leaves out is 145–162 kB a viewer whichever app
  it is, while the ledger runs from 1.3 kB to 7 034 kB: everything that varies with the
  pipeline is on its side of the line, and what is left is the per-connection floor.

  **Reported, not enforced — and that is the decision the box asked for.** The budget evicts
  apps, and evicting an app frees nothing its viewers hold: their graph keeps its sources alive
  until they leave. That is also the gap pricing them surfaced. An app evicted while somebody is
  still looking at it leaves `resident_bytes` at once and memory only when they do;
  `held_after_eviction` lists it, matched by admission rather than by key, because a rollback is
  the original key again — matched by key, the viewer who sat through it would be booked against
  the reloaded copy and the copy they hold would vanish from the report. A test holds that, and
  `docs/adr/0010-viewers-are-reported-not-budgeted.md` records the decision.

- **What a viewer costs while they are *using* it — and the memory does not come back.**
  `benches/sessions/busy.sh`, `ROADMAP.md` §7's last open box, and the exclusion the held rig
  wrote into its own method: *"an interaction allocates transiently and would be measured as
  noise."*

  **The instrument is the reason it is measurable.** A pass over the bundled example takes about
  a third of a millisecond, so a sampler reading RSS every 50 ms observes an interaction costing
  nothing roughly a hundred and fifty times in a hundred and fifty-one. The rig reads `VmHWM` —
  a high-water mark the kernel maintains on every page fault — and resets it with `clear_refs`
  per window.

  **A burst's peak becomes the process's floor**, at every rung of all three ramps. It is a
  plateau rather than a leak, and those are two readings that look alike and mean opposite
  things: the identical burst fired again costs about a tenth of the first, and a window ten times
  longer raises the ceiling by about a quarter rather than by ten times. So the charge lands
  **once per viewer who has ever touched a control** — ≈ 12 kB of it on the bundled example,
  ≈ 1 449 kB on the same pipeline over 200 000 rows, and on an aggregating pipeline over those
  same rows a slope whose sign changes between runs, which is flat.

  **The two 200 000-row apps are 50× apart held and differ in *shape* under load.** Past about
  four concurrent viewers — the worker-thread count here — the aggregating app is at its ceiling
  and sixteen times as many viewers do not move it, while the row-keeping app climbs from 37 MB
  to 126 MB. Pinning the server to one core with `taskset` drops the aggregating app's transient
  to **0 kB at every rung**, which is the mechanism stated as an experiment: what a burst has to
  fault in is the *second and later* concurrent pass's scratch buffer, and with one worker there
  is never a second.

  **And the half not paid by the viewer who is busy.** `apply` calls `session.commit()` inline in
  the connection's `async fn`, so a pass occupies a tokio worker for its whole duration. A viewer
  held back from the ramp, asking only for state it already holds, is answered in 0.5 ms when
  nobody is busy and waits **2.3 s** with 64 neighbours dragging a 200 000-row app — while the
  same 64 on the bundled example cost it **9.0 ms**. Divide by each app's own pass and three apps
  spanning more than 300× in pass cost collapse onto one rule:

  > a viewer who is doing nothing waits about **(busy viewers ÷ worker threads)** passes,

  which holds when the denominator is moved with `taskset` and not only the numerator. That is
  the tail-latency item that had been reasoned from `crates/serve` for two rounds and was never
  a number.

  **A conclusion first drawn from that number is withdrawn in the same breath.** It read 2.7 s
  against a 25 s keepalive as an order of magnitude of margin — and the 2.7 s is two probes seen
  through a **three-second** window, which records a longer wait as censored and reports a lower
  bound. Such a window cannot produce a number above about three seconds whatever the truth is,
  so it could not have falsified the claim it was cited for.

  **`busy.sh` gained a rung with a thirty-second aperture and it answers the question.** Across
  two bursts on three processes, **75 of 81** probes were answered inside the window — median
  about 2 343 and 2 285 ms, longest **4 905 ms**, roughly **5.1×** under the 25 s keepalive. The
  other six were cut short at window close: bounded below by their truncation and above by
  nothing, so they are consistent with the rest and cannot confirm it. Read at that size, the
  wait did not grow to fill the wider window. The conclusion comes back **narrower than it
  went**: this load does not starve the keepalive, rather than the keepalive being safe. The
  rule remains the worrying part, because the wait is pass × viewers ÷ workers: a slower app or
  a smaller host walks toward that interval with nothing else changing.

  **And a third correction, which reverses a diagnosis published one round earlier.** The rig
  was folding censored probes into the same median as completed ones, at the clock time the
  window shut — a value known to be too small. Where nothing is censored that changes nothing;
  at the worst rung of the worst app, where 3 of 11 probes never returned, it dragged the median
  from 2 248.5 ms down to **431.6 ms**, *below* that app's own thirty-two-viewer rung. That
  impossible row was published, and blamed on the three-second window being too narrow. It was
  not the window. Over completed probes the three-second ramp agrees with the rule at **every
  rung of all three apps** and matches the thirty-second measurement of the same rung to within
  4%; what the wider window buys is sample count — five completed probes become thirty-eight —
  and therefore the right to make the claim at all. `busy-session.mjs` now aggregates completed
  and censored apart, keeps the mixed figures under `_with_censored`, and prints what never came
  back as the rung's health warning.

  The rig needed three corrections before it could be believed, and each is a finding rather than
  tidying: a **fresh process per rung**, because the first version walked one process up the
  ladder and so measured every rung against the previous rung's peak; the **same burst twice**,
  to tell a plateau from a leak; and **three processes a rung, medianed**, because `peak − idle`
  depends on what the allocator was already holding free and two runs of one rung came back
  12 MB and 0 kB. Its guard earned its place too: a patch carrying no panes fails the run, and it
  did — a per-burst value cursor re-sent a viewer the value it already held, the engine reused,
  and without the check the rig would have reported that an interaction is free while reporting
  that it never caused one.

  **And a spot check that changes who those numbers describe.** Everything above is a glibc build;
  the `Dockerfile` ships a static **musl** binary on `scratch`. On musl the retained memory is
  *negative* — the process ends a burst 15 MB smaller than it started it at four dragging viewers,
  235 MB smaller at sixty-four — and a pass costs **1.7× more with one viewer working and more
  than fourteen times more with four**, on a constant sixty-five sessions so that concurrency is
  the only thing varying. That gap between the two is the finding: a build that is uniformly
  slower and one that serialises look alike at four dragging viewers and want different fixes.
  This runtime allocates heavily per pass and mallocng serialises where glibc's per-thread arenas
  do not. One app, two repetitions, four rungs: a spot check, and enough to say that **every
  published figure here is glibc's and the container is not.** `OPERATIONS.md` says so where an
  operator meets it and `ROADMAP.md` §7 carries what is left.

  `OPERATIONS.md` §Sizing now says to size for *viewers × (held + busy)*, and its advice to
  aggregate upstream is kept with a better reason and a correction: aggregating does not make a
  pass cheap — `filter` builds all 200 000 rows before `group_by` discards them — it makes the
  cost stop growing with viewers.

- **`dagpane_serve::Options` carries the heartbeat and both deadlines — `heartbeat`,
  `write_timeout` and `ping_timeout`** (`Some(HEARTBEAT)`, `Some(WRITE_TIMEOUT)` and
  `Some(PING_TIMEOUT)` by default) — and **`serve_host_replica` takes them together, as a
  `Liveness`**, rather than as three `Option<Duration>`s side by side, which would swap
  without a word from the compiler. `Options::default()` takes all three from
  `Liveness::default()`, so the two front doors cannot drift apart. `HEARTBEAT`,
  `WRITE_TIMEOUT`, `PING_TIMEOUT` and `SLOWEST_READER` are public.

- **Public API for refresh.** `Graph::with_sources`, `Graph::initial`, `Session::rebase`,
  `App::with_sources`, `AppSession::rebase`, `refresh::read` and `refresh::Reading`,
  `Host::reload`, `SessionLease::rebase` and `SessionLease::admission`,
  `ServerMessage::Reloaded`, `dagpane_auth::Viewer::expired` and `dagpane_serve::TOKEN_EXPIRED`.
  `SessionError` gains `OtherGraph`, which an exhaustive `match` has to name, as it has to name
  `ServerMessage::Reloaded`: **Breaking** for an exhaustive `match` on either enum.
  `dagpane_app::source_builder` is public so that a refresh loads in the representation the
  compile chose, and `dagpane refresh` asks it rather than deciding again from a feature of
  its own.

- **`Host::session` returns `(Session, SessionLease)`**, and a host connection holds the lease for
  as long as it lives. There is no way to get a session from a `Host` without one, on purpose: a
  path that skipped it would be a viewer the process holds memory for and cannot see.
  `--budget-mb`'s help says what it does not count and where that is reported.

- **`dagpane host` is operated like `dagpane serve`.** The same probes on a listener of their
  own, the same unready-then-drain stop, and the same `SIGTERM`. What is not the same is the
  one decision worth stating:

  > **A hosting process is ready when it can compile and serve, not when every app it holds is
  > healthy.**

  The tempting answer is the other one, and it is wrong for a reason rather than a preference:
  one broken manifest is a fault *every* replica has, for the same reason, at the same moment,
  because the manifests are the shared thing. A readiness probe that walked the fleet would
  take every replica out of the pool together and turn one bad file into a total outage, while
  reporting something no amount of rescheduling can fix. `dagpane check` in front of the deploy
  is the gate for a broken manifest, and it fails before anything is listening.

  What does differ is the **description**. A single app's identity is fixed when it compiles; a
  fleet's changes while it runs, so `Health` is asked per request and `/healthz` lists what is
  resident *now* — each app with the digest of its manifest bytes and what it costs, against the
  byte budget. The fleet question one app answers ("do the replicas agree?") is then askable of
  every app at once, and a redeploy is visible as the digest changing rather than inferred.

  `an_app_that_cannot_compile_does_not_make_the_replica_unready` is the test, and the mutation
  that makes `/readyz` walk the fleet fails it.

- **A connection that survives being ignored, and a page that comes back.** Two halves of one
  property — a viewer should not have to touch anything — and the second half was a claim this
  project had already been making.

  **The server pings every 25 s.** A dashboard nobody is clicking is the ordinary case, not an
  idle one, but an AWS ALB, an nginx `proxy_read_timeout` and most ingress controllers reclaim
  a connection they have seen no bytes on for sixty seconds. So a viewer who is merely
  *reading* was disconnected, and the page left behind rendered perfectly and answered nothing
  with no error anywhere. `--heartbeat-seconds`, `0` to disable. It needs no client half: a
  browser answers a Ping in the transport and cannot send one from script, so the server is the
  only end that can start it.

  **The page reconnects on its own** — exponential, capped at 30 s, and jittered, which is the
  part that is about a fleet rather than one page: every viewer of a drained replica is
  reconnecting at the same instant, and without jitter they keep arriving together for as long
  as the outage lasts. It costs one pass and can land on a different replica, because a session
  *is* its input values and the viewer carries those in their URL fragment.

  One close is deliberately not retried: a socket that never spoke, on a page holding a token,
  is a refusal rather than a drop, and retrying it on a timer hammers a door that is not going
  to open and buries the message saying so.

  `crates/serve/tests/run.sh` is new and is what makes the client half checkable at all —
  nothing here had ever executed `client.html`; the existing check greps it. Real Chromium over
  the DevTools Protocol, driven from bare Node with **no npm dependency**, which is the same
  rule the wasm smoke test follows. Nine checks, and three mutations caught: never retrying,
  never clearing a pass that was in flight when the socket went, and retrying a refusal like
  any other close.

- **`dagpane serve` — the same app, deployed as any number of replicas.** `dagpane run` was
  written for a person at a terminal: it binds loopback, prints a URL, derives its `Origin`
  allowlist from the address it bound, and stops when that person stops it. A replica is none
  of those things — it is stopped by something that will not read output, sent traffic by
  something that only asks yes-or-no questions, and reached at a name it was never told. So
  the defaults are a separate command rather than a flag on that one, and `run` keeps its
  laptop defaults.

  **Stopping is a sequence.** A replica that closes its listener the moment it is signalled is
  still in the load balancer's pool — the balancer finds out at its own pace, and every
  connection routed in the meantime is a reset. So a stop goes unready first (`/readyz` →
  `503`), waits `--drain-seconds` for the balancer to notice, and only then stops accepting.
  Measured against a real `SIGTERM` with `--drain-seconds 3`: `readyz=503` while the app port
  was **still serving `200`**, exit `0` after 3.004 s.

  **`/healthz` and `/readyz`, on `--admin-port` and not the app's.** The app's port has four
  endpoints and no others, `GET /{*path}` is a namespace an app's manifest controls, and the
  app's port is the one an ingress publishes — three reasons agreeing that the supervisor gets
  its own door. Leave it out of the Service.

  `/healthz` stays `200` **while draining**, which is the one part worth stating twice: a
  liveness probe that failed during a drain would have the supervisor conclude the process had
  hung and `SIGKILL` it, in the middle of the graceful stop it had just asked for.

  **`--origin`, which `OPERATIONS.md` said did not exist yet.** A container needs a wildcard
  bind to be reachable, and the allowlist derived from `0.0.0.0:8787` is an origin no browser
  sends — so the page loaded with `200`, the upgrade was refused with `403`, and the controls
  did nothing with nothing in the log to say why. Naming the origins you publish at
  **replaces** the derived list rather than extending it, and a trailing slash or a pasted path
  is refused at start-up naming the fix, because both look correct in an address bar and fail
  identically to a string that is nothing like it.

  **`/healthz` reports the digest of the manifest bytes this replica holds** —
  `dagpane_host::manifest_digest`, the identity `dagpane host` already routes and evicts by.
  `OPERATIONS.md` named the failure and called it a deployment problem: *two replicas holding
  different bytes are serving two different apps under one name*. It still is one. It was also
  invisible, with no symptom but viewers disagreeing with each other, and now it is one field
  to collect and one `sort -u` to count.

  `--origin` **drops the scheme's default port**, because a browser's `Origin` omits it:
  `https://x.example:443` is sent as `https://x.example`, and the comparison is exact, so the
  explicit spelling — the one somebody copies out of a config file — would otherwise declare an
  origin that can never match and refuse every upgrade. `https://x:80` keeps its port, because a
  default port for the *other* scheme is not a default port.

  `crates/serve/tests/replica.rs` drives the real server on two real listeners. Eight
  mutations, eight caught: sleeping before going unready, not sleeping at all, making
  `/healthz` mirror `/readyz`, shutting the probes down when the drain starts, letting declared
  origins extend rather than replace, letting a stopped replica report itself draining again,
  never telling the probe listener the app stopped, and making the fingerprint a constant.
  ADR-0009 is the argument.

- **A page can boot its half from the opening frame alone.** `ServerMessage::Init` carries a
  `client_half` block for a split app: the manifest, and one column list per `[[source]]`.

  The manifest is **re-emitted from what the server parsed**, not re-read from disk, so the
  page compiles exactly what the server compiled rather than a file somebody edited since —
  a manifest's bytes are its identity here, and two halves built from different bytes are two
  different apps wearing one name. The schemas come from frames already loaded, so producing
  them costs no re-read; `Source::schema` is explicitly not promised to be cheap and for a
  CSV it is a full parse.

  It carries the app's renderer scripts too, as bytes and not paths. `compile_with` demands a
  declared script by name — a missing one is the same `ManifestError::Renderer` a missing file
  is — and the manifest is re-emitted whole, so a split app with `[app] renderers` would hand
  the page a manifest naming scripts it was never given and fail at `compile_with` rather than
  draw anything. `a_page_whose_half_declares_a_renderer_gets_the_renderer` is the case.

  `SchemaSource` is what the page compiles against: a source that answers with a shape and a
  frame of no rows. It exists because `compile_with` must load every source to decide a CSV's
  column types, and the point of cutting below the data is that the page does not get the
  data. The compiler wants types, not rows, and types are a few dozen bytes for a table of any
  size.

  Two tests carry it. `a_half_compiled_from_shapes_is_the_same_half` requires a half compiled
  from shapes to be identical to one compiled from the CSV — cell for cell, id for id, same
  frontier, same drawn views once real rows arrive. `a_page_can_boot_from_the_opening_frame_alone`
  serialises a real `init`, discards the server, and requires a page built from that message
  and nothing else to draw what the undivided app draws.

  A stand-in whose shape is **wrong** does not produce a subtly different app — it fails to
  compile, which is the failure mode to want.

  The costs are asserted rather than hoped for: the boot block is under 4 KB and constant in
  the size of the data, while the opening frame is dominated by the frontier. An `init` for a
  split app is as big as the app's rows, because cutting below the data means the data crosses
  once — the same cost `dagpane export` pays.

- **Either half of a split app can now be run, and the protocol carries the frontier between
  them.** The placement entry below checks a cut and reports it; this is the layer that would
  serve one.

  `AppSession::open_side` runs the server half or the page half over its own graph, with its
  own rendered-view cache — a pane repainted in the browser is not recorded on the server,
  which would otherwise make the stats block claim it sent something nobody saw. **A pane
  belongs to whichever side holds its cell**, so no `Pane` field says which side it is on and
  there is no second answer that could disagree with the cut.

  On the wire, `init` carries the **full** frontier and `patch` carries the delta — the same
  pairing `full_views` and `patch` already had, for the same reason. `BoundaryValue` is the
  wire shape and holds an `Outcome` rather than a `Value`, so a failure upstream of the cut
  arrives as a failure instead of a null the page would draw as a legitimately empty answer.
  Both fields are omitted from the encoding when empty, so an app that declared no placement
  sends byte-identical messages to the ones it sent before. In Rust they are new fields of
  `ServerMessage::Init` and `Patch`, beside `client_half` (above), `renderers` and `dropped`
  on `Init`: **Breaking** for code that builds either variant, or destructures one without
  `..`.

  `dagpane-wasm` takes `side: "client"` to open the page's half, and `dp_deliver` applies a
  server message and answers with the page's own patch. The extraction is in Rust and not in
  JavaScript deliberately: applying a pass's boundary values **together** is the one
  obligation the transport carries, and a page that unpacked a frontier itself could deliver
  half of one with no test in this repository seeing it. Absent `side`, the module runs the
  whole app — which is what a `dagpane export` bundle does, since it has no server to feed it.

  What this buys is pinned by
  `the_two_halves_together_show_what_one_undivided_session_shows`: two sessions talking over
  the real messages produce the same panes with the same rendered views as one undivided
  session, first paint and after every interaction. And
  `a_page_side_interaction_never_reaches_the_server` is the point of the whole feature as two
  assertions — the page repaints, and the server's epoch does not move.

  **`dagpane run` still evaluates every cell on the server for a placed app**, exactly as it
  would with the `place` lines deleted, and `dagpane check` says so. The switch is one line
  and is deliberately not flipped: a browser that cannot yet consume a frontier would render a
  placed app with its page-side panes simply missing, which is worse than ignoring the cut.
  `ROADMAP.md` §4 has what is left, including two design questions this work surfaced — the
  page has to type-check its half without the data, and the stats bar needs a defined meaning
  when two halves each run a pass.

- **Where a cell runs is a line in the manifest.** `place = "client"` on a `[[cell]]` or an
  `[[input]]`, and nothing else about the app changes — same verbs, same pipeline, same
  compiler. `examples/apps/20-placed.toml` is `examples/sales.toml`'s pipeline with four of
  them added.

  **Placement is monotone: a cell on the server may not read a cell in the page.** That one
  rule is what makes a cut a *frontier* — values cross once, in one message per pass — rather
  than a sieve costing a round trip per height boundary. A manifest that breaks it is refused
  at `check` time, by name:

  ```
  dagpane: `region_totals` runs on the server and reads `filtered`, which runs on the
  client: values cross the cut once and never come back. Move `region_totals` to the
  client, or `filtered` to the server.
  ```

  `dagpane check` reports the two numbers a deployment turns on — how wide the frontier is,
  and how many controls would need no network at all.

  **Nothing serves a split yet**, and `check` says so on every placed app: `dagpane run` and
  `dagpane export` evaluate every cell on their own side, so a placed app runs today exactly
  as it would with the `place` lines deleted. What exists is the mechanism and its proof —
  `Graph::split`, `Frontier`, `Split::deliver`, and the tests below. ADR-0008 argues the
  design and states plainly what is left; `ROADMAP.md` §4 lists it.

  The check that matters is the **split oracle**: two hundred generated graphs, each cut at a
  random admissible place, both halves driven through twelve interactions, and after every one
  the pair must agree **cell for cell** with an undivided session. It asserts its own coverage
  too, failing if too few seeds produced a real split. It has already earned its keep — it
  caught that a client seeded with only a *delta* starts with holes, which is why
  `full_frontier` exists beside `frontier`.

  Also new in `dagpane-core`: `Session::set_outcome`, so a boundary cell that failed crosses
  as a failure rather than as a null the page would draw as a legitimate empty answer.

- **The engine runs in a browser, and the client cannot tell.** `crates/wasm` holds an
  `AppSession`, takes a `ClientMessage` from a function call, and answers with a
  `ServerMessage` — which is what `dagpane-serve` does with a socket in the middle. The client
  gained a `transport`; everything above it is written once.

  ```sh
  $ rustup target add wasm32-unknown-unknown
  $ cargo build -p dagpane-wasm --target wasm32-unknown-unknown --release
  $ dagpane export examples/sales.toml --out dist
  dagpane: Sales explorer — dist
      1.3 MiB  dist/dagpane.wasm
      4.8 KiB  dist/dagpane.js
     70.4 KiB  dist/index.html
      1.4 MiB  total

    Serve the whole directory over http — `cd dist && python3 -m http.server`
    — or put it behind any static host. A browser will not run it from file://.
  ```

  A folder for any static host — served over `http://`, since a browser refuses modules and
  WebAssembly from a `file://` origin, and the page says so if you try.
  `crates/wasm/tests/run.sh` drives that bundle in a real WebAssembly engine and asserts the
  interaction costs **11 cells / 8 visited / 6 evaluated / 1 reused / 4 changed / 3 untouched /
  3 of 7 panes** — the same numbers CI asserts against the server, because a browser build
  that recomputed a different number would be a different product with the same name.

  **1.32 MiB raw, 365 KiB gzipped** as 0.2.0 builds it (1.10 MiB and 318 KiB when
  `BENCHMARKS.md` measured it on 2026-09-18), five exports and **no imports** — no `getrandom`
  backend, no wasi shim, no COOP/COEP, which is what `dagpane-core`'s clocklessness buys once
  there is a browser to spend it in. Against DuckDB-Wasm's 34.25 MB and DataFusion's 27 MiB,
  the payload argument `ROADMAP.md` §4 calls false for a query engine is true for a thin
  evaluator, and `BENCHMARKS.md` now has it measured rather than asserted.

  **No wasm-bindgen.** `cargo build --target wasm32-unknown-unknown --release` is the whole
  build: about forty lines of `extern "C"` over linear memory and about the same again of
  hand-written JavaScript, against a proc-macro tree and a CLI whose version has to match.

  **And the measurement came back sideways, which is the useful part.** §4's trigger was an
  interaction dominated by the round trip. It is — the wire is about half of every interaction
  on loopback — but wasm is **2.2–2.8× slower at the identical pass**, so the browser is
  *slower* on two of the three apps measured. What transfers is the *method* rather than the
  figure: a break-even is `wasm pass − server pass`, a property of the app's own pipeline, and
  **0.08–0.49 ms** is what these three apps came to on one machine. Typical round trips clear
  that, and `benches/roundtrip/` is how to check a fourth app rather than assume it.
  Client-side compute buys you the wire and charges 2.5× on the pass to do it; `BENCHMARKS.md`
  and ADR-0007 say so in those words. Not built here: a Web Worker, and everything a server
  was doing. (Per-cell placement was on this list and is now the entry above it — the
  mechanism, not a served split.)

- **`custom` panes — a new drawing is one JavaScript function, not a new server binary.** The
  runtime draws five things, and a sixth used to mean editing `PaneKind`, `View`, `render`, the
  manifest compiler and the client's `switch`.

  ```toml
  [app]
  renderers = ["renderers/heatmap.js"]

  [[pane]]
  cell = "latency_by_hour"
  custom = { renderer = "heatmap", columns = ["day", "hour", "p99"],
             options = { low = "#f7f4ea", high = "#2f6f4f" } }
  ```

  ```js
  window.dagpane.renderer("heatmap", (view, options, el) => { … });
  ```

  The engine keeps the part that can be wrong: it still decides which rows exist, whether
  anything moved, and what goes on the wire. A renderer is handed the answer and an element and
  is never on the path that produces one — so a custom pane whose view did not change is still
  absent from the patch, and a renderer cannot make the product claim untrue. `options` is
  opaque JSON rather than `Value`, because typing it would make every new option a change to
  `dagpane-app`, which is the cost the whole thing exists to remove.

  Three things stay the runtime's job because a renderer cannot do them: a named column that is
  gone is an error rather than a silently missing series, truncation is reported, and a
  renderer that throws takes out its own pane and nothing else. Scripts are read when the app is
  compiled, so `dagpane check` fails on a missing one and serving one is a map lookup rather
  than a file read a request steered. `examples/renderers/heatmap.js` is a working example.
  `PaneKind` and `View` gain `Custom`: **Breaking** for an exhaustive `match` on either.

- **Ordering constraints — a `sort`'s column is a question about order, not a dependency.** A
  top-N pane depends on the order its ranking column put the rows in and on the columns it
  totals. Move every value in the ranking column and the ranking is identical, so the pane is
  identical, so it does not run.

  ```console
  $ dagpane explain examples/apps/19-wide-telemetry.toml --set busy_cpu=35 --change-column metrics.cpu0_user
      ran      busy_scrapes         changed
      ran      memory_by_host       changed
      ran      hosts_present        same value — nothing below it ran
      reused   busiest_ten_memory   its inputs had not moved
    changed 1 column of a 122-column frame; recomputed 4 of 11 cells
  ```

  One column, one edit, one pass. Three cells *filter* on `cpu0_user` and their rows moved;
  one *ranks* by it and its order did not. Without the constraint that same edit recomputes 5
  of 11.

  The same two conditions as a predicate constraint, and the same cheap check first. What it
  is worth, measured rather than asserted:
  `a_top_n_pane_mostly_sleeps_through_a_single_edit_to_its_ranking_column` puts a top-five
  pane through forty single-row edits to its ranking column and it sleeps through 16; an
  order-preserving edit — a uniform shift, a rescale, a re-baseline — scores 40 of 40.
  Whole-value granularity scores 0 on both. `ROADMAP.md` §3 records what it does *not* buy:
  nineteen of the twenty bundled apps sort after a `group_by` and meet neither condition.

- **Predicate-range constraints — a filter's column is a question, not a dependency.** A cell
  downstream of `filter(amount >= 400)` depends on *which rows survived*, not on the values
  that picked them. So the engine records the predicate and the rows it selected, and compares
  that.

  ```console
  $ dagpane explain examples/apps/19-wide-telemetry.toml --set busy_cpu=40 --change-column metrics.cpu0_user
    changed 1 column of a 122-column frame; recomputed 0 of 11 cells

  $ dagpane explain examples/apps/19-wide-telemetry.toml --set busy_cpu=35 --change-column metrics.cpu0_user
    changed 1 column of a 122-column frame; recomputed 4 of 11 cells
    patch: 3 of 9 panes — busy_scrapes, tightest_host, memory_by_host
  ```

  Same column, same edit, three cells filtering on it. At a floor of 40 the same 129 of 204
  rows clear it before and after, so none of them can have a different answer. At 35, three
  rows cross.

  The cheap check runs first: an unmoved column cannot have moved its selection, so the common
  case still costs one digest comparison and the predicate is never re-run. Two conditions
  keep it sound — the filtered column must be the input's own, and the rows it ran over must
  be the input's rows — so a filter on a derived column is never a constraint, and neither is
  a filter after another. ADR-0006 §4 has the constructed case that makes the second of those
  a correctness rule rather than a tidiness one.

- **Sub-node invalidation — a column is the unit, not a table.** A cell that reads three
  columns of a hundred now sleeps through a change to the other ninety-seven.

  ```console
  $ dagpane explain examples/apps/19-wide-telemetry.toml --change-column metrics.disk_sdb_write_ops
    changed 1 column of a 122-column frame; recomputed 0 of 11 cells
    patch: 0 of 9 panes — nothing to send
  ```

  The table changed. Every cell was still visited — they all declare an edge to `metrics`
  and the engine cannot know better until it looks — and none ran. Moving `cpu0_user`, which
  three cells filter on and a fourth ranks by, can recompute only those four and the cells
  below them; moving `net_eth0_rx_bytes`, which one cell sums, recomputes one and sends one
  pane.

  What a cell read is recorded as it runs, once per pipeline step rather than once per cell
  of the table, and an input nothing was said about keeps the whole-value comparison — so the
  default is always the old, safe behaviour and every narrowing is a claim somebody wrote
  down. ADR-0006 has the design, what it costs in memory, and the two things to know before
  relying on it.

  The counts on `examples/sales.toml` are unchanged, which is the assertion that none of this
  altered what the runtime does on an app that is not wide enough to need it.

  `Inputs` now carries the read log, a `RefCell`, so it is no longer `Send` or `Sync`:
  **Breaking** for a compute that moves or shares `inputs` across threads (*Upgrading from
  0.1.1*).

- **`dagpane explain --change-column CELL.COLUMN`** — rewrite one column of one source frame
  and report what it cost, the way `--set` reports what turning a control costs. The edit is
  synthetic and the output says so. Given alongside `--set`, the controls settle in their own
  pass first and the column change is still the one thing measured — which is how you ask what
  a data change costs at a threshold other than the manifest's default.

- **`examples/apps/19-wide-telemetry.toml`** — a node exporter's scrape flattened one column
  per metric, 122 columns wide, of which the page reads five. The nineteenth example, and the
  only one whose lesson is about the data moving rather than about the controls. Its eleventh
  cell is the one app in the set that earns an ordering constraint: a top-ten by CPU reporting
  free memory, which never shows the column it ranks by.

- **SQL cells — a front end over the nine verbs, in a grammar small enough to close.**

  ```toml
  [[cell]]
  name = "by_region"
  sql = """
    select region, sum(amount) as revenue
    from sales
    where amount >= :min_amount
    group by region
    order by revenue desc
  """
  ```

  **It is not a second engine.** The statement is parsed, its tables are resolved, and it
  lowers to the same `Step` values a `[[cell.step]]` compiles to — a `filter`, a `group_by`,
  a `sort`. By the time anything runs there is no SQL left, so nulls, type rules, division by
  zero, the join's duplicate-key refusal and the digest short-circuit are the ones already
  written down and cannot acquire an exception. `crates/app/tests/sql.rs` holds eight
  questions written once as SQL and once as steps, asserted to render identically; that
  differential is the contract.

  **The edges come out of the parse tree.** `from sales` makes the cell depend on the cell
  `sales`; `:min_amount` makes it depend on that control. Nothing scans the text, so a table
  name inside a comment or a string literal is not a dependency and a quoted identifier is not
  a keyword — the two cases `ROADMAP.md` §6 named as the reason SQL was last, both tested.

  **The grammar is closed, and hand-written.** The parser accepts only what lowers, so "refuse
  what cannot be resolved" — the gate this item had to pass — is a property of the grammar
  rather than a blocklist somebody has to keep complete. That is why it took no dependency
  despite the roadmap anticipating one: a third-party parser accepts all of SQL and would have
  inverted the arrangement, and a blocklist of SQL features is never complete. ADR-0005 is the
  record, and it states the cost rather than hiding it — **this is not SQL**, it is a dialect
  that fits on a page.

  Refused by name, with what to write instead where there is something: `with`, `union`,
  `having`, `distinct`, window functions, subqueries, `right` and `full` joins, `cast`, `like`,
  a comma-separated `from`, `count(<expression>)`, chained comparisons, a multi-column
  `order by`, and a second join.

  ```console
  $ dagpane check app.toml
  dagpane: app.toml: cell `out`: `having` is not supported; filter the grouped cell in a
    second cell instead
    line 4: group by region having n > 1
                            ^
  ```

  Supported: `select` with expressions and `as`, `*`, one `join` (`inner`, `left`,
  `left semi`, `left anti`), `where`, `group by`, `order by`, `limit`, the five aggregates,
  and `case` / `between` / `in` / `is null` / `||`, which are desugared into the expression
  language. What the dialect cannot say and does not pretend to: there is no `skip_when`, and
  a `select` produces a table, so `scalar` and `count = true` stay steps.

- **`examples/apps/18-team-load.toml`** — delivery against deploys, five teams, every cell a
  `select`. `tools/verify.py` now gates nineteen manifests.

- **Two more expression functions: `is_null(x)` and `contains(haystack, needle)`.** `is_null`
  is the second function that sees a null and keeps going, and without it a null was something
  an expression could propagate but never *ask about* — which made "how many of these are
  missing?" unwriteable. `contains` is the substring test, matching the `filter` step's
  comparison. Both are reachable from `derive` as well as from SQL's `is null` and the
  `contains(...)` call.

- **`Expr` can be built from parts** — `Expr::column`, `Expr::binary`, `Expr::call` and the
  rest — so a front end that parsed something else produces an expression directly instead of
  rendering text for the parser to read back. The constructors also render the source, fully
  parenthesised, so an error about a lowered expression still quotes something a person can
  read.

- **Joins — the ninth verb.** `join = { with = "accounts", left_on = "account_id",
  right_on = "account", how = "left" }`, with `inner`, `left`, `semi` and `anti`.

  `with` names a cell, so the edge is written out exactly the way a filter's `param` is and
  resolved by the same function — `dagpane graph` draws both sides, and a `with` that names
  nothing is a compile error rather than an edge that quietly does not exist. That was never
  the hard part of a join. **Everything that is hard is about data that does not fit the join
  the author had in mind**, and each of those now fails loudly:

  * **a duplicated key on the right** silently multiplies rows and doubles a total. Refused,
    unless `multiple = true` says it was meant — so the ordinary join is a *lookup*, and the
    flag tells the next reader that the output may be longer than the left.
  * **a key that is `int` on one side and `text` on the other** would match nothing and leave
    an empty page with no explanation. Refused by `dagpane check`, where both schemas are
    known, and at run time where they are not.
  * **a column name on both sides** would leave every later step finding the first one.
    Refused unless `suffix` distinguishes them.
  * **a null key** matches nothing, including another null.

  `how` is required and has no default: `inner` is SQL's, and choosing it silently is how a
  page loses rows nobody asked it to lose. `semi` and `anti` add no columns and no rows — they
  are filters that happen to read another table — so they return `left.take_rows(…)` and
  allocate nothing but the hash map. `right` is `left` with the two cells swapped; `full` is
  not built, and `How`'s documentation names the one decision that would have to be made
  first rather than guessing at it.

  `transform::join_schema` is one function with two callers, the checker and the transform,
  which is what stops a join that `dagpane check` passes from being one the run time refuses.

  ```console
  $ dagpane explain examples/apps/17-service-risk.toml --set environment=staging
    6 cell(s) never looked at: slo, deploys, tier, slo_scoped, burn_by_service,
                               services_watched
    patch: 1 of 5 panes — risk
  ```

  Two sources, two controls, and each control reaches one side of the join. Filtering the
  deploy log cannot touch the SLO half of the page, and the graph says so before it runs.

- **`examples/apps/17-service-risk.toml`** — error budget against deploy activity, which
  needs both tables on one row and so could not be written before this. `tools/verify.py`
  now gates eighteen manifests.

- **Derived columns — the eighth verb.** `derive = { name = "margin", expr = "revenue - cost" }`
  computes a new column one row at a time, over a hand-written expression language in
  `dagpane-core/src/expr.rs`: literals, column references, `$parameter` references, arithmetic,
  comparisons, `and`/`or`/`not`, and thirteen functions. No aggregates, no joins, no user
  functions, no SQL.

  **A bare name is a column. An edge is spelled `$`.** `revenue - cost` reads two columns and
  depends on nothing new; `amount * (1 - $discount)` reads one column and one cell, and
  `discount` becomes an edge in the compiled graph. The compiler builds edges from the `$`
  tokens the lexer produced and reads the expression for nothing else, so the dependencies a
  derived column declares are visible by reading it and a `$` that resolves to nothing is a
  compile error rather than an edge that quietly does not exist. That is ADR-0001's rule
  applied to an expression, and the ADR carries the amendment saying so.

  What it costs at run time: one column. `derive` shares every column it was given through a
  new `frame::with_column` adapter rather than materialising a new frame, so it is the same
  `Arc` bump every other verb became.

  ```console
  $ dagpane explain examples/apps/16-margins.toml --set target_margin=70
    4 cell(s) never looked at: accounts, plan, costed, book_margin
    patch: 2 of 6 panes — clearing, by_verdict
  ```

  `costed` computes margin, margin percent and revenue per user for all 360 accounts and is
  **not looked at** when the floor moves, because none of those three expressions contains a
  `$`. The one that reads the slider is a cell of its own. That is the mechanic the new
  example app exists to show.

- **`examples/apps/16-margins.toml`** — account margins, and the app `15-unit-economics`
  could not be. It is in `tools/verify.py`, which now gates seventeen manifests.

- **An OIDC front door** — `crates/auth`, `--auth-jwks` and friends, and the PKCE flow in the
  bundled page. Without the flags nothing changes: the socket is open and the CLI warns about
  a non-loopback bind, as before (the warning is reworded, and comes after the bind; see
  *Upgrading from 0.1.1*).

  **This process never talks to the identity provider.** Keys come from a file the operator
  supplies, so there is no discovery request to fail at start-up, nothing to redirect, and an
  air-gapped install works — the runtime still makes no outbound requests, even with a front
  door on it. Rotating keys is a copy and a restart.

  Getting a token is the page's job, which is what PKCE is for: a public client with no secret
  to keep. Verified end to end in a real browser against a stub provider — redirect out, code
  back, exchanged, code stripped from the URL, token in `sessionStorage`. **Never in a URL**:
  it travels in `Authorization: Bearer`, or in a `Sec-WebSocket-Protocol` entry for a browser,
  which cannot set headers on `new WebSocket()`. A query string is logged by every proxy in
  the path.

  **`alg: none` and `HS256`-signed-with-the-public-key are closed by construction.** The
  algorithm type has no variant for either, so they cannot be allowlisted; the JWKS loader
  skips symmetric keys, so there is no secret to HMAC against. Both attacks are mounted in
  `crates/auth/tests/verify.rs` and refused.

  A bad token is `401` and says the same thing whatever was wrong with it, so a caller cannot
  iterate towards one that works. A **good** token for another app is `403` — sending that
  person back to a login would be a loop that cannot succeed. The detail goes to the log.

  One flag has no default and the server refuses to start without it: `--auth-apps-claim` or
  `--auth-any-app`. Both wrong answers are silent ones.

  Not covered, and `SECURITY.md` says so: per-pane authorisation, an audit of who read what,
  and revocation before a token expires.

- **Durable sessions — and there is still no session store.** A session is its input values,
  so the viewer carries them: the client keeps them in the page's URL **fragment** and hands
  them back on the socket's query string, and `AppSession::resume` stages them before the
  first render. Reconnecting after a restart costs **one pass**, not a render at the defaults
  followed by a correction.

  Reload the page and your filters are still there. Send the URL to a colleague and they see
  what you see. A viewer who lands on a different replica after a deploy sees the state they
  left, because they brought it — there is nothing to run, replicate, evict or lose.

  A store would have been the obvious design and was rejected on ordering, not scale: a
  session id is a bearer token, and a store keyed by one — shipped before there is any
  authentication in front of it — is a way to read somebody else's session.

  **A resume is an ordinary `Set`**, through the same two predicates, with no privileged
  seeding path. A saved state naming a computed cell or an unknown one is dropped and
  reported, never applied. It differs from `Set` in one way only: `Set` is all-or-nothing,
  and a resume applies what it can and tells the client what it could not — so a manifest
  that renamed an input last week does not break every bookmarked link, and the viewer is
  told rather than shown different numbers under the same URL.

  The opening frame of a connection that carries no saved state is **byte-identical** to
  before, asserted by a test.

- `benches/loadgen/` — a protocol-level load generator, and the apps-per-core figure it
  found. Built because the browser rig's own result said it had to be: a Chromium page per
  viewer costs ~24 ms a round trip, which is larger than a dagpane interaction. This one
  costs **67 µs** over an in-process echo.

  **224 apps on one pinned core** — 448 concurrent sessions, 1 908 interactions/s, p99 75 ms
  inside a 250 ms budget, generator at 8.9% of its cores, reproduced three times. The server
  runs under `taskset` on one named CPU and the generator on the others, so *per core* is
  literal. Against the same workload, service demand measured by the browser rig puts marimo
  at 3.7 apps/core and Streamlit at 1.2; what licenses reading those as capacity is that the
  same model predicts 200 for dagpane where the ramp measured 224 — two rigs, no shared code,
  12% apart.

  Conditional on a heavy workload that `BENCHMARKS.md` states beside the number: two viewers
  per app moving a control every 200 ms, continuously, over 600-row apps.

  Every reply is held to an oracle, **including the absences** — a patch carries only panes
  whose view changed, so a generator that ignored a missing pane could not tell "nothing
  needed to change" from a missed invalidation. A mismatch fails the run and exits non-zero.

- `benches/fleet/` — the fleet benchmark, and the first result published from it.

  The same app written three times — dagpane, Streamlit, marimo — each idiomatically in its
  own runtime, driven by one browser that sets a control and waits until the number on
  screen matches an **independent oracle**, so a runtime that renders a wrong number fails
  rather than scoring well. Four arrangements, because dagpane is measured *both* ways: one
  process per app (how the baselines arrange themselves) and N apps in one process (what
  `crates/host` is for). The difference between those two is multiplexing alone.

  Marginal resident cost of one more app, as PSS: **0.25 MB** for `dagpane host`, 94.8 MB
  for Streamlit, 106.6 MB for marimo. 128 apps in one process hold 37 MB. Both RSS and PSS
  are reported, because summing RSS across a fleet of Python processes counts every shared
  page of libpython once per process — and where they differ, PSS is the honest one.

  **It did not produce an apps-per-core number, and says so where the number would be.** A
  browser per viewer on the same machine as the fleet saturates before dagpane does, so
  every point past sixteen apps measures the load generator. The driver floor is 24 ms and
  dagpane's p50 at small N is 22 ms, which means the only honest reading of those rows is
  "below this harness's resolution" rather than a latency. Both are stated in
  `BENCHMARKS.md` rather than rounded off.

- `crates/connect` — where a source's rows come from. One trait with **two** questions:
  `version()` is cheap and answers "has anything changed?" from metadata alone; `load()`
  reads the rows. A scheduled refresh asks the cheap one every tick and the expensive one
  only when it moved.

  Three implementations. `file` (CSV, and the format is an enum now rather than a hardcoded
  `csv:` field, so the next reader is an addition). `http` (a URL returning CSV) and `sql`
  (one read-only Postgres `SELECT`, no pushdown, no cursor) are **behind features that are
  off by default** — see *Changed* below.

  A `Version` is deliberately **not** a content digest, and the type says so at length: it
  is the source's own claim about its own metadata, comparable only against an earlier claim
  by the same source, and it can be wrong in one direction. Each implementation documents
  when. A server that sends no `ETag` and no `Last-Modified` reports a version that never
  repeats, so it reloads every tick rather than risking the stale-but-equal answer; a
  Postgres source versioned by row count alone cannot see an `UPDATE`, which is why `watch`
  exists and why the documentation says to name a column. A test asserts *both* halves of
  that — the blind source failing to notice, and the watching one noticing.

- `dagpane refresh <app>` — re-read the sources and print exactly what it cost.

  ```
  sales  unchanged (d75d49f577730d08)
  no cell moved: 0 of 11 cells visited
  ```

  Two filters, and each catches what the other cannot. The source's staleness check decides
  whether it is read; the engine's digest of what came back decides whether any cell
  recomputes. So `--force` over an untouched file reads 600 rows and *still* repaints
  nothing — a nightly export that produces identical bytes leaves a viewer's dashboard
  alone.

  `--watch <seconds>` re-reads on an interval and prints a line only when something moved.
  It exists because a single run on a freshly compiled app is *always* the unchanged case —
  compiling it read the sources a moment ago — so without it the command could only ever
  demonstrate half of what it measures. Watching the bundled example while its CSV is edited
  reports `9 of 11 cells visited`: the two control cells are not downstream of the source
  that moved, and are never looked at.

- Manifest: `[[source]]` takes `file = { path, format }`, `http = { url }` and
  `sql = { dsn, query, watch }` alongside the original `csv = "…"`, which is unchanged and
  is exactly `file = { path, format = "csv" }`. Exactly one, checked by the same rule that
  checks a control's kind. A manifest naming `http` or `sql` against a binary built without
  that feature fails at compile time, naming the feature — not at the first refresh, and
  never as a source that silently loads nothing. In Rust, `SourceSpec.csv` is an
  `Option<PathBuf>` now, as `CellSpec.from` is an `Option<String>`, since a SQL cell has
  none: **Breaking** for code that builds or reads either.

- `App::sources` — the compiled app keeps the things that produced its rows, so it can read
  them again. Without it a compiled app is a photograph, and a refresh, a schedule and a
  control plane are all impossible for the same reason. **Breaking** for anything
  constructing `App` literally.

- `crates/host` — many apps in one process. An app is keyed by `(app id, manifest digest)`,
  so a redeploy is a *different key* rather than a mutation of the same one, and three
  properties fall out of that with no mechanism of their own: a viewer who reconnects after
  a deploy cannot be handed the graph that was deployed over, a rollback is a key change
  rather than a rebuild, and two processes holding one key hold the same graph. One
  `Arc<App>` per key however many viewers; every connection owns its own `Session` over it.
  Eviction is against a **measured** byte budget — see `Frame::memory_size` below — with the
  least recently opened app going first, an app larger than the whole budget refused rather
  than admitted at every other app's expense, and an idle sweep that only an explicit sweep
  performs. `tests/isolation.rs` carries thirteen tests, including a source that resolves
  one key and returns a different manifest's bytes: nothing is compiled, because the key
  names the bytes.

  No socket and no runtime in this crate, and CI greps for it. `crates/serve` owns the
  socket.

- `dagpane host <dir>` — every `*.toml` in a directory served from one process on one port,
  routed by the `Host` header. `sales.toml` is the app `sales`, reachable as exactly one label
  in front of a declared domain: `sales.localhost` always, and `sales.example.com` for each
  `--domain example.com`. Any other name — a bare `sales`, an address, `x.sales.localhost`,
  `sales` in front of a domain nobody declared — gets `404` before anything is read, compiled
  or evicted; *Fixed* below has why. `--domain` repeats, takes `*.example.com` and a trailing
  dot as spellings of `example.com`, and refuses — at start-up, before anything is bound, with
  the fix or the reason named — a URL, a port, a path, an address, a comma list, a single
  label other than `localhost`, `internal` or `test`, a name ending in `.local` (multicast DNS,
  which any machine on the network answers for), and anything else that is not a domain to
  publish under. Declaring one trusts every name directly under it, so it must be a zone
  whose DNS you control. Start-up prints which names reach an app, and warns on a wide bind
  with no `--domain` and on a `--domain` that begins with an app's own name. A filename that
  is not a DNS label is skipped and reported at start-up rather than taking the process down.
  Editing a manifest on disk changes its digest, so the next request compiles the new one and
  the old graph is evicted — a redeploy with no deploy step. `--budget-mb` and
  `--idle-minutes` are the eviction policy.

- `dagpane_serve::serve_host` / `serve_host_on` — the same, as a library.

  The `Origin` check **generalises** here rather than carrying over. With one app it is the
  address the process bound; with many on one port there is no single address to derive one
  from, and the port a browser saw is the proxy's, not this process's. So the rule becomes:
  the `Origin` must be `http` or `https` and name the `Host` the request is already asking
  for — the same "open it at its own address", stated for a server that has more than one.
  Without it, a page one party has open could open a neighbouring app's socket on the same
  port; that case does not exist for a single-app server and is a test now.

  **Under `localhost` the port must agree too**, when `Host` carries one: the port `Origin`
  names, or 80 or 443 by its scheme, must be `Host`'s. A browser resolves `sales.localhost` to
  loopback whoever serves it, so any other local server — a dev server on `:3000`,
  `python -m http.server` — serves pages at `sales.localhost:3000`, and those must not open
  `sales.localhost:8787`'s socket. A `Host` with no port, as a proxy forwarding nginx's `$host`
  sends, is compared by name alone, and a name under a `--domain` stays port-blind, for the
  proxy reason above. All of this is CSRF defence and not the rebinding defence — a page whose
  name is pointed at this machine sends that name as both headers — which is why the names
  answered are the boundary. An unrouted name gets a `404` at `/` rather than the client shell,
  which would otherwise be a page whose socket fails with nothing to read; a name outside every
  declared domain is told `this server does not answer to that name`, and stderr says so once
  per refused domain.

- `OPERATIONS.md` and `docs/RUNBOOK.md` — how to run this in front of other people, and what
  to do when it is already broken. Every message quoted in either was produced by this
  binary rather than written from memory, and the two facts most likely to cost an operator
  an afternoon are stated with the evidence: the `/ws` `Origin` check refuses a reverse proxy
  on a different hostname (`403`, page loads, controls dead), and 0.1.1 handles only `SIGINT`
  while systemd and Kubernetes both send `SIGTERM` by default. 0.2.0 handles both; *Fixed*
  below has it.

- `examples/` — fifteen worked apps grouped by role, the data behind them, a Jupyter bridge
  and an object-storage refresh loop. `examples/tools/verify.py` asserts per app that an
  interaction both skips work and repaints something; it runs in the `claim` job.

### Changed

- **`run`, `serve` and `host` print their addresses once they are bound, so a URL on screen
  means its port is listening, and `--port 0` works.** Each printed its URL before it tried to
  bind it: `run` its URL, `serve` its app and probe addresses, `host` its list of apps. With the
  port taken, `run` printed its URL and then `Address already in use`, and a URL was no
  evidence of anything. Now every address is printed after its listener is bound, from the
  listener itself:
  - a URL means its port is bound and listening;
  - `--port 0` and `--admin-port 0` print the ports the kernel picked;
  - a bind that fails is an error naming the address,
    `127.0.0.1:8787: Address already in use (os error 98)`, where `run` used to leave the
    address out.

  The start-up lines are reordered to match: the settings first, then any warning, then the
  addresses. Both warnings that name an address — a reachable address with no front door, and
  `serve` on a wildcard with no `--origin` — name the address bound. A fixed port is bound
  before a port 0, so with `--port 0` and a fixed `--admin-port` the kernel cannot hand the
  probes' port to the app first, and `--port 0` with `--admin-port 0` is no longer refused as
  two listeners on one port. **Breaking** for a script that took `run`'s URL from the second
  line of its output, where 0.1.1 printed it: match `^dagpane: http://` instead.

  The tests change with it. `crates/cli/tests/liveness.rs` runs each server on port 0 and reads
  the port it printed, which replaces binding a port and letting it go, and the retry that came
  with it. `crates/cli/tests/e2e.rs` requires no URL, and an error naming the address, when the
  app's port or the probes' is taken, and that every address printed on port 0 answers: the
  app's, and the probes' `/healthz`. Unit tests hold both warnings. Seventeen mutations,
  thirteen caught. The four that survive are where a warning is printed and which address it
  is handed, which a test could only reach by binding a wildcard address, and the bind order,
  which depends on the port the kernel picks and was checked in a network namespace instead.
  `docs/RUNBOOK.md` §2 is rewritten for the new behaviour.

- **A verdict moved and four documents that totalled it up did not.** `POSITIONING.md` §3's score
  line read *zero of four fully met* after condition 1's own verdict above it had been changed to
  met, and so did every other place that totals it up — `ROADMAP.md`'s opening among them, and
  one of them uses that score as half of a gate. The honest reading is **two of four fully met,
  two partly**, and all four now say so with a note about what they said before. The same sweep found per-session memory still called unmeasured in four more places a
  round after it was measured. `ROADMAP.md` §7 had already written the lesson down and it was
  learned again anyway, in files that were open at the time; the habit that catches it is one
  line — when a measurement lands or a verdict moves, grep the tree for the word that used to be
  true.

- **What one more viewer costs, measured — and it narrows a claim this project makes in nine
  places.** `benches/sessions/`, `ROADMAP.md` §7's first item, and the last of its four to be
  answered.

  The rig ramps *idle* sessions 0 → 512 against one `dagpane run`, reads `smaps_rollup` rather
  than `ps`, and takes the least-squares slope rather than a subtraction between two rungs —
  RSS grows in allocator steps and does not come back down. The bundled example: **179 kB per
  session**.

  **The comparison is the result, not that number.** The same pipeline over 200 000 rows costs
  **7 248 kB** a session; an *aggregating* pipeline over the same 200 000 rows costs **145 kB**.
  Same data, same process, same sockets — 50× apart. So a session costs what its pipeline
  **materialises**, not what its app **sources**.

  Both halves of that matter. **The sources really are shared**, and the 145 kB is the first
  measurement that says so — §7 had singled out `Arc::ptr_eq` as *"asserted by a test rather
  than inferred from an RSS reading"*, and this is the reading. **The computed frames are not
  shared**, and cannot be: two viewers with two filters must have two answers. That was never
  wrong, and it was never priced.

  So *"a hundred viewers of a 600-row app are a hundred slot vectors over one table, not a
  hundred copies of it"* — true, and read as a statement about the total, which it is not. Even
  on the bundled example a session costs **8.5× the CSV it is sharing**. The sentence has been
  narrowed everywhere it appears to say what is shared rather than to imply what is not.

  The operational consequence is in `OPERATIONS.md` under *Sizing*: **`--budget-mb` counts
  source bytes and none of this is in it**, so a fleet of row-keeping apps with many viewers is
  sized against the smaller of its two costs.

- **`dagpane check` names a bad column reference before the app runs**, in every verb and not
  just the new one. Sources are loaded by `compile`, so the schema at each step of each
  pipeline is known before a session exists; the checker threads it through `filter`,
  `derive`, `select`, `sort`, `group_by` and `scalar`, and reports the column that is missing,
  the columns that are there *at that point*, and a Damerau-Levenshtein suggestion.

  ```console
  $ dagpane check app.toml
  dagpane: app.toml: cell `net`, step `derive`: `net = amont * (1 - $discount)`:
    no column `amont` — did you mean `amount`?; the table here has `order_id`, `day`,
    `region`, `channel`, `units`, `amount`
  ```

  It is best-effort **by construction**: a cell whose `from` names a cell declared later in
  the file has no knowable schema, and everything downstream of one is left to the run time
  rather than guessed at. The run-time checks did not move, and they are the same code —
  `Expr::bind` against a different scope. All sixteen example apps compile unchanged.
  **Breaking** for a manifest with such a reference, which 0.1.1 compiled and which failed
  only at run time.

- **The client's "fetches nothing" is now "fetches no third party",** and the server has a
  fourth endpoint. A renderer script is code the page did not ship with, so `GET /<renderer>`
  serves one from memory — the bytes were read when the app was compiled, so no request steers
  an `open(2)` and a path this process does not already hold is a `404`. The route is absent
  unless a manifest declares a renderer.

  The old claim was absolute and is not any more, so it is restated rather than quietly
  dropped: `the_client_is_one_self_contained_file` now enumerates **four** same-origin
  requests — `GET /auth`, a configured provider's token endpoint, a declared renderer script,
  and `./dagpane.js` in an exported bundle — and fails on a fifth. `compile_renderers` refuses
  a renderer path that is absolute, climbs with `..`, or contains a `:`, so neither `import`
  can name another origin; a renderer that fails to load takes out its own pane rather than
  the page. **The air-gapped deployment still renders**, which is the property the original
  rule was protecting. `ARCHITECTURE.md`, `OPERATIONS.md`, `crates/serve/README.md` and
  ADR-0007 say it in those words.

- **`dagpane export --wasm` says what the default is relative to.** With no flag it looks in
  `target/wasm32-unknown-unknown/release/` **relative to the current directory**, which
  resolves to a module only in a dagpane workspace that has just built one. The failure now
  prints the absolute path it tried and names the three cases that need `--wasm` — an
  installed binary, a shell below the workspace root, and a `CARGO_TARGET_DIR` pointing
  elsewhere — instead of leaving a relative path on screen for the reader to resolve against
  a working directory they cannot see from it.

- **"There is no benchmark in this repository" is narrowed to the claim that is still true.**
  `ROADMAP.md` §7 and `ARCHITECTURE.md` both said it in the present tense while
  `BENCHMARKS.md` sat beside them holding a row sweep, payload sizes, a fleet comparison and
  round-trip figures. What is actually still unmeasured is what §7 is about: apps-per-core,
  memory under N viewers, and latency against another runtime under identical load. The rule
  those documents were protecting survives with one word added — **no *general* performance
  claim** — so a dated figure that names its app, its machine and its command is allowed, and
  a sentence about how fast this runtime *is* remains blocked on §7.

- **A cell with no steps is an alias of whatever it reads, including a control.** It was
  documented as an alias and was one only for tables; a cell reading a slider produced a
  `CellError` at run time. It now passes the value through, and a cell that has a *step* and
  reads something that is not a table — a control, or a cell ending in `count` or `scalar` —
  is a compile error naming both. **Breaking** for a manifest with such a cell, which 0.1.1
  compiled.

- **`ColumnData` gained `with_capacity` and `push`,** replacing two private helpers in
  `transform.rs` that did the same thing. `push` promotes an `Int` into a `Float` column — the
  one conversion an expression needs, because `if(c, 1, 2.5)` is statically a float and
  evaluates to an int on the rows that take the first branch.

- **A missing column at run time now suggests the nearest one too**, through the same function
  the compile-time checker uses.

- **A cell's steps are normalised before they are compiled.** `StepSpec` (the TOML shape)
  becomes a `Step` — one verb, literals resolved, expressions parsed — and `compile_cell`
  works on that. It is what lets a SQL cell lower to the *same* steps a pipeline does rather
  than to a second kind of step that would need a second copy of every check below it.

- **`Agg` and `How` print the word the manifest spells.** An error saying `Sum` or `Anti` was
  telling an author about a word they did not type; both now `Display` in the `snake_case` the
  TOML uses.

- **"No HTTP client anywhere" is now "one crate, optional, off by default".** The old rule
  was worth what it cost — a data-app runtime that can phone home is not one anybody
  self-hosts — and real sources made it impossible to keep literally. It became a shape
  instead: the clients live in `crates/connect` and nowhere else, both are `optional`, and
  `connect`'s `default` feature list is empty. CI checks those three and then checks the one
  that actually holds — that `cargo tree` on a default `dagpane-cli` resolves neither. A
  manifest rule can be satisfied while another crate's default feature turns the client on;
  the resolution cannot. `cargo install --path crates/cli` still links no HTTP client and no
  database driver.

- `dagpane_app::csv` moved to `dagpane-connect` and is re-exported from its old path, so
  `dagpane_app::csv::parse` still resolves.

- `Frame::memory_size` is now part of the `Frame` trait, required rather than defaulted. It
  was an inherent method on the Arrow backend; a caller admitting apps against a byte budget
  needs to ask it through `Arc<dyn Frame>`, and a default implementation could only guess —
  rows times a nominal width per column type — which is the one thing such a caller must not
  be handed. `Table` answers exactly (buffer capacity plus the heap behind every string),
  Arrow answers with `get_array_memory_size`, so a dictionary-encoded column reports its
  dictionary once rather than once per row. **Breaking** for anything outside this repository
  implementing `Frame`, and for a caller of `ArrowFrame::memory_size`, which now needs the
  trait in scope.

### Fixed

Several of these fix something no release had. `host`, the heartbeat, custom panes and their
renderers, `OPERATIONS.md` and the ADRs from 0005 on are all new in 0.2.0, so a bug in any of
them lived only on `main` between 0.1.1 and this release, and nobody on 0.1.1 met it.

- **A stop closes every socket with `1001` and waits for it, instead of dropping it.** The
  drain's last step, "stop accepting and let what is in flight finish", was true of requests
  and only half true of sockets: `axum`'s graceful shutdown stops tracking a connection the
  moment it upgrades, so `axum::serve` returned with every viewer still connected and the
  runtime was dropped under them — a pass in flight finished, but the socket then went with no
  close frame, so a browser was told `1006` and backed off as from a failure. Now each socket
  is closed between passes with `1001`, *going away* (`GOING_AWAY`), after the drain and never
  during it: a viewer is served through the drain, a pass already running is answered before
  the close, and a message not yet read is dropped with it (the page carries the viewer's
  values to its next connection). Everything after the listener closes — the requests `axum`
  is finishing, then the sockets — is held to `CLOSE_GRACE` (2 s), because a client that sent
  half a request, or stopped reading, could otherwise hold the stop until a supervisor's
  `SIGKILL` took every other close with it; and the binary then lets its runtime go rather
  than wait on a pass still running, which is abandoned and its viewer reconnects. A pass
  already running when the stop is signalled can still delay the stop by what it has left: it
  holds its thread, and while it does the runtime may not see the signal or a timer. The page answers `1001` by going back inside half a second
  without advancing its backoff. Measured against a real `SIGTERM` with `--drain-seconds 3`:
  `close=1006` at 3.005 s before, `close=1001` at 3.005 s after, exit `0` both times. Held by
  `tests/replica.rs` and `tests/fleet.rs` (served through the drain, then `1001`; a half-sent
  request cannot hold the stop), `tests/deadline.rs` (a viewer stuck in a write cannot hold
  it, under `serve` and `host`), `crates/cli/tests/liveness.rs` (a real `SIGTERM` under
  `run`, `serve` and `host`, and a stuck viewer under `run`) and `tests/reconnect.mjs` (a
  browser is told `1001`, says the server is stopping, and comes back). Under `run`, which
  has no drain, the change is the close and a wait for it — a round trip, normally, and never
  more than 2 s.

- **The image is asked a browser's question now, and the docs no longer hand out a 0.1.1
  container path whose controls are dead.** CI asked a built image `--version` and `check`,
  and neither is a browser, so nothing caught that the documented
  `docker run … mancube/dagpane:0.1.1 run /app/your-app.toml --host 0.0.0.0` served a page
  whose socket refused every browser: a wildcard-bound `run` allows only
  `http(s)://0.0.0.0:<port>`, an origin no browser sends. One step, the same in the image job
  of `.github/workflows/ci.yml` on every CI run and of `.github/workflows/docker.yml` before every publish, against the
  image about to be pushed — nothing is pushed until it passes — starts the image as
  `serve /app/sales.toml --origin http://localhost:8787 --drain-seconds 1`, waits for
  `/readyz`, and requires `101` from `http://localhost:8787`, `403` from `https://evil.example`
  and from the bound `http://0.0.0.0:8787`, and then that the container exits `0` within 4 s
  of `docker stop` — which, as PID 1, it does only by handling `SIGTERM`.
  `crates/cli/tests/e2e.rs` holds the rule through the binary: under
  `--origin https://dash.example` that origin gets `101`, any other and the bound address
  `403`, and no `Origin` `101`. **0.1.1 has no `serve`**, so `README.md`, `docs/DOCKERHUB.md`
  and `examples/bucket/README.md` stop offering its `run --host 0.0.0.0` as a way to serve a
  browser, `OPERATIONS.md`'s container example stops running a `serve` that 0.1.1 does not
  have, and `OPERATIONS.md` and `docs/RUNBOOK.md` stop saying there is no flag to fix it:
  serving from a container means `mancube/dagpane:0.2.0` and `serve … --origin` with the URL
  the browser opens — `http://localhost:8787` for a port published on the same machine.
  `docs/RUNBOOK.md` §10 stops saying `SIGTERM` is not handled, which the same step now proves
  false of 0.2.0, and names 0.1.1 as the build it is true of; `examples/bucket/serve.sh`, the
  notebook quickstart and its `Panel.serve` stop saying there is no authentication, and say
  what a wildcard bind costs under `run`; the quickstart stops pulling 0.1.1 to serve; and
  `COMPETITORS.md` stops crediting 0.1.1 with the optional front door, which arrives in 0.2.0.

- **`dagpane host` answered any name whose first label was an app's, so a page whose name
  rebinds to the machine could read every pane.** Builds of `main` since `dagpane host` landed
  routed any name whose first label was `sales` — `sales.<anything>`, a bare `sales` — to
  `sales.toml`, and an address by its first number, `127.0.0.1` to `127.toml`; the socket's
  `Origin` check asked only that `Origin` name the same host as `Host`. A page at
  `http://sales.attacker.example:8787` whose owner then points that name at `127.0.0.1` sends
  its own name as both, so it passed the check and read every pane; `GET /` for that name
  compiled the app as well, and could evict others to fit it. Only `<app>.localhost` and
  `<app>.<a --domain>` are answered now — exactly one label in front of a declared domain,
  compared exactly and never as a suffix — and any other name gets `404` before anything is
  read, compiled or evicted. As a library: `DirAppSource::new` answers `<app>.localhost` alone
  and `with_domains` adds a `dagpane_host::Domain` per domain, checked by `Domain::parse`; a
  refused name is the new `HostError::OutsideDomains`; a provided `AppSource::domains`,
  none by default, lets the refusal log say that `x.team.example.com` is one label too deep
  under a declared `example.com`, rather than under no domain that is answered; and the
  contract on `AppSource::resolve` now binds every source to answer only names its operator
  declared.
  Under `localhost` the socket's `Origin` must agree with `Host` on the port too, when `Host`
  carries one, because any other local server can serve a page at `sales.localhost:3000`, and
  until now such a page could open `sales.localhost:8787`'s socket; both holes were reproduced
  against the built binary. **No release has them**: `dagpane host` first ships in 0.2.0, with
  this fix, so only a build of `main` from before the fix has them. `SECURITY.md`,
  *`dagpane host` and DNS rebinding*, has the rule and what it still does not cover, and
  ADR-0012 the decision. Tests: every name, in `crates/host/src/source.rs`; the rebinding
  shape, a proxy that moves the port and the `localhost` port rule, in
  `crates/serve/tests/multi_app.rs`; and the names and the once-per-domain stderr line through
  the binary, in `crates/cli/tests/e2e.rs`.

- **A heartbeat too long to schedule, or of zero, no longer panics every connection.** A
  `--heartbeat-seconds` of about 2^63 or more, or an `Options::heartbeat` of `Duration::MAX` —
  a natural way to say never — overflowed the clock when the first ping was scheduled. Every
  connection died the moment its opening frame went out, and its page reconnected into the same
  panic. `serve`, `host` and `run` all take the flag. The interval is
  capped at a hundred years, which is never in practice. An `Options::heartbeat` of
  `Duration::ZERO` died the same way, because the timer refused a zero period; zero now sends no
  pings, as `--heartbeat-seconds 0` always has. `crates/serve/tests/heartbeat.rs` holds both.

- **A CSV source's dictionary columns were billed for Arrow's default capacity.** The streaming
  builder chose a dictionary from the reader's counts and then built it with
  `StringDictionaryBuilder::new()`, which starts at 1 024 keys and grows by doubling — and
  `memory_size`, which `--budget-mb` is summed from, counts a buffer's capacity rather than its
  length. It is now sized from the same counts: one key a row, and the dictionary at its distinct
  count. The bundled example's source goes from 43 140 bytes to **23 252**, nearly half of it
  slack; the 200 000-row fixture in `benches/sessions/` from 7 962 180 to **7 201 652**, within
  about a kilobyte of what a viewer of its row-keeping pipeline holds — so *about its source
  again per viewer* is now what the accounting says as well as what the kernel did. Found by the
  session ledger: a host test printed a 456 652-byte source for 400 000 bytes of data. A plain
  text column still reserves on Arrow's twelve-bytes-a-value rule of thumb, because the reader's
  counts carry no text lengths, and the builder now says so where it does it.

- **`ROADMAP.md` §7 and `POSITIONING.md` described measured work as unbuilt.** §7 was titled
  *"the concurrency numbers that do not exist"* and its body said *"nothing here measures what
  it costs to host many apps or serve many viewers"* — while `benches/fleet/` held the memory
  comparison, `benches/loadgen/` held **224 apps on one core** across four runs, and both held
  p99 under load. `POSITIONING.md` graded the same condition *"not met"* on the grounds that
  *"no apps-per-core number has been measured. No p99 has been measured. No memory figure has
  been measured"*, and asserted that *"the multiplexing story does not exist"* — which had been
  false since `crates/host` landed on `main`.

  All four of §7's boxes are ticked, with what each one actually measured beside it, and a new
  list of what is genuinely still open underneath. §7 keeps both of its wrong headers on the
  record, because the pattern is the point: a roadmap item is not done when the work lands, it
  is done when the file claiming it is undone is edited.

- **`--idle-minutes` configured a sweep that never ran.** `Host::sweep_idle` has existed since
  the day `crates/host` did and was called only by that crate's own tests, so on `main` before
  this fix an app left residency on a redeploy or under budget pressure and **never for being
  idle** — whatever the flag said. `OPERATIONS.md` and `ROADMAP.md` §1 both listed it as a known
  gap. `dagpane_serve::sweep_idle` is the caller; it lives in the crate that owns a clock,
  because the one that owns the map deliberately does not. It runs at half the idle window, so
  an app leaves somewhere between `--idle-minutes` and one and a half times it, and
  `--idle-minutes 0` keeps the old behaviour.

  The sizing advice that went with the gap was wrong as a result: *"size `--budget-mb` on the
  assumption that everything opened stays resident until the budget forces a choice"* was only
  honest while nothing was sweeping.

- **Evictions were recorded and never printed.** The log is in memory and bounded and nothing in
  the binary read it, so an app leaving residency was invisible from outside except as a
  slower next request. The sweep prints one line per eviction, naming the key, the reason and the
  bytes freed.

- **`OPERATIONS.md` promised a reconnect that did not exist.** *"A restart drops every open
  page. Viewers reconnect automatically and get a fresh first render"* was in the
  **Refreshing the data** section from the start, and it was false: `client.html` answered
  a closed socket with a banner reading "Disconnected" and stopped. Every documented data
  refresh was therefore a reload on every open dashboard. The sentence is now true rather than
  edited.

- **`ClientMessage::Refresh` said it was what a client does after a reconnect.** It is not, and
  the reason is structural: a session *is* a connection, so a reconnect is a new session and
  its opening frame is an `init` carrying the viewer's values back off the query string — there
  is nothing left over to refresh. Nothing in this repository ever sent it. The message stays,
  for a client that keeps a socket across losing its own state; a page is not one.

- **ADR-0009 claimed a rolling update was invisible to viewers.** Half true as written: the
  drain closed sockets — with no close frame, it later turned out — and the page's answer to a
  closed socket was that banner, so "their next connection" meant a reload the viewer had to
  think of. The ADR now carries the
  correction beside the claim rather than a quiet edit.

- **`SIGTERM` is handled, in every mode.** It was not, and what that meant depended on the
  PID: as an ordinary process, immediate termination; **as PID 1** — which is how the published
  `scratch` image runs the binary — there is no default disposition to apply, so the signal was
  *ignored* and the process ran until the grace period expired and `SIGKILL` arrived.
  `OPERATIONS.md` measured 11 s for a `podman stop`, paid once per replica per rollout. Since
  systemd and Kubernetes both send `SIGTERM` by default, that was the ordinary path and not an
  edge case. Measured now: `SIGTERM` to `dagpane run`, exit `0` in 3 ms. The
  `KillSignal=SIGINT` and `STOPSIGNAL SIGINT` workarounds `OPERATIONS.md` recommended are no
  longer needed, and are harmless if you have them. **Breaking** for a program that embeds
  `dagpane_serve::serve` or `serve_on`, whose future now returns `Ok(())` on `SIGTERM`;
  *Upgrading from 0.1.1* has the rest of what changed under them.

- **`examples/renderers/heatmap.js` printed `Infinity – -Infinity`** as its legend when a
  frame arrived empty or with a value column that was all nulls, because `min`/`max` were
  still their seeds. It now reads `no data`, keeping the row and column names — an empty
  result should look empty, not like a fault in the engine.

- `SECURITY.md` and this file both said the `/ws` upgrade does not check `Origin`. It has
  since the check landed; the text had not followed it. Corrected in both, with the residual
  weakness — a request with no `Origin` is allowed — stated rather than dropped.

## [0.1.1] — 2026-09-17

Two gates that had never run, and a container image that had never been built.

All three were found within minutes of publishing 0.1.0, and they share one cause: the
checks that would have caught them live on the public mirror, and the mirror had never
been synced. The first real publish ran them for the first time. Nothing in the engine
changed here — `fmt`, `clippy`, the full test suite, the architecture invariants and the
job that re-measures every count the README prints all passed on 0.1.0 and still do.

**0.1.0 has no container image.** Its build failed on the assertion below, so
`mancube/dagpane` carries no `0.1.0` tag and never will. 0.1.1 is the first published
image.

### Fixed

- **The Dockerfile could not build, and the check that was meant to catch that could not
  work.** The final builder stage asserted static linking by asking `ldd` for "not a
  dynamic executable" or "statically linked". That is glibc's wording and the builder is
  Alpine. musl's `ldd` prints the loader path for a static binary and a dynamic one
  alike, so the check was reading an answer that carries no information, and the `grep`
  simply never matched. Replaced with the thing that actually differs: a dynamically
  linked executable carries a `PT_INTERP` program header naming its interpreter, and a
  static one has nothing to name. `readelf` now answers that question, `binutils` is
  installed explicitly rather than relied on, and the output is printed instead of being
  swallowed by `grep -q`, so the next failure says what it saw.

- **The licence gate rejected a public-domain dedication.** `cargo-deny` refused
  `tiny-keccak`, which reaches the tree as `arrow-array` and `arrow-select` -> `ahash` ->
  `const-random` -> `const-random-macro`. Its licence is CC0-1.0, which is a dedication
  rather than a copyleft licence: it puts no condition on a binary that links the code,
  so allowing it satisfies the rule `deny.toml` already states rather than bending it. It
  arrived with the Arrow backend and went unnoticed because this gate had never executed.

## [0.1.0] — 2026-09-17

First public release, and the first publication of this source anywhere. The mirror
`lucheeseng827/dagpane` was created on 2026-09-10 and has carried nothing since but the
README it was initialised with: the sync publishes on a `dagpane-oss-v*` tag and no such
tag had been pushed, so nothing was ever mirrored. The code below is not new work — it
has been building and passing its gates in the private tree — but this is the first time
anyone outside it can read, clone or depend on it.

### Added

- **`dagpane` — a reactive runtime for data apps.** An interaction recomputes the cells
  that depend on it, and nothing else. `crates/core` is the engine: cells, declared edges,
  a build-time topological order, dirty propagation over the structural closure, and a
  trace saying which cells ran. Pure — no I/O, no async, no network, no clock, no `unsafe`,
  one dependency (serde).

- **Declared edges, and the three things that follow from them.** A cell names its inputs
  rather than having them traced at run time, so a cycle is a *build* error carrying the
  loop path, the graph is built once and shared immutably (`Arc<Graph>`) across every
  session, and `dagpane graph` can print the app before it runs. The cost is stated rather
  than hidden: a cell that reads an input only on a branch it did not take still declares
  it, and still re-runs when that input moves. See `docs/adr/0001-declared-edges.md`.

- **Height-ordered evaluation, which is what makes the pass glitch-free.** Every cell
  carries the longest path from any source, computed when the graph is built, and a pass
  evaluates in ascending height. Every edge runs from a lower height to a strictly higher
  one, so a cell's inputs are final before it runs: a diamond evaluates its join exactly
  once and never on a mixture of old and new values. No re-entrancy, no second pass, no
  recompute-until-stable loop. `docs/adr/0002-height-ordered-evaluation.md`.

- **A 128-bit content digest, taken once when a value is produced.** A cell reuses when its
  inputs' digests match the ones it recorded the last time it ran, which makes the decision
  two `u128` comparisons for a 600-row table instead of a walk over it. This is also what
  contains an over-declared edge: the cell recomputes, produces the value it already held,
  and nothing below it runs. Written in-tree, FNV-1a, seventy-nine lines with the comments
  stripped. `docs/adr/0003-digest-equality.md`.

- **Errors are values.** A failing cell holds a `CellError`; every cell below it holds
  `Upstream { cause, message }` naming the cell that actually failed rather than the
  immediate input. The pass finishes and the rest of the page renders, so one bad column
  takes out one number and leaves the slider that will fix it working.
  `docs/adr/0004-errors-are-values.md`.

- **A TOML manifest that compiles to a graph.** Sources (CSV), inputs with their widgets,
  cells as a pipeline of seven verbs — `filter`, `select`, `sort`, `limit`, `group_by`,
  `scalar`, `count` — and panes. No SQL and no expression language: the manifest's job is to
  produce *edges*, and a dependency inferred wrongly from SQL text by a regular expression
  is a wrong app. Unknown keys are refused rather than ignored.

- **A patch protocol, not a page.** `ServerMessage::Patch` carries only the panes whose
  *rendered view* differs from the one the viewer already has — a second check beyond the
  engine's, because a table pane sends its first 50 rows and a change in row nine thousand
  changes the cell and not the view. Every patch carries a `PassStats` block saying how many
  cells the pass looked at, ran, changed and never touched, so the claim is checkable in a
  browser's network tab.

- **The CLI: `check`, `graph`, `explain`, `run`.** `graph` prints text, Mermaid or JSON
  without executing a cell. `explain --set NAME=VALUE` runs one interaction and prints
  exactly what it cost, with `--json` for a CI gate that asserts on the numbers.

- **The server, and a client that is one file.** axum 0.8 and tokio in `crates/serve` only;
  one session per WebSocket connection; the whole front end compiled into the binary as a
  single HTML file with inline CSS and JS — no npm, no bundler, and nothing fetched at run
  time. A unit test enumerates every `http`-prefixed string in it and asserts there are
  exactly two, so a third one fails the build instead of quietly making an air-gapped
  deployment render blank.

- **The differential oracle**, `crates/core/tests/oracle.rs`. 200 pseudo-random DAGs of 8
  to 40 cells from a 64-bit LCG written in-tree (so a failing seed reproduces anywhere,
  forever), 12 random interactions each — 2,400 commits — and after every one of them two
  assertions: **correctness**, every cell's value is identical to what a fresh session
  computes from scratch with the same inputs; and **economy**, every cell the pass touched
  is inside `graph.closure(roots)`. A count assertion on a hand-drawn graph is a test of the
  author's expectations, and a scheduler that skips too much passes all of those.

- **Also asserted, because each is a property somebody could break while optimising:** two
  sessions over one `Arc<Graph>` share one allocation per untouched source (`Arc::ptr_eq`,
  not an RSS measurement, which is flaky on every runner); setting an input to the value it
  already holds produces an empty pass; a repeated identical failure does not re-wake the
  page; recovery clears a whole poisoned subtree in one pass.

- **A static musl binary and a `scratch` image.** No shell, no libc, no package manager, no
  Python and no Node — the front end is inside the executable. CI builds it, checks it is
  actually static, and runs `check` against the bundled app with it.

### Fixed

- **An error's digest covered its message and not its attribution, so a cell could go on
  naming a failure that had moved.** Two upstream cells failing with the same words digested
  alike; a downstream cell whose *cause* changed from one to the other compared equal,
  served its cached error, and kept naming the cell that was no longer the problem. The page
  showed a plausible message pointing at the wrong cell.

  Found by `tests/oracle.rs`, not by review and not by any hand-written test — every one of
  those used a single failing cell, and a single failing cell cannot exhibit it. The oracle
  found it because its `Divide` op fails on any zero input and 200 random graphs eventually
  put two of those under one join.

  Fixed by giving `CellError` its own `Digestible` impl, which tags the two variants apart
  and hashes `cause` before `message`. The regression test is
  `a_failure_that_moves_to_a_new_origin_stops_naming_the_old_one` in
  `crates/core/tests/reactive.rs`. The lesson recorded in ADR-0003 is not "hash more
  fields" — it is that anything the engine treats as a value must digest everything a
  reader will act on, and attribution is something a reader acts on.

  Found and fixed inside this development cycle, so no released version carries it.

### Measured

On this checkout, 2026-09-08, with the commands named:

```
$ dagpane explain examples/sales.toml --set min_amount=400
dagpane: Sales explorer — 11 cells, 7 panes
first render: 8 of 11 cells evaluated

set min_amount = 400
  epoch 2 — looked at 8 of 11 cells
    set      min_amount
    ran      filtered             changed
    ran      order_count          changed
    ran      region_totals        changed
    ran      channels             same value — nothing below it ran
    ran      top_orders           same value — nothing below it ran
    ran      revenue              changed
    reused   channel_count        its inputs had not moved
  3 cell(s) never looked at: sales, region, all_time_revenue
  patch: 3 of 7 panes — revenue, order_count, region_totals
```

The app is 11 cells — one CSV source, two controls, eight computed — and 7 panes. One
slider move visits 8 of them, runs 6, reuses 1, never looks at 3, and repaints 3 panes.
Two of the six that ran produced the value they already held, which is why nothing below
them ran. `.github/workflows/ci.yml`'s `claim` job reads those eight numbers out of `explain --json` and
fails the build when they move, because a document a reader can falsify in one command
costs more than the change that moved it.

`cargo test --workspace --locked`: **122 passed, 0 failed**, same checkout and date.
`cargo check -p dagpane-core --target wasm32-unknown-unknown` exits 0, and CI runs it.

### Known limits

Stated here as well as in the README, because a changelog is where people look for what
changed and not for what was never there.

- **No authentication.** `dagpane run` binds `127.0.0.1`; `--host` anything else prints a
  warning naming the consequence. A session is a connection — closing the tab discards it —
  and there is no session store, no eviction, no TTL and no reconnection token. `SECURITY.md`
  has the rest. The `/ws` upgrade does check `Origin` against the bound address, which stops
  another page in the same browser from opening the socket — but a client that sends no
  `Origin` at all is allowed, so loopback still means "only software on this machine can read
  it" and not "only you can read it".

- **Nothing runs in a browser.** `cargo check -p dagpane-core --target
  wasm32-unknown-unknown` passes and CI runs it. That is the entire WASM claim. There is no
  `crates/wasm`, no wasm-bindgen and no client-side compute; the check is a real constraint
  on the core — no filesystem, no clock, no threads — and nothing more.

- **The table is small on purpose.** `Vec<Option<T>>` per column, four column types, no
  chunking, no dictionary encoding. It is not Arrow and does not pretend to be. There is no
  polars, no duckdb and no arrow; `ARCHITECTURE.md` §6 names the seam a real engine plugs
  into and exactly which types change when one does, and there is deliberately no trait in
  the tree with one implementation and no second caller.

- **Invalidation is at whole-value granularity.** Change one cell of a `Table` and
  everything reading that table recomputes. Column-level provenance — the comemo idea named
  in `NOTICE` — is the gap this version has not closed.

- **The dirty closure is structural.** A pass *visits* every cell downstream of what
  changed, including the ones that turn out to reuse. Visiting is a digest comparison per
  input, so it is cheap, but it is not zero and `Trace::visited` reports it rather than
  folding it into `evaluated`.

- **No performance claim of any kind.** No apps-per-core figure, no p99 under concurrent
  viewers, no memory measurement, and no comparison in seconds against any other runtime.
  None has been measured. The only numbers this project prints are cell counts, pane
  counts, test counts and the trace.
