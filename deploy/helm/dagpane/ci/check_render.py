#!/usr/bin/env python3
"""Render checks for the dagpane chart. Called by scripts/helm-chart-check.sh.

    python3 ci/check_render.py --dagpane target/debug/dagpane --out <directory>

Renders ci/serve.yaml, ci/worker.yaml, ci/schedule.yaml and ci/host.yaml and asserts what the
chart is for:

- the arguments are ones this tree's `dagpane` takes, and the manifests are ones it accepts;
- the admin port is on a ClusterIP Service of its own and on nothing else;
- the probes, the drain and the grace period fit together;
- every pod meets the `restricted` Pod Security Standard and holds no Kubernetes token;
- the workers write the snapshot store and the replicas cannot, and each has an account of its own;
- what the sources need reaches the pods that read them, and no others;
- every value that has to roll the pods does, and no other.

Then every refusal: values that would install something that comes up and does not work must fail
the render, with a sentence that says what to write instead. Every check prints what it checked,
and any failure exits 1. Each rendered set is left in --out for kubeconform. Needs helm and PyYAML.
"""

import argparse
import copy
import json
import pathlib
import re
import subprocess
import sys
import tempfile

import yaml

CHART = pathlib.Path(__file__).resolve().parent.parent
FAILURES = []


class Loader(yaml.SafeLoader):
    """Refuses a key written twice, which YAML parsers take the last of and helm lets through."""


def mapping(loader, node):
    keys = [loader.construct_object(key, deep=True) for key, _ in node.value]
    twice = {key for key in keys if keys.count(key) > 1}
    if twice:
        raise yaml.YAMLError(f"written twice: {', '.join(map(str, twice))} {node.start_mark}")
    return yaml.SafeLoader.construct_mapping(loader, node, deep=True)


Loader.add_constructor(yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, mapping)


def check(ok, what):
    print(f"  {'ok  ' if ok else 'FAIL'}  {what}")
    if not ok:
        FAILURES.append(what)
    return ok


def helm(values, *args, chart=CHART, release="panels"):
    """`helm template` with these values: (succeeded, its output or its complaint)."""
    with tempfile.NamedTemporaryFile("w", suffix=".yaml") as f:
        yaml.safe_dump(values, f)
        f.flush()
        run = subprocess.run(
            ["helm", "template", release, str(chart), "-n", "apps", "-f", f.name, *args],
            capture_output=True, text=True, check=False)
    return run.returncode == 0, run.stdout if run.returncode == 0 else run.stderr


class Rendered:
    def __init__(self, values, **kwargs):
        ok, self.text = helm(values, **kwargs)
        if not ok:
            sys.exit(f"FAIL  these values do not render:\n{self.text}")
        self.docs = [d for d in yaml.load_all(self.text, Loader) if d]

    def all(self, kind):
        return [d for d in self.docs if d["kind"] == kind]

    def one(self, kind, name="panels-dagpane"):
        found = [d for d in self.all(kind) if d["metadata"]["name"] == name]
        return found[0] if found else None

    def pod(self, name="panels-dagpane"):
        return self.one("Deployment", name)["spec"]["template"]

    def pods(self):
        """Every pod template there is: (the object's kind and name, the template)."""
        for d in self.docs:
            job = d["spec"]["jobTemplate"] if d["kind"] == "CronJob" else d
            if d["kind"] in ("Deployment", "Job", "CronJob"):
                yield f"{d['kind']} {d['metadata']['name']}", job["spec"]["template"]


def values_of(name):
    return yaml.safe_load((CHART / "ci" / f"{name}.yaml").read_text())


def merged(base, change):
    """`change` over `base`, as helm lays one values file over another."""
    out = copy.deepcopy(base)
    for key, value in change.items():
        if isinstance(value, dict) and isinstance(out.get(key), dict):
            out[key] = merged(out[key], value)
        else:
            out[key] = value
    return out


def container(pod):
    return pod["spec"]["containers"][0]


def after(args, flag):
    """The values given to a flag, in order."""
    return [args[i + 1] for i, a in enumerate(args) if a == flag]


def check_pods(r):
    """What holds for every pod of every set of values."""
    accounts = {}
    for name, template in r.pods():
        pod = template["spec"]
        box = pod["containers"][0]
        who, how = pod["securityContext"], box["securityContext"]
        check(who["runAsNonRoot"] is True
              and who["runAsUser"] == who["runAsGroup"] == who["fsGroup"] == 65532
              and who["seccompProfile"] == {"type": "RuntimeDefault"}
              and how == {"allowPrivilegeEscalation": False, "readOnlyRootFilesystem": True,
                          "capabilities": {"drop": ["ALL"]}},
              f"{name}: meets the restricted Pod Security Standard, on a read-only file system")
        check(pod["automountServiceAccountToken"] is False and pod["enableServiceLinks"] is False,
              f"{name}: no Kubernetes token, and no Service addresses in its environment")
        check("limits" in box["resources"] and "cpu" not in box["resources"]["limits"],
              f"{name}: memory is limited and CPU is not")
        check(re.fullmatch("[0-9a-f]{64}", template["metadata"]["annotations"]["checksum/config"]),
              f"{name}: carries a digest of its configuration")
        accounts.setdefault(template["metadata"]["labels"]["app.kubernetes.io/component"],
                            set()).add(pod["serviceAccountName"])
    made = {a["metadata"]["name"] for a in r.all("ServiceAccount")}
    check(all(len(names) == 1 for names in accounts.values())
          and len(set.union(*accounts.values())) == len(accounts)
          and set.union(*accounts.values()) == made,
          f"an account for each role, and it exists: {', '.join(sorted(made))}")

    for d in r.all("Deployment"):
        name, spec = d["metadata"]["name"], d["spec"]
        pod = spec["template"]["spec"]
        box = pod["containers"][0]
        labels = spec["template"]["metadata"]["labels"]
        check(all(labels.get(k) == v for k, v in spec["selector"]["matchLabels"].items()),
              f"{name}: selects its own pods")
        check(spec["strategy"]["rollingUpdate"] == {"maxSurge": 1, "maxUnavailable": 0},
              f"{name}: a new pod is ready before an old one goes")
        admin = [p["containerPort"] for p in box["ports"] if p["name"] == "admin"]
        check(admin == [9787] and all(
            box[p]["httpGet"]["port"] == "admin" and box[p]["httpGet"]["path"] == path
            for p, path in (("startupProbe", "/healthz"), ("readinessProbe", "/readyz"),
                            ("livenessProbe", "/healthz"))),
              f"{name}: every probe asks the admin port, readiness of /readyz")
        start, live = box["startupProbe"], box["livenessProbe"]
        check(start["periodSeconds"] * start["failureThreshold"] >= 300,
              f"{name}: the first load may take five minutes")
        check(live["periodSeconds"] * live["failureThreshold"] >= 60,
              f"{name}: only a minute of silence restarts it")
        check(pod["terminationGracePeriodSeconds"] >= int(after(box["args"], "--drain-seconds")[0]) + 15,
              f"{name}: the grace period leaves time after the drain")
        spread = pod["topologySpreadConstraints"][0]
        check(spread["labelSelector"]["matchLabels"] == spec["selector"]["matchLabels"],
              f"{name}: its pods are spread over nodes, counted apart from the other kind's")

    app = r.pod()["spec"]
    box = app["containers"][0]
    drain = int(after(box["args"], "--drain-seconds")[0])
    ready = box["readinessProbe"]
    check(ready["periodSeconds"] * ready["failureThreshold"] < drain,
          "the replicas are out of the endpoints before the drain is over")
    waits = [int(s) for s in after(box["args"], "--snapshots-wait-seconds")]
    check(bool(waits) == ("--snapshots" in box["args"] and box["args"][0] == "serve"),
          "serve, and not host, is told how long to wait for the first snapshots")
    start = box["startupProbe"]
    check(all(start["periodSeconds"] * start["failureThreshold"] > s for s in waits)
          and r.one("Deployment")["spec"]["progressDeadlineSeconds"]
          > start["periodSeconds"] * start["failureThreshold"],
          "a start has longer than that, and a rollout longer than a start")
    check(all(b["spec"]["selector"]["matchLabels"]["app.kubernetes.io/component"] == "app"
              for b in r.all("PodDisruptionBudget")), "no worker holds up a node drain")
    check("--bind" in box["args"] or box["args"][0] == "serve",
          "host is told to listen on every interface, which it does not by default")

    for s in r.all("Service"):
        name, ports = s["metadata"]["name"], [p["name"] for p in s["spec"]["ports"]]
        check(len(ports) == 1 and (ports == ["http"] or s["spec"]["type"] == "ClusterIP"),
              f"Service {name}: one port, and the admin port only inside the cluster")
        check("sessionAffinity" not in s["spec"], f"Service {name}: no session affinity")
        aimed = [d["metadata"]["name"] for d in r.all("Deployment")
                 if all(d["spec"]["template"]["metadata"]["labels"].get(k) == v
                        for k, v in s["spec"]["selector"].items())]
        want = "panels-dagpane-worker" if name.endswith("-worker") else "panels-dagpane"
        check(aimed == [want], f"Service {name}: reaches {want} and nothing else")
    for i in r.all("Ingress"):
        behind = {p["backend"]["service"]["name"] for rule in i["spec"]["rules"]
                  for p in rule["http"]["paths"]}
        check(behind == {"panels-dagpane"}, "the Ingress publishes the app's Service alone")
    names = [d["metadata"]["name"] for d in r.docs]
    check(all(len(n) <= 63 for n in names), "every name fits in a DNS label")


def check_serve():
    print("\nci/serve.yaml")
    r = Rendered(values_of("serve"))
    check_pods(r)
    check(sorted(d["kind"] for d in r.docs)
          == ["ConfigMap", "Deployment", "Service", "Service", "ServiceAccount"],
          "nothing that was not asked for is installed")
    check(container(r.pod())["args"] == [
        "serve", "/etc/dagpane/sales.toml", "--origin", "https://sales.example.com",
        "--drain-seconds", "10"], "the arguments are the ones written in the values, and no more")
    check(r.one("Deployment")["spec"]["replicas"] == 2, "two replicas")
    return r


def environment(box):
    """The names in a container's environment, and the Secrets it takes whole."""
    return ([e["name"] for e in box.get("env", [])],
            [e["secretRef"]["name"] for e in box.get("envFrom", [])])


def check_worker():
    print("\nci/worker.yaml")
    r = Rendered(values_of("worker"))
    check_pods(r)
    app, worker = container(r.pod()), container(r.pod("panels-dagpane-worker"))
    store = ["--snapshots", "s3://acme-dagpane/prod"]
    check(worker["args"] == ["worker", "/etc/dagpane/sales.toml", *store, "--parallel", "2",
                             "--drain-seconds", "40"],
          "the worker is given the manifest, the store and its two settings, and no more")
    check(after(app["args"], "--snapshots") == store[1:], "and the replicas the same store")
    check(after(app["args"], "--heartbeat-seconds") == ["20"],
          "extraArgs is the replicas', whose viewers it is about")
    check(environment(app) == (["AWS_REGION"], [])
          and environment(worker) == (["AWS_REGION", "LAKE_TOKEN"], ["warehouse"]),
          "what the store needs reaches both, and the sources' credentials the worker alone")
    roles = {a["metadata"]["name"]: a["metadata"]["annotations"]["eks.amazonaws.com/role-arn"]
             for a in r.all("ServiceAccount")}
    check(roles.get(r.pod()["spec"]["serviceAccountName"], "").endswith("dagpane-replica")
          and roles.get(r.pod("panels-dagpane-worker")["spec"]["serviceAccountName"], "")
          .endswith("dagpane-worker"), "each has a role of its own: one reads, one writes")
    check([p["containerPort"] for p in worker["ports"]] == [9787], "the worker opens no app port")
    check(r.one("Deployment", "panels-dagpane-worker")["spec"]["replicas"] == 2, "two workers")
    check(not r.all("PersistentVolumeClaim"), "a bucket needs no volume")
    return r


def check_schedule():
    print("\nci/schedule.yaml")
    r = Rendered(values_of("schedule"))
    check_pods(r)
    name = "panels-dagpane-worker"
    cron, jobs = r.one("CronJob", name), r.all("Job")
    check(not r.one("Deployment", name) and not r.one("Service", name),
          "no worker that stays up, and no port of one")
    check(cron["spec"]["schedule"] == "0 5 * * *" and cron["spec"]["concurrencyPolicy"] == "Forbid",
          "a CronJob on the schedule, one run at a time")
    job = cron["spec"]["jobTemplate"]["spec"]
    check(job["activeDeadlineSeconds"] == 3600 and job["template"]["spec"]["restartPolicy"] == "Never",
          "a run that never ends is ended, and a failed one keeps its log")
    box = container(job["template"])
    check(box["args"] == ["worker", "/etc/dagpane/sales.toml", "--snapshots",
                          "s3://acme-dagpane/prod", "--parallel", "4", "--once"]
          and "startupProbe" not in box and "ports" not in box,
          "it pulls once and exits, and nothing probes it")
    check(len(jobs) == 1 and jobs[0]["spec"] == job
          and re.fullmatch(name + "-[0-9a-f]{8}", jobs[0]["metadata"]["name"]),
          "and a Job does the same at the deploy, for the replicas that wait for it")

    def first(change):
        return Rendered(merged(values_of("schedule"), change)).all("Job")[0]["metadata"]["name"]

    check(first({"files": {"a.csv": "a\n"}}) != first({}) == first({"replicas": 5}),
          "again when the worker's pod changes, and not otherwise")
    policies = {p["metadata"]["name"]: p["spec"]["ingress"] for p in r.all("NetworkPolicy")}
    check(policies[name] == [], "nobody may connect to it")
    groups = r.one("PrometheusRule")["spec"]["groups"]
    here = 'namespace="apps", cronjob="panels-dagpane-worker"'
    exprs = {rule["alert"]: rule["expr"] for g in groups for rule in g["rules"]}
    check([g["name"] for g in groups] == ["dagpane-worker-cronjob"]
          and exprs["DagpaneWorkerJobFailing"].count(here) == 3
          and exprs["DagpaneWorkerJobUnwatched"] == "absent(kube_cronjob_info{%s})" % here,
          "with the shared alerts off, the ones about this CronJob are left, and name it")
    longer = Rendered(merged(values_of("schedule"), {"worker": {"scheduleTimeoutSeconds": 7200}}))
    waits = {rule["alert"]: rule["for"]
             for g in longer.one("PrometheusRule")["spec"]["groups"] for rule in g["rules"]}
    check(waits["DagpaneWorkerJobFailing"] == "130m", "and wait for as long as a run may take")
    return r


def check_host():
    print("\nci/host.yaml")
    r = Rendered(values_of("host"))
    check_pods(r)
    app, pod = container(r.pod()), r.pod()
    args = app["args"]
    check(args[:4] == ["host", "/etc/dagpane", "--bind", "0.0.0.0"], "host over the directory")
    check(after(args, "--domain") == ["example.com", "*.Apps.example.org."], "every domain")
    check(after(args, "--budget-mb") == ["600"] and after(args, "--idle-minutes") == ["120"],
          "the budget and the extra arguments")
    mounted = {m["name"]: m for m in app["volumeMounts"]}
    writes = {m["name"]: m for m in container(r.pod("panels-dagpane-worker"))["volumeMounts"]}
    check(mounted["snapshots"].get("readOnly") is True
          and mounted["snapshots"]["mountPath"] == after(args, "--snapshots")[0]
          and "readOnly" not in writes["snapshots"],
          "the worker may write the store, and the replicas only read it")
    check(r.pod("panels-dagpane-worker")["spec"]["securityContext"]["fsGroup"] == 65532,
          "and the volume is given to the group it runs as")
    check(r.all("PersistentVolumeClaim")[0]["spec"]["accessModes"] == ["ReadWriteMany"],
          "on a volume every node can mount")
    jwks = r.one("ConfigMap", "panels-dagpane-auth")["data"]["jwks.json"]
    check(after(args, "--auth-jwks") == ["/etc/dagpane-auth/jwks.json"]
          and "keys" in json.loads(jwks) and "auth" not in writes,
          "the key set is in the replicas, where people sign in, and not in the worker")
    check(all(after(args, f"--auth-{f}") == [v] for f, v in (
        ("issuer", "https://id.example.com/"), ("audience", "dagpane"),
        ("apps-claim", "dagpane_apps"), ("authorize-url", "https://id.example.com/authorize"),
        ("token-url", "https://id.example.com/token"), ("client-id", "dagpane"))),
          "and every part of the sign-in is an argument")
    ingress = r.one("Ingress")["spec"]
    check([rule["host"] for rule in ingress["rules"]] == ["*.example.com", "*.apps.example.org"],
          "the Ingress serves the domains, as an Ingress writes them")
    scale = r.one("HorizontalPodAutoscaler")["spec"]
    check("replicas" not in r.one("Deployment")["spec"] and scale["minReplicas"] == 2,
          "with an autoscaler, the chart does not set the number of replicas back")
    check(scale["behavior"]["scaleDown"]["policies"]
          == [{"type": "Pods", "value": 1, "periodSeconds": 300}],
          "scaling down closes one replica's sockets at a time")
    budgets = r.all("PodDisruptionBudget")
    check(len(budgets) == 1 and budgets[0]["spec"]["maxUnavailable"] == 1
          and budgets[0]["spec"]["selector"] == r.one("Deployment")["spec"]["selector"],
          "one disruption budget, and it is the replicas'")
    monitor = r.one("ServiceMonitor")
    admin = [s for s in r.all("Service")
             if all(s["metadata"]["labels"].get(k) == v
                    for k, v in monitor["spec"]["selector"]["matchLabels"].items())
             and any(p["name"] == monitor["spec"]["endpoints"][0]["port"]
                     for p in s["spec"]["ports"])]
    check(sorted(s["metadata"]["name"] for s in admin)
          == ["panels-dagpane-admin", "panels-dagpane-worker"],
          "the ServiceMonitor finds the replicas and the workers")
    check(all(monitor["spec"]["jobLabel"] in s["metadata"]["labels"] for s in admin),
          "and its job label is on both")
    rules = r.one("PrometheusRule")["spec"]
    shared = yaml.safe_load((CHART / "files/monitoring/alerts.yml").read_text())["groups"]
    check(rules["groups"][:-1] == shared, "the shared rules are the file's, braces and all")
    check([(rule["alert"], rule["expr"]) for rule in rules["groups"][-1]["rules"]]
          == [("DagpaneWorkerAbsent",
               'absent(dagpane_build_info{namespace="apps", job="panels", role="worker"})')],
          "and one says that this release's worker is not there")
    board = r.one("ConfigMap", "panels-dagpane-dashboards")
    check(board["metadata"]["labels"]["grafana_dashboard"] == "1"
          and json.loads(board["data"]["dagpane.json"])["uid"] == "dagpane",
          "the dashboard is there, whole, under the sidecar's label")
    policies = {p["metadata"]["name"]: p["spec"] for p in r.all("NetworkPolicy")}
    opened = {name: sorted(port["port"] for rule in p["ingress"] for port in rule["ports"])
              for name, p in policies.items()}
    check(opened == {"panels-dagpane": ["admin", "http"], "panels-dagpane-worker": ["admin"]}
          and all("from" in rule for p in policies.values() for rule in p["ingress"]),
          "the policies open each port, to the peers that were named")
    check(pod["metadata"]["labels"]["team"] == "data"
          and pod["metadata"]["annotations"]["example.com/owner"] == "data"
          and pod["spec"]["nodeSelector"] == {"kubernetes.io/arch": "arm64"}
          and pod["spec"]["priorityClassName"] == "high"
          and pod["spec"]["imagePullSecrets"] == [{"name": "registry"}]
          and pod["spec"]["tolerations"] and "renderers" in mounted and "renderers" in writes,
          "the pods' own settings reach the pods, and the extra volume both kinds")
    return r


def check_variants():
    print("\nsmaller things")
    serve, worker, host = values_of("serve"), values_of("worker"), values_of("host")

    def digest(values, name="panels-dagpane"):
        return Rendered(values).pod(name)["metadata"]["annotations"]["checksum/config"]

    changed = merged(serve, {"files": {"orders.csv": "order_id,region,amount\n"}})
    check(digest(serve) == digest(serve) != digest(changed), "a changed file rolls the replicas")
    check(digest(merged(worker, {"files": {"a.csv": "a\n"}}), "panels-dagpane-worker")
          != digest(worker, "panels-dagpane-worker"), "and the workers")
    keys = merged(host, {"auth": {"jwks": '{"keys":[]}'}})
    check(digest(keys) != digest(host), "a rotated key set rolls the replicas too")
    check(digest(keys, "panels-dagpane-worker") == digest(host, "panels-dagpane-worker"),
          "and not the workers, which would pull every source again for it")

    r = Rendered(merged(worker, {"worker": {"extraArgs": ["--anything", "9"]}}))
    check(container(r.pod("panels-dagpane-worker"))["args"][-2:] == ["--anything", "9"]
          and "--anything" not in container(r.pod())["args"], "worker.extraArgs is the worker's alone")

    # The same values with and without a store: who reads the sources, and so gets their secrets.
    secret = {"env": [{"name": "DATABASE_URL", "value": "x"}],
              "envFrom": [{"secretRef": {"name": "warehouse"}}]}
    alone = Rendered(merged(serve, secret))
    check(environment(container(alone.pod())) == (["DATABASE_URL"], ["warehouse"]),
          "without a store, the replicas read the sources and get their credentials")
    kept = {"snapshots": {"store": "s3://acme-dagpane/prod", "envFrom": [{"secretRef": {"name": "s3"}}],
                          "env": [{"name": "AWS_ACCESS_KEY_ID", "value": "reads"},
                                  {"name": "AWS_REGION", "value": "eu-west-1"}]},
            "env": [{"name": "AWS_ACCESS_KEY_ID", "value": "writes"}, *secret["env"]],
            "envFrom": secret["envFrom"], "worker": {"enabled": True}}
    r = Rendered(merged(serve, kept))
    app, pull = container(r.pod()), container(r.pod("panels-dagpane-worker"))
    check(environment(app) == (["AWS_ACCESS_KEY_ID", "AWS_REGION"], ["s3"])
          and app["env"][0]["value"] == "reads", "with one, they get the store's and nothing else")
    check(environment(pull)
          == (["AWS_REGION", "AWS_ACCESS_KEY_ID", "DATABASE_URL"], ["s3", "warehouse"])
          and pull["env"][1]["value"] == "writes",
          "and the worker both, each name once, with its own key where the two differ")
    check(all(d["spec"]["template"]["spec"]["containers"][0]["args"][0] == "worker"
              for d in r.all("Deployment") if "DATABASE_URL" in yaml.safe_dump(d)),
          "no other pod so much as names the database's variable")

    for uri in ("gs://acme-dagpane/prod", "abfss://dagpane@acme.dfs.core.windows.net/prod"):
        r = Rendered(merged(worker, {"snapshots": {"store": uri}}))
        check(all(uri in container(pod)["args"] for pod in
                  (r.pod(), r.pod("panels-dagpane-worker"))), f"both are given {uri}")

        # An S3 source beside a store that is not on S3: its region is the worker's own business.
        r = Rendered(merged(worker, {"snapshots": {"store": uri, "env": []},
                                     "env": [{"name": "AWS_REGION", "value": "eu-west-1"}]}))
        check("env" not in container(r.pod())
              and container(r.pod("panels-dagpane-worker"))["env"][0]["name"] == "AWS_REGION",
              f"and with {uri} the worker may have a region of its own")

    # One store for both. What may be said twice is what leaves the worker with the replicas' store.
    def store(shared, own):
        kept = merged(worker, {"snapshots": {"env": shared}, "env": own})
        return container(Rendered(kept).pod("panels-dagpane-worker"))["env"]

    region = [{"name": "AWS_REGION", "value": "eu-west-1"}]
    check(store(region, region) == region, "the worker may be told the store's region once more")
    at = [{"name": "AWS_ENDPOINT_URL_S3",
           "valueFrom": {"configMapKeyRef": {"name": "store", "key": "url"}}}]
    check(store(at, at) == at, "and its address, from the same key of the same ConfigMap")
    unread = [{"name": "AWS_DEFAULT_REGION", "value": "us-east-1"}]
    check(store(region, unread) == region + unread,
          "and given a variable that the ones of the store win over")
    spaced = [{"name": "AWS_REGION", "value": " eu-west-1 "}]
    check(store(region, spaced) == spaced, "and spaces do not make it another region")
    other = [{"name": "AWS_DEFAULT_REGION", "value": "eu-west-1"}]
    check(store(other, region) == other + region, "nor does the variable's other name")

    slow = Rendered(merged(worker, {"snapshots": {"waitSeconds": 900}}))
    start = container(slow.pod())["startupProbe"]
    check(start["periodSeconds"] * start["failureThreshold"] == 960
          and slow.one("Deployment")["spec"]["progressDeadlineSeconds"] == 1020,
          "a longer wait for snapshots makes the start and the rollout longer")
    who = Rendered(merged(worker, {"runAsUser": None})).pod("panels-dagpane-worker")["spec"]
    check(who["securityContext"]["runAsNonRoot"] is True
          and not {"runAsUser", "runAsGroup", "fsGroup"} & set(who["securityContext"]),
          "runAsUser: null leaves the user to the cluster, which still may not be root")
    joined = Rendered(merged(worker, {"worker": {"serviceAccount": {"create": False,
                                                                    "annotations": None}}}))
    check(joined.pod("panels-dagpane-worker")["spec"]["serviceAccountName"] == "panels-dagpane",
          "a worker with no account of its own uses the replicas'")

    given = {"origins": serve["origins"], "existingConfigMap": "mine", "manifest": "sales.toml"}
    r = Rendered(given)
    volume = r.pod()["spec"]["volumes"][0]
    check(not r.all("ConfigMap") and volume["configMap"] == {"name": "mine"}
          and container(r.pod())["args"][1] == "/etc/dagpane/sales.toml",
          "a ConfigMap of your own is mounted, and the chart makes none")
    auth = {"existingConfigMap": "keys", "existingConfigMapKey": "idp.json",
            "issuer": "https://i", "audience": "a", "anyApp": True}
    r = Rendered(merged(serve, {"auth": auth}))
    volume = [v for v in r.pod()["spec"]["volumes"] if v["name"] == "auth"][0]["configMap"]
    check(volume == {"name": "keys", "items": [{"key": "idp.json", "path": "jwks.json"}]}
          and "--auth-any-app" in container(r.pod())["args"], "and so is a key set of your own")

    held = {"snapshots": {"persistence": {"enabled": True, "existingClaim": "theirs",
                                          "accessMode": "ReadWriteOnce"}}}
    r = Rendered(merged(serve, held))
    volume = [v for v in r.pod()["spec"]["volumes"] if v["name"] == "snapshots"][0]
    check(not r.all("PersistentVolumeClaim") and not r.one("Deployment", "panels-dagpane-worker")
          and volume["persistentVolumeClaim"] == {"claimName": "theirs"},
          "replicas may read what another release's worker writes, on a claim of your own")

    one = merged(serve, {"podDisruptionBudget": {"enabled": True}, "replicas": 1})
    check(not Rendered(one).all("PodDisruptionBudget"), "no disruption budget for one replica")
    digest_ = "sha256:" + "0" * 64
    check(container(Rendered(merged(serve, {"image": {"digest": digest_}})).pod())["image"]
          .endswith("@" + digest_), "an image can be pinned by digest")
    long = Rendered(host, release="a" * 53)
    names = [d["metadata"]["name"] for d in long.docs]
    check(all(len(n) <= 63 for n in names) and len(set(zip([d["kind"] for d in long.docs], names)))
          == len(long.docs), "the longest release name helm takes gives names that fit and differ")
    r = Rendered(merged(host, {"networkPolicy": {"adminFrom": []},
                               "metrics": {"serviceMonitor": {"enabled": False},
                                           "prometheusRule": {"enabled": False}}}))
    check([p["spec"]["ingress"] for p in r.all("NetworkPolicy")
           if p["metadata"]["name"].endswith("-worker")] == [[]],
          "with nobody named for the admin port, the workers' policy admits nobody")


def check_notes():
    """helm template does not print NOTES.txt, so a copy of the chart renders it as a value."""
    print("\nNOTES.txt")
    with tempfile.TemporaryDirectory() as tmp:
        chart = pathlib.Path(tmp) / "dagpane"
        subprocess.run(["cp", "-r", str(CHART), str(chart)], check=True)
        (chart / "templates/NOTES.txt").rename(chart / "notes.tpl")
        (chart / "templates/notes.yaml").write_text(
            'kind: ConfigMap\nmetadata: { name: notes }\n'
            'data: { notes: {{ tpl (.Files.Get "notes.tpl") . | toJson }} }\n')

        def notes(values):
            return Rendered(values, chart=chart).one("ConfigMap", "notes")["data"]["notes"]

        serve, host = values_of("serve"), values_of("host")
        warning = "WARNING: THERE IS NO SIGN-IN"
        inside = notes(serve)
        check(warning not in inside and "There is no sign-in" in inside
              and "https://sales.example.com" in inside,
              "says where the app answers, and that nobody is asked who they are")
        check(warning in notes(merged(serve, {"ingress": {"enabled": True}}))
              and warning in notes(merged(serve, {"service": {"type": "LoadBalancer"}})),
              "warns loudly when it is published without sign-in")
        signed = notes(host)
        check("sign-in" not in signed.lower() and "*.example.com, *.apps.example.org" in signed,
              "and not when there is sign-in")
        check("deploy/panels-dagpane-worker" in signed and "claim panels-dagpane-snapshots" in signed,
              "names the worker and the volume it writes")
        worker = values_of("worker")
        roles = notes(worker)
        check("panels-dagpane-worker: s3:GetObject, s3:PutObject and s3:DeleteObject on "
              "acme-dagpane/prod/*" in roles
              and "panels-dagpane: s3:GetObject on acme-dagpane/prod/*, s3:ListBucket on "
              "acme-dagpane\n" in roles and "One prefix for each environment" in roles,
              "says what each account needs on the bucket, and that environments do not share it")
        shared = {"worker": {"serviceAccount": {"create": False, "annotations": None}}}
        check("share the ServiceAccount panels-dagpane" in notes(merged(worker, shared)),
              "warns when the replicas could write it as well")
        check("create job --from=cronjob/panels-dagpane-worker" in notes(values_of("schedule")),
              "and says how to pull now, when there is a schedule")


def check_refusals():
    print("\nrefusals")
    serve, worker, host = values_of("serve"), values_of("worker"), values_of("host")
    app = serve["manifests"]["sales.toml"]
    rwo = {"persistence": {"enabled": True, "accessMode": "ReadWriteOnce"}}

    def at(address=None, key=None):
        value = ({"value": address} if address else
                 {"valueFrom": {"configMapKeyRef": {"name": "store", "key": key}}})
        return {"name": "AWS_ENDPOINT_URL_S3", **value}

    refused = [
        ({}, "there is no app to run"),
        (merged(serve, {"manifests": {"b.toml": app}}), "mode serve runs one app and manifests has 2"),
        (merged(serve, {"existingConfigMap": "mine"}), "existingConfigMap replaces manifests"),
        ({"origins": serve["origins"], "existingConfigMap": "m", "manifest": "app"},
         "manifest names the key"),
        (merged(host, {"manifests": {"Sales_EU.toml": app}}), "would be skipped"),
        (merged(serve, {"files": {"a/b.csv": "x"}}), "A ConfigMap has no directories"),
        (merged(serve, {"files": {"b.toml": app}}), "belongs in manifests"),
        (merged(serve, {"origins": []}), "mode serve needs origins"),
        (merged(serve, {"origins": ["https://sales.example.com/"]}), "is not what a browser sends"),
        (merged(serve, {"origins": ["sales.example.com"]}), "is not what a browser sends"),
        (merged(serve, {"domains": ["example.com"]}), "domains is for mode host"),
        (merged(host, {"domains": []}), "mode host needs domains"),
        (merged(host, {"domains": ["https://example.com"]}), "is not a domain"),
        (merged(host, {"origins": ["https://a.example.com"]}), "origins is for mode serve"),
        (merged(serve, {"auth": {"issuer": "https://i"}}), "auth is set without a key set"),
        (merged(serve, {"auth": {"anyApp": True}}), "auth is set without a key set"),
        (merged(host, {"auth": {"issuer": ""}}), "needs auth.issuer and auth.audience too"),
        (merged(host, {"auth": {"audience": ""}}), "needs auth.issuer and auth.audience too"),
        (merged(host, {"auth": {"appsClaim": ""}}), "exactly one of auth.appsClaim"),
        (merged(host, {"auth": {"anyApp": True}}), "exactly one of auth.appsClaim"),
        (merged(host, {"auth": {"clientId": ""}}), "needs all three of auth.authorizeUrl"),
        (merged(host, {"auth": {"existingConfigMap": "keys"}}), "both give the key set"),
        (merged(host, {"auth": {"jwks": "https://id.example.com/jwks"}}), "JWKS document itself"),
        (merged(host, {"auth": {"authorizeUrl": "", "tokenUrl": "", "clientId": "",
                                "scope": "openid"}}), "do not configure one"),
        (merged(serve, {"worker": {"enabled": True}}), "worker.enabled needs somewhere to publish"),
        (merged(worker, {"snapshots": rwo}), "are two places for the snapshots"),
        (merged(worker, {"snapshots": {"store": "", **rwo}}), "attached to one node at a time"),
        (merged(worker, {"snapshots": {"store": "", **rwo}}), "and 4 pods mount the volume"),
        (merged(serve, {"snapshots": {"persistence": {"enabled": True}}}),
         "an empty volume that nothing writes to"),
        (merged(serve, {"snapshots": {"store": "/data"}}), "snapshots.store is a bucket"),
        (merged(serve, {"snapshots": {"store": "https://example.com/data"}}),
         "snapshots.store is a bucket"),
        (merged(host, {"budgetMb": 1024}), "the budget is source rows alone"),
        (merged(host, {"resources": {"limits": {"memory": "512Mi"}}}),
         "budgetMb is 600 and resources.limits.memory is 512Mi"),
        (merged(serve, {"extraArgs": ["--drain-seconds", "60"]}), "from drainSeconds"),
        (merged(serve, {"extraArgs": ["--admin-port=1"]}), "the chart writes --admin-port itself"),
        (merged(worker, {"worker": {"extraArgs": ["--snapshots", "x"]}}),
         "worker.extraArgs: the chart writes --snapshots itself"),
        (merged(worker, {"worker": {"extraArgs": ["--once"]}}),
         "worker.extraArgs: the chart writes --once itself, from worker.schedule"),
        (merged(worker, {"worker": {"extraArgs": ["--drain-seconds=9"]}}), "from worker.drainSeconds"),
        (merged(serve, {"extraArgs": ["--snapshots-wait-seconds", "9"]}), "from snapshots.waitSeconds"),
        (merged(serve, {"worker": {"schedule": "@daily"}}), "there is no worker: set worker.enabled"),
        (merged(worker, {"worker": {"schedule": "@daily"}}), "and worker.replicas is 2"),
        (merged(worker, {"worker": {"schedule": "every day"}}), "worker.schedule: Does not match"),
        (merged(worker, {"env": [{"name": "AWS_REGION", "value": "x"}], "snapshots": {"env": []}}),
         "env has AWS_REGION, and with a snapshot store env goes to the worker alone"),
        (merged(worker, {"env": [{"name": "AWS_ENDPOINT_URL", "value": "https://s3.example.com"}]}),
         "env has AWS_ENDPOINT_URL,"),
        (merged(worker, {"env": [{"name": "AWS_REGION", "value": "us-east-1"}]}),
         "env has AWS_REGION, and it is not what snapshots.env gives the replicas"),
        (merged(worker, {"env": [{"name": "AWS_REGION", "value": ""}]}),
         "env has AWS_REGION, and it is not what snapshots.env gives the replicas"),
        # One name each, and the worker would take its own: AWS_REGION before AWS_DEFAULT_REGION.
        (merged(worker, {"snapshots": {"env": [{"name": "AWS_DEFAULT_REGION", "value": "eu-west-1"}]},
                         "env": [{"name": "AWS_REGION", "value": "us-east-1"}]}),
         "env has AWS_REGION, and it is not what snapshots.env gives the replicas"),
        (merged(worker, {"snapshots": {"env": [at("https://a.example.com")]},
                         "env": [at("https://b.example.com")]}),
         "env has AWS_ENDPOINT_URL_S3, and it is not what snapshots.env gives the replicas"),
        (merged(worker, {"snapshots": {"env": [at(key="a")]}, "env": [at(key="b")]}),
         "env has AWS_ENDPOINT_URL_S3, and the chart cannot see whether it is what snapshots.env"),
        # A blank is something to say: Kubernetes takes it over what the same name has in envFrom.
        (merged(worker, {"snapshots": {"envFrom": [{"secretRef": {"name": "store"}}]},
                         "env": [{"name": "AWS_ENDPOINT_URL_S3", "value": ""}]}),
         "env has AWS_ENDPOINT_URL_S3, and with a snapshot store env goes to the worker alone"),
        (merged(worker, {"snapshots": {"envFrom": [{"secretRef": {"name": "store"}}],
                                       "env": [{"name": "AWS_ENDPOINT_URL",
                                                "value": "https://a.example.com"}]},
                         "env": [{"name": "AWS_ENDPOINT_URL_S3", "value": ""}]}),
         "env has AWS_ENDPOINT_URL_S3, and it is not what snapshots.env gives the replicas"),
        # Whoever reads a key that is not there, or has nothing in it, goes on to the next name.
        (merged(worker, {"snapshots": {"env": [at(key="a"), {"name": "AWS_ENDPOINT_URL",
                                                             "value": "https://a.example.com"}]},
                         "env": [{"name": "AWS_ENDPOINT_URL", "value": "https://b.example.com"}]}),
         "env has AWS_ENDPOINT_URL, and the chart cannot see whether it is what snapshots.env"),
        (merged(worker, {"worker": {"enabled": False}}), "with a snapshot store and no worker"),
        (merged(serve, {"snapshots": {"env": [{"name": "AWS_REGION", "value": "x"}]}}),
         "are what a snapshot store needs, and there is none"),
        (merged(host, {"autoscaling": {"minReplicas": 9}}), "minReplicas is 9 and maxReplicas is 5"),
        (merged(host, {"resources": {"requests": {"cpu": None}}}), "the autoscaler never acts"),
        (merged(serve, {"serviceAccount": {"create": False, "annotations": {"a": "b"}}}),
         "set serviceAccount.create"),
        (merged(serve, {"worker": {"serviceAccount": {"create": False, "annotations": {"a": "b"}}}}),
         "set worker.serviceAccount.create"),
        (merged(serve, {"runAsUser": 0}), "runAsUser: Must be greater than or equal to 1"),
        (merged(host, {"metrics": {"serviceMonitor": {"enabled": False}}}),
         "metrics.prometheusRule needs metrics.serviceMonitor"),
        (merged(host, {"networkPolicy": {"adminFrom": []}}), "name Prometheus in"),
        (merged(serve, {"ingress": {"enabled": True, "hosts": ["other.example.com"]}}),
         "not the host of any of origins"),
        (merged(host, {"ingress": {"hosts": ["a.b.example.com"]}}), "not one label under any"),
        # The schema's: a misspelled key, a value of the wrong kind, a drain the probe outlasts.
        (merged(serve, {"replica": 3}), "Additional property replica is not allowed"),
        (merged(serve, {"mode": "run"}), "mode must be one of the following"),
        (merged(serve, {"drainSeconds": 2}), "drainSeconds: Must be greater than or equal to 5"),
        (merged(serve, {"image": {"digest": "abc"}}), "image.digest: Does not match pattern"),
    ]
    for values, sentence in refused:
        ok, said = helm(values)
        if not check(not ok and sentence in " ".join(said.split()), sentence):
            print("        " + (said.strip()[:600] if not ok else "it rendered"))


def check_against_binary(sets, dagpane):
    """The rendered arguments and manifests, against the program that will be given them."""
    print(f"\nagainst {dagpane}")
    for name, r in sets.items():
        config = r.one("ConfigMap")["data"]
        with tempfile.TemporaryDirectory() as tmp:
            for file, text in config.items():
                pathlib.Path(tmp, file).write_text(text)
            for file in (f for f in config if f.endswith(".toml")):
                run = subprocess.run([dagpane, "check", str(pathlib.Path(tmp, file))],
                                     capture_output=True, text=True, check=False)
                said = (run.stdout + run.stderr).strip()
                # A bucket is not read here, and the binary of a check may be built without it:
                # either way the manifest was taken and only its data was not there.
                away = "s3://acme-lake" in said and "parse error" not in said
                if not check(run.returncode == 0 or away, f"{name}: it accepts {file}"):
                    print(f"        {said}")
        for _, pod in r.pods():
            args = container(pod)["args"]
            run = subprocess.run([dagpane, args[0], "--help"], capture_output=True, text=True,
                                 check=False)
            if not check(run.returncode == 0, f"{name}: it has a `{args[0]}` command"):
                continue
            taken = set(re.findall(r"--[a-z][-a-z]*", run.stdout))
            given = {a for a in args if a.startswith("--")}
            check(given <= taken, f"{name}: {args[0]} takes every flag it is given"
                  + (f", and not {', '.join(sorted(given - taken))}" if given - taken else ""))


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--dagpane", required=True, help="the binary of this tree")
    parser.add_argument("--out", required=True, help="where to leave the rendered sets")
    args = parser.parse_args()

    sets = {"serve": check_serve(), "worker": check_worker(), "schedule": check_schedule(),
            "host": check_host()}
    for name, r in sets.items():
        pathlib.Path(args.out, f"{name}.yaml").write_text(r.text)
    check_variants()
    check_notes()
    check_refusals()
    check_against_binary(sets, args.dagpane)
    if FAILURES:
        print(f"\n{len(FAILURES)} failed:")
        for what in FAILURES:
            print(f"::error::chart: {what}")
        return 1
    print("\nchart: every check passed")
    return 0


if __name__ == "__main__":
    sys.exit(main())
