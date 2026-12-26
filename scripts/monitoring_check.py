#!/usr/bin/env python3
"""What promtool cannot see in monitoring/. Called by scripts/monitoring-check.sh.

    python3 scripts/monitoring_check.py <file to write the panels' queries to>

- Every metric a rule, a rule's test or a panel names exists in crates/serve/src. A renamed metric
  otherwise leaves an alert that can never fire and a panel that is empty for ever, and both look
  like good news. Those of kube-state-metrics are not ours to look up, and are listed here.
- What is said of a source or of a job is said of one deployment's: two may each have an `orders`.
- Every alert has a severity, a summary and a description, and a test in which it fires.
- The dashboard loads into any Grafana: its data source is a variable, and no two panels overlap.
"""

import json
import pathlib
import re
import sys

import yaml

ROOT = pathlib.Path(__file__).resolve().parent.parent
RULES = sorted(p for p in (ROOT / "monitoring/prometheus").glob("*.yml")
               if not p.name.endswith(".test.yml"))
TESTS = ROOT / "monitoring/prometheus/alerts.test.yml"
DASHBOARDS = sorted((ROOT / "monitoring/grafana/dashboards").glob("*.json"))
SERVE = ROOT / "crates/serve/src"
# The four process_* metrics are named as Prometheus client libraries name them, and dagpane
# writes them itself, so they are looked for in the same place.
METRIC = re.compile(r"\b((?:dagpane|process|kube)_[a-z0-9_]+)\b")
KUBE_STATE_METRICS = {"kube_cronjob_info", "kube_cronjob_status_last_schedule_time",
                      "kube_cronjob_status_last_successful_time"}
GRID = 24

problems = []


def problem(text):
    problems.append(text)
    print(f"::error::{text}")


def exported():
    """The names a query may read: whole string literals in the code, tests left out, since a test
    may name a metric nobody writes. A histogram is written under one name and read under three,
    and no series has the one: a query for it, or for the `_count` of a gauge, reads nothing."""
    if not (SERVE / "metrics.rs").is_file():
        sys.exit("::error::crates/serve/src/metrics.rs is not there, so no metric name can be checked")
    names, histograms = set(), set()
    for path in sorted(SERVE.rglob("*.rs")):
        code = path.read_text().split("#[cfg(test)]\nmod ")[0]
        names.update(re.findall(f'"{METRIC.pattern}"', code))
        histograms.update(re.findall(rf'\.histogram\(\s*"{METRIC.pattern}"', code))
    if not histograms:
        problem("no histogram was found in crates/serve/src, which has some: exported() looks for "
                "the wrong thing")
    return names - histograms | {name + part for name in histograms
                                 for part in ("_bucket", "_sum", "_count")}


def check_names(where, queries, known):
    names = {name for query in queries for name in METRIC.findall(query)}
    for name in sorted(names):
        if name not in known:
            by = ("is not one of kube-state-metrics' that this check knows" if name.startswith("kube_")
                  else "nothing in crates/serve/src writes")
            problem(f"{where} names {name}, which {by}")
    return names


def check_deployments(where, queries):
    """A `by` that names a source, an app or a job drops every label it does not name, so without
    the namespace and the job it reads two deployments as one."""
    for query in queries:
        for by in re.findall(r"\bby\s*\(([^)]*)\)", query):
            by = set(re.findall(r"\w+", by))
            if by & {"app", "source", "job"} and not {"namespace", "job"} <= by:
                problem(f"{where}: by ({', '.join(sorted(by))}) adds up deployments that have the "
                        f"same names: keep namespace and job")


def check_rules(known):
    names, groups = set(), set()
    for path in RULES:
        where, before, queries = path.name, len(names), []
        for group in yaml.safe_load(path.read_text())["groups"]:
            # The chart puts the files into one object, which may name a group once.
            if group["name"] in groups:
                problem(f"{where}: another file has a group named {group['name']}")
            groups.add(group["name"])
            for rule in group["rules"]:
                name = rule.get("alert")
                if not name:
                    problem(f"{where}: group {group['name']} has a rule that is not an alert")
                    continue
                if name in names:
                    problem(f"{where}: {name} is there twice")
                names.add(name)
                queries.append(rule["expr"])
                if rule.get("labels", {}).get("severity") not in ("info", "warning", "critical"):
                    problem(f"{where}: {name} needs a severity: info, warning or critical")
                for key in ("summary", "description"):
                    if not rule.get("annotations", {}).get(key, "").strip():
                        problem(f"{where}: {name} needs a {key}")
        if len(names) == before:
            problem(f"{where} has no alerts")
        check_deployments(where, queries)
        used = check_names(where, queries, known)
        print(f"{where}: {len(names) - before} alerts over {len(used)} metrics")
    return names


def check_tests(alerts, known):
    fires, series = set(), []
    tests = yaml.safe_load(TESTS.read_text())
    if sorted(tests["rule_files"]) != [p.name for p in RULES]:
        problem(f"alerts.test.yml loads {tests['rule_files']}, not every file of rules beside it")
    for case in tests["tests"]:
        series += [s["series"] for s in case.get("input_series", [])]
        for want in case.get("alert_rule_test", []):
            if want["alertname"] not in alerts:
                problem(f"alerts.test.yml tests {want['alertname']}, which is not an alert")
            if want.get("exp_alerts"):
                fires.add(want["alertname"])
    check_names("alerts.test.yml", series, known)
    for name in sorted(alerts - fires):
        problem(f"alerts.test.yml never makes {name} fire")
    print(f"alerts.test.yml: {len(fires)} alerts shown firing")


def check_dashboard(path, known):
    board = json.loads(path.read_text())
    where = path.name
    if board.get("uid") != path.stem:
        problem(f"{where}: uid is {board.get('uid')!r}, and links are made from the file's name")
    if board.get("id") is not None:
        problem(f"{where}: id belongs to the Grafana it was exported from: remove it")
    if board.get("schemaVersion") != 39:
        problem(f"{where}: schemaVersion is {board.get('schemaVersion')}, not 39")
    variables = {v["name"]: v for v in board["templating"]["list"]}
    if variables.get("datasource", {}).get("type") != "datasource":
        problem(f"{where}: there is no `datasource` variable to pick a Prometheus with")

    rows, ids, taken, queries = [], set(), {}, []
    for panel in board["panels"]:
        title = f"{where}: panel {panel['id']} ({panel.get('title')})"
        if panel["id"] in ids:
            problem(f"{title}: the id is used twice")
        ids.add(panel["id"])
        at = panel["gridPos"]
        if at["x"] + at["w"] > GRID:
            problem(f"{title}: wider than the grid")
        for cell in ((x, y) for x in range(at["x"], at["x"] + at["w"])
                     for y in range(at["y"], at["y"] + at["h"])):
            if cell in taken:
                problem(f"{title}: overlaps panel {taken[cell]}")
                break
            taken[cell] = panel["id"]
        if panel["type"] == "row":
            rows.append(panel["title"])
            continue
        if not panel.get("description"):
            problem(f"{title}: has no description")
        if not panel.get("targets"):
            problem(f"{title}: asks nothing")
        check_deployments(title, [target["expr"] for target in panel.get("targets", [])])
        for target in panel.get("targets", []):
            for source in (panel.get("datasource"), target.get("datasource")):
                if source != {"type": "prometheus", "uid": "${datasource}"}:
                    problem(f"{title}: reads {source}, not the data source that was picked")
            for name in re.findall(r"\$\{?([a-z_]+)", target["expr"]):
                if name not in variables and not name.startswith("__"):
                    problem(f"{title}: uses ${name}, which is not a variable")
            queries.append((panel["id"], target["refId"], target["expr"]))
    for variable in board["templating"]["list"]:
        if variable["type"] == "query":
            queries.append((0, "V", variable["query"]["query"]))
    used = check_names(where, [q for _, _, q in queries], known)
    print(f"{where}: {len(ids) - len(rows)} panels in {len(rows)} rows, over {len(used)} metrics")
    return [
        {"record": f"panel:{path.stem}:{panel}_{ref}",
         "expr": expr.replace("$__rate_interval", "5m")}
        for panel, ref, expr in queries if ref != "V"
    ]


def main():
    known = exported() | KUBE_STATE_METRICS
    check_tests(check_rules(known), known)
    if not DASHBOARDS:
        problem("there is no dashboard in monitoring/grafana/dashboards")
    rules = [rule for path in DASHBOARDS for rule in check_dashboard(path, known)]
    out = pathlib.Path(sys.argv[1])
    out.write_text(yaml.safe_dump({"groups": [{"name": "panels", "rules": rules}]}))
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
