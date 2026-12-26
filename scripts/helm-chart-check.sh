#!/usr/bin/env bash
# The Helm chart, deploy/helm/dagpane, against this tree.
#
#   bash scripts/helm-chart-check.sh
#
# In order: the chart deploys this tree's version; `helm lint`; deploy/helm/dagpane/ci/
# check_render.py, which renders the chart, asserts what it is for, has every refusal refuse,
# and holds each argument and manifest it writes against this tree's `dagpane`; and every
# rendered object against the Kubernetes 1.31 schemas.
#
# Needs helm and kubeconform (scripts/deploy-tools.sh installs both), python3 with PyYAML, cargo,
# and the network for the schemas. A missing tool fails the check: one that skips what it cannot
# run is green on the machine that needed it.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
chart=deploy/helm/dagpane

# The Kubernetes this renders for, and where the schemas are. The Operator's kinds are not in the
# Kubernetes set, and their catalogue has no releases, so it is pinned to a commit.
KUBERNETES=1.31.0
CRDS=https://raw.githubusercontent.com/datreeio/CRDs-catalog/6e41066928e40c53fca051e347546547ec96bb43

for tool in helm kubeconform cargo; do
  command -v "$tool" >/dev/null || {
    echo "::error::helm-chart-check needs $tool on PATH (scripts/deploy-tools.sh installs helm and kubeconform)" >&2
    exit 1
  }
done
python3 -c 'import yaml' || { echo "::error::helm-chart-check needs python3 with PyYAML" >&2; exit 1; }

echo "── the version"
version="$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml)"
app="$(python3 -c 'import sys, yaml; print(yaml.safe_load(open(sys.argv[1]))["appVersion"])' "$chart/Chart.yaml")"
if [ -z "$version" ] || [ "$app" != "$version" ]; then
  echo "::error file=$chart/Chart.yaml::appVersion is '$app' and Cargo.toml says '$version': the chart would deploy another release than the one beside it" >&2
  exit 1
fi
echo "appVersion $app"

echo "── helm lint"
for values in "$chart"/ci/*.yaml; do
  helm lint --strict --quiet "$chart" -f "$values"
done

echo "── what it renders"
cargo build --locked -p dagpane-cli
target="$(cargo metadata --format-version 1 --no-deps --locked | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')"
rendered="$(mktemp -d)"
trap 'rm -rf "$rendered"' EXIT
python3 "$chart/ci/check_render.py" --dagpane "$target/debug/dagpane" --out "$rendered"

echo "── the Kubernetes $KUBERNETES schemas"
kubeconform -strict -summary -kubernetes-version "$KUBERNETES" \
  -schema-location default \
  -schema-location "$CRDS/{{.Group}}/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json" \
  "$rendered"/*.yaml
echo "helm chart: ok"
