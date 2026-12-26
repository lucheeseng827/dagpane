# dagpane

**A reactive runtime for data apps: an interaction recomputes the cells that depend on it, and nothing else.**

You write an app as a TOML manifest of cells. Each cell names the inputs it reads. `dagpane`
builds a graph from those declarations once, orders it by height, and when an input moves it
evaluates only the cells downstream of the change, then sends a patch rather than a page.

The image is the binary and the app you give it. `scratch` plus one static musl executable:
no shell, no package manager, no libc, no Python and no Node. The front end is compiled into
the executable as a single HTML file, so there is no build step to reproduce inside the
container and nothing for it to fetch at run time.

## Where it fits

dagpane sits between your data and the people who look at it. Your pipeline keeps writing files,
tables or a bucket, dagpane keeps the page current, and each viewer explores the same rows their
own way.

![Browsers, and your own product's pages through signed embeds, open dagpane over HTTP and a WebSocket, usually through a TLS proxy. dagpane reads app manifests and the files, APIs, databases and buckets they name, recomputes only the cells a change reaches, and sends back only the panes that differ. An identity provider's public keys, your orchestrator's health probes and a CI check sit alongside.](https://mancube.net/assets/dockerhub/dagpane.svg)

- **Who looks:** people in a browser, on a desktop or a phone, and your own product, which can
  frame a dashboard in its pages. Under `dagpane host`, a short-lived token your service signs fixes
  that frame's inputs, so each customer sees their own rows.
- **dagpane:** one process, `serve` for one app or `host` for a folder of them. It holds an app's rows
  once however many people look, gives each viewer their own session, and answers a change with
  only the panes that differ.
- **A second role, if you want it:** `worker` reads each URL, query and bucket once for all the
  replicas and hands them the rows through a directory or a bucket, so the containers people reach
  need no credentials for the data.
- **What it reads:** the manifest, and what the manifest names, re-read on the schedule you set:
  CSV, JSON, NDJSON and Parquet files beside it or at a URL, a Postgres query, and a
  bucket on S3, Google Cloud Storage or Azure Blob. It connects to what a manifest names and to
  nothing else, except to sign in to a bucket: for one read with `credentials = "ambient"`, or
  one that holds the snapshots, it asks the cloud it
  runs in for an identity, at the metadata address (`169.254.169.254`) or the token service of AWS,
  Google or Azure.
- **Alongside:** your identity provider's public keys as a mounted file for sign-in, your
  orchestrator on `/healthz` and `/readyz` and Prometheus on `/metrics` (port `9787`, which you
  do not publish), and `dagpane check` in CI before a manifest ships.

## Read this before you expose it

**Authentication is optional, and off unless you turn it on** (0.1.1 has none at all).
`dagpane run` binds loopback by default and warns when told to bind anything else;
`dagpane serve`, below, binds every interface by default and gives the same warning. Inside
a container, "anything else" is the only useful choice — so unless you pass `--auth-jwks`,
the warning applies to every containerised deployment.

Two answers, and you need one of them before the port is reachable by anyone you would not
show the data to. Whoever can open the page can move every input in the app and read every
value it computes.

1. **Put something that authenticates in front of it.** Unchanged, still supported, and the
   right answer where a proxy already does this.
2. **Use the built-in front door** (0.2.0 and later): mount a JWKS file and pass `--auth-jwks`
   with `--auth-issuer`, `--auth-audience` and either `--auth-apps-claim` or `--auth-any-app`.
   The process verifies OIDC id tokens against that file and makes **no request to the
   provider**, so there is no discovery call to fail at start-up and an air-gapped host works.
   Access is per app, never per pane, and a token cannot be revoked before it expires.

## Run it

Run these from the directory holding your app manifest and its data.

```sh
docker pull mancube/dagpane:0.5.0

# what version is in here
docker run --rm mancube/dagpane:0.5.0 --version

# check an app without running it, and print the graph it would build
docker run --rm -v "$PWD:/app:ro" mancube/dagpane:0.5.0 check /app/your-app.toml
docker run --rm -v "$PWD:/app:ro" mancube/dagpane:0.5.0 graph /app/your-app.toml

# serve it to a browser on this machine
docker run --rm -p 8787:8787 -v "$PWD:/app:ro" \
  mancube/dagpane:0.5.0 serve /app/your-app.toml --origin http://localhost:8787
```

`serve` binds every interface, which is what a container needs, and the socket behind the
page accepts a browser only from the origins you pass with `--origin`. Without one it would
accept only the bound address — here `http(s)://0.0.0.0:8787`, an origin no browser sends —
and the page would load with dead controls; with one, nothing in front has to rewrite
`Origin`.

Behind a proxy or on a real hostname, pass `--origin https://<the name your users type>`
instead, once per name.

**0.1.1 cannot serve a browser from a container on its own.** It has no `serve`; as
`run --host 0.0.0.0` its socket accepts a browser only from `http(s)://0.0.0.0:8787`, so the
page loads with `200`, the socket is refused with `403`, and nothing in the log says why. Use
0.2.0, or on 0.1.1 a proxy in front that allowlists `Origin` and then rewrites it to
`http://0.0.0.0:8787`.

The app is mounted rather than baked in. There is no shell in the image and no example inside
it, so a bind mount is both the only way and the way you would really run this. Read-only is
enough: `dagpane` reads the manifest and its data sources and writes nothing back. Only `dagpane
worker` writes, and only to the store of its own that you give it.

**It runs as user 65532, not root** (from 0.5.0). If it stops with
`Permission denied (os error 13)`, that user cannot read what you mounted: add
`--user "$(id -u):$(id -g)"` to run as yourself, which keeps the files private. `chmod -R a+rX .`
works too, and lets every user of the machine read them, so it is only for files that are no secret.
A worker with a directory for its store writes there as well, and a named volume belongs to 65532:
with `--user`, give the directory to that user.

A credential goes in by an environment variable that the manifest names, and not in the
manifest:

```sh
# in the manifest:  sql = { dsn_env = "DATABASE_URL", query = "select region, amount from daily_orders" }
docker run --rm -p 8787:8787 -v "$PWD:/app:ro" -e DATABASE_URL \
  mancube/dagpane:0.5.0 serve /app/your-app.toml --origin http://localhost:8787
```

With several replicas, or a source that should not be asked by each of them, let one container read
and the others show what it read:

```sh
docker volume create snapshots
docker run -d -v "$PWD:/app:ro" -v snapshots:/var/lib/dagpane/snapshots -e DATABASE_URL \
  mancube/dagpane:0.5.0 worker /app/your-app.toml --snapshots /var/lib/dagpane/snapshots
docker run -d -p 8787:8787 -v "$PWD:/app:ro" -v snapshots:/var/lib/dagpane/snapshots:ro \
  mancube/dagpane:0.5.0 serve /app/your-app.toml --origin http://localhost:8787 \
  --snapshots /var/lib/dagpane/snapshots
```

On more than one machine the store is a bucket: `--snapshots s3://bucket/prefix`. *Pulling each source
once*, in `OPERATIONS.md`, has the rest.

For Kubernetes there is a Helm chart, and for one machine a compose file with a worker, Prometheus
and Grafana, both under `deploy/` in the source repository.

To try the bundled example, clone the source repository and mount its `examples` directory as
`/app`; `sales.toml` is in there.

`check` and `graph` answer questions about an app that has not run yet, which is possible
precisely because a cell's inputs are written down rather than discovered while evaluating.
`explain` answers the question the project exists to answer: what did that interaction
actually cost.

## What you get back

`explain` and the live page report counts, not timings. The subcommand takes the same
arguments in the container as it does on a host; this is the recorded run against the bundled
example, 600 rows of synthetic sales in 11 cells and 7 panes:

```console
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

Read the last four lines. `channels` recomputed and produced the value it already held, so
`channel_count` below it did not run at all. Three cells were never looked at, including the
one holding all 600 rows. Three of seven panes went on the wire, because the other four were
still correct.

A count only means something against a named app. "8 of 11 cells" is a fact about that
manifest and that interaction; the same slider move over a differently shaped graph gives a
different number.

There are no timings here and no benchmark claim on this page. The engine is clockless on
purpose, because an engine that needs a clock to be tested behaves differently under a test
harness. Wall-clock microseconds are measured around a pass by the server and reported per
interaction, never aggregated into a headline.

## Tags and platforms

| Tag | What it is |
| --- | --- |
| `0.5.0` | The current release. Immutable once published. Coming from 0.4.1, read *Upgrading to 0.5.0* in `OPERATIONS.md` first: it no longer runs as root. |
| `0.4.1` | The previous release: reads files only, runs as root, `linux/amd64` only, and has no `/metrics` and no `worker`. Immutable. |
| `0.4.0` | An older release: the same features as 0.4.1, without its dependency security updates. Immutable. |
| `0.3.0` | An older release: `order_by`, column projection on refresh and the `refused` freshness code, without 0.4.0's sections, views, themes, metric targets, `dagpane new` or `run --watch`. Immutable. |
| `0.2.0` | An older release: `serve`, the built-in front door and graceful `SIGTERM`, without 0.3.0's `order_by`, column projection on refresh or `refused` freshness code. Immutable. |
| `0.1.1` | An older release: no `serve`, no authentication, and it stops gracefully on `SIGINT` only, so `docker stop` waits for `SIGKILL` unless the container was started with `--stop-signal SIGINT`. Immutable. |
| `latest` | The highest version that is not a pre-release. Moves. Pin the version for anything that matters. |

There is no `0.1.0` image. That release's build failed on a static-linking assertion that
could not work on Alpine, and 0.1.1 is the fix; the source tag `v0.1.0` exists and is fine.

**`linux/amd64` and `linux/arm64`**, under one tag, from 0.5.0. Each is compiled and run on a
machine of its own kind before it is published. Earlier tags are `linux/amd64` only, and run
under emulation on Apple Silicon.

The binary is verified static inside the builder, so a dynamic-linking regression is a build
failure rather than a surprise on your machine.

## What is in the image

```
/dagpane     the binary, the entrypoint
/LICENSE     Apache-2.0
/NOTICE      the prior art this engine owes, which is most of it
/var/lib/dagpane/snapshots   an empty directory that belongs to the image's user, so that a volume
                             mounted there is one `dagpane worker` can write
```

`EXPOSE 8787`. The user is `65532:65532`, and the default command is `--help`.

The `http`, `sql` and `bucket` sources are compiled in. For an image with no network client in
it at all, build one from the source repository, and it will refuse a manifest that names such a
source:

```sh
docker build --build-arg FEATURES= -t dagpane:offline .
```

## Where it is built

The image is built and pushed by the public repository that holds its source, from exactly
the tree published there, on the release tag. Nothing is compiled from source you cannot
read.

## Source, issues and documentation

https://github.com/lucheeseng827/dagpane

`ARCHITECTURE.md` explains the engine, the thirteen architecture decision records in `docs/adr`
cover the choices that constrain it, and `SECURITY.md` covers authentication in full: the
optional front door, and what it does not cover.

Apache-2.0.
