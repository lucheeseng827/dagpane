#!/usr/bin/env bash
# monitoring/: the alert rules, their tests and the Grafana dashboard.
#
#   bash scripts/monitoring-check.sh          # check them
#   bash scripts/monitoring-check.sh sync     # copy them into the Helm chart, after an edit
#
# Helm can read only files inside a chart, so the chart carries a copy. The check fails when the
# copy differs, and `sync` is the way to change it.
#
# Needs promtool (scripts/deploy-tools.sh installs one) and python3 with PyYAML. A missing tool
# fails the check: one that skips what it cannot run is green on the machine that needed it.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
chart=deploy/helm/dagpane/files/monitoring

# Where each file lives, and where the chart keeps its copy.
bundle() {
  for rules in monitoring/prometheus/*.yml; do
    case "$rules" in *.test.yml) continue ;; esac
    echo "$rules $chart/$(basename "$rules")"
  done
  for dashboard in monitoring/grafana/dashboards/*.json; do
    echo "$dashboard $chart/dashboards/$(basename "$dashboard")"
  done
}

case "${1:-check}" in
  sync)
    rm -rf "$chart"
    while read -r from to; do
      mkdir -p "$(dirname "$to")"
      cp "$from" "$to"
    done < <(bundle)
    echo "copied monitoring/ into $chart"
    exit 0
    ;;
  check) ;;
  *) echo "usage: bash scripts/monitoring-check.sh [check|sync]" >&2; exit 2 ;;
esac

command -v promtool >/dev/null || {
  echo "::error::monitoring-check needs promtool on PATH: bash scripts/deploy-tools.sh <directory>" >&2
  exit 1
}
python3 -c 'import yaml' || { echo "::error::monitoring-check needs python3 with PyYAML" >&2; exit 1; }
fail=0

echo "── the chart's copy"
if ! diff -r <(bundle | cut -d' ' -f2 | sort) <(find "$chart" -type f | sort); then
  echo "::error::$chart does not hold the files of monitoring/: bash scripts/monitoring-check.sh sync" >&2
  fail=1
fi
while read -r from to; do
  if [ -f "$to" ] && ! diff -u "$from" "$to"; then
    echo "::error::$to is not $from: bash scripts/monitoring-check.sh sync" >&2
    fail=1
  fi
done < <(bundle)

scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT

echo "── the rules, the dashboard, and the names in both"
python3 scripts/monitoring_check.py "$scratch/panels.yml" || fail=1

echo "── promtool"
for rules in monitoring/prometheus/*.yml; do
  case "$rules" in *.test.yml) continue ;; esac
  promtool check rules "$rules" || fail=1
done
promtool test rules monitoring/prometheus/alerts.test.yml || fail=1
# Every query of every panel, as recording rules, because promtool reads those.
if [ -s "$scratch/panels.yml" ]; then
  promtool check rules "$scratch/panels.yml" || fail=1
fi

if [ "$fail" != 0 ]; then
  echo "::error::monitoring/ failed its checks: see above" >&2
  exit 1
fi
echo "monitoring: ok"
