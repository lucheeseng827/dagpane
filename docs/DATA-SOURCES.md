# Connecting your data

You already have the data somewhere. Find the row that says how it arrives today, copy the block
in that section into your `app.toml`, and change the names. Each section says what a refresh
costs and what dagpane will not do for you.

| what you have | write | section |
|---|---|---|
| a script or a cron job that rewrites a CSV, JSON or Parquet file | `file` | [§1](#1-a-file-a-cron-job-rewrites) |
| files in S3 (or MinIO, or R2) that a job or a stream adds to | `bucket` | [§2](#2-files-in-s3-that-keep-arriving) |
| a JSON API you poll | `http` | [§3](#3-a-json-api-you-poll) |
| an export of JSON or NDJSON, perhaps gzipped | `file`, `http` or `bucket` | [§4](#4-an-export-of-json-or-ndjson) |
| a Postgres, MySQL or MariaDB database, yours or a managed one | `sql` | [§5](#5-a-managed-postgres-or-mysql) |
| a change feed that Debezium or AWS DMS writes as files | `bucket` and `changes` | [§6](#6-a-change-feed-from-debezium-or-aws-dms) |
| an application that has the rows as they happen | `push`, or a file it writes | [§7](#7-an-application-that-pushes-rows) |
| Kafka, SQS, Iceberg, Delta, another database | something in front | [§8](#8-what-dagpane-does-not-read) |

[CUSTOMISING.md §3](CUSTOMISING.md#3-where-the-data-comes-from) is the reference behind this
page: every key, its default, its limit and what it refuses.

Seven things are true of every section below.

- **dagpane reads.** It never writes to your bucket, your table or your files, so a credential
  that can only read is enough, and is the one to give it.
- **A refresh runs only while somebody is viewing**, unless you run a worker. `refresh_secs = 300`
  is every five minutes while the app has a viewer, and nothing at all while it has none. The first
  viewer back is shown the rows last read, with their age, and a check starts at once.
- **It asks before it reads.** Each tick first asks whether the source moved — a file's time, an
  `ETag`, a listing, a count — and reads the rows only when it did. Rows that come back the same
  repaint nothing.
- **A refresh that fails keeps the rows.** The panes stay, dimmed, and say since when. The next
  tick tries again.
- **A source is bounded.** At most a million rows and 256 MiB, unless it sets `max_rows` and
  `max_bytes`. Over its limit it is refused, never cut short. Two are looser: a CSV that is not
  compressed has no limit on rows until you name one, and on local disk none on bytes; a query
  has none on rows until you name one, and never one on bytes. Point a dashboard at an
  aggregated table, not at the raw events.
- **Secrets are named, not written.** A key ending in `_env` takes the *name* of an environment
  variable, never the secret, so a manifest can be committed. A process keeps the environment it
  was started with, so restart the one that reads the source after you change a token or a password.
- **Each process reads for itself**, unless you run a worker. Two replicas that both have viewers
  make twice the requests. [`dagpane worker`](../OPERATIONS.md#pulling-each-source-once-dagpane-worker)
  reads an `http`, `sql` or `bucket` source once for all of them, on its `refresh_secs`, with viewers
  or without. The blocks below stay as they are; what a refresh costs is then paid once, by the
  worker, which is also the only one that needs the credentials.

`http`, `sql` and `bucket` are in the published container image from 0.5.0. A binary you build
yourself needs them asked for: `cargo install --locked --path crates/cli --features http,sql,bucket`.
That takes Rust 1.88, for `sql` and `bucket`; a build without those two takes 1.85. Without
`--locked`, `cargo install` takes the newest compatible release of every dependency, and one of those
may need a newer Rust than either.

Two commands tell you whether a block works, before anybody sees it:

```console
$ dagpane check app.toml                    # reads every source once; exits non-zero on any error
$ dagpane refresh app.toml --watch 60       # polls it as a server does; a line when rows moved
```

`dagpane new dash --from orders.csv` writes a whole first dashboard from a file, JSON and
compressed ones included. Start there if you have no `app.toml` yet.

## 1. A file a cron job rewrites

```toml
[[source]]
name = "orders"
refresh_secs = 60
file = { path = "data/orders.csv" }
```

The path is relative to the manifest. The extension says what the file is: `.csv`, `.tsv`,
`.json`, `.ndjson`, `.jsonl` or `.parquet`, and for the text ones also with `.gz` or `.zst` after it.
Name it with `format = "csv"` when the extension does not say.

**Write beside it, then rename.** A job that writes the file in place can be read half way
through. This cannot:

```sh
psql "$DATABASE_URL" -c "\copy (select * from orders_daily) to 'data/orders.csv.tmp' csv header" &&
  mv data/orders.csv.tmp data/orders.csv
```

In a container, mount the **directory**, not the file. A single file that is bind-mounted stays
the one it was when the container started, and the renamed one never reaches it.

- **A refresh costs** one look at the file's time and length. The file is read again when either
  moved.
- **It does not** guess at a CSV. The first row is the header, the separator is a comma unless
  you say otherwise (below), the text is UTF-8, and a quoted field stays on one line. Text with
  line breaks in it belongs in JSON (§4).
- **It misses** a rewrite that leaves both the length and the modification time as they were.

### A CSV that is not separated by commas

```toml
file = { path = "data/umsatz.csv", separator = ";", decimal = "," }
```

| key | what it does |
|---|---|
| `separator = ";"` | what stands between two fields: one character, such as `;` or <code>&#124;</code>, or `tab`. A file named `.tsv` has tabs without being told |
| `decimal = ","` | `12,5` is twelve and a half, as a spreadsheet writes it in much of Europe. It needs a `separator` that is not a comma |

Both go in `file`, `http` and `bucket` alike. With `decimal = ","`, a value with a point in it,
such as `1.234,50`, is not read as a number: whether that point separates thousands is not
something the file says. The column is then text, so export it without them.

### A folder of files

One file for each day, store or run, read as one table:

```toml
[[source]]
name = "orders"
refresh_secs = 60
file = { path = "data/orders/", select = "all", match = "*.csv" }
```

| key | what it does |
|---|---|
| `select = "all"` | every file in the folder and the folders in it, in the order of their paths. `select = "newest"` reads only the one written last |
| `match = "*.csv"` | only files whose name fits, `*` for any run of characters and `?` for one. Without it, every file whose name does not start with `_` or `.` |
| `last = 30` | with `all`, only the 30 written last |

The files are all of one format. CSV and JSON files may differ in their columns, as objects in a
bucket may (§2); Parquet files must all have one shape. Together they are held to one limit, 1
million rows and 256 MiB unless `max_rows` and `max_bytes` say otherwise, and that holds for plain CSV too.

- **A refresh costs** one look at each file's time and length. When any of them moved, was added
  or is gone, all that are chosen are read again.
- **Write a file under a hidden name, then rename it.** A folder is read as it is at that moment,
  a half-written file included; one called `.orders-24.csv` is passed over until it has its name.
- **It does not** make columns of `dt=2026-12-24/` directories, as `partitions` does in a bucket.
  It reads the files in them.
- `dagpane export` takes one file for each source, and refuses a folder.

## 2. Files in S3 that keep arriving

Or in Google Cloud Storage or Azure Blob: the examples say `s3://`, and [what
differs](#google-cloud-storage-and-azure-blob) is the address and who signs in.

### One finished object per run

A job writes a new object every night, or replaces one. `newest` is the default: the source is
whichever matching object was written last.

```toml
[[source]]
name = "revenue"
refresh_secs = 900

[source.bucket]
uri = "s3://acme-lake/marts/revenue_daily/"
match = "*.parquet"
ready = "_SUCCESS"
region = "eu-west-1"
credentials = "ambient"
```

`ready` names a marker object the job writes last. Until it is there, and at least as new as the
object it vouches for, the app keeps the rows it has. Leave `ready` out if your job writes one
object: S3 shows an object whole or not at all.

**`newest` reads one object, so the run has to be one object.** Spark writes `_SUCCESS` for you,
but also a `part-…` file for each partition, and `newest` would show the rows of one of them and
say nothing. Have the job write a single file (`coalesce(1)`), or add `select = "all"` and have
each run replace the one before.

### Many objects, added to all day

A stream or a job drops an object every few minutes, and the table is all of them:

```toml
[[source]]
name = "events"
refresh_secs = 60

[source.bucket]
uri = "s3://acme-lake/events/"
select = "all"
last = 288
partitions = ["dt", "hour"]
region = "eu-west-1"
credentials = "ambient"
```

for a prefix that looks like this:

```text
events/dt=2026-11-30/hour=08/part-0000.ndjson.gz
events/dt=2026-11-30/hour=09/part-0000.ndjson.gz
events/dt=2026-11-30/hour=09/part-0001.ndjson.gz
```

| key | what it does here |
|---|---|
| `select = "all"` | every object under the prefix, read in the order of their keys, as one table. Without it, the newest only |
| `last = 288` | only the 288 objects written last: a day, at one every five minutes. Without it the table grows until it meets a limit and is refused |
| `match = "*.csv"` | only objects whose name fits, `*` for any run of characters and `?` for one. It looks at the last part of the key, not at the directories |
| `partitions = ["dt", "hour"]` | the `dt=…` and `hour=…` directories become columns. `hour` is text here, because `08` would not print back from a number |

CSV and JSON objects may differ in their columns: the table has the columns of all of them, and
a row has no value where its object had no such column. A column that first appears while the
app is running is left out, and named in the log, until it restarts. Parquet objects must all
have one shape. Directories whose name starts with `_` or `.` are passed over (`_delta_log/`,
`_temporary/`). So are objects whose name does, unless you set `match`: `*.csv` fits `_old.csv`.

**From Amazon Data Firehose**, say `format = "json"`: its objects have no extension that says
so. Records run together with no line break between them, which is Firehose's default, are read
as they are. Its default `2026/11/30/09/` prefix is not `name=value`, so `partitions` cannot use
it; a custom prefix of `events/dt=!{timestamp:yyyy-MM-dd}/` can be. Give the stream an error
prefix as well, outside the source's own, such as `events-errors/!{firehose:error-output-type}/`.
Firehose requires one beside a prefix like that. Beside a plain `events/` it does not, and writes
the records it could not process under `events/processing-failed/`, where they are read as rows.

### Credentials

`credentials = "ambient"` uses the identity the process already has, looked for in this order:

1. `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`, with `AWS_SESSION_TOKEN` if set;
2. a web identity token: an EKS service account with a role (IRSA);
3. the container credentials endpoint: an ECS task role, or EKS Pod Identity;
4. the EC2 instance role.

The first one that is set up is used, and if it fails the source says so rather than trying the
next. The last three expire, and are renewed before they do. Temporary keys in the environment
are not: when they expire the source fails until dagpane is started with new ones. For keys under
names of your own — a store that is not AWS's, or two accounts in one app — name them instead:

```toml
[[source]]
name = "events"

[source.bucket]
uri = "s3://lake/events/"
select = "all"
endpoint = "https://minio.example.com"
access_key_env = "LAKE_KEY_ID"
secret_key_env = "LAKE_SECRET"
```

With neither, requests go unsigned, which is right for a public bucket. This is all the access a
source needs, for the first block above:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    { "Effect": "Allow", "Action": "s3:ListBucket", "Resource": "arn:aws:s3:::acme-lake",
      "Condition": { "StringLike": { "s3:prefix": "marts/revenue_daily/*" } } },
    { "Effect": "Allow", "Action": "s3:GetObject",
      "Resource": "arn:aws:s3:::acme-lake/marts/revenue_daily/*" }
  ]
}
```

Objects encrypted with a KMS key of yours need `kms:Decrypt` on that key as well.

### Google Cloud Storage and Azure Blob

Everything above holds for them too, but for `region`, which is S3's alone. The address says whose
store it is:

```toml
[source.bucket]
uri = "gs://acme-lake/marts/revenue_daily/"
match = "*.parquet"
credentials = "ambient"
```

```toml
[source.bucket]
uri = "abfss://marts@acmelake.dfs.core.windows.net/revenue_daily/"
match = "*.parquet"
credentials = "ambient"
```

An Azure container may also be written as the URL the portal shows,
`https://acmelake.blob.core.windows.net/marts/revenue_daily/`, without a signature after it.

| | `ambient` is the first of these that is set up | the role a source needs |
|---|---|---|
| Google | the file `GOOGLE_APPLICATION_CREDENTIALS` names: a service account's key, or a workload identity federation configuration whose token is in a file; what `gcloud auth application-default login` left; the metadata server: **GKE Workload Identity**, Cloud Run, a virtual machine | *Storage Object Viewer* on the bucket |
| Azure | **AKS Workload Identity**; `AZURE_CLIENT_SECRET` with `AZURE_CLIENT_ID` and `AZURE_TENANT_ID`; a managed identity, on Container Apps, App Service or a virtual machine | *Storage Blob Data Reader* on the container |

*Owner* or *Contributor* of an Azure account is not that role, and is answered with 403.

Without an identity to sign in with, name a key: for Google an HMAC key, in `access_key_env` and
`secret_key_env`, and for Azure the storage account's own, in `secret_key_env` alone. That one can
do anything to the account, so prefer the role. A shared access signature is not taken.

These two are newer than the S3 half. They are tested against Azure's own emulator and against
stand-ins written from Google's and Azure's documentation, and not yet against a real account.

### What it costs, and what it does not do

- **A refresh costs** one listing request per thousand objects under the prefix (five thousand on Azure), whatever
  `match` and `last` leave of them. That is the whole of it when nothing changed. A new object
  is fetched by itself, in one `GET`, or in a few when it is Parquet read by its columns: under
  `all`, the ones already read are kept in memory and not fetched again. A prefix of more than
  one page is listed once more when something did change.
- **Under `all` it holds two copies**: the rows, and beside them the objects as they were
  fetched, up to `max_bytes`. Under `newest` it holds the rows alone.
- **It does not** follow a prefix of more than 100,000 objects. Point `uri` further down, at the
  directory that matters.
- **It does not** count partitions: `last = 7` is seven objects, not seven days.
- **It does not** read an Iceberg or Delta table from its files (§8), and does not listen for S3
  events. The schedule is the only trigger.

## 3. A JSON API you poll

```toml
[[source]]
name = "tickets"
refresh_secs = 300

[source.http]
url = "https://api.example.com/v2/tickets?status=open"
format = "json"
records = "data.items"
bearer_env = "TICKETS_TOKEN"
header_env = { name = "X-Workspace", env = "TICKETS_WORKSPACE" }
```

for an answer that looks like this:

```json
{
  "data": {
    "items": [
      { "id": 41, "opened_at": "2026-11-30T08:12:00Z", "team": { "name": "web" }, "hours": 2.5 },
      { "id": 42, "opened_at": "2026-11-30T09:40:00Z", "team": { "name": "mobile" } }
    ],
    "total": 2
  }
}
```

- `records` is the path to the array of rows, with a dot between names. Leave it out when the
  answer is the array itself, or one object per line.
- An API that answers a page at a time is read to its last page: add `pages = { next = "links.next" }`,
  or the way yours says it ([CUSTOMISING §3b](CUSTOMISING.md#3b-a-url)). Without it the first page is
  all there is.
- A nested object becomes columns with a dot in them: `team.name` here. A nested array is kept
  as its JSON text. A key a row does not have is a missing value.
- `bearer_env` sends `Authorization: Bearer …`. `header_env` sends one header of your choosing,
  for an API that wants `X-Api-Key` or the like. Use either or both. Neither is sent over plain
  `http://` to another machine or carried across a redirect.
- `format` is never guessed from a URL. Without it the answer is read as CSV, and one that is JSON
  objects or arrays, one or several, or whose first line is, is refused. Any other JSON value is
  not: `42` is also a CSV, of one column and no rows, and is read as that.

A number the API sends in quotes is text. Declare the columns you use, so a change upstream is
named rather than drawn:

```toml
[[source]]
name = "tickets"
refresh_secs = 300
http = { url = "https://api.example.com/v2/tickets?status=open", format = "json", records = "data.items", bearer_env = "TICKETS_TOKEN" }

[[source.column]]
name = "team.name"
type = "text"

[[source.column]]
name = "hours"
type = "float"
```

With its columns declared, the app also starts while the API is down, and says *never loaded*
until it answers.

- **A refresh costs** one `HEAD`, unless it has `pages`. If the answer carries an `ETag` or a `Last-Modified` that did
  not move, that is all. Many APIs send neither, and then every tick is a `GET` of the whole
  answer as well: set `refresh_secs` to what their rate limit allows, times the replicas you
  run, or run a worker and count it once. An API that answers 429 or 5xx is asked again at the next
  tick, not sooner. A worker asks again after 30 seconds, or `refresh_secs` if that is less, and
  waits twice as long each time, up to five minutes.
- **With `pages`, there is no `HEAD`**: no one answer speaks for all of them, so every refresh is a
  `GET` of each page.
- **Without, it needs `HEAD` answered, or refused as unsupported.** 405 and 501 are taken as that, and the
  body is read instead. Any other error to a `HEAD` fails the source, even where a `GET` would
  work. A URL pre-signed for `GET` does this: it answers `HEAD` with 403. Read the object as a
  `bucket` (§2).
- **It does not** sign a person in, or follow pages said in another way than those `pages` has. A
  small job that does, and writes one file (§1) or object (§2), is the thing to put in front.
- **It does not** wait for ever: 30 seconds for the whole exchange, or `timeout_secs`.

### One that is asked with a `POST`

A search, a report builder or a GraphQL endpoint takes its question in a body. Give it one, and the
request is a `POST` of it as JSON:

```toml
[source.http]
url = "https://api.example.com/v1/reports/query"
format = "json"
records = "rows"
bearer_env = "REPORTS_TOKEN"
body = { metric = "orders", group_by = ["day", "region"], filter = { status = "paid" } }
pages = { cursor = "next_cursor", param = "cursor" }
```

`body` is a TOML table, or JSON in `'''` quotes, as you would paste it from the API's own page. With
`pages`, the parameter of `cursor`, `number` or `offset` is a field of the body: `param =
"variables.after"` sets `after` inside `variables`, as GraphQL wants it.

- **Every refresh sends it.** Ask for a read, and never for something that changes what it is sent to.
  There is no `HEAD`, so every refresh is the whole answer.
- **A redirect is refused.** Following one would turn the `POST` into a `GET`. Use the address it moved
  to.

### One that gives a program a token: OAuth

Where the API has you register an application and gives it an id and a secret (the *client
credentials* grant, also called machine-to-machine), name them, and dagpane fetches the token:

```toml
[source.http]
url = "https://api.example.com/v1/orders"
format = "json"

[source.http.oauth]
token_url = "https://login.example.com/oauth2/token"
client_id = "dashboards"
client_secret_env = "ORDERS_CLIENT_SECRET"
scope = "orders.read"
```

| key | |
|---|---|
| `client_secret_env` | the **name** of the variable holding the secret, which never goes in the manifest |
| `scope`, `audience` | what the token is for, if the API asks. Several scopes have spaces between them |
| `send = "body"` | puts the id and the secret in the form rather than in a header, for a server that answers `invalid_client` to the header |

One token serves every request until a minute before it expires, and is then replaced. If the API
answers 401 to one that was kept, it is replaced once and the request sent again. The secret goes to
`token_url` and nowhere else, over `https://` or on this machine, and neither it nor the token is in
an error, a log line or the page. A refused client says why in the API's own word, such as
`invalid_scope`. It does not sign a person in: there is no browser and no refresh token.

## 4. An export of JSON or NDJSON

```toml
[[source]]
name = "signups"
refresh_secs = 300
file = { path = "exports/signups.ndjson.gz" }
```

The same file behind a URL, or in a bucket:

```toml
[[source]]
name = "signups"
refresh_secs = 300
http = { url = "https://exports.example.com/signups.ndjson.gz", format = "json" }

[[source]]
name = "signups_all"
refresh_secs = 300
bucket = { uri = "s3://acme-lake/signups/", select = "all", format = "json", region = "eu-west-1", credentials = "ambient" }
```

It may be an array of objects, one object per line, or objects one after another; `json`,
`ndjson` and `jsonl` are three names for one reader that takes them all. gzip and zstd are
recognised by their first bytes, not by the name, for CSV as well as JSON. To begin from one:

```console
$ dagpane new dash --from exports/signups.ndjson.gz
$ dagpane new dash --from tickets.json --records data.items
```

Types are decided over every row, not the first few. All whole numbers is `int`, any fraction
makes it `float`, `true` and `false` are `bool`, and anything else, dates included, is `text`.
Declare a column `text` to keep a mixed one as written.

- **A refresh costs** what the source it is in costs: §1, §2 or §3. A file that moved is read
  whole; there is no reading only the new lines of an NDJSON file that is appended to.
- **The limits hold the text once decompressed**, 256 MiB unless `max_bytes` says otherwise. A
  small archive that unpacks to more is refused when it passes the limit, not when memory runs
  out.
- **It does not** take a value where another row has an object, under one name, unless the
  column is declared `text`. It says which name.
- **It does not** read Snappy, LZ4, bzip2, ZIP or tar, nor Avro, ORC or XML.

## 5. A managed Postgres or MySQL

```toml
[[source]]
name = "orders"
refresh_secs = 300

[source.sql]
dsn_env = "ORDERS_DSN"
ca_file = "certs/rds-global-bundle.pem"
watch = "updated_at"
timeout_secs = 20
max_rows = 200_000
query = """
select day, region, revenue, updated_at
from orders_daily
where day > current_date - 90
"""
```

```console
$ export ORDERS_DSN='postgres://dashboard:…@db.example.com:5432/shop?sslmode=require'
$ dagpane check app.toml
```

| key | |
|---|---|
| `dsn_env` | the variable that holds the connection string. `dsn = "…"` writes it in the manifest instead; keep that for a database with no password |
| `sslmode=require` | an encrypted connection, with the server's certificate and name checked. Without it the connection is plain text. There is no mode that encrypts and does not check |
| `ca_file` | the certificate authority your provider signs with, when it is one of its own, as Amazon RDS does. Relative to the manifest. Leave it out when the server's certificate comes from a public authority |
| `watch` | a column of the result that every change moves |
| `timeout_secs` | how long the query may take, 30 unless set. The database stops it |
| `max_rows` | refuse a larger result. Without it there is no limit on a query |

**Most columns need no cast.** A `numeric` is read as a float, a `date` as `2026-03-31`, a
`timestamptz` as `2026-03-31T09:00:00Z` in UTC, and a `uuid`, an enum or a `citext` as text. An amount
of 2^53 or more, where a float is no longer exact to the unit, is refused and not rounded. So are `json`,
arrays and intervals, by the column's name: select what you want of one, or write `::text`.

**Name a `watch`.** Without one, a refresh looks at the number of rows alone, so an `UPDATE`
that changes a value is never seen; `dagpane check` warns about it. With one, it looks at the
count and the column's greatest value, and reads the rows when either moved. An `UPDATE` that
commits late, with an `updated_at` no later than one already read, moves neither, unless its row
alone held the latest: it is read with the next change that does, and a second late one is not
such a change. An aggregate can watch too: select the group's greatest `updated_at`.

Use a role of its own that can only `select`, and point it at a replica if you have one.

- **A refresh costs** one connection and one run of the query, inside a `count(*)`, at every
  tick. When the answer moved, the query runs again for the rows. So the query decides the load:
  make it a small table or a materialised view, not a scan of the orders.
- **It does not** pass a viewer's controls to the database. The query is fixed and the controls
  work on its rows, so it has no parameters: a `$1` is refused.
- **It does not** write. The query runs in a read-only transaction, and is one `select`.
- **It does not** speak to SQL Server, Oracle, Snowflake or BigQuery. Those are §8.

### MySQL and MariaDB

The same block, with the connection string that database has:

```toml
[[source]]
name = "orders"
refresh_secs = 300

[source.sql]
dsn_env = "SHOP_DSN"
ca_file = "certs/rds-global-bundle.pem"
watch = "updated_at"
query = """
select day, region, revenue, updated_at
from orders_daily
where day > current_date - interval 90 day
"""
```

```console
$ export SHOP_DSN='mysql://dashboard:…@db.example.com:3306/shop?ssl-mode=REQUIRED'
$ dagpane check app.toml
```

Dates and times come as text, a `timestamp` in UTC, and a `decimal` as a float. Everything said of Postgres above holds here too: the user of its own that can
only `select`, the `watch`, and what a refresh costs. [CUSTOMISING §3e](CUSTOMISING.md#3e-a-query-on-postgres-mysql-or-mariadb)
has every type.

## 6. A change feed from Debezium or AWS DMS

These tools follow a database's log and write one record for every insert, update and delete. A
source with `changes` reads that feed and gives the app the table it describes: for each key,
its latest row, unless the latest change was a delete.

### Debezium, written to S3 as JSON

```toml
[[source]]
name = "orders"
refresh_secs = 60

[source.bucket]
uri = "s3://acme-lake/topics/shop.public.orders/"
select = "all"
format = "json"
region = "eu-west-1"
credentials = "ambient"
max_rows = 5_000_000
max_bytes = 1_073_741_824

[source.changes]
preset = "debezium-postgres"
key = ["id"]
```

One prefix is one table. `preset` knows where Debezium puts the operation, the row and the log
position; `key` is the table's primary key, in the names of the table. For MySQL the preset is
`debezium-mysql`.

What to set on the other side:

| Debezium or its sink | why |
|---|---|
| the sink writes JSON, one topic to a prefix | the preset reads Debezium's own envelope, `before`, `after`, `op` and `source` |
| `value.converter.schemas.enable=false` | otherwise every record repeats its own schema. If you cannot, add `records = "payload"` to the `bucket` block |
| `decimal.handling.mode=double`, or `string` | the default, `precise`, writes a `NUMERIC` as base64 |
| `time.precision.mode=isostring`, from Debezium 3.1 | the default writes a date as a number of days and a timestamp as a number since 1970. Before 3.1 there is no such mode, and that is what the pane has to work with |
| keep the initial snapshot | the feed is all dagpane knows of the table. A row with no record in it is not in the table |
| leave `skipped.operations` at its default, `t` | a `TRUNCATE` in the feed is refused, and so is the feed from then on. After truncating a table, snapshot it again into a new prefix |
| `REPLICA IDENTITY FULL` on a table with large text columns | otherwise an update that leaves such a value alone writes `__debezium_unavailable_value` for it, and that is what the pane shows |

Deletes need no setting: a delete's `before` holds the primary key, and that is where the preset
looks. The empty records Debezium sends after a delete are passed over; if your sink stops on
them, set `tombstones.on.delete=false`.

If the records go through `ExtractNewRecordState` first, they are plain rows with no envelope.
Ask it to keep deletes and the log position (`delete.tombstone.handling.mode=rewrite`, or
`delete.handling.mode=rewrite` on a release that has no such setting, and `add.fields=lsn`), and
describe them without a preset:

```toml
[[source]]
name = "orders"
refresh_secs = 60
bucket = { uri = "s3://acme-lake/topics/shop.public.orders/", select = "all", format = "json", region = "eu-west-1", credentials = "ambient" }

[source.changes]
key = ["id"]
order_by = ["__lsn"]
deleted = "__deleted"
```

The same three lines read any table that marks its deleted rows rather than removing them: name
the column that is set on a deleted row, and one that says which of two versions is later.

### AWS DMS, with an S3 target

```toml
[[source]]
name = "orders"
refresh_secs = 60

[source.bucket]
uri = "s3://acme-lake/dms/sales/orders/"
select = "all"
region = "eu-west-1"
credentials = "ambient"

[source.changes]
preset = "dms"
key = ["order_id"]
order_by = ["changed_at"]
```

| S3 endpoint setting | why |
|---|---|
| `AddColumnName=true` | DMS writes CSV with no header unless told to, and dagpane reads the first line as one |
| `TimestampColumnName=changed_at` | the column `order_by` names. The preset requires one: `LOAD00000001.csv` sorts after `20261130-….csv`, so the order of the files is not the order of the changes |
| `IncludeOpForFullLoad` left at `false`, for CSV | a row of the full load then has no operation, which marks it as older than every change. Set, the load's rows are inserts stamped with the time they were copied, and one can win over a change made just before that |
| for Parquet, `IncludeOpForFullLoad=true` and `UseTaskStartTimeForFullLoadTimestamp=true` | Parquet objects must have one shape, so the load needs its `Op` column, which DMS writes to Parquet from 3.4.7. The second setting stamps the load with the time the task began, before every change |

DMS writes a file of changes every 60 seconds or so (`CdcMaxBatchInterval`), so a `refresh_secs`
below that finds nothing more.

### What it costs, and what it does not do

- **A refresh costs** what the bucket costs: a listing, and one `GET` for each new object. The
  fold itself is then done over the whole feed, in memory. With a worker both are the worker's, and
  the replicas are handed the finished table: the feed's objects are never in their memory.
- **The limits are the feed's, not the table's.** `max_rows` and `max_bytes` hold every change
  since the snapshot. When a feed outgrows them, start it again from a fresh snapshot into a new
  prefix, and change `uri`. dagpane does not compact a feed.
- **Do not trim the feed.** `last`, `newest`, or a lifecycle rule that expires old objects drops
  the only record of rows that have not changed since.
- **It refuses** what it cannot place: an operation it does not know, a change with no key or no
  value to order it by, a truncate. The message names the row and the column, the app keeps the
  rows it had, and nothing is guessed.
- **It does not** put a partial row together. Each change must carry the whole row.
- **It is not** a replica. It is as late as the tool, the sink's flush and `refresh_secs` add up
  to.

If the table is all you want and the database can bear it, §5 is less to run.

## 7. An application that pushes rows

A program that already has the rows as they happen can hand them over instead of being polled.
This needs a program that **embeds** dagpane as a library: nothing in `dagpane run`, `serve` or
`host` listens for rows.

```toml
[[source]]
name = "orders"
push = { window = "24h", max_rows = 100_000, coalesce = "5s" }

[[source.column]]
name = "region"
type = "text"

[[source.column]]
name = "amount"
type = "float"
```

```rust
use std::{sync::Arc, time::SystemTime};
use dagpane_core::{Column, Table};

let window = app.push("orders").expect("a `push` source of that name");
let rows = Arc::new(Table::new(vec![
    Column::text("region", vec![Some("north".into()), Some("south".into())]),
    Column::float("amount", vec![Some(12.5), Some(7.0)]),
])?);
window.append("batch-0001", rows, SystemTime::now())?;
```

The source is a window: at most `max_rows` rows, and a batch leaves once one arrives more than
`window` after it. Send a batch again with the same id and the same rows, as a retry does, and
it counts once.

**An application in another language** has two shorter ways than embedding. Let it write a file
and rename it (§1), or serve its rows as JSON at an address of its own and poll that (§3).

- **A refresh costs** nothing outside the process. Batches that land are shown at most once
  every `coalesce`, while anybody is viewing.
- **It does not** keep history. The window is in memory, at most seven days long, and empty
  after a restart. Write the events somewhere as well.
- **It does not** make room: a batch that would go over `max_rows` is refused whole. Aggregate
  before pushing.
- **It is one process's window.** Two replicas are two windows, and each has to be sent every
  batch. `dagpane worker` does not help here: it reads sources, and this one is written to.

## 8. What dagpane does not read

It has no client for these, and it is better to say what stands in front than to half read them.

| you have | put in front |
|---|---|
| **Kafka**, Redpanda, Kinesis | a sink that writes the topic to S3 as JSON or Parquet (a Kafka Connect S3 sink, Amazon Data Firehose), then §2. A topic of database changes is §6. For a number that has to be seconds old, a stream processor that keeps the aggregate in Postgres, then §5 |
| **SQS**, or another queue | the consumer you already have, writing what it learned to Postgres (§5) or an object (§2). A dashboard that took messages off a queue would take them from somebody else |
| an **Iceberg** or **Delta** table | the engine that owns it. Have it publish the aggregate as plain Parquet files (§2), or put an HTTP export in front that answers in CSV or Parquet (§3), such as Lakeleto's `/v1/export`. The Parquet files under such a table are not the table: they hold rows it has deleted. `select = "all"` over a whole one is refused by name; `newest`, or a `uri` that points inside its `data/`, is not caught |
| a **database's own log** | Debezium or AWS DMS, then §6. dagpane opens no replication slot and reads no binlog |
| **SQL Server**, Oracle, Snowflake, BigQuery, Athena | a scheduled query that exports its result to a bucket (§2) or a file (§1). Most warehouses have one built in |
| a **spreadsheet** | its CSV export: the file (§1), or the link that serves one (§3) |

One rule covers the table. Whatever reduces the data belongs before dagpane: it is handed rows,
holds them in memory, and draws them.
