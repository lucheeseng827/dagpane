# A panel whose data lives in a bucket

```
sync.sh     pull an app directory out of object storage. One job, no serving.
serve.sh    sync -> compile -> if it changed AND it compiles, swap the snapshot and restart.
```

## Only the data is in the bucket? Then you do not need this

A `bucket` source reads objects from S3, or a store that speaks its API, with no script beside
it:

```toml
[[source]]
name = "orders"
refresh_secs = 300

[source.bucket]
uri = "s3://my-bucket/exports/orders/"
match = "*.csv"
region = "eu-west-1"
credentials = "ambient"
```

The running server lists the prefix every five minutes while anybody is viewing the app, and
reads only when it changed. The published container image can do this from 0.5.0; a binary you
build needs `--features bucket`. [`docs/DATA-SOURCES.md`](../../docs/DATA-SOURCES.md) has the
rest: many objects as one table, a marker to wait for, and the access it needs. With several
replicas, each lists the prefix for itself; a `dagpane worker` beside them does it once for all, with
nobody viewing too, and is then the only one that needs to read the bucket
([`OPERATIONS.md`](../../OPERATIONS.md#pulling-each-source-once-dagpane-worker)).

The loop on this page is for a bucket that holds the **manifest as well**, so that whoever
writes the bucket can change the dashboard; for a store dagpane cannot sign in to;
and for keeping the last good snapshots to go back to.

## The constraint this is built around

A refresh brings new rows to a running app. A bucket snapshot is more than new rows. It carries
the manifest beside the data, its columns can change, and a refresh is refused anything but new
rows in the shape the app was checked against — so a snapshot is a **deploy**, and there is no
hot reload of an app. That is not an oversight: it is what keeps `check` the gate in front of
everything a viewer can be shown.

So "the dashboard follows the bucket" means exactly one thing:

```
sync  →  compile  →  if it changed AND it compiles  →  swap the snapshot  →  restart
```

`serve.sh` is that loop. Doing it in that order, rather than pointing a cron line at the live
directory, buys three things:

**A snapshot that will not compile never reaches a viewer.** `dagpane check` runs on the
staged copy before anything is swapped. A half-finished upload, a CSV the sync did not
deliver, a manifest a colleague broke in the bucket — the previous snapshot keeps serving, and
the log says why.

**An unchanged bucket costs nothing.** The content digest gate means a restart only happens
when the bytes actually moved. A five-minute poll over a bucket that updates daily restarts
once a day, not 288 times.

**Rollback is a symlink.** Snapshots are kept by digest under `snapshots/`, and `current`
points at the live one. Going back is `ln -sfn` and a restart, with no bucket round trip.

## Try it without a bucket

`sync.sh` takes a local directory anywhere it takes a bucket URI, so the loop is testable on
a laptop with nothing configured:

```sh
mkdir -p /tmp/fakebucket
cp examples/apps/04-campaigns.toml /tmp/fakebucket/app.toml
sed -i 's|../data/campaigns.csv|campaigns.csv|' /tmp/fakebucket/app.toml
cp examples/data/campaigns.csv /tmp/fakebucket/

INTERVAL=10 MIN_ROWS=100 examples/bucket/serve.sh /tmp/fakebucket app.toml
```

Now edit files in `/tmp/fakebucket` and watch the log. This is a real run of that loop, with
a broken manifest published at 19:10:58 and a truncated CSV at 19:11:01:

```
19:10:52Z  promoted 7db0d4483c87416b
19:10:52Z  serving snapshot 7db0d4483c87416b on http://127.0.0.1:8795 (pid 3957)
19:10:55Z  bucket unchanged (7db0d4483c87416b) — no restart
19:10:58Z  REFUSING 0b1ec55cf519a1ae: it does not compile (see above); keeping 7db0d4483c87416b
19:11:01Z  REFUSING a518048d960f7604: under MIN_ROWS=100 — campaigns.csv:0; keeping 7db0d4483c87416b
```

The page stayed up and stayed correct through both.

## Against a real bucket

```sh
INTERVAL=300 PORT=8787 ./serve.sh s3://my-bucket/panels/sales            app.toml
INTERVAL=300           ./serve.sh gs://my-bucket/panels/sales            app.toml
INTERVAL=300           ./serve.sh az://my-container/panels/sales         app.toml
INTERVAL=300           ./serve.sh rclone:myremote:my-bucket/panels/sales app.toml
```

| variable | default | what it does |
|---|---|---|
| `INTERVAL` | `300` | seconds between polls. Set it against how often the data genuinely moves |
| `PORT` / `HOST` | `8787` / `127.0.0.1` | bind address. Read the warning below before changing `HOST` |
| `MIN_ROWS` | `0` (off) | refuse a snapshot whose smallest CSV has fewer data rows than this |
| `KEEP` | `5` | snapshots kept for rollback |
| `WORK` | `./.dagpane-bucket` | where stage, snapshots and `current` live |
| `DAGPANE` | `dagpane` | path to the binary |

**Credentials are whatever the underlying CLI already reads** — an instance role, a workload
identity, a profile, the ambient environment. Nothing in these scripts takes a key, and
nothing in them should be given one.

## The bucket layout

A manifest's paths resolve against **its own directory**, so the directory — not the file — is
the unit that travels. Upload it whole:

```
s3://my-bucket/panels/sales/
  app.toml
  orders.csv
  regions.csv
```

One prefix per panel. **`sync.sh` mirrors on every backend**, so a file removed upstream is
removed locally too — a stale CSV nobody meant to keep serving is the failure this prevents.
S3, GCS and rclone get that from their own delete flag; `az` and a local directory have no such
flag, so those two download into a fresh directory and replace the destination only once the
transfer succeeds. A failed transfer therefore leaves the previous snapshot exactly as it was.

Only the local-directory branch is exercised by this repository's own walkthrough. The four
cloud branches are each vendor's documented mirror command and are not run by any test here.

The publishing side is whatever already writes to the bucket: an unload, a dbt post-hook, a CI
job, or `Panel.write()` from a notebook followed by `aws s3 sync`. See `../notebook/`, which
produces exactly this directory shape.

## What the gate does and does not catch

The gate is only worth what it actually rules out, so:

| failure | caught by | outcome |
|---|---|---|
| malformed manifest TOML | `check` | refused, previous snapshot keeps serving |
| a CSV the sync did not deliver | `check` | refused |
| a filter naming an input that no longer exists | `check` | refused |
| a pane naming a cell that no longer exists | `check` | refused |
| a cycle, a duplicate cell or pane id | `check` | refused |
| a column a step or a `chart` pane names, gone or of a type it cannot use | `check` | refused |
| a CSV that arrived as a header with no rows | `MIN_ROWS` | refused, if you set it; and by `check` when a `chart` pane draws numbers from it, since a column with no values is text |
| a column only a `table`, `metric`, `bar` or `line` pane names, gone | neither | promoted; that pane says which column it is missing, and the rest of the page works |
| **numbers that are wrong and well formed** | **neither** | promoted |

`check` reads every source and follows its columns through the steps, so a file that still
parses and has lost a column a step uses is named before it is promoted:

```console
$ dagpane check app.toml        # after the upstream job dropped `spend`
dagpane: app.toml: cell `scoped`, step `filter`: no column `spend`; the table here has `day`, `channel`, `campaign`, `impressions`, `clicks`, `signups`
```

A column that no step and no chart names is not missed. To hold the job that writes the bucket to more than the
app happens to read, declare the columns with `[[source.column]]`
([`docs/CUSTOMISING.md`](../../docs/CUSTOMISING.md) §3h): a snapshot without one of them, or
with one of another type, is then refused too. What a value should be is for the job that writes
it to say.

## Running it for real

**systemd** — the loop is already a supervisor, so this is a plain long-running unit:

```ini
[Unit]
Description=dagpane panel from object storage
After=network-online.target

[Service]
ExecStart=/opt/dagpane/serve.sh s3://my-bucket/panels/sales app.toml
Environment=INTERVAL=300 PORT=8787 HOST=127.0.0.1 MIN_ROWS=1 DAGPANE=/usr/local/bin/dagpane
WorkingDirectory=/var/lib/dagpane
Restart=always
DynamicUser=yes

[Install]
WantedBy=multi-user.target
```

**Containers.** The published image is `scratch` plus one static musl binary — no shell, no
`aws`, no `cp`. So `serve.sh` cannot run *inside* it, and that is the right shape anyway: run
the sync as a sidecar or init container that writes into a shared volume, and let the dagpane
container do nothing but serve what it finds there. The tradeoff is that the dagpane container
must be restarted to pick up a new snapshot — which is a deployment's normal job, and in
Kubernetes is what a `CronJob` that syncs and then rolls the Deployment does:

```sh
# the sidecar / init container, on any image that has your cloud CLI
aws s3 sync s3://my-bucket/panels/sales /shared --delete

# the dagpane container — no shell needed, and no auth, so keep it off the public network;
# --origin is what the viewer's browser sends: https://<the name they type>, behind a proxy
docker run --rm -p 8787:8787 -v /shared:/app:ro \
  mancube/dagpane:0.5.0 serve /app/app.toml --origin http://localhost:8787
```

Run `dagpane check /app/app.toml` as the init container's last step to keep the gate: a
non-zero exit there stops the rollout, and the previously running pods carry on serving.

## Authentication, which is off unless you turn it on

`HOST` defaults to loopback, and binding anything else prints a warning that says so.
`--host 0.0.0.0`, or `serve` in a container, which binds every interface by default, makes
the page — and therefore the bucket's contents — readable by anyone who can route to the
port. Either pass `--auth-jwks` with a mounted JWKS file, or put something that
authenticates in front. `SECURITY.md` covers both in full. `HOST=0.0.0.0` has a second cost:
`serve.sh` runs `dagpane run`, whose socket accepts a browser only from the address it bound,
and `http(s)://0.0.0.0:<port>` is an origin no browser sends — so the page loads with dead
controls unless a proxy in front allowlists `Origin` and then rewrites it to
`http://0.0.0.0:<port>`. `OPERATIONS.md` has the config, written for the default loopback
`HOST`, where the rewrite target is `http://127.0.0.1:<port>` instead.

Two things that follow and are easy to miss. A restart drops every open page, because a
session *is* a connection — viewers reconnect, and the client replays the control values held
in its own URL, so they come back to the view they were on rather than to the manifest
defaults. And everyone who gets through sees the same snapshot, because sources are shared
across sessions and the front door does not change that: access is per app, so do not put rows
in the bucket that some viewers should not see.
