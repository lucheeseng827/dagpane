# Watching dagpane

Alert rules for Prometheus and one Grafana dashboard, on what `dagpane serve`, `dagpane host` and
`dagpane worker` answer at `/metrics`.

| File | What it is |
|---|---|
| `prometheus/alerts.yml` | the alerts for every dagpane, as a Prometheus rule file |
| `prometheus/worker.yml` | one more where there should always be a worker |
| `prometheus/worker-cronjob.yml` | two more where the worker is a Kubernetes CronJob |
| `prometheus/alerts.test.yml` | a `promtool` test for each: the input that fires it, and one that must not |
| `grafana/dashboards/dagpane.json` | the dashboard |

## Scraping

`/metrics` is on the **admin port**, 9787, beside `/healthz` and `/readyz`, and never on the port
people open the app at. It has no sign-in and names your apps and their sources, so keep that port
where only Prometheus and the supervisor reach it.

```yaml
scrape_configs:
  - job_name: dagpane
    static_configs:
      - targets: ["dagpane-1:9787", "dagpane-2:9787", "dagpane-worker:9787"]

rule_files:
  - dagpane-alerts.yml # a copy of prometheus/alerts.yml
  - dagpane-worker.yml # and of prometheus/worker.yml, if you run a worker
```

`worker.yml` has to name what it misses, and names `namespace="", job="dagpane"`: write your own job
there, and the namespace if your targets have that label. One rule is about one deployment. With
workers in two, give each a copy of the file, since `absent()` over both is quiet while either has one.

Put the replicas of one deployment and its workers under one `job`, and each deployment under its
own: the alerts and the dashboard tell deployments apart by `job` (and by `namespace`, when there
is one).

[`OPERATIONS.md`](../OPERATIONS.md#metrics), *Metrics*, lists what `serve`, `host` and `worker`
answer: every name, its type, its labels and what it means.

In Kubernetes the Helm chart installs all of it, with the names filled in, for a Prometheus Operator
and a Grafana with the dashboard sidecar. Every pod in the cluster can read the admin port unless its
`networkPolicy` is on, so name Prometheus there too:

```yaml
metrics:
  serviceMonitor: { enabled: true }
  prometheusRule: { enabled: true }
  dashboards: { enabled: true }
networkPolicy:
  enabled: true
  adminFrom:
    - namespaceSelector: { matchLabels: { kubernetes.io/metadata.name: monitoring } }
```

[`deploy/compose`](../deploy/compose) runs a Prometheus and a Grafana with both files in place, to
look at before you decide.

## The alerts

| Alert | Severity | When |
|---|---|---|
| `DagpaneDown` | critical | a role (`serve`, `host`, `worker`) that answered within the last day has answered nowhere for 5 minutes |
| `DagpaneReplicaNotReady` | warning | one process has said it is not ready for 5 minutes: a worker that has a source with no snapshot yet, or a replica that waits for one |
| `DagpaneSourceFailing` | warning | every check of a source has failed for 10 minutes |
| `DagpaneSourceChecksStopped` | warning | a source whose schedule is running has not been checked for three intervals (5 minutes at least), and reports no failure |
| `DagpaneSourceUnheld` | warning | the workers know of a source that none of them has pulled for 5 minutes |
| `DagpaneStoreErrors` | warning | more than 3 requests of one kind to the snapshot store failed in 15 minutes |
| `DagpaneConnectionsRefused` | warning | more than 100 requests were refused for one reason in 10 minutes, sign-in and unpublished apps aside |
| `DagpaneAppUnpublished` | warning | for 10 minutes somebody has been shown the page of an app under `host` whose rows no worker has published |
| `DagpaneAppNotCompiling` | warning | under `host`, somebody opened an app that does not compile |
| `DagpaneMetricsLabelsDropped` | info | there are more than 500 pairs of app and source, and the rest share one label |
| `DagpaneWorkerAbsent` (`worker.yml`) | critical | there is no worker, and has been none for 5 minutes, whether or not there ever was one |
| `DagpaneWorkerJobFailing` (`worker-cronjob.yml`) | warning | the last run the CronJob started has not succeeded in 70 minutes (in the chart, `scheduleTimeoutSeconds` and ten minutes) |
| `DagpaneWorkerJobUnwatched` (`worker-cronjob.yml`) | warning | nothing reports on that CronJob, so the alert above could not fire |

A source is one alert, however many processes see it fail: the worker that pulls it and every replica
that shows it. The two about sources speak only of one that is on a schedule at the time. A worker
always is. A replica that pulls for itself stops when nobody is looking, and what it saw last would
otherwise page all night for a page nobody has open.

The two in `worker-cronjob.yml` read `kube_cronjob_*`, which
[kube-state-metrics](https://github.com/kubernetes/kube-state-metrics) exports and dagpane does not. A
run is over before Prometheus would scrape it, so there is nothing of dagpane's own to alert on. Write
the namespace and the name of your CronJob there, in a copy of the file for each.

None fires on the age of the rows. A table that is published once a week is a week old and healthy,
and only you know how old is too old for yours. The age is on the dashboard, and the metric is
`dagpane_source_data_timestamp_seconds`:

```yaml
- alert: OrdersAreOld
  expr: time() - dagpane_source_data_timestamp_seconds{app="sales", source="orders"} > 6 * 3600
```

`DagpaneDown` reads the last day, because in Kubernetes a deleted pod's `up` disappears with it. A
deployment you remove on purpose therefore alerts until the day is over: silence it. So does a worker
you replace by a CronJob. While `DagpaneWorkerAbsent` is firing for a worker, `DagpaneDown` leaves that
worker to it.

## The dashboard

Import `dagpane.json` and pick your Prometheus. Four rows: whether the data is fresh, who is looking
and what their interactions cost, what the workers pull, and the processes themselves. Panels about a
role you do not run are empty.

## Changing them

```console
$ bash scripts/monitoring-check.sh          # the rules, their tests, the dashboard's queries
$ bash scripts/monitoring-check.sh sync     # and then the Helm chart's copy
```

The check needs `promtool` (`scripts/deploy-tools.sh` installs one) and Python with PyYAML. It also
fails when a rule or a panel names a metric that nothing in `crates/serve/src` writes, since such an
alert never fires and such a panel is always empty.
