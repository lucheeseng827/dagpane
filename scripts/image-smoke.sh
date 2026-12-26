#!/usr/bin/env bash
# Run a dagpane image the way somebody would, and fail if it is not what it says it is.
#
#   bash scripts/image-smoke.sh dagpane:ci                        # the image the Dockerfile builds
#   VERSION=0.5.0 bash scripts/image-smoke.sh NAME@sha256:…       # and it must report this version
#   NO_CLIENT=1 bash scripts/image-smoke.sh dagpane:offline       # built with --build-arg FEATURES=
#
# One script with two callers: .github/workflows/ci.yml runs it on every push, on both architectures, and
# .github/workflows/docker.yml on the exact image it is about to put a tag on. They were two copies of the
# same steps under a comment asking people to keep them identical.
#
# Needs docker and curl, and ports 8787 and 9787 free. Run from anywhere.
set -euo pipefail

REF="${1:-}"
[ -n "$REF" ] || { echo "usage: bash scripts/image-smoke.sh <image>" >&2; exit 2; }
VERSION="${VERSION:-}"
NO_CLIENT="${NO_CLIENT:-}"
cd "$(dirname "${BASH_SOURCE[0]}")/.."

name="dagpane-smoke-$$"
apps="$(mktemp -d)"
cleanup() {
  rc=$?
  if [ "$rc" != 0 ] && docker inspect "$name" >/dev/null 2>&1; then docker logs "$name" 2>&1; fi
  docker rm -f "$name" >/dev/null 2>&1 || true
  rm -rf "$apps"
}
trap cleanup EXIT
fail() { echo "::error::$*"; exit 1; }

# ── the image is the binary, and the binary works ───────────────────────────────────────
#
# The image is `scratch` and one static binary: no shell, and no examples inside it. The app
# is therefore mounted, which is also how anybody would really run this.
said="$(docker run --rm "$REF" --version)"
echo "$said"
if [ -n "$VERSION" ] && [ "$said" != "dagpane $VERSION" ]; then
  fail "$REF says '$said', not 'dagpane $VERSION'"
fi
docker run --rm -v "$PWD/examples:/app:ro" "$REF" check /app/sales.toml

# With no arguments it says what it can do and succeeds, as it always has.
said="$(docker run --rm "$REF")" || fail "$REF exits with an error when it is given no arguments"
case "$said" in *"Usage: dagpane <COMMAND>"*) ;; *) fail "$REF alone does not print its help: $said" ;; esac

# Not root, by a number, or Kubernetes refuses `runAsNonRoot` for it.
user="$(docker image inspect --format '{{.Config.User}}' "$REF")"
[ "$user" = 65532:65532 ] || fail "$REF runs as '$user', not 65532:65532"

# And that user owns the directory a snapshot store is mounted on: a new named volume takes its
# owner from here, and one that belongs to root is a worker whose first write fails.
docker create --name "$name" "$REF" >/dev/null
owner="$(docker export "$name" | tar -tvn var/lib/dagpane/snapshots | awk 'NR == 1 { print $2 }')"
docker rm "$name" >/dev/null
[ "$owner" = 65532/65532 ] || fail "$REF: /var/lib/dagpane/snapshots belongs to '$owner'"

# ── the sources that reach over the network are in it, or are not ───────────────────────
#
# Asked of a port nothing listens on, so nothing leaves the container and the answer is only
# ever about the build: "could not be reached" from a binary that holds the client, and
# "compiled without" from one that does not. Up to 0.4.1 the published image held none of the
# three, and nothing here said so.
for source in \
  'http|http = { url = "http://127.0.0.1:1/rows.csv" }' \
  'sql|sql = { dsn = "postgres://nobody@127.0.0.1:1/none", query = "select 1 as a" }' \
  'bucket|bucket = { uri = "s3://nothing-here/rows/", endpoint = "http://127.0.0.1:1" }'; do
  feature="${source%%|*}"
  cat > "$apps/$feature.toml" <<TOML
[app]
title = "Is $feature in this build?"
[[source]]
name = "rows"
${source#*|}
[[cell]]
name = "count"
from = "rows"
[[cell.step]]
count = true
[[pane]]
cell = "count"
metric = { label = "Rows" }
TOML
done
chmod -R a+rX "$apps"
for feature in http sql bucket; do
  if out="$(docker run --rm -v "$apps:/app:ro" "$REF" check "/app/$feature.toml" 2>&1)"; then
    fail "a $feature source on a port nothing listens on passed the check: $out"
  fi
  case "$out" in
    *"compiled without the \`$feature\` feature"*) linked=no ;;
    *"could not be reached"*) linked=yes ;;
    *) fail "unexpected answer about a $feature source: $out" ;;
  esac
  want=yes; [ -z "$NO_CLIENT" ] || want=no
  echo "the $feature source is compiled in: $linked"
  [ "$linked" = "$want" ] || fail "expected the $feature source to be compiled in: $want. It is: $linked"
done

# ── a browser can open the socket ───────────────────────────────────────────────────────
#
# A browser-shaped upgrade, which `--version` and `check` never were. The documented `docker
# run` served a page whose socket refused every browser (the bound address was the only
# origin, and a browser never names 0.0.0.0), and nothing caught it, because the image was
# only ever asked those two questions.
#
# With the root file system read-only and no capabilities, which is how the Helm chart and
# the compose file run it.
docker run -d --name "$name" -p 8787:8787 -p 9787:9787 \
  --read-only --cap-drop ALL --security-opt no-new-privileges \
  -v "$PWD/examples:/app:ro" "$REF" \
  serve /app/sales.toml --origin http://localhost:8787 --drain-seconds 1

ready=""
for _ in $(seq 100); do
  code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 2 \
    http://127.0.0.1:9787/readyz || true)
  if [ "$code" = 200 ]; then ready=1; break; fi
  sleep 0.2
done
[ -n "$ready" ] || fail "/readyz never answered 200"

# --max-time because a successful upgrade holds the socket open: curl may then exit 28 having
# already printed 101, so the status is read and the exit code is not.
upgrade() {
  curl -s -o /dev/null -w '%{http_code}' --max-time 3 \
    -H 'Connection: Upgrade' -H 'Upgrade: websocket' \
    -H 'Sec-WebSocket-Version: 13' -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' \
    -H "Origin: $1" http://127.0.0.1:8787/ws || true
}
expect() {
  got=$(upgrade "$2")
  echo "Origin $2 -> $got"
  [ "$got" = "$1" ] || fail "Origin $2 got $got, expected $1"
}
expect 101 http://localhost:8787   # the origin it was given
expect 403 https://evil.example    # any other page
expect 403 http://0.0.0.0:8787     # the bind's own: --origin replaces it, not adds

# ── and it stops on the signal every supervisor sends ───────────────────────────────────
#
# The binary is PID 1 on scratch, where SIGTERM has no default action: unhandled, `docker
# stop` waits out its whole grace period and then SIGKILLs, which shows as exit code 137
# rather than 0. In milliseconds, and under the 5 s default drain, so a binary that ignored
# --drain-seconds fails here too rather than passing on a rounded-down second.
start=$(date +%s%N)
docker stop -t 10 "$name" >/dev/null
took=$(( ($(date +%s%N) - start) / 1000000 ))
code=$(docker inspect -f '{{.State.ExitCode}}' "$name")
echo "docker stop: ${took} ms, exit ${code}"
[ "$code" = 0 ] || fail "exit ${code} after docker stop: SIGTERM went unhandled"
[ "$took" -le 4000 ] || fail "docker stop took ${took} ms with a 1 s drain"
echo "$REF: ok"
