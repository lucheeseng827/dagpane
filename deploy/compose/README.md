# dagpane on one machine

One page and one worker, with a demo feed to look at. The worker pulls the data and publishes it;
the page reads what was published and never asks the source itself.

```console
$ docker compose up -d
```

Open <http://localhost:8787>. The orders are written by the `feed` container, three more every five
seconds, and the page follows. Move a control: only the cells under it run.

| | |
|---|---|
| <http://localhost:8787> | the page |
| `curl localhost:9787/metrics` | the page's health and metrics (`/healthz`, `/readyz`, `/metrics`) |
| `curl localhost:9788/metrics` | the worker's |

Every port is on this machine only. The page asks nobody who they are, and the admin ports name your
apps and sources.

## Your own app

1. Replace `app/app.toml` with your manifest, and put any small file it names beside it.
2. Delete the `feed` service from `compose.yaml`, and `feed.sh`.
3. Give the worker what the sources need to sign in: the `environment` of the `worker` service, by
   the names your manifest uses (`dsn_env`, `bearer_env`, `access_key_env`, `client_secret_env`). The page does not need
   them, and is better off without.
4. `docker compose up -d`. After a later edit of the manifest, `docker compose restart serve worker`.

The worker pulls `http`, `sql` and `bucket` sources, each on its `refresh_secs`. `csv` and `file`
sources are read by the page itself, from `app/`. To pull everything now, whatever the interval:

```console
$ docker compose run --rm worker worker /etc/dagpane/app.toml --snapshots /var/lib/dagpane/snapshots --once
```

To let other people in, put a proxy with TLS in front, set `DAGPANE_ORIGIN` to the address they will
type (`https://sales.example.com`, exactly as the browser shows it) and, if the proxy is on another
machine, `DAGPANE_BIND`. Do not publish the page without something that asks people who they are: the
proxy, or `--auth-jwks`.

## The snapshots

They are in the `snapshots` volume, which the worker writes and the page can only read. Deleting them
loses nothing but time, since the worker pulls the sources again. `docker compose down` keeps the
volume and `docker compose down -v` removes it. A directory of the machine in place of the volume has
to belong to the image's user first: `chown 65532:65532`.

To use a bucket instead, give both services `--snapshots s3://bucket/prefix`, the region in
`AWS_REGION` and credentials, and drop the volume: a key that may read for the page, and one that may
also write, delete and list for the worker. One prefix for each environment, or staging and production
show each other's rows. With a bucket the page and the worker can be on different machines, and there
can be more than one of each. At that point the [Helm chart](../helm/dagpane) may suit you better, and
its README has the permissions as policies.

## Watching it

```console
$ docker compose --profile monitoring up -d
```

Adds a Prometheus with [the alerts](../../monitoring) (<http://localhost:9090/alerts>), the one for a
worker that is not there included, and a Grafana
with the dashboard on its first page (<http://localhost:3000>, no sign-in, and nothing can be changed
in it). Nobody is told about an alert until you add an Alertmanager to `monitoring/prometheus.yml`.

## From a checkout

```console
$ docker build -t dagpane ../..
$ DAGPANE_IMAGE=dagpane docker compose up -d
```

`bash scripts/compose-check.sh dagpane`, from the repository's root, brings all of it up on that image
under another name, waits for the feed's rows to reach the page, and takes it down again.
