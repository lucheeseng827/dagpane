#!/usr/bin/env bash
# Install helm, promtool and kubeconform into a directory, each at one version and checked
# against the SHA-256 its project publishes. What scripts/helm-chart-check.sh and
# scripts/monitoring-check.sh need on a machine that has none of them.
#
#   bash scripts/deploy-tools.sh "$HOME/.local/bin"
#
# For the machine it runs on: Linux on x86-64 or on arm64, which is also what a Linux VM on an
# Apple Silicon Mac is. Anywhere else, install the three by hand: the checks use whatever is on
# PATH.
set -euo pipefail

DIR="${1:-}"
[ -n "$DIR" ] || { echo "usage: bash scripts/deploy-tools.sh <directory>" >&2; exit 2; }

# A checksum is one archive's, so each version has one for each architecture: move them together.
HELM_VERSION=3.16.4
PROMETHEUS_VERSION=3.0.1
KUBECONFORM_VERSION=0.6.7
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64)
    ARCH=amd64
    HELM_SHA256=fc307327959aa38ed8f9f7e66d45492bb022a66c3e5da6063958254b9767d179
    PROMETHEUS_SHA256=43f6f228ef59e0c2f6994e489c5c76c6671553eaa99ded0aea1cd31366222916
    KUBECONFORM_SHA256=95f14e87aa28c09d5941f11bd024c1d02fdc0303ccaa23f61cef67bc92619d73
    ;;
  Linux-aarch64)
    ARCH=arm64
    HELM_SHA256=d3f8f15b3d9ec8c8678fbf3280c3e5902efabe5912e2f9fcf29107efbc8ead69
    PROMETHEUS_SHA256=58e8d4f3ab633528fa784740409c529f4a434f8a0e3cf4d2f56e75ce2db69aa8
    KUBECONFORM_SHA256=dc82f79bb03c5479b1ae5fd4af221e4b5a3111f62bf01a2795d9c5c20fa96644
    ;;
  *)
    echo "deploy-tools: there are builds here for linux/amd64 and linux/arm64, and this is $(uname -s)/$(uname -m)" >&2
    exit 1
    ;;
esac

mkdir -p "$DIR"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# <url> <sha256> <path of the program inside the archive>
install_from() {
  curl -fsSL --retry 3 -o "$tmp/archive.tar.gz" "$1"
  echo "$2  $tmp/archive.tar.gz" | sha256sum -c - >/dev/null || {
    echo "::error::the checksum of $1 is not the one written here" >&2
    exit 1
  }
  tar -xzf "$tmp/archive.tar.gz" -C "$tmp" "$3"
  install -m 0755 "$tmp/$3" "$DIR/$(basename "$3")"
}

install_from "https://get.helm.sh/helm-v${HELM_VERSION}-linux-${ARCH}.tar.gz" \
  "$HELM_SHA256" "linux-${ARCH}/helm"
install_from "https://github.com/prometheus/prometheus/releases/download/v${PROMETHEUS_VERSION}/prometheus-${PROMETHEUS_VERSION}.linux-${ARCH}.tar.gz" \
  "$PROMETHEUS_SHA256" "prometheus-${PROMETHEUS_VERSION}.linux-${ARCH}/promtool"
install_from "https://github.com/yannh/kubeconform/releases/download/v${KUBECONFORM_VERSION}/kubeconform-linux-${ARCH}.tar.gz" \
  "$KUBECONFORM_SHA256" kubeconform

"$DIR/helm" version --short
"$DIR/promtool" --version | head -1
"$DIR/kubeconform" -v
