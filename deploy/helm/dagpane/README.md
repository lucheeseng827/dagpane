# The dagpane Helm chart

Replicas that serve your dashboards, and optional workers that pull the data once for all of them.
The chart is installed from a checkout of this repository.

```yaml
# sales.yaml
origins: [https://sales.example.com]
manifests:
  sales.toml: |
    [app]
    title = "Sales"
    [[source]]
    name = "orders"
    csv = "orders.csv"
    [[cell]]
    name = "total"
    from = "orders"
    [[cell.step]]
    group_by = { agg = [{ column = "amount", agg = "sum", as = "total" }] }
    [[cell.step]]
    scalar = { column = "total" }
    [[pane]]
    cell = "total"
    metric = { label = "Revenue", prefix = "$" }
files:
  orders.csv: |
    region,amount
    north,40
    south,12
ingress:
  enabled: true
  className: nginx
```

```console
$ helm install sales deploy/helm/dagpane -f sales.yaml
```

Or from the files themselves: `--set-file 'manifests.sales\.toml=sales.toml'`.

`origins` is every address people open the app at, exactly as the browser shows it. A page opened at
any other address loads, and its controls do nothing. `values.yaml` documents every value, and values
that cannot work are refused when the chart renders, with a sentence that says what to write instead.

## Many apps

`mode: host` serves every manifest, each at its own name under your domains:

```yaml
mode: host
domains: [example.com]       # sales.toml answers at sales.example.com
manifests:
  sales.toml: |
    ...
  stock-eu.toml: |
    ...
ingress:
  enabled: true
  className: nginx
  tls: [{ secretName: wildcard, hosts: ["*.example.com"] }]
```

`budgetMb` is how much source data one replica keeps in memory across its apps. The apps used least
recently make room, and are read again when somebody opens them.

## What the sources need

A manifest names the environment variable a credential is in, and not the credential. Put the
credential in a Secret, and name the Secret in `envFrom`:

```yaml
manifests:
  sales.toml: |
    ...
    [[source]]
    name = "orders"
    refresh_secs = 300
    [source.sql]
    dsn_env = "DATABASE_URL"
    ca_file = "rds-ca.pem"
    query = "select region, amount, updated_at::text from marts.daily_orders"
    watch = "updated_at"
envFrom: [{ secretRef: { name: warehouse } }]     # it has the key DATABASE_URL
serviceAccount:                                   # for a bucket with credentials = "ambient"
  annotations: { eks.amazonaws.com/role-arn: arn:aws:iam::111122223333:role/dagpane }
```

```console
$ helm install sales deploy/helm/dagpane -f sales.yaml --set-file 'files.rds-ca\.pem=rds-ca.pem'
```

`ca_file` is the bundle of whoever signs the database's certificate, and a file like any other.
Without a worker, all of this is the replicas', and every manifest they load can use it.

## A worker

Without one, every replica pulls every source for itself, and only while somebody is looking. With
one, the sources are pulled once, on their `refresh_secs`, whether or not anybody is, and the replicas
read what the worker published:

```yaml
worker:
  enabled: true
  replicas: 2                # they share the sources; two, for when one is being moved
  serviceAccount:
    annotations: { eks.amazonaws.com/role-arn: arn:aws:iam::111122223333:role/dagpane-worker }
serviceAccount:              # the replicas', which can only read the store
  annotations: { eks.amazonaws.com/role-arn: arn:aws:iam::111122223333:role/dagpane-replica }
snapshots:
  store: s3://acme-dagpane/prod
  env: [{ name: AWS_REGION, value: eu-west-1 }]     # every pod that uses the store
envFrom: [{ secretRef: { name: warehouse } }]       # what the sources need: the worker's alone
```

`env` and `envFrom` are what the sources need, and they go to the pods that read the sources: with a
worker that is the worker, and the replicas people reach never see them. `snapshots.env` is what the
store needs and goes to both.

**One prefix for each environment.** A snapshot is found by what the manifest says of its source, and
a manifest says `dsn_env = "DATABASE_URL"` in staging and in production alike. On one prefix each would
show the other's rows.

The two roles, on that prefix. The worker's, which also needs whatever its sources are read with:

```json
{ "Version": "2012-10-17", "Statement": [
  { "Effect": "Allow", "Action": ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"],
    "Resource": "arn:aws:s3:::acme-dagpane/prod/*" },
  { "Effect": "Allow", "Action": "s3:ListBucket", "Resource": "arn:aws:s3:::acme-dagpane" } ] }
```

And the replicas':

```json
{ "Version": "2012-10-17", "Statement": [
  { "Effect": "Allow", "Action": "s3:GetObject", "Resource": "arn:aws:s3:::acme-dagpane/prod/*" },
  { "Effect": "Allow", "Action": "s3:ListBucket", "Resource": "arn:aws:s3:::acme-dagpane" } ] }
```

The replicas list nothing, and need `s3:ListBucket` all the same: without it S3 answers 403, and not
404, for a snapshot that is not there yet, and nobody can tell that from a role that is wrong. Put no
`s3:prefix` condition on it in either policy, since the request for a missing object carries no prefix
to match. With a KMS key of your own, add `kms:Decrypt` to both and `kms:GenerateDataKey` to the worker.

* **On GKE**, `store: gs://acme-dagpane/prod`. Annotate each account with
  `iam.gke.io/gcp-service-account: NAME@PROJECT.iam.gserviceaccount.com`, or grant the roles to the
  Kubernetes accounts themselves: *Storage Object User* on the bucket to the worker's, *Storage Object
  Viewer* to the replicas'.
* **On AKS**, `store: abfss://dagpane@acme.dfs.core.windows.net/prod`. Annotate each account with
  `azure.workload.identity/client-id`, and set `podLabels: { azure.workload.identity/use: "true" }`,
  without which the pods are given no token. *Storage Blob Data Contributor* on the container to the
  worker's identity, *Storage Blob Data Reader* to the replicas'.
* With EKS Pod Identity, leave the annotations out and associate each role with its account.
* For another S3-compatible store, put its address in `snapshots.env` as `AWS_ENDPOINT_URL_S3`, a key
  that may only read in `snapshots.envFrom`, and one that may write in `envFrom`, which wins in the
  worker. The address and the region are for `snapshots.env` alone: the chart refuses another value in
  `env`, with which the worker and the replicas would look for the store in two places. It cannot see
  into what `envFrom` names, so keep both out of there.
* No lifecycle rule that expires objects by age. A source that does not change keeps its one snapshot
  for as long as that is true. In a versioned bucket, expire the *noncurrent* versions.

### On a volume

Without a bucket, a volume does: `snapshots.persistence.enabled`, on a storage class that has
`ReadWriteMany` (NFS, EFS, Filestore, CephFS). Most default classes are disks, which one node mounts
at a time. The chart refuses `ReadWriteOnce`, because a pod on a second node would wait for the volume
for ever. The snapshots can be deleted at any time: the workers pull the sources again.

The worker runs as user 65532 and has to be able to write it. Kubernetes hands a disk to the pod's
group, and usually leaves a shared file system as it is. If the worker's log says `Permission denied`:

* EFS: `uid: "65532"`, `gid: "65532"` and `directoryPerms: "750"` in the StorageClass's parameters.
* An NFS export: `chown 65532:65532` it, or set `runAsUser` to the user it belongs to.
* OpenShift assigns the user itself, and refuses 65532: `runAsUser: null`.

### On a schedule

`worker.schedule: "0 5 * * *"` makes a CronJob of it, in place of a worker that stays up: a run pulls
every source once and exits. An install, and an upgrade that changes the worker's pod, also run it at
once, because a changed query is a new snapshot that the new replicas wait for.

Give every source a `refresh_secs` of the schedule's own interval, `86400` here. A replica looks for a
newer snapshot only for a source that has one. A run in which any source fails counts as failed, and is
tried three more times; what the other sources published stays.

## Who may read it

Nobody is asked to sign in until you say so. With an OpenID Connect provider:

```yaml
auth:
  issuer: https://id.example.com/
  audience: dagpane
  anyApp: true               # or appsClaim: the claim that lists the apps a token opens
  authorizeUrl: https://id.example.com/authorize
  tokenUrl: https://id.example.com/token
  clientId: dagpane
```

```console
$ curl -s https://id.example.com/.well-known/jwks.json > jwks.json
$ helm upgrade sales deploy/helm/dagpane -f sales.yaml --set-file auth.jwks=jwks.json
```

dagpane never fetches the key set, so when the provider rotates its keys, do that again.

The admin port has no sign-in whatever `auth` says, and `/metrics` and `/healthz` on it name your apps
and sources, and a worker's the store. It is on a ClusterIP Service of its own, so nobody outside the
cluster reads it, and **by default every pod inside can**. `networkPolicy.enabled` with
`networkPolicy.adminFrom` lets Prometheus read it and nobody else, on a cluster whose network enforces
policies. The chart leaves it off because it cannot know who your Prometheus is, nor whether a load
balancer checks the pods on that port, and a policy that leaves either out cuts it off.

## In front of it

A page holds a WebSocket open for as long as it is open.

* **Idle timeouts** have to be longer than 25 seconds, which is how often dagpane pings a quiet
  connection. The defaults of nginx and of an AWS ALB are 60.
* **A limit on a whole request** cuts every page off when it is reached. Google Cloud's load balancer
  has one, 30 seconds by default: raise `timeoutSec` in a BackendConfig and name it in
  `service.annotations`.
* **Health checks** of a load balancer that reaches the pods itself belong on the admin port, at
  `/readyz`. With the AWS Load Balancer Controller:
  `alb.ingress.kubernetes.io/healthcheck-port: "9787"` and
  `alb.ingress.kubernetes.io/healthcheck-path: /readyz`. With `networkPolicy.enabled`, the balancer's
  subnets have to be in `networkPolicy.adminFrom` as an `ipBlock`, or every target is unhealthy.
* **No session affinity.** A page that loses its replica reconnects to another and brings its control
  values with it.

## Rolling out

A change to `manifests` or `files` rolls the pods, one new pod before an old one goes. In mode `serve`
the old replicas go on serving until the new ones are ready, so what is broken reaches nobody, and
`helm upgrade --wait` is what tells you:

* **A manifest that does not compile** leaves the new replica restarting. `kubectl logs` has the
  sentence. A worker does not compile it, so with one the new worker is ready and the old one is gone:
  a source that you changed as well is no longer refreshed for the old replicas, and in some minutes
  their pages say so. With `worker.schedule` they do not: a run promises nothing about the next.
* **A query that does not work**, with a worker: the new worker is ready only when every source has a
  snapshot, and a new replica waits for them. Both logs name the source. The old worker goes on
  pulling for the old replicas.

Then `helm rollback`, and do not leave it like that: the manifests are already the new ones, so an old
pod that is moved to another node comes back reading them.

In mode `host` there is no such net. dagpane reads the directory again when it changes, and Kubernetes
updates it in running pods within a minute or so, whatever the rollout is doing. An app whose new
manifest or query is broken says so on its own page, on every replica, and the other apps go on.

So run `dagpane check` in CI, on the manifests, before `helm upgrade`. It reads the sources themselves
and compiles every cell, which the worker does not. Do not make it an init container of the replicas:
with a worker they have neither the credentials nor a way to the sources.

A Secret that changes rolls nothing. After you rotate a password, `kubectl rollout restart` the pods that
use it: the worker's, or without one the replicas'.

A pod that is stopping turns unready, goes on serving for `drainSeconds`, and then closes its sockets.
The pages reconnect by themselves.

## Watching it

```yaml
metrics:
  serviceMonitor: { enabled: true, labels: { release: kube-prometheus-stack } }
  prometheusRule: { enabled: true, labels: { release: kube-prometheus-stack } }
  dashboards: { enabled: true }
networkPolicy:               # or every pod in the cluster can read the metrics too
  enabled: true
  adminFrom:
    - namespaceSelector: { matchLabels: { kubernetes.io/metadata.name: monitoring } }
```

The dashboard and most of the rules cover every dagpane that Prometheus scrapes. In a second release
leave the dashboard off and set `prometheusRule.shared: false`, which keeps only the rules about that
release's own worker: that it is there, or with `worker.schedule` that its runs succeed. The last needs
kube-state-metrics, which kube-prometheus-stack brings.
[`monitoring/`](../../../monitoring) says what each alert means.

## Changing the chart

```console
$ bash scripts/deploy-tools.sh "$HOME/.local/bin"   # helm, kubeconform and promtool, pinned
$ bash scripts/helm-chart-check.sh
$ bash scripts/monitoring-check.sh
```
