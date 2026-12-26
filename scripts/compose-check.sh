#!/usr/bin/env bash
# deploy/compose: that the file is right, and, given an image, that it runs.
#
#   bash scripts/compose-check.sh                 # the files alone
#   bash scripts/compose-check.sh dagpane:ci      # and bring it up on this image, then down
#
# The second is the whole path a row takes: the feed writes it, the worker pulls and publishes
# it, and the page reads what was published. It uses a project name of its own, so a deployment
# of yours on this machine is not touched, but needs the ports the file publishes free.
#
# Needs docker with the compose plugin, python3 with PyYAML, and curl.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."
image="${1:-}"
file=deploy/compose/compose.yaml

echo "── the files"
DAGPANE_IMAGE='' docker compose -f "$file" --profile monitoring config --quiet
version="$(sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml)"
python3 - "$file" "$version" <<'PY'
import sys, yaml
path, version = sys.argv[1:]
services = yaml.safe_load(open(path))["services"]
bad = []
# The credentials of the sources are for the worker. The page is what other people reach.
if services["serve"].get("environment") or services["serve"].get("env_file"):
    bad.append("serve has an environment, and whatever the sources need belongs to the worker")
grace = int(services["worker"]["stop_grace_period"].removesuffix("s"))
drain = services["worker"]["command"]
if grace < int(drain[drain.index("--drain-seconds") + 1]) + 10:
    bad.append("the worker's stop_grace_period cuts off its --drain-seconds")
want = "${DAGPANE_IMAGE:-docker.io/mancube/dagpane:%s}" % version
for name in ("serve", "worker"):
    if services[name]["image"] != want:
        bad.append(f"{name} runs {services[name]['image']}, and Cargo.toml's version makes it {want}")
for name, service in services.items():
    if not (service.get("read_only") and service.get("cap_drop") == ["ALL"]
            and service.get("security_opt") == ["no-new-privileges:true"] and service.get("mem_limit")):
        bad.append(f"{name} is not confined like the others: read_only, cap_drop, security_opt, mem_limit")
    for port in service.get("ports", []):
        if not port.startswith(("127.0.0.1:", "${DAGPANE_BIND:-127.0.0.1}:")):
            bad.append(f"{name} publishes {port}, on more than this machine")
# A second worker is `--scale worker=2`. Scraped by the service's one name it is not seen, and an
# alert says that nobody holds the sources it holds.
scraped = yaml.safe_load(open("deploy/compose/monitoring/prometheus.yml"))["scrape_configs"]
found = {name for job in scraped for sd in job.get("dns_sd_configs", []) for name in sd["names"]}
if not {"serve", "worker"} <= found:
    bad.append("monitoring/prometheus.yml does not look up every container of serve and worker")
for text in bad:
    print(f"::error file={path}::{text}")
sys.exit(1 if bad else 0)
PY
# What README.md has people do first: put their own app in, and delete the demo's feed.
python3 - "$file" <<'PY' | docker compose --project-directory deploy/compose -f - config --quiet
import sys, yaml
file = yaml.safe_load(open(sys.argv[1]))
del file["services"]["feed"]
yaml.safe_dump(file, sys.stdout)
PY
[ -n "$image" ] || { echo "compose: ok (the files; give an image to run it)"; exit 0; }

echo "── running on $image"
export DAGPANE_IMAGE="$image"
compose() { docker compose -p dagpane-check -f "$file" "$@"; }
viewer=""
cleanup() {
  rc=$?
  [ -z "$viewer" ] || kill "$viewer" 2>/dev/null || true
  [ "$rc" = 0 ] || compose logs --no-color --tail 60 || true
  compose down --volumes --timeout 5 >/dev/null 2>&1 || true
}
trap cleanup EXIT
compose up -d

# Somebody looking, because a page nobody has open is not refreshed. It answers no ping, so the
# server lets it go after a minute, and it comes back.
viewer() {
  while :; do
    curl -s -o /dev/null --max-time 45 -H 'Connection: Upgrade' -H 'Upgrade: websocket' \
      -H 'Sec-WebSocket-Version: 13' -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' \
      -H 'Origin: http://localhost:8787' http://127.0.0.1:8787/ws || true
    sleep 1
  done
}

# The value of the first series that starts like this, on an admin port. Nothing yet is 0.
metric() {
  curl -s --max-time 3 "http://127.0.0.1:$1/metrics" |
    awk -v name="$2" 'index($0, name) == 1 { print int($NF); found = 1; exit } END { if (!found) print 0 }'
}
until_true() { # <seconds> <what is waited for> <command…>
  local left="$1" what="$2"; shift 2
  while ! "$@"; do
    left=$((left - 1))
    [ "$left" -gt 0 ] || { echo "::error::$what: not in time" >&2; return 1; }
    sleep 1
  done
  echo "$what"
}
ready() { [ "$(curl -s -o /dev/null -w '%{http_code}' --max-time 3 "http://127.0.0.1:$1/readyz")" = 200 ]; }
published() { [ "$(metric 9788 'dagpane_worker_published_total{')" -ge 1 ]; }
rows() { [ "$(metric 9787 'dagpane_source_rows{')" -ge "$1" ]; }

# Ready is every source published, which takes a volume that the image's user can write.
until_true 60 "the worker is ready" ready 9788
until_true 60 "the worker has published the feed" published
until_true 60 "the page is ready" ready 9787
viewer & viewer=$!
until_true 60 "the page has its rows" rows 200
had="$(metric 9787 'dagpane_source_rows{')"
until_true 60 "and more of them as the feed grows" rows $((had + 3))
code="$(curl -s -o /dev/null -w '%{http_code}' --max-time 3 http://127.0.0.1:8787/)"
[ "$code" = 200 ] || { echo "::error::the page answered $code" >&2; exit 1; }
echo "compose: ok"
