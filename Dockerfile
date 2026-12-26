# dagpane — a static musl binary on `scratch`.
#
# The image is the binary and the app you give it. No shell, no package manager, no libc,
# no Python and no Node — which is most of the point: the front end is compiled into the
# executable as one HTML file, so there is no build step to reproduce inside the image and
# nothing for it to fetch at run time.
#
#   docker build -t dagpane .
#   docker run --rm -p 8787:8787 -v "$PWD/examples:/app" \
#     dagpane serve /app/sales.toml --origin http://localhost:8787
#
# `serve` binds every interface already, which is what a container needs. The `--origin` is
# not decoration: the WebSocket origin allowlist is otherwise derived from the address bound,
# so a wildcard bind allows an origin no browser sends and the page loads with dead controls.
#
# Note what it prints. There is **no authentication unless you ask for it**: on a wildcard
# bind `serve` warns that anyone who can reach the port can read every pane. Pass
# `--auth-jwks` and it verifies a bearer token itself, or put something that authenticates
# in front, before it is reachable by anyone you would not show the data to. See SECURITY.md.
#
# `docker stop` stops it. The binary is PID 1 here, where SIGTERM has no default action, so
# it handles the signal itself: it fails readiness, drains for `--drain-seconds` (5 by
# default), and exits 0. scripts/image-smoke.sh runs the image that way — a browser's
# upgrade, a stranger's refused, then a stop. .github/workflows/ci.yml runs it on every push, and
# .github/workflows/docker.yml on each platform's image before a tag names it.
#
# ── What is compiled in ───────────────────────────────────────────────────────────────
#
# The sources that reach over the network are ON here, and stay off in a plain `cargo
# build`. The two have different readers: a crate somebody links should not carry a client
# nobody asked for, and an image that can only read files mounted into it cannot be used
# where the data is in a bucket or a database. Compiled in is not switched on: a request goes
# out only for a source a manifest names. For an image that holds no client at all:
#
#   docker build --build-arg FEATURES= -t dagpane:offline .
#
# ── Architectures ─────────────────────────────────────────────────────────────────────
#
# linux/amd64 and linux/arm64, each built ON its own architecture (.github/workflows/docker.yml runs one
# builder of each), so nothing here is emulated or cross-compiled.

FROM rust:1.94-alpine AS build
# musl-dev has the headers and the start files the C in `ring` and `zstd-sys` is compiled
# against. binutils is for readelf, which is what actually answers the static question below;
# `strip` happens to come from the same package.
RUN apk add --no-cache musl-dev binutils
WORKDIR /src
# The network sources, as `cargo --features` takes them. Empty means none.
ARG FEATURES="http,sql,bucket"
# Set by BuildKit and podman. Declared in the stage that reads it, or it is empty here.
ARG TARGETARCH

# LICENSE and NOTICE are copied into the builder because the final stage copies them OUT of
# it. Staging only the sources built a binary and then failed on `COPY --from=build
# /src/LICENSE`, and nothing in CI built the image, so it would have shipped broken to the
# mirror — where the Dockerfile is the documented deployment path. `.github/workflows/ci.yml` now builds it.
COPY Cargo.toml Cargo.lock LICENSE NOTICE ./
COPY crates ./crates

# --locked: the lockfile is the build. It matters more here than in most projects, because
# this module's claims are counts and a count is only meaningful against a fixed dependency
# set — see the note in .gitignore.
#
# The target follows the platform being built, and a platform nobody has run this on is a
# failed build. The alternative is an image whose manifest says one architecture and whose
# binary is another: a container that cannot start, published as one that can. The
# pre-BuildKit builder sets no TARGETARCH and builds for the machine it runs on, so there the
# machine is asked.
#
# The binary is staged at one path, so the stages below never name an architecture.
RUN case "${TARGETARCH:-$(uname -m)}" in \
      amd64|x86_64)  T=x86_64-unknown-linux-musl ;; \
      arm64|aarch64) T=aarch64-unknown-linux-musl ;; \
      *) echo "ERROR: no dagpane image for '${TARGETARCH:-$(uname -m)}': linux/amd64 and linux/arm64 only" >&2; exit 1 ;; \
    esac \
 && cargo build --release --locked --target "$T" -p dagpane-cli ${FEATURES:+--features "$FEATURES"} \
 && mkdir -p /out/snapshots \
 && cp "target/$T/release/dagpane" /out/dagpane \
 && strip /out/dagpane

# Prove the static claim inside the builder, where a failure is a build failure rather than
# a runtime surprise on somebody else's machine.
#
# NOT `ldd`. This asked ldd for "not a dynamic executable" or "statically linked", which is
# glibc's wording, and the builder is Alpine. musl's ldd prints the loader path for a
# static binary and a dynamic one alike:
#
#     $ ldd ./static-binary
#             /lib/ld-musl-x86_64.so.1 (0x7d02d07f4000)
#     $ ldd ./dynamic-binary
#             /lib/ld-musl-x86_64.so.1 (0x79e406f88000)
#
# So the check was not merely worded for the wrong libc, it was reading an answer that
# carries no information here. It never ran until the first real image build, because the
# CI that builds this Dockerfile lives on the public mirror and the mirror had never been
# synced.
#
# A PT_INTERP program header is the thing that actually differs: a dynamically linked
# executable names its interpreter, a static one has nothing to name. The output is printed
# rather than swallowed by `grep -q`, so a future failure says what it saw.
RUN readelf -l /out/dagpane > /tmp/prog-headers.txt \
 && if grep -q INTERP /tmp/prog-headers.txt; then \
      echo "ERROR: the musl build is not static - it names an interpreter:"; \
      grep -A1 INTERP /tmp/prog-headers.txt; \
      exit 1; \
    fi \
 && echo "static: no PT_INTERP segment, nothing to load at run time"

FROM scratch
COPY --from=build /out/dagpane /dagpane
COPY --from=build /src/LICENSE /LICENSE
COPY --from=build /src/NOTICE /NOTICE

# Where a snapshot store kept on a volume goes, owned by the user below. A named volume
# mounted here for the first time starts as a copy of this directory, ownership included, so a
# worker can write to it; without it the volume belongs to root and the first write fails.
COPY --from=build --chown=65532:65532 /out/snapshots /var/lib/dagpane/snapshots

# Not root. The process answers strangers and parses files other people wrote, and it needs
# nothing root has: both ports are above 1024, and it only reads what is mounted. A number
# and not a name, because there is no /etc/passwd here to look one up in, and because a
# number is what lets Kubernetes check `runAsNonRoot`.
#
# What it cannot do is read a file only root may read. A manifest mounted from a root-only
# directory fails at start-up with "Permission denied": make it readable, or run the
# container as the user who owns it with `--user "$(id -u):$(id -g)"`.
USER 65532:65532

# The app. The probes and metrics are on 9787, which is not listed because it is not one to
# publish: `docker run -P` publishes every port that is.
EXPOSE 8787
ENTRYPOINT ["/dagpane"]
CMD ["--help"]
