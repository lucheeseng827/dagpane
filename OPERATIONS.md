# Operating dagpane

How to run this in front of other people, what it costs, and what it will not do for you.
`docs/RUNBOOK.md` is the symptom-first companion: reach for it when something is already
wrong.

Everything below was checked against a running `dagpane` — 0.2.0 or a build of the commits
leading to it, and what 0.5.0 added against a build of that — rather than inferred from the
source. Where a number comes from `BENCHMARKS.md` it says so, because those were measured on one
machine and yours is not that machine.

**Coming from 0.4.1?** Read [Upgrading to 0.5.0](#upgrading-to-050) first: a query is now stopped
after 30 seconds, and the image no longer runs as root.

---

## What you are deploying

One statically linked binary that reads your data and serves HTTP. It serves **one** app on one
machine (`dagpane run`), **one app as any number of replicas** (`dagpane serve`), or **many
apps on one port** (`dagpane host`), and which of those you run is the only structural choice
in this document. Everything below holds whichever it is:

* **No database, no cache, no broker, no sidecar** it depends on. One more role is there if you
  want it: `dagpane worker` reads each source once for all the replicas, and hands them the rows
  through a bucket or a directory. *[Pulling each source
  once](#pulling-each-source-once-dagpane-worker)* says when that is worth running.
* **No writes.** It opens your sources read-only — a Postgres query runs in a read-only
  transaction — and never writes to disk. A worker writes, and only to the store you give it:
  never to anything a manifest names.
* **No server-side session state.** A session *is* a WebSocket connection: no session store,
  no reconnection token, nothing to back up. The viewer's own control values live in their
  page's URL **fragment** — which a browser never puts on the network — and the client
  replays them on connect, so a reload returns to the same filtered view and a filtered
  dashboard is a link somebody can be sent, with nothing kept here.
* **It calls out only for a source a manifest names.** The published image is compiled with the
  `http`, `sql` and `bucket` sources, so it can reach a URL, a database and a bucket,
  and it opens a connection only when a manifest has such a source, to what that source
  names. A replica given `--snapshots` connects to that store and to none of them. A plain
  `cargo build` or `cargo install` links no HTTP client and no database driver,
  and neither does an image built with `docker build --build-arg FEATURES= -t dagpane:offline .`;
  `crates/connect` is the one place either may appear. The front door never makes a request
  whichever way you build it: it verifies tokens against a JWKS **file**.
* **Authentication is optional, and off unless you turn it on** with `--auth-jwks`. Read the
  front door section before the topology section either way — what it covers and what it does
  not is the constraint the rest of this bends around.

Four endpoints, and no others:

| endpoint | what it is |
|---|---|
| `GET /` | the single client page, served **without** a token, because the page is where signing in starts. It carries no data, and it fetches nothing but the three rows below and, when a browser sign-in is configured, the provider's token endpoint |
| `GET /auth` | what the page needs before it has a token: whether one is required, and the browser sign-in parameters if you configured them. JSON, and no secret in it |
| `GET /ws` | the WebSocket upgrade. One connection, one session — and the place the token is actually checked |
| `GET /<renderer>` | a renderer script an app declared in `[app] renderers`, and nothing else. Served from memory — the bytes were read when the app was compiled, so no request steers an `open(2)`, and a path this process did not already hold is a `404`. Absent unless a manifest declares one |

`GET /auth` and the renderer route both arrived in 0.2.0 — 0.1.1 serves only `/` and `/ws` —
and the renderer route is the reason the page's old *"fetches nothing"* is now *"fetches no
third party"*. It is a map lookup over bytes fixed at compile time, not a static file server:
pointing this process at a directory still does not put that directory on the network.

The process is therefore horizontally scalable by accident — any number of replicas behind a
load balancer are correct, because there is nothing to share and nothing to stick. What they
must agree on is the *data*, and under `dagpane host` the manifest directory. A worker sees to the
first: the replicas show what it published last, and not what each happened to read. For the
second, a manifest's bytes are its identity, so two replicas holding different bytes are
serving two different apps under one name. That is a deployment problem, not a runtime one —
but it is now one you can **see**, which it was not before. See **Refreshing the data**.

**`dagpane serve` adds a second listener, and it is not on the app's port.** Three more
endpoints, for the supervisor and the monitoring rather than the public:

| endpoint | what it is |
|---|---|
| `GET /healthz` | liveness, plus this replica's identity: the app name, the **digest of the manifest bytes it holds**, its cell and pane counts, its state and its version. `200` for as long as the process runs, **including while it drains** — see below on why |
| `GET /readyz` | readiness: `200` while serving, `503` the moment a drain begins and, with `--snapshots`, until the app's rows are in the store. This is the one a load balancer polls |
| `GET /metrics` | the process as numbers, for Prometheus: who is connected, what their interactions cost, and how each source is doing. *[Metrics](#metrics)*, below, has every name |

`dagpane worker` answers the same three, and has no other port: *[Probes, and what readiness
means](#probes-and-what-readiness-means)* says what each is about there.

`dagpane host` takes them too, and answers the first of them differently: `/healthz` lists
the apps it is **currently** holding, each with the digest of its manifest bytes and what it
costs, against the byte budget — and beside that, how many viewers each app has and what they
hold beyond its sources (`sessions`, `session_bytes`), and any app the budget has let go of that
a viewer is still holding (`held_after_eviction`). A fleet's residency changes while it runs —
apps arrive on first request and leave under budget pressure or the idle sweep — so that is
asked per request rather than snapshotted at start-up.

**Readiness under `host` is whether the process can compile and serve, not whether every app it
holds is healthy.** A fleet of four hundred manifests where one is broken is not an unready
replica: that app's viewers get its error and the other three hundred and ninety-nine are fine.
Failing the probe on it would pull a working replica out of the pool to report a fault that
*every* replica has, for the same reason, at the same moment — so every replica goes unready
together and one bad file takes the whole service down. Put `dagpane check` in front of the
deploy; that is the gate for a broken manifest, and it is the one that fails before anything is
listening.

They are on `--admin-port` (default `9787`) rather than the app's port for three reasons that
all point the same way: the app's port has four endpoints and that is a claim worth keeping, a
`/healthz` there would collide with the renderer route's namespace, and the app's port is the
one an ingress publishes. **Leave the admin port out of the Service, the target group or the
upstream.** It carries no row of anybody's data, but it has no sign-in whatever `--auth-jwks`
says, and it names your apps, their sources and how both are doing. Under `dagpane host` keep it
out of reach of every browser, not only out of the ingress: the probe listener checks no `Host`
at all, so the app port's refusal of names it was not given does not cover it, and it binds
every interface unless `--admin-bind` says otherwise. A page whose DNS has been pointed at this
machine can read `/healthz` and `/metrics` there — the resident apps' names, their digests and
what they hold, the names of their sources and when each was last read, though no pane.
`--admin-bind 127.0.0.1` keeps it from browsers on other machines, not from one on this machine.

The digest is the one `dagpane host` already routes and evicts by, so the two modes agree on
what an app's identity is. Checking that a fleet agrees is one line:

**Under `dagpane serve`**, where the process holds one app and `.fingerprint` is that app:

```console
$ for ip in $(kubectl get endpointslices -l kubernetes.io/service-name=sales \
      -o jsonpath='{.items[*].endpoints[*].addresses[0]}'); do
    curl -s "http://$ip:9787/healthz" | jq -r .fingerprint
  done | sort -u
732b83079d170591
```

**Under `dagpane host` there is no `.fingerprint`**, because there is no single app: the payload
carries an `apps` array, one entry per resident app with its own digest. The same check is then
per app, and a replica holding a *different set* of apps is as interesting as one holding
different bytes — so compare the whole pairing rather than a single field:

```console
$ for ip in $(kubectl get endpointslices -l kubernetes.io/service-name=panels \
      -o jsonpath='{.items[*].endpoints[*].addresses[0]}'); do
    curl -s "http://$ip:9787/healthz" | jq -cr '[.apps[] | "\(.app)@\(.manifest)"] | sort'
  done | sort -u
["sales@732b83079d170591","weekly@4c19aa02b1e7d350"]
```

**Residency is not deployment, and this is the one place that distinction bites.** A host
compiles an app on its first request, so two replicas legitimately differ while one has been
asked for something the other has not. What must not differ is the digest **for an app they both
hold** — so a second line whose app *names* differ is a warm-up, and one where the same name
carries two digests is the failure. The `jq` above shows both; only the second is a problem.

One line out is a finished rollout. Two is two apps under one name, which previously had no
symptom at all except viewers disagreeing with each other about what the data said.

---

## The constraint that catches everyone: the Origin check

**Symptom when you get this wrong: the page loads and the controls do nothing.**

The `/ws` upgrade checks the browser's `Origin` header against an allowlist derived from **the
address the process bound**, and nothing else — under `dagpane run` always, and under
`dagpane serve` unless `--origin` replaces it. `run` has no flag to change it; `serve --origin`,
below, is that flag. This is an anti-CSRF measure — without it, any page open in the same
browser could connect to `ws://127.0.0.1:8787/ws` and read every pane of your app — and it is
*not* authentication.

Verified against a running `dagpane 0.2.0` on loopback, at the port `--port 0` picked, which is
written below as `8802`. The rule is the one 0.1.1 has, so the table holds for it too:

| `Origin` sent | result |
|---|---|
| *(none — `curl`, scripts, tests)* | `101 Switching Protocols` |
| `http://127.0.0.1:8802` | `101 Switching Protocols` |
| `https://127.0.0.1:8802` | `101 Switching Protocols` |
| `http://localhost:8802` | `101 Switching Protocols` |
| `https://panels.example.com` | **`403 Forbidden`** |
| `https://evil.example` | **`403 Forbidden`** |

```
this app does not accept WebSocket connections from https://panels.example.com;
open it at its own address
```

The fifth row is the deployment case. Put this behind nginx, an ALB, or a Kubernetes Ingress
on a real hostname and the browser sends *that hostname* as the Origin — which is never the
bound address — so `GET /` returns the page with `200` and the upgrade is refused with `403`.
The page renders its first paint and then sits there, inert, with nothing in the server log to
explain it.

**A wildcard bind with no `--origin` makes this unconditional, which is worse than it first
looks.** That is `run --host 0.0.0.0`, and `serve` as it binds by default. The derived
allowlist is the bound address literally, so binding `0.0.0.0:8787` allows exactly
`http://0.0.0.0:8787` and `https://0.0.0.0:8787` — origins no browser ever sends. Since a
wildcard bind is required for a container to be reachable at all, **every containerised
deployment needs `serve --origin`, or under `run` the second of the two shapes below**, even
reached over plain `localhost` with no proxy in the picture. Verified against a process bound
`0.0.0.0:8813`:

```console
$ curl ... -H 'Origin: http://127.0.0.1:8813' http://127.0.0.1:8813/ws
403
$ curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8813/
200
```

That `200` on the page beside a `403` on the socket is the whole trap in two lines.

Both `http://` and `https://` of the bound address are allowed, because the process cannot
know whether something in front of it terminates TLS. `localhost` is allowed alongside a
loopback IP because a browser sends whichever the user typed. Neither helps a proxy on a
different hostname.

**`dagpane serve --origin` is the flag this section used to say did not exist.** Name the
origins you publish the app at, once per name, and they replace the list derived from the bound
address outright:

```sh
dagpane serve /app/app.toml --origin https://panels.example.com
```

Verified against a process bound `0.0.0.0` with that flag — the four rows that matter:

| `Origin` sent | result |
|---|---|
| `https://panels.example.com` | `101 Switching Protocols` |
| a second `--origin` you also declared | `101 Switching Protocols` |
| `https://evil.example` | `403 Forbidden` |
| `http://0.0.0.0:8787` — the address it bound | **`403 Forbidden`** |

That last row is the design: declaring origins **replaces** the derived allowlist rather than
extending it. Once you have said where the app is published, the address it happened to bind is
not one of those places.

It is scheme, host and port, exactly as a browser sends them — **no trailing slash and no
path**, which are the two ways to get this wrong and which look right in an address bar. Both
are refused at start-up, by name, rather than at the first upgrade:

```console
$ dagpane serve app.toml --origin https://panels.example.com/
dagpane: `https://panels.example.com/` has a trailing slash and an `Origin` header never
does — a browser sends `https://panels.example.com`. Drop the slash
```

A wildcard bind with no `--origin` at all prints a warning at start-up saying the page will
load and the controls will do nothing, because that is exactly what will happen.

**Without that flag — under `dagpane run`, or on an older binary — the supported shapes are:**

1. **Reach it at the address it bound** — and note that this means the process must have
   bound a *loopback* address. An SSH tunnel (`ssh -L 8787:127.0.0.1:8787 host`) is the least
   work and keeps the no-auth story honest: the remote process binds `127.0.0.1:8787`, the
   browser's origin is `http://127.0.0.1:8787`, and that matches.

   **A tunnel does not rescue a `0.0.0.0` bind.** Forwarding a local 8787 to a process bound
   `0.0.0.0:8787` still sends `Origin: http://127.0.0.1:8787` while the allowlist holds only
   `http://0.0.0.0:8787`, so the upgrade is still refused. A wildcard bind needs option 2.
2. **A proxy that validates the incoming `Origin`, then rewrites it** to the bound address on
   the upgrade request. Both halves matter: an unconditional rewrite forwards *every* origin
   as the allowed one, which hands back exactly the CSRF the check exists to stop — any page
   in a viewer's browser could then reach your panel through your proxy. So allowlist first,
   rewrite second:

   ```nginx
   # The origins YOU serve this panel on. Anything else never reaches the upstream.
   map $http_origin $dagpane_origin_ok {
       default                          0;
       "https://panels.example.com"     1;
   }

   location /ws {
       # An absent Origin is a non-browser client, which is not the case this defends against.
       if ($http_origin != "") { set $dagpane_check "$dagpane_origin_ok"; }
       if ($dagpane_check = "0") { return 403; }

       proxy_pass http://127.0.0.1:8787;
       proxy_http_version 1.1;
       proxy_set_header Upgrade    $http_upgrade;
       proxy_set_header Connection "upgrade";
       # REQUIRED: without this the upstream refuses and the page loads but never updates.
       proxy_set_header Origin     "http://127.0.0.1:8787";
   }
   ```

   Authentication at the proxy does **not** substitute for that allowlist: a CSRF request
   carries the viewer's own cookies, so an authenticating proxy will happily let it through.
   The two controls answer different questions — *who is this* and *which page asked* — and
   you need both. See the next section for the first one.

**Under `dagpane host` the rule generalises, and most of the trap goes with it.** With many
apps on one port there is no single bound address to build an allowlist from, so the check
compares the `Origin` against the **`Host` header the request already carries**: a page at
`https://sales.example.com` may open `sales`'s socket, and a page at anything else may not.
That is the same rule — *open it at its own address* — stated for a server that has more than
one, and it is the version that survives a proxy. Here it is **CSRF defence and nothing
more**: a page whose own name has been pointed at this machine by DNS sends that name as both
`Host` and `Origin`, and the two agree. The single-app allowlist does stop that page, because
it names fixed origins and a rebound page's `Origin` is its own name; comparing against `Host`
gives that up.

**What stops that page is that `dagpane host` answers only the names it was given** —
`<app>.localhost` always, and `<app>.<domain>` for each `--domain` — and gives any other `Host`
a `404` before anything is read or compiled for it (ADR-0012). So a proxy forwarding a real
hostname needs that hostname's domain declared, or every app behind it is a `404`. Start it
with the domain you publish under, forward `Host` unchanged, and there is no `Origin` to
rewrite:

```sh
dagpane host ./apps --domain example.com     # sales.toml answers at sales.example.com
```

```nginx
location / {
    proxy_pass http://127.0.0.1:8787;
    proxy_http_version 1.1;
    proxy_set_header Upgrade    $http_upgrade;
    proxy_set_header Connection "upgrade";
    # This one header both routes the request and satisfies the Origin check.
    proxy_set_header Host       $host;
}
```

[`docs/PUBLIC-HTTPS.md`](docs/PUBLIC-HTTPS.md) is this shape done with eggrd, which **cannot**
forward `Host` unchanged — it sets one from its own upstream URL, so the recipe there is to
make that URL's hostname the public name, and that name's domain a `--domain`. It also carries
the TLS and abuse settings, and the one eggrd default that breaks every dashboard until it is
changed.

**The `Origin`'s scheme must be `http` or `https`, and its hostname must be the `Host`'s** — in
full, case-insensitively. Whether the port must agree as well depends on the name:

* **Under a `--domain` — any name not under `localhost` — the port is not compared**, because
  behind a proxy the two need not agree for an honest request: the browser's `Origin` carries
  the public port, usually none, and `Host` carries this process's. eggrd sends
  `Host: sales.example.com:8787` with `Origin: https://sales.example.com`.
* **Under `localhost`, it is, whenever the `Host` carries one**: the `Origin`'s port — the one
  it names, or `80` or `443` by its scheme — must be the `Host`'s. A browser resolves
  `sales.localhost` to loopback whoever is serving it, so any other local server — a dev server
  on `:3000`, `python -m http.server` — serves pages at `sales.localhost:3000`, and with the
  port ignored those pages could open `sales.localhost:8787`'s socket and read every pane.
  Nothing rewrites either header for a `.localhost` name, so an honest request always agrees. A
  `Host` with no port — a proxy forwarding nginx's `$host` drops it — is compared by name alone,
  because there is no port to agree with.

The app is the one label in front of a declared domain, so `sales.example.com` reaches
`sales.toml` under `--domain example.com`, and `sales.internal` needs `--domain internal`.

Answering only the names it was given decides *which* names reach an app, not *who* does. A
page request at one of them still compiles that app — and may evict others to fit the budget —
before and without a token, which is checked only at `/ws`; and the probe port checks no `Host`
at all, which is why it must stay out of a browser's reach.

Test it from the shell before you hand out the URL. The page returning `200` proves nothing:

```console
$ curl -s -o /dev/null -w '%{http_code}\n' \
    -H 'Connection: Upgrade' -H 'Upgrade: websocket' \
    -H 'Sec-WebSocket-Version: 13' -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' \
    -H 'Origin: https://panels.example.com' \
    https://panels.example.com/ws
101
```

`101` means the upgrade would succeed. `403` means you have shipped a dead page. Under
`dagpane host`, a `404` whose body (drop `-o /dev/null` to see it) ends *this server does not
answer to that name* means the name is not one it was given — `docs/RUNBOOK.md` §15.

---

## The front door, and what it does not do

**It is optional and off by default.** With no `--auth-jwks`, there is no login and no
authorisation, `dagpane run` binds `127.0.0.1`, and anything else prints:

```
dagpane: warning — binding 0.0.0.0:8787, which is reachable from outside this machine,
         with no authentication. Anyone who can reach that address can read every
         pane of this app. Pass --auth-jwks to put a front door on it, or put one in
         front. See SECURITY.md.
```

`dagpane host` prints the same thing about *every app below*, which is the case where it
matters more.

### Turning it on

The process **verifies** OIDC id tokens; it never obtains one and never talks to your
provider. You supply the JWKS as a file:

```sh
dagpane host ./apps \
  --auth-jwks idp-jwks.json \
  --auth-issuer https://idp.example.com/ \
  --auth-audience dagpane \
  --auth-alg RS256 \
  --auth-apps-claim dagpane_apps
```

That is the operational property rather than a limitation: there is **no discovery request to
fail at start-up**, nothing to redirect, and an air-gapped install works. Rotating keys is
copying a file and restarting. The flags are flat rather than one opaque string because OIDC
genuinely has this many inputs and you want to know which one you got wrong — and a policy
that cannot work is refused at start-up rather than refusing every viewer later, which looks
identical from outside and is far harder to diagnose.

Two flags you must choose between, with no default: `--auth-apps-claim NAME` (a token's claim
lists the apps its holder may open; `*` is all of them) or `--auth-any-app` (any valid token
opens anything this process serves — right for a single app behind something that already
decided who may reach it, wrong for a fleet). Given neither, the process will not start.

For a browser sign-in, add `--auth-authorize-url`, `--auth-token-url` and `--auth-client-id`
and the bundled page runs PKCE itself — a public client with no secret, which is what a page
is. Without them the page says a token has to arrive another way, which is the right answer
when an authenticating proxy in front is already supplying one. The token is never put in a
URL: it travels in `Authorization: Bearer`, or in a `Sec-WebSocket-Protocol` entry for a
browser, which cannot set headers on a WebSocket. In the page it lives in `sessionStorage`
and dies with the tab.

**Note what the socket's query string does carry.** The viewer's saved control values ride on
the `/ws` URL as `?s=…` — not the token, and not on the page's own URL. If you log full
request URLs at the proxy, you are logging which filters people chose.

### Embedding an app in another site's page

`dagpane host` can let an app be framed inside your customers' own pages, with inputs fixed by
the page — a customer id, say — so each viewer is shown their own rows. It is a second door
beside the first, and only beside it:

```sh
dagpane host ./apps \
  --auth-jwks idp-jwks.json --auth-issuer https://idp.example.com/ \
  --auth-audience dagpane --auth-apps-claim dagpane_apps \
  --embed-jwks minter-jwks.json \
  --embed-issuer https://control.example.com \
  --embed-audience dagpane-embed
```

The minting service holds the private key; this process gets its JWKS, as it does a provider's.
A page framed as `https://<app's host>/?embed=<token>` is served only inside a frame on the
token's one origin, with `frame-ancestors` naming it; its inputs locked by the token cannot be
changed, and a lock to a value one of the app's filters steps aside at (`skip_when`) is refused.
Tokens are short-lived: `--embed-max-lifetime-secs` (900) refuses one good for longer, whoever
minted it. A page opened without an embed token may be framed by its own origin only.

### What it does not cover

Stated because the gap is the interesting part, and it is the same list as `SECURITY.md`:

* **Per-pane authorisation.** Access is per **app**. A viewer who may open an app sees every
  pane of it. Split data that some viewers must not see into separate apps, do not rely on a
  pane.
* **An audit of who read what.** A refusal is logged with the subject. An accepted connection
  is not logged at all.
* **Revocation before a token expires.** There is no introspection call and no deny list —
  because the front door makes no request to your provider. `--auth-leeway-secs` defaults to 5,
  and the practical control is a short token lifetime at your provider.
* **A connection that outlives its token.** A token is checked when the socket opens, and
  not again. A page open when its token expires keeps what it was sent and can go on moving
  controls over the rows it holds until it closes. What it is not sent is *new* data: when a
  scheduled refresh reads new rows, a connection whose token has expired is closed with code
  `4401` instead, and the bundled page asks the viewer to sign in again. A short token
  lifetime bounds which data a viewer can see, not how long a page stays open.

### Whether the door is on or off, these stay yours

Three consequences an operator owns:

* **With no `--auth-jwks`, whatever is in front must authenticate**, and must do so before the
  request reaches the port — an OAuth2 proxy, an identity-aware proxy, an SSO ingress, or a
  network boundary you actually trust. This is now one of two answers rather than the only
  one, and it remains a perfectly good answer where a proxy already does it.
* **Sources are shared across every session, and the sign-in door does not change that.** A
  signed-in viewer is not filtered: everyone who gets through it sees the same rows, so **do
  not put rows in the file that some signed-in viewers should not see.** Split the data into
  separate apps and let the apps claim decide, which under `dagpane host` is a directory of
  manifests rather than a second deployment. The one per-viewer filter is an embed's locks
  (above), and only for an app every pane of which `dagpane check --embed-lock` passes.
* **No rate limit and no inbound message size limit.** A connection is a sequential loop, so
  one client cannot overlap passes with itself, but nothing bounds how fast it sends or how
  many connections exist. `refresh` costs no recomputation and serialises every pane, which
  makes it the cheapest message to send and one of the more expensive to answer. With both
  deadlines on, as they are by default, a client that stops reading is dropped whether or not
  it is being sent anything — see *A connection that stops reading* — but one that reads
  keeps its connection however little it asks, and how many connections a client opens is not
  bounded at all. If the port is reachable by
  anyone you would not hand a shell to, put a rate limit in the proxy, and a limit on how many
  connections one client may hold.

`SECURITY.md` has the full list of known weaknesses and the threat model. Read it before the
first deployment, not after the first incident.

---

## Lifecycle and signals

**`SIGTERM` and `SIGINT` both stop every mode gracefully.** Verified by signalling a running
process:

| signal | behaviour | exit |
|---|---|---|
| `SIGINT` | **graceful** — `axum` stops accepting, in-flight requests finish | `0` |
| `SIGTERM` | **graceful, identically.** Under `dagpane serve` and `dagpane host` either signal runs the drain below first | `0` |

That second row used to read *not handled*, and the consequence was worse than it sounds. The
published image is `scratch` plus a static binary, so the binary is **PID 1** — and PID 1 has
no default disposition to apply, so an unhandled `SIGTERM` is not a termination, it is
*ignored*. The process ran until the stop grace period expired and `SIGKILL` arrived: a
measured 11 s for a `podman stop` that should have taken milliseconds, paid once per replica
per rollout. Since systemd and Kubernetes both send `SIGTERM` by default, that was the normal
path and not an edge case. Measured now, on the same shape: `SIGTERM` to `dagpane run`, exit
`0` in 3 ms.

**`KillSignal=SIGINT` and `STOPSIGNAL SIGINT` are no longer needed** from 0.2.0, and are
harmless if you already have them. 0.1.1 — the `mancube/dagpane:0.1.1` image included —
handles `SIGINT` only, so keep them there (`docs/RUNBOOK.md` §10). Leave `TimeoutStopSec` /
`terminationGracePeriodSeconds` comfortably above your drain window, your slowest pass, and the
2 s the sockets are given to close after it.

### Draining, under `dagpane serve`

A stop that is graceful to *this* process can still be visible to viewers, and the reason is
ordering. A replica that closes its listener the moment it is signalled is still in the load
balancer's pool — the balancer finds out at its own pace, and every connection it routes in
the meantime is a reset. So `dagpane serve` stops in three steps:

1. **Go unready.** `/readyz` starts answering `503`. The listener is still open and in-flight
   work is untouched.
2. **Wait `--drain-seconds`** (default `5`). This is the window the balancer has to notice.
3. **Stop accepting**, and let what is in flight finish. Every open socket is then closed with
   `1001`, *going away* — between passes, so a pass already running is answered first; a
   message that has arrived but not been read is dropped with the close, and the page carries
   the viewer's values to its next connection anyway — and the process waits for them, for at
   most 2 s, before it exits.

Measured against a real `SIGTERM`, with `--drain-seconds 3`:

```
before: readyz=200  healthz=200
during: readyz=503  healthz=200  state="draining"  app port still serving 200
exit=0 elapsed=3.004s
after:  both ports refused
```

Two things in that transcript are the point. The app port **still serves 200 while `/readyz`
says 503** — that is the drain working rather than a contradiction. And `/healthz` **stays
200**: a liveness probe that went red during a drain would have the supervisor conclude the
process had hung and `SIGKILL` it, turning the graceful stop into exactly the ungraceful one
the drain exists to avoid. Liveness answers *is this alive*; readiness answers *should it be
sent work*. Wire them to the two different endpoints.

Set `--drain-seconds` above your balancer's health interval times its unhealthy threshold —
that product is how long the balancer may take to notice. Too short and the last connections
routed here are reset; too long and every rollout pays it per replica.

**Viewers are served through the drain and closed after it.** The drain is for the balancer,
not for them: a viewer already connected keeps working until the listener closes, and is then
sent a close that says the server is going away, which the page answers by reconnecting inside
half a second — to a replica that is still serving. Measured against a real `SIGTERM`, one viewer
connected:

```
--drain-seconds 3:  close=1001 "the server is stopping" at 3.005s; exit=0 at 3.006s
--drain-seconds 0:  close=1001 "the server is stopping" at 0.004s; exit=0 at 0.004s
```

Before, the process exited at the same moment with no close at all, and the same viewer was
told `1006` — the connection died, nothing said why. **Everything after the listener closes is
held to 2 s**: the requests still being answered, and then the sockets. A client that sent half
a request, or one that has stopped reading and so can hold a close for as long as the write
deadline allows, would otherwise spend the supervisor's grace period; instead the process says
what it left and goes, and a pass still running then is abandoned — its viewer reconnects with
its values. What the 2 s cannot cut short is a pass already running when the stop is
signalled: a pass holds its thread until it ends, and while it does the runtime may not see the
signal, or the end of the drain, at all. So the stop takes the drain, plus at most the rest of
one pass, plus at most 2 s — leave `TimeoutStopSec` / `terminationGracePeriodSeconds` above
that sum, with your slowest pass in it.

**`dagpane host` drains the same way**, because the thing being drained is the same thing:
connections, which belong to no app in particular. `dagpane run` stops gracefully but does not
drain — it is not behind a balancer, so there is nothing to wait for — and closes its sockets
with `1001` at once, giving them the same 2 s.

### The other half: the page comes back

A drain is only worth something if the viewer's page reconnects, and until recently it did not
— a closed socket produced a banner reading "Disconnected" and nothing else, so a rolling update
was invisible on the server and a reload on every open dashboard.

**The page now retries on its own**: exponential backoff, capped at 30 s, jittered so that
every viewer of a drained replica does not arrive back in the same instant. It carries its
control values on the socket's query string, so it comes back to the view it left in one pass,
on whichever replica answers. Nothing to configure. A socket closed with `1001` — a server
stopping on purpose — does not advance the backoff: the page's first attempt comes at a random
moment inside half a second, sooner on average than the backoff's first step and spread so a
drained replica's viewers do not all arrive at the next one together.

**One close is not retried**, on purpose: a socket that never spoke, on a page holding a token,
is a refusal rather than a drop. That page says so and offers a sign-in, instead of hammering a
door that is not going to open.

### The quiet connection, and the timeout in front of it

**A dashboard nobody is clicking is the ordinary case, not an idle one.** Whatever is in front
of this process does not know that: an AWS ALB, an nginx `proxy_read_timeout` and most ingress
controllers reclaim a connection they have seen no bytes on for **60 seconds**. So a viewer who
is merely *reading* gets disconnected, and — before the reconnect above — stayed that way.

So the server sends a **WebSocket Ping every 25 s** by default, which is under that 60 and
leaves room for one tick to be missed. `--heartbeat-seconds` changes it, on `run`, `serve` and
`host`, and `0` turns it off.
It needs nothing from the page: a browser answers a Ping in the transport with no JavaScript
involved, and cannot send one from script even if it wanted to — the server is the only end
that can start this. Those answers are what the ping deadline below waits for, so `0` turns
that off too.

**Raise the timeout in front of it as well, not instead.** The two settings answer different
questions, and a proxy configured to reap at 20 s will still reap a connection pinged at 25.

### A connection that stops reading

The heartbeat is for a client that is reading and has nothing to say. **A client that has
stopped reading** is the opposite problem: a wedged tab, a proxy that stopped forwarding, or a
client holding the connection open on purpose. A connection is a sequential loop, so a frame it
cannot write stops everything behind it, and the kernel lets it wait for as long as the client
advertises a zero window — holding its session and, for an app with a scheduled source, the
rows it had when it stopped, which every other viewer has since moved off.

So **every frame is written within its allowance** — 30 s by default, plus the time a
128 kbit/s link needs to carry the frame — or the connection is dropped, not closed, because a
Close frame would queue behind the bytes that are stuck, and stderr says so:

```
dagpane: dropped a connection to sales: a frame waited 30.1s to be written, so its client had stopped reading or fallen behind
```

The second half of the allowance is what keeps this from mistaking a slow reader for a stopped
one. A deadline on the whole frame alone would drop a client reading steadily over a poor link
whenever one frame — a large table, say — took longer than the deadline to carry, and the page
would reconnect into the same frame for ever. A client reading at 128 kbit/s or better is never
dropped for the size of a frame. `--write-timeout-seconds` sets the first half, on `run`,
`serve` and `host`, and `0` waits forever.

**A client that falls behind can be dropped like one that stopped.** A write finishes when
the kernel takes the bytes, and once the kernel's buffers hold frames the client has not read,
the next one waits until a share of those has been read — time its allowance, which counts
only its own bytes, does not include. A client sent more than its link carries — answers to
requests it pipelined, or new rows landing faster than it can read them — fills those buffers,
and over a slow enough link the wait outlasts the allowance. From here that looks the same as a
client that stopped, hence the log line's wording; the page reconnects onto the newest state,
which serves it better than data minutes old.

**On a quiet connection, a ping has to be answered.** The write deadline runs while a frame
waits to be written, and on a quiet connection — an idle dashboard with no scheduled source —
no write ever waits: a ping is a few bytes the client's kernel takes and acknowledges whether
its process reads them or not. Nothing else ends such a connection either. The heartbeat's
pings are what stop the proxy's idle timeout firing, and TCP gives up on a peer only once it
stops acknowledging, after a quarter of an hour of retransmissions — and never on one whose
kernel still does: measured against a Linux client, that kernel grows its buffer to fit the
pings and compacts them when the buffer reaches its ceiling, and a month's worth and a
compaction went by with none refused.

So **every ping is answered within its allowance** — 30 s by default, plus the time a
128 kbit/s link needs for everything the connection wrote since the client last answered one —
or the connection is dropped the same way, and stderr says so:

```
dagpane: dropped a connection to sales: a ping went 30.0s unanswered, so its client had stopped reading or gone
```

An answer is a Pong echoing the ping, which a client can send only once it has read everything
before it — each ping carries its number and its HMAC-SHA256 under a key drawn per connection,
so it cannot be answered by counting, nor worked out from a ping the client did read. Nothing else a client sends proves it reads, and a Pong nobody asked for
counts for nothing. An answer that lands while the server is busy — writing a large frame to
that client, running a pass, waiting for a free worker — counts too: whatever has arrived is
read before anyone is dropped. A desktop browser answers in its network layer with no
JavaScript involved — measured in Chromium, a page whose script was busy, a page frozen the way
a background tab is, and a page in a background tab all kept answering — so a viewer who has
merely looked away keeps their connection. A phone may be another matter: a mobile browser that
suspends a page in the background stops answering with it, and that viewer is dropped and
reconnects when they come back. A client that has *gone* stops answering too: a laptop shut, a
phone off the network, a NAT that forgot the connection, which TCP would otherwise take that
quarter of an hour over. The second half of the allowance does the write deadline's job for
pings: one written behind a large frame waits for the frame, and a client reading at 128 kbit/s
or better is never dropped for it. `--ping-timeout-seconds` sets the first half, on `run`,
`serve` and `host`; `0` waits forever, and with `--heartbeat-seconds 0` there is no ping to
answer. `docs/RUNBOOK.md` §13 and §14 have what to do about either log line.

Restarting is the *normal* way to pick up new data, so this is not a rare path. See below.

---

## Sizing

**`--budget-mb` counts source bytes, and that is not all a viewer costs.** Measured
(`BENCHMARKS.md`, *What one more viewer costs*): a session holds the frames its pipeline
materialises, and on identical 200 000-row data a row-keeping pipeline costs **7.2 MB per
viewer** while an aggregating one costs **145 kB** — 50× apart, and neither is in the budget.
The sources genuinely are shared; it is the computed frames that are not, and they cannot be,
because two viewers with two filters must have two answers.

**Under `dagpane host` the process now reports that term itself.** `/healthz` gives, per
app, `sessions` and `session_bytes` — what its viewers hold beyond the sources they share — beside
`resident_bytes`, and the totals across the fleet. It is the frames: checked against the kernel
(`BENCHMARKS.md`, *The same viewers, priced from inside the process*), it leaves out a steady
**145–162 kB per connection** whatever the app, and it does not include the busy term below. It
is **reported, not budgeted**: nothing is evicted or refused on it, because evicting an app frees
nothing its viewers are holding.

**If you run the published container, read the allocator note first.** Everything below is
measured on a glibc build and the image is a static **musl** binary. A spot check
(`BENCHMARKS.md`, *The allocator, and the build that actually ships*) says the two do not behave
alike: on musl the memory a burst takes **comes back** rather than becoming the floor, and a pass
under load costs **more than ten times** what it costs on glibc. So the memory guidance below is
conservative for the container and the CPU guidance is optimistic for it. Build with glibc if you
want these numbers to describe your process.

**And a viewer who is *using* the page costs more again, permanently.** Measured
(`BENCHMARKS.md`, *What a viewer costs while they are using it*): a pass allocates, the process
does not give the pages back, and firing the same interaction again is nearly free — so the
charge lands **once per viewer who has ever touched a control**, not per interaction. It is
about **7%** on top of the held figure for the bundled example and **20%** for the 200 000-row
row-keeping app. Budget for it the way you would budget for the viewer arriving at all.

What to do about it, given a budget that still sees neither term:

* **Watch `session_bytes` beside `resident_bytes`**, under `dagpane host`. For the memory
  limit, add 145–162 kB per viewer for the connection itself and the busy figure below; for
  whether one app is the reason, the per-app entries say which. And watch
  `held_after_eviction`: an app evicted — by a redeploy, the sweep or the budget — while
  somebody was looking at it stays in memory, sources and all, until they leave, and
  `resident_bytes` stopped counting it the moment it was evicted.
* **Work out both figures for your own app** — `./benches/sessions/run.sh` for the held cost,
  `./benches/sessions/busy.sh` for the rest — and hold `--budget-mb` plus *viewers × (held +
  busy)* under the memory you have.
* **Prefer pipelines that aggregate before they reach a pane**, and for a sharper reason than
  this page gave before. A `group_by` upstream of a table pane is the difference between the two
  held numbers above. It does **not** make a pass free — the aggregating app still builds all
  200 000 rows before it throws them away. What it does is make that cost **stop growing with
  viewers**: past about as many concurrent viewers as the process has worker threads, the
  aggregating app is at its ceiling and sixteen times more viewers do not move it, while the
  row-keeping app climbs all the way.

  The two pipelines' passes do not cost the same and an earlier draft of this bullet said they
  did. Measured, one viewer dragging: **≈ 16 MB on the row-keeping pipeline** — it is left
  holding a fresh allocation of everything it materialised — against **0 MB on the aggregating
  one**, whose scratch buffer was already resident and free from the sessions opening. Per
  extra viewer who has interacted: **flat against ≈ 1 449 kB**.
* **An app whose panes show raw rows is the expensive shape**, and it is expensive per viewer
  rather than per app, so it gets worse exactly when the app succeeds.

From `BENCHMARKS.md` — median of three runs, one x86-64 Linux machine, release profile, six
columns with only the row count varying. Treat as an order of magnitude, not a promise:

| rows | CSV | first render | one interaction | RSS |
|---:|---:|---:|---:|---:|
| 600 | 0.04 MB | 7 ms | 8 ms | 10 MB |
| 10 000 | 0.4 MB | 55 ms | 67 ms | 10 MB |
| 100 000 | 3.7 MB | 1 000 ms | 768 ms | 67 MB |
| 1 000 000 | 37.8 MB | 8 471 ms | 10 216 ms | 637 MB |

**The interactive ceiling is around 100 000 rows.** Below ten thousand, every interaction is
imperceptible. At a million, a filter over the source cell costs a million rows of work however
few other cells run — the graph saves you the cells that did not change, not the scan itself.

**Memory amplifies about seventeen times** over the CSV on disk, and the ratio settles as rows
grow (25× at ten thousand, 17× at a million), so it is the per-row representation rather than
fixed overhead. Size the container against RSS, not the file. The `frame-arrow` backend cuts
this by roughly 40% — it is behind a default-on feature — and `ARCHITECTURE.md` §6 names the
seam a real engine would plug into.

Practical limits to set:

* **Memory limit:** at least 20× the total size of the CSVs, plus headroom, **plus the two
  per-viewer terms in *Sizing* above** — that 20× is a figure for a process with one viewer and
  it is the smaller number the moment the app is popular. A limit below the load-time peak means
  the process is killed during start-up, which reads as a crash loop. A compressed file counts at
  the size it decompresses to. A `bucket` source with `select = "all"` also keeps the objects it
  fetched, so that a later read fetches only what is new: up to its `max_bytes`, 256 MB unless
  the source says otherwise, beside the rows.
* **CPU:** more cores buy concurrency across viewers, never speed for one — a pass is sequential
  per connection and always will be. **What this line used to say next was "one core is enough
  below the ceiling", and that is only true of a process with one viewer.** A pass runs inline on
  a tokio worker, there are as many workers as the affinity mask allows, and measurement
  (`BENCHMARKS.md`, *What a viewer costs while they are using it*) gives the rule:

  > a viewer who is doing nothing waits about **(busy viewers ÷ worker threads) passes**.

  Three apps spanning more than 300× in pass cost agree on it at every rung measured, and pinning
  the server to one core makes it between four and five times worse at the same viewer count. So
  cores are the denominator under everybody who is *not* currently being served: a single-core
  container with a 150 ms pass and a dozen busy viewers leaves everyone else waiting nearly two
  seconds. Size CPU against the viewers you expect to be active at once, not against the app's own
  pass alone.

  **A search or a sort of a `browse` table counts as a pass here.** No cell runs, but the server
  goes through every row the table's cell holds, on the same worker. Over a million rows a sort by
  a number took 0.05 s, a search 0.7 s and a search sorted by text 2.7 s, where moving a control of
  the same app took 4.0 s. Offer `browse` on a cell the size you would let a control recompute.

  **A core is not free in the other direction**, and it is the one place the two costs on this
  page pull against each other: on one core the transient memory above is **zero** at every
  viewer count, because there is never a second concurrent pass wanting a second scratch buffer.
  More cores answer everyone sooner and hold more at the peak. The trade is real and it is small
  — tens of megabytes against seconds.
* **Replicas:** any number. Nothing is shared, nothing is sticky — provided every replica
  mounts the same snapshot.

**Many apps on one process** is sized differently, and `BENCHMARKS.md` has that measurement
too: **224 apps on one core**, at 448 concurrent sessions and 1 908 interactions per second,
against 200 predicted by a service-demand model from a second rig sharing no code with the
first. Read it as capacity for small apps rather than a promise for yours — the ceiling moved
with the app, and the figure is the bundled example's.

`--budget-mb` is the number to think about, and it is written in **source bytes**: the sum of
what every resident app's loaded sources hold — their rows, and the objects a `select = "all"`
bucket source keeps — which excludes the graphs, the sessions and the allocator's slack. It is a
figure for comparing and summing apps, not an RSS prediction, so set the container's memory
limit well above it. The sessions are reported beside it rather than in it — see the top of this
section. An app whose own sources exceed the whole budget is **refused** rather than admitted
and then evicted — admitting it would evict everything else first and still fail, turning one
oversized deploy into an outage for every app on the node.

---

## Configuration surface

There is deliberately almost none: no config file and no feature flags at run time. Every setting
is an argument or a line of the manifest. The environment holds credentials and how to reach the
network, and nothing else: *[Credentials and the
environment](#credentials-and-the-environment)*, below, lists what is read.

```
dagpane new     <dir> --from FILE [--title TITLE] [--records PATH]   # writes <dir>/app.toml from a data file
dagpane check   <manifest> [--embed-lock INPUT ...]                  # exit 0 ok, 1 on any error
dagpane graph   <manifest> [--format text|mermaid|json]
dagpane explain <manifest> [--set NAME=VALUE ...] [--change-column CELL.COLUMN | --replace-source CELL=FILE] [--json]
dagpane refresh <manifest> [--force] [--watch SECONDS] [--json]
dagpane export  <manifest> [--out dist] [--wasm PATH]   # static files; an installed dagpane needs --wasm
dagpane run     <manifest> [--port 8787] [--host 127.0.0.1] [--auth-* ...] [--embed-* ...]
                           [--watch] [--heartbeat-seconds 25] [--write-timeout-seconds 30]
                           [--ping-timeout-seconds 30]
dagpane serve   <manifest> [--port 8787] [--bind 0.0.0.0] [--auth-* ...] [--embed-* ...]
                           [--admin-port 9787] [--admin-bind 0.0.0.0]
                           [--origin URL ...] [--drain-seconds 5]
                           [--snapshots STORE] [--snapshots-wait-seconds 120]
                           [--heartbeat-seconds 25] [--write-timeout-seconds 30]
                           [--ping-timeout-seconds 30]
dagpane host    <dir>      [--port 8787] [--bind 127.0.0.1] [--auth-* ...] [--embed-* ...]
                           [--domain DOMAIN ...] [--snapshots STORE]
                           [--budget-mb 512] [--idle-minutes 60]
                           [--admin-port 9787] [--admin-bind 0.0.0.0]
                           [--drain-seconds 5] [--heartbeat-seconds 25]
                           [--write-timeout-seconds 30] [--ping-timeout-seconds 30]
dagpane worker  <manifest|dir> ... --snapshots STORE       # reads the sources, for serve and host
                           [--once] [--parallel 4] [--drain-seconds 5]
                           [--admin-port 9787] [--admin-bind 0.0.0.0]
```

**`run` takes `--host` while `serve` and `host` take `--bind`, and all three mean the same
thing.** That is an inconsistency in the binary rather than a typo here; `dagpane <command>
--help` is authoritative, and this list was wrong about it on both sides of a merge before
anybody checked. `serve` follows `host` because the new command is the one that can still pick.
Each of them, and `--admin-bind`, takes an IP address and not a name; an IPv6 one with or without
brackets, `::1` or `[::1]`.

**`run` and `serve` are the same app deployed two ways, and every default they disagree about
is a default one of them would get wrong.** `run` binds loopback, derives its origin allowlist
from that, prints a URL, and stops when you stop it — right for a laptop, wrong for a
container that nothing can reach on loopback. `serve` binds every interface, takes the origins
you publish it at, answers probes on a port you do not publish, and drains before it stops —
right for one replica of several, and needlessly ceremonious for a laptop. Neither is a mode
flag on the other, because a mode flag would mean every one of those defaults has to be read
twice to know which way it went. `run` takes no `--snapshots`: it reads the sources itself, and so
do `check`, `graph`, `explain`, `refresh` and `export`. Each needs the sources' credentials wherever
it runs.

`--auth-*` is the flat group in the front door section, shared by `run`, `serve` and `host`
— a replica takes a front door exactly as the other two do, and a public one should have one.
`--heartbeat-seconds`, `--write-timeout-seconds` and `--ping-timeout-seconds` are one group
shared the same way, defaulting to the server's own settings, so the three commands cannot
disagree about a name or a default.

**`--domain` is `host`'s alone, and declaring one trusts every name directly under it.** With
`--domain example.com`, `sales.toml` answers at `sales.example.com` as well as at
`sales.localhost`, which is answered whatever you pass; repeat the flag for more. Case, one
trailing dot and a leading `*.` are forgiven — `*.example.com` means what `example.com` does,
exactly one label in front of it. These are refused at start-up, exiting non-zero before
anything is bound or any address printed, and each refusal says why and, where it can, what to
write instead: a URL, a comma list, a path, a port, an IP address, a leading dot, any other
`*`, a name that is not ASCII (write its punycode form), an invalid label, a name over 253
bytes, a numeric last label, which a browser reads as an address, a name ending in `.local`,
which multicast DNS lets any machine on the network answer for, and a single label other than
`localhost`, `internal` and `test` — `--domain com`, `--domain uk` — because anyone can register
a name directly under a top-level domain. So name a zone whose DNS you control. **Never a
shared wildcard service** (`localtest.me` and `lvh.me` answer every name with loopback, `nip.io`
and `sslip.io` with the address the name spells) **or a public suffix** (`duckdns.org`,
`github.io`, `co.uk`): under the first somebody else's DNS
answers for every name, and under the second strangers register names and point them wherever
they like — either reopens the attack this flag is the boundary against. The parser cannot tell
a multi-label public suffix from a domain you own, so that part is yours to get right.

`explain --change-column CELL.COLUMN` is the measurement behind column- and
predicate-granular invalidation: it rewrites one column of one source frame and reports what
that cost, the way `--set` reports what turning a control costs. Given alongside `--set`, the
controls settle in their own pass first and the column change is the one measured — which is
how you ask what a data change costs at a threshold other than the manifest's default.

`explain --replace-source CELL=FILE` reads FILE in place of a csv or file source's own file,
through the path a scheduled refresh takes — its declaration, then the shape the app was
checked against — and reports what it cost: nothing for the same data, a pass and a patch for
new rows, and "not applied" with the reason for a file a refresh would refuse — a column the
app holds gone or retyped. A column added upstream is dropped and named, and a reorder of
columns absorbed, as a refresh does. It is how to price an upstream change before
it lands on a running server. FILE is relative to the current directory, not the manifest. A
refusal exits 0, since it is the answer; a gate asserts on `interaction.replaced_source.outcome`
in `--json`.

Everything else is the manifest, which is **trusted input from whoever deploys the app** — a
`csv =` path resolves against the manifest's own directory and is not otherwise constrained.
Treat a manifest like a program, because it is one: whoever can write it decides what the app
computes and which panes show it. Under `dagpane host` that goes further: a manifest's bytes
*are* the app's identity, so write access to the directory is deploy access.

`check` exiting non-zero is the gate to put in front of every deployment. It catches malformed
TOML, a CSV that is not there, a filter naming an input that does not exist, a pane naming a
cell that does not exist, duplicate names and cycles — before the process serves anything. It
reads the sources to do it, so run it where their credentials are.

### Credentials and the environment

**Keep credentials out of the manifest.** A manifest is a file people commit, so it names the
environment variable that holds a credential, and not the credential:

```toml
[[source]]
name = "orders"
refresh_secs = 300
[source.sql]
dsn_env = "DATABASE_URL"
query = "select region, amount, updated_at::text from marts.daily_orders"
watch = "updated_at"
```

| in the manifest | what the variable holds | read |
|---|---|---|
| `sql`: `dsn_env = "NAME"` | the connection string | at each connection |
| `http`: `bearer_env = "NAME"` | a token, sent as `Authorization: Bearer` | at each request |
| `http`: `header_env = { name = "X-Api-Key", env = "NAME" }` | the value of that header | at each request |
| `http`: `oauth = { …, client_secret_env = "NAME" }` | the client's secret, which a token is fetched with | when the token is about to expire |
| `bucket`: `access_key_env`, `secret_key_env`, `session_token_env` | an S3 key, and its session token if it has one; a Google HMAC key; `secret_key_env` alone, an Azure account's key | at each request |
| `bucket`: `credentials = "ambient"` | nothing you name: what the machine gives it, as below | when it is about to expire |

A variable that is not set is an error that names it, from `dagpane check` as well. A password, a
token or a key is never in an error, a log line, a metric or anything a page is sent; a
connection string is shown as `postgres://host:port/database`. A process keeps the environment it
started with, so a rotated secret needs a restart. `dsn = "…"` in the manifest still works, for a
manifest nobody commits.

**With a worker, these belong in the worker's environment and in no other.** A replica started
with `--snapshots` never looks at them, and starts without them. What both need is a way into the
store: *[The store](#the-store)*, below.

`credentials = "ambient"` signs with the identity of wherever the process runs. The first of
these that is set up is used, and if it then fails, the read fails: the next is not tried.

1. `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`, with `AWS_SESSION_TOKEN` if there is one.
2. A role for a service account (EKS): `AWS_WEB_IDENTITY_TOKEN_FILE` and `AWS_ROLE_ARN`,
   exchanged at AWS STS in `AWS_REGION`, else `AWS_DEFAULT_REGION`, else the source's `region`.
   `AWS_ROLE_SESSION_NAME` names the session, which is `dagpane` without it.
3. A role for the container: `AWS_CONTAINER_CREDENTIALS_RELATIVE_URI` (ECS) or
   `AWS_CONTAINER_CREDENTIALS_FULL_URI` (EKS Pod Identity), with
   `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE` or `AWS_CONTAINER_AUTHORIZATION_TOKEN`.
4. The instance's role, from the EC2 metadata service. `AWS_EC2_METADATA_DISABLED=true` leaves
   this one out.

One lookup serves every source in the process, and is renewed five minutes before it expires.
For a source, `AWS_REGION` chooses the STS endpoint and nothing else: a bucket that is not in
`us-east-1` still needs its `region` in the manifest. **It is the process's identity, so every
manifest the process loads can use it** — `SECURITY.md`, *Known weaknesses*.

Those four are for S3. A `gs://` bucket and an Azure container are read with a token, from the first
of these that is set up, held and renewed in the same way:

* **Google**: the file `GOOGLE_APPLICATION_CREDENTIALS` names (`service_account`, `authorized_user`, or
  `external_account` with its token in a file); `application_default_credentials.json` in
  `CLOUDSDK_CONFIG` or `~/.config/gcloud`; the metadata server, at `GCE_METADATA_HOST` if set.
* **Azure**: `AZURE_FEDERATED_TOKEN_FILE`, else `AZURE_CLIENT_SECRET`, for the application
  `AZURE_CLIENT_ID` in `AZURE_TENANT_ID`, asked for at `AZURE_AUTHORITY_HOST`; `IDENTITY_ENDPOINT` with
  `IDENTITY_HEADER`; instance metadata, for the identity `AZURE_CLIENT_ID` names or the only one.

A bucket given to `--snapshots` is signed for in the same order, and since no manifest describes
it, the rest of an S3 one comes from the environment too: its region from `AWS_REGION`, else
`AWS_DEFAULT_REGION`, and its address, when it is not Amazon's, from `AWS_ENDPOINT_URL_S3`, else
`AWS_ENDPOINT_URL`. The two address variables have no effect on a source, which names its
`endpoint` in the manifest.

`http` and `bucket` sources, and a bucket given to `--snapshots`, go through a proxy when
`ALL_PROXY`, `HTTPS_PROXY` or `HTTP_PROXY` names one, in that order and in either case, except for
the hosts in `NO_PROXY`. A request that carries a credential over plain `http`, which is allowed
only to this machine, never does. `sql` uses no proxy.

### What a `sql` source asks of your database

* **One connection for each read, and one read-only transaction in it.** A query that writes, or
  calls a function that does, is refused by the database. That is a guard against a mistake and
  not a boundary. The boundary is the role: give it `select` on what the page shows, and nothing
  else.

  ```sql
  create role dagpane login password '…';
  grant usage on schema marts to dagpane;
  grant select on marts.daily_orders to dagpane;
  ```

  ```sql
  -- MySQL and MariaDB
  create user dagpane@'%' identified by '…' require ssl;
  grant select on marts.daily_orders to dagpane@'%';
  ```
* **A statement is stopped after 30 seconds**, by the database, with
  `statement_timeout` in Postgres, `max_execution_time` in MySQL and `max_statement_time` in MariaDB. A
  source whose query needs longer says so: `timeout_secs = 120`. A connection is given up after
  10 seconds for each host the connection string names, or after what its `connect_timeout` says.
  An app that is starting asks twice, for the version and for the rows, so with nothing to talk to
  it takes 20 seconds to say so, and with a query that is too slow 60. Give whatever waits for it
  to start more than that.
* **On a schedule it runs your query to ask whether anything moved**, wrapped in a `count(*)` and
  the `max` of the `watch` column, and runs it again to read the rows when something did. Each
  process with a viewer asks for itself: four replicas are four times the queries. Behind a
  [worker](#pulling-each-source-once-dagpane-worker) it is asked once an interval, however many
  replicas there are. Point it at a table that is already aggregated, or raise `refresh_secs`.
* **It is encrypted when the connection string says `sslmode=require`**, and then the certificate
  and the host name are always checked: `require`, `verify-ca` and `verify-full` are one thing
  here. For MySQL and MariaDB the word is `ssl-mode=REQUIRED`, and `VERIFY_CA` and `VERIFY_IDENTITY` are
  the same thing. Without one, or with `prefer` or `disable`, it is plaintext. A managed database
  is usually signed by its provider's own authority. Download that bundle, put it beside the
  manifest and name it: `ca_file = "rds-ca.pem"`. It is read at each connection, so a new bundle
  needs no restart.
* **`max_rows` refuses a result with more rows than you meant.** There is no limit without it.

---

## Refreshing the data

There are two kinds of change, and they take two different paths: **new rows** in a source
the app already reads, which a running server can follow on its own, and **a new app** —
a manifest, or data that lost or retyped a column the app holds — which is a deploy.

### New rows: `refresh_secs`, followed by the server

```toml
[[source]]
name = "sales"
csv = "sales.csv"
refresh_secs = 300
```

`dagpane run`, `serve` and `host` all act on it. While anybody is viewing the app, every
`refresh_secs` the server asks the source the cheap staleness question — a file's mtime and
length, an `ETag`, a row count, a `watch` column's maximum — and only when the answer moved
does it read the rows. What happens next is the engine's ordinary behaviour applied to a new
kind of root:

* **The rows are read once and held once**, however many viewers there are. Each viewer's
  session moves onto the one new copy and lets go of the old, so the rows from before the
  refresh are freed as soon as the last viewer has moved — milliseconds, not the length of
  anybody's visit. A hundred viewers are still a hundred vectors of values over one
  allocation per source; it is simply a newer allocation.
* **Each viewer recomputes what reads the source, and nothing else**, at *their* filter: a
  control a viewer moved stays where they put it. Only panes whose view changed are sent, in
  a `reloaded` frame the page paints without being asked, and its stats line says
  `new data in sales` rather than claiming an interaction the viewer never made.
* **Rows identical to the last ones change nothing.** A nightly export that produced
  yesterday's numbers again is read — its version moved — then digested, found equal, and
  dropped: no viewer runs a pass and no frame is sent. A viewer whose panes the new rows do
  not move is sent nothing either.
* **A refresh changes rows, never their shape.** New rows are put in the shape the app holds
  — its columns, by name, in its order — so a column added upstream is dropped and named in
  the refresh's line, and a reorder of columns is absorbed. New rows that lost a column the app
  holds (or renamed it), or have it as a type it cannot be read as, are **refused**, and the
  app keeps the rows it had. Every cell was checked against those columns when the manifest
  compiled, and changing them is what a deploy, with `dagpane check` in front of it, is for.
  This closes, for scheduled refreshes, the gap the promotion gate below leaves open. A
  column blanked upstream — no value in any row, so read as another type — is refused too,
  rather than read as nulls: an export bug is a breakage to keep the old rows through. (A
  `[[source.column]]` declaration is more lenient, by design: a blank declared column is read
  as nulls of its declared type.) A refusal reaches the page as *refresh failing … sent rows
  missing a column this page reads*.
* **Two settings that work and can be wrong in the stale direction are said.** `dagpane check`
  warns about a `sql` source on a schedule with no `watch`: its version is the row count
  alone, so an `UPDATE` that keeps the count is never read. And a server logs, once per source,
  an `http` source whose server sends neither an `ETag` nor a `Last-Modified`: it is read whole
  on every tick, never stale and possibly expensive.
* **A source that cannot be read keeps its rows** and is tried again at the next interval.
  One API being down does not blank a dashboard with four sources.

Every refresh that moved something is a line on stdout, and every failure or refusal one on
stderr — repeated at each interval until the source is put right, because a dashboard that has
quietly stopped refreshing is the failure most worth being loud about:

```
dagpane: refreshed sales — sales reloaded 900 rows (9ec1083a213284ba → 2b117267d30067ab); 3 viewer(s) moved onto it
dagpane: refreshed sales — sales reloaded 900 rows (2b117267d30067ab → 77c0a1d5e9f3b402); dropped 1 undeclared column(s): channel; 3 viewer(s) moved onto it
dagpane: refresh of sales: sales — csv file sales.csv answered, but: its columns no longer hold the ones this app was checked against, [region: text, amount: float]: column `amount` is missing — held float; the source has 2 columns: region: text, value: float; a refresh may add or reorder columns, but not take away or retype one the app holds — redeploy to change it; keeping the rows it had
```

A log that nobody reads does not hold the server up. When what is behind stdout or stderr stops
reading, 1,024 lines are kept for it and the rest are dropped, and the first line after that says how
many: *… line(s) before this one were lost: nothing was reading them*.

A panic is said the same way: `dagpane: thread '…' panicked at …` with the file and line, and the
reason on the line after it. While the server serves, a panic ends the request, the connection or the
refresh it happened in, and not the process. As it starts, one ends the process, which exits 101. The
released binary carries no function names, so `RUST_BACKTRACE=1` adds a backtrace that says something
only in a build of your own.

Things worth knowing before relying on it:

* **It runs while somebody is looking.** Nobody viewing, no polling — under `host` that is the
  difference between polling every source of every resident app and polling the ones on a
  screen. The first viewer after a quiet spell is shown the rows last read and the source is
  checked at once, so a page that opens stale is corrected within one read. A
  [worker](#pulling-each-source-once-dagpane-worker) is what reads a source with nobody looking.
* **It is an interval, not a watcher.** A file that changes is seen within `refresh_secs`, not
  the moment it is written; one second is the floor, and `0` means one second. Set it from how
  often the data genuinely moves — a `sql` source is a query per interval while anybody is
  viewing.
* **Under `host`, a refresh replaces the app's resident copy**, under the same key: the next
  viewer opens on the new rows, and `--budget-mb` is spent against what the app now holds. A
  refresh that grows an app evicts others least-recently-opened first, as an admission would,
  and one that would not fit in the whole budget on its own is refused. Viewers of an app that
  was evicted while they were still looking at it keep being refreshed for as long as they stay.
* **Behind a front door, new rows go only to a token that still holds.** A connection whose
  token has expired — its `exp`, plus `--auth-leeway-secs` — is closed with code `4401` when
  new rows arrive, instead of being sent them, and stderr says whose:
  `dagpane: closed alice's connection to sales: their token expired before new rows arrived,
  so they were not sent them`. The bundled page keeps what it was last sent and asks the viewer
  to sign in again; see *What it does not cover* above for what such a connection still holds.
* **A refresh holds two copies of a source for a moment** — the rows being read and the rows on
  screen — so leave room under the memory limit for the largest scheduled source twice. *A
  moment* assumes every connection is reading. One whose client has stopped reading is stuck
  in a send and cannot be moved until it completes, so it keeps the rows it had until the write
  deadline drops it — 30 s by default, plus what a slow link would need for the frame; see *A
  connection that stops reading*.
* **`dagpane check` says which sources are scheduled**, one line each, before anything runs.

### A new app: a deploy

A manifest change, a change of columns, or a snapshot that replaces the manifest and its data
together is a deploy, and the supported shape is:

```
sync  →  check  →  swap the snapshot  →  restart
```

`examples/bucket/serve.sh` implements exactly that loop against S3, GCS, Azure Blob, rclone or
a local directory, and `examples/bucket/README.md` documents it. The order is the point: a
snapshot that will not compile never reaches a viewer, an unchanged bucket costs no restart,
and rollback is a symlink.

Know the gap the gate leaves, because it is not obvious. `check` compiles the manifest and loads
the sources, and it refuses a CSV that has lost a column that one of the app's *steps* or a `chart`
pane names. It does not look at what the other panes name: a column that only a `table`, `metric`,
`bar` or `line` pane asks for can go, and the app **compiles cleanly and that pane fails at run
time**, while the rest of the page keeps working. That is errors-as-values behaving correctly
(ADR-0004), and it is a good failure, but it is not one the promotion gate catches. Assert the
schema in the job that writes the data, where the producer is. `MIN_ROWS` in
`examples/bucket/serve.sh` covers the other case `check` may not see: a CSV that arrived as a header
with no rows under it.

A `chart` pane is the other way round. The gate catches it, and without the gate a restart after an
upstream rename does not start: the message begins ``pane `revenue`:`` and names the column. A
running server keeps its rows, as it does for every column the app holds.

**`dagpane refresh` is the gate for that loop**, and it runs in its own process against the
manifest rather than against a running server. It asks each source the same staleness
question a schedule does, re-reads only what moved, and reports what that cost. A source that
could not be read — or that lost or retyped a column the app holds — is a **non-zero exit**, because the thing that
runs this is a cron job and a cron job that cannot tell a failed refresh from a successful one
is one nobody notices has stopped.

```sh
dagpane refresh app.toml --json      # what would a refresh actually cost right now?
dagpane refresh app.toml --force     # read regardless: the cases a staleness check cannot see
```

`--force` is for exactly those cases — a file rewritten within its filesystem's timestamp
granularity at the same length, a server that sends no validator, a table whose row count did
not move. For a `sql` source, naming `watch = "updated_at"` closes the common one, because a
row count is unchanged by every `UPDATE`. A schedule has no `--force`: it is the case these
cannot see that a deploy, or a `watch` column, is for.

**Under `dagpane host` a *manifest* change needs no restart.** The manifest's bytes are the
app's key: the directory is read on every request it answers, so changed bytes mean a new key,
a recompile — which re-reads that app's sources — and the old graph evicted immediately, while
viewers of the other apps notice nothing. A data change without a manifest change is what
`refresh_secs` is for; an app that names none serves the rows it compiled with until its bytes
change.

**The client's refresh button is not any of this.** It re-renders the panes the session
already holds, which is why its stats line reports `visited: 0`.

A restart drops every open page. Viewers reconnect automatically and get a fresh first render
— and, since the client replays the control values held in its own URL, back to the view they
were looking at rather than to the manifest defaults.

---

## Pulling each source once: `dagpane worker`

```console
$ dagpane worker sales.toml --snapshots s3://acme-dash/prod
$ dagpane serve  sales.toml --snapshots s3://acme-dash/prod --origin https://sales.example.com
```

The same manifest and the same store, and as many of either as you like. The worker reads every
`http`, `sql` and `bucket` source of the manifest on its `refresh_secs`, whether or not anybody is
viewing, and publishes the rows to the store when they have changed. The replicas show what is in
the store and never ask the source, so they need none of its credentials. For a directory of apps
it is `dagpane worker ./apps …` beside `dagpane host ./apps …`. A source that several apps have is
read once, as often as the most impatient of them asks.

Each opens the admin port, 9787, so two of them on one machine need an `--admin-port` each: the
second otherwise stops with `0.0.0.0:9787: Address already in use (os error 98)`.

With Docker on one machine, [`deploy/compose`](deploy/compose/README.md) is a page and a worker
already. In Kubernetes it is `worker.enabled` in the
[Helm chart](deploy/helm/dagpane/README.md#a-worker).

### When to run one, and when not

Without one, every process reads the sources itself, and only while somebody is viewing. For one
replica that is all there is to want, and for a few it is fine if the source does not mind being
asked by each. Run a worker when:

* **the source should be asked once an interval**, however many replicas there are: a warehouse that
  bills by the query, an API with a rate limit;
* **the rows should be there before anybody looks**, because reading them takes longer than a person
  waits;
* **the processes people reach should hold no credentials** of the systems behind them;
* **a replica has to start while the source is down.** It starts on the rows published last.

What it does not do:

* **It does not read files.** A `csv` or `file` source is read by whoever serves the app, and a
  `push` source is filled by the program that embeds it. An app with nothing but these gains nothing
  from a worker, and the worker says so when it starts.
* **It is not a scheduler or a pipeline.** It reads sources on their `refresh_secs` and nothing else,
  and runs none of your cells: those run where the page is served, for each viewer. It writes to its
  store alone, never to a table or a bucket of yours, and the files in there are for dagpane to read.
  Rows that others should query belong in your warehouse, put there by what you already use.
* **It does not check the app.** A cell over a column that is not there is noticed by the replica, or
  by `dagpane check` in CI, which reads the sources and so needs their credentials there.

### The store

`--snapshots` takes a directory or a bucket.

**A directory** has to exist: a path that is not there is refused at start-up, since it is more often
a volume that was not mounted. The worker writes it and the replicas only read it, so mount it
read-only in them. The image runs the worker as user 65532, so `chown 65532:65532` it first. When the
worker and the replicas are on different machines it has to be a volume they share, such as NFS or
EFS. The tests of this project cover a directory on one machine, and a bucket, and no such volume.

**A bucket** is `s3://bucket/prefix`, on Amazon S3 or another store that speaks its protocol,
`gs://bucket/prefix` on Google Cloud Storage, or
`abfss://container@account.dfs.core.windows.net/prefix` on Azure. It takes no credentials in the
address. They are those of wherever the process runs, as
*[Credentials and the environment](#credentials-and-the-environment)* lists them, with an S3 bucket's
region in `AWS_REGION` and another store's address in `AWS_ENDPOINT_URL_S3`. The worker and the
replicas ask for different things, so give them different roles. On Google these are *Storage Object
User* for the worker and *Storage Object Viewer* for the replicas, and on Azure *Storage Blob Data
Contributor* and *Storage Blob Data Reader*. On S3, the worker's, which also needs whatever its
sources are read with:

```json
{ "Version": "2012-10-17", "Statement": [
  { "Effect": "Allow", "Action": ["s3:GetObject", "s3:PutObject", "s3:DeleteObject"],
    "Resource": "arn:aws:s3:::acme-dash/prod/*" },
  { "Effect": "Allow", "Action": "s3:ListBucket", "Resource": "arn:aws:s3:::acme-dash" } ] }
```

The replicas':

```json
{ "Version": "2012-10-17", "Statement": [
  { "Effect": "Allow", "Action": "s3:GetObject", "Resource": "arn:aws:s3:::acme-dash/prod/*" },
  { "Effect": "Allow", "Action": "s3:ListBucket", "Resource": "arn:aws:s3:::acme-dash" } ] }
```

The replicas list nothing and work without the second statement. It is there because S3 answers
`404` for a missing object only to somebody who may list, and `403` to anybody else, and a snapshot
that is not published yet should not look like a role that is wrong. **Put no `s3:prefix` condition
on it, in either policy**: a request for one missing object carries no prefix, and a worker that is
answered `403` for the first snapshot of a source never publishes one. Without the condition both
roles may list the names of everything in the bucket, so give the store a bucket of its own if that
matters. With a KMS key of your own, add `kms:Decrypt` to both and `kms:GenerateDataKey` to the
worker.

* **One prefix for each environment.** A snapshot is found by what the manifest says of its source —
  the URL, the query, the *name* of the variable the credential is in — and staging says the same as
  production. On one prefix each would show the other's rows. A worker that finds rows there which
  were read from somewhere else says so: *published until now from …, and by this worker from …*.
* **You can empty it at any time**, with everything running. A worker looks every 75 seconds whether
  each source it holds is still there, and reads the ones that are not. Its `/readyz` does not say
  meanwhile that anything is missing. Until a source is back, the pages keep its rows and say that
  refreshing fails, and a replica that starts has to wait. `dagpane worker … --once` fills the store
  without the wait.
* **No rule that deletes by age.** A source that does not change keeps its one snapshot for as long as
  that is true, and an expiry would take it away, again and again. The worker that holds the source
  notices within about 75 seconds and reads it again. A replica that starts before that waits for it
  as it does for a first snapshot, and says which file is gone. In a versioned bucket, expire the
  *noncurrent* versions, or every snapshot ever replaced is kept.
* **It cleans up after itself, but not after a manifest.** A snapshot goes ten minutes or more after a
  newer one took its place. A source you removed, or whose query you changed, leaves its last one
  behind until you empty the prefix.
* **A directory needs room for ten minutes of snapshots**, not for one of each source: a source that
  changes at every check of 30 seconds has some twenty there at a time. When the disk is full the
  pages say that refreshing fails, and it goes on by itself once old ones have been deleted, which
  can take 25 minutes.
* **What it asks of a bucket while nothing changes.** Each worker writes its heartbeat and lists the
  others' every 15 seconds, which is some 11 500 requests a day. For each source it holds, it reads one
  small object twice at every check, and once every 75 seconds when that is oftener, and writes it
  about once a minute, or once an interval when that is longer. About once a minute it also asks
  whether the rows are still there, with a `HEAD`. A replica reads the same small object every
  30 seconds, or every `refresh_secs` if that is less, while somebody is viewing. Rows are moved only
  when they have changed.
* **It holds your rows as they were read**, in Parquet and in the clear: `SECURITY.md`, *Known
  weaknesses*, has who should be able to read it and who to write it.

What is in it, for when you go looking: `v1/sources/<key>/` for each source, with a `status.json`
that says what was read, when, and what went wrong last, and the rows beside it; and `v1/workers/`,
a small file for each worker. The worker's `/healthz` says which key belongs to which source.

### How many to run

One pulls everything. Two keep the rows moving while one of them is replaced, and more share the
work. There is no leader and nothing to configure: workers with the same store and the same sources,
at the same intervals, divide the sources among them, each source to one worker. Workers whose
sources differ, as for a while in a rollout, share nothing: each reads all of its own.

A worker writes a heartbeat to the store every 15 seconds, and one whose last is 45 seconds old is
taken to be gone.

| what happens to a worker | its sources |
|---|---|
| it is stopped, with `SIGTERM` or `SIGINT` | another has them within 15 seconds |
| it is killed, or its machine is lost | within about a minute |
| it is started beside the others | it has its share within 15 seconds |
| it cannot reach the store for 45 seconds | it lets go of all of them, and starts again when it can |

While they change hands two workers may both read a source once. That costs a read, and no page
shows a wrong row for it. The first time a worker reads a source it reads all of it, moved or not, so
a restart costs one full read of each.

A worker looks for what another has published just before it publishes. If there are rows it did not
know of when its own read began, it drops its own, and reads the source again at its next check, or
15 seconds later when it has no `refresh_secs`. So the first to publish stands, and until then its
rows may be the older of the two. In a store that does conditional writes, as S3 does, that look is
exact. In a directory that several workers share, or in a store that has none, two can still publish
within the same moment. Then the last of them stands, which may be the older one as well, and its rows,
whole and that much older, stay until the next check of the source. One with no `refresh_secs` has no
next check, and keeps them until it is read again, by `--once` or by a worker that starts.

`--parallel`, 4 by default, is how many sources one worker reads at once. It holds the rows of a
source only while it reads them, so that number and your largest source decide its memory. A
`bucket` source with `select = "all"` is the exception, and keeps the objects it fetched, up to its
`max_bytes`.

### What happens when something fails

* **The source does not answer.** Its last snapshot stays and the pages keep those rows, with the age
  they have and a mark that refreshing them fails. The worker tries again after 30 seconds, or after
  `refresh_secs` if that is less, and waits twice as long each time, up to five minutes. So after a
  long outage the rows can be five minutes behind the source, unless you run `--once`. Its log says
  it once, and once when the source is back:

  ```
  dagpane: sales: orders — url https://feeds.example.com/orders.csv could not be reached: io: Connection refused (os error 111); its readers keep the rows of 2026-12-22 09:27:18 UTC
  dagpane: sales: orders — can be read again
  ```
* **Every worker is gone.** The pages keep their rows. After three or four minutes, or two to three
  intervals and a minute of a source read less than once a minute, they say that refreshing fails, and
  the replica's log says why: *no worker has checked it since …*. A replica that restarts meanwhile
  opens on the same rows.
* **The store does not answer.** The worker logs it and keeps trying, and publishes nothing. The
  replicas keep the rows in memory and say that refreshing fails. One that starts has nothing to
  start on, and waits; if the bucket or the directory does not exist, it stops with 1 at once.
* **The store takes no more rows**, because a disk is full or a role may not write. The source is
  reported as failing with *its rows could not be published* and why, though the origin answers.
* **There is more to read than time to read it in.** A source whose turn has not come for three
  intervals and a minute, and four minutes at least, gets no new promise, so its pages say that
  nobody has checked it. The worker says once *… take longer to read, 4 at once, than they may*, and
  what helps: a higher `--parallel`, another worker, or a longer `refresh_secs`.
* **A read never comes back.** After three intervals and a minute, and four minutes at least, it is
  reported as failing and stops counting against `--parallel`.
* **A replica starts before the first snapshot is there**, or while the rows of one are gone from the
  store. `serve` waits up to `--snapshots-wait-seconds`, 120 by default, for every source it cannot
  start without; then it exits with 1, naming them, and whatever supervises it starts it again. A
  store that does not answer holds it for five seconds longer at most. A source that declares its
  columns and has a `refresh_secs` is not waited for: its panes say it has not been loaded, and fill
  when it is. `host` does not wait. An app that needs a source nobody has published answers `503`
  with a page that tries again every five seconds, and the log says which source.

`docs/RUNBOOK.md` §23 to §27 start from what you see in each case.

### On a schedule of your own: `--once`

`--once` reads every source now, publishes what changed, and exits: `0` if every source was read and
its rows are in the store, `1` if one was not or a manifest in the directory is no good. The others
are published all the same. Where another worker publishes the same source meanwhile, the rows there
may be that one's, read since the run began.

```
30 5 * * *  dagpane worker /srv/apps --snapshots /srv/snapshots --once
```

In Kubernetes, `worker.schedule: "30 5 * * *"` in the chart makes a CronJob of it, and runs it once
at every install and upgrade that changes the worker as well. Without the chart:

```yaml
apiVersion: batch/v1
kind: CronJob
metadata: { name: dagpane-worker }
spec:
  schedule: "30 5 * * *"             # in the time zone of the cluster, nearly always UTC
  concurrencyPolicy: Forbid
  jobTemplate:
    spec:
      activeDeadlineSeconds: 3600    # or one read that never returns holds up every run after it
      backoffLimit: 3
      template:
        spec:
          restartPolicy: Never
          serviceAccountName: dagpane-worker
          containers:
            - name: worker
              image: mancube/dagpane:0.5.0
              args: [worker, /etc/dagpane, --snapshots, "s3://acme-dash/prod", --once]
              env: [{ name: AWS_REGION, value: eu-west-1 }]
              envFrom: [{ secretRef: { name: warehouse } }]
              volumeMounts: [{ name: apps, mountPath: /etc/dagpane, readOnly: true }]
          volumes: [{ name: apps, configMap: { name: dagpane-apps } }]
```

* **Give every source a `refresh_secs` all the same**, of the schedule's own interval. A replica looks
  for a newer snapshot only for a source that has one, every 30 seconds or sooner while somebody is
  viewing. The page then shows the age of the rows, too.
* **Nothing says the rows are late.** A source that a run could not read is marked on the page. But a
  run promises nobody that there will be a next one, so when the schedule stops the page goes on
  without a mark. Alert on the job.
* It takes no share of the sources and opens no port, so it can also run beside workers that stay up:
  that is how to have everything read *now*. It clears the time by which the next check was promised,
  because the workers that promised it may be the ones it replaces, and those that stay promise again
  at their next check or within 75 seconds, whichever is sooner. Should every one of them be lost for
  good in that time, no page would say that its rows are late: `DagpaneWorkerAbsent` does.

### Probes, and what readiness means

A worker listens on the admin port alone, `9787`, and like the replicas' that is not a port to
publish: it names your apps, their sources and the store.

* `GET /healthz` is `200` for as long as the process runs. Its body has every source with its key in
  the store, the worker that holds it and, for those this one holds, when it was last checked, how
  many rows it has and whether it is failing. `manifests_refused` has the manifests of a directory
  that cannot be used, and why.
* `GET /readyz` is `200` once a heartbeat has reached the store and **every source it was given has
  rows there**, whoever put them there and however old they are. Until then it is `503`, with what it
  waits for in `awaiting`. So a rollout stops at a query that has never worked, in any of its apps,
  with the old worker still running. It is `503` again once the store has not answered for 45
  seconds. A source that fails later does not make a worker unready, since replacing it would mend
  nothing.
* `GET /metrics` is under *[Metrics](#metrics)*.

```console
$ curl -s localhost:9787/healthz | jq -c '.sources[] | {app, source, key, held, rows, failing}'
{"app":"sales","source":"orders","key":"063f19173011419016ade99601b40ac2","held":true,"rows":3,"failing":null}
```

On `SIGTERM` it goes unready, starts no new read, gives the ones under way `--drain-seconds`, 5 by
default, and hands its sources over. Keep the supervisor's grace period above that. A read that is
cut off costs only itself: a snapshot is published whole or not at all.

### Alerts

Three things are worth being woken for, and [`monitoring/`](monitoring/README.md) has the rules:
nobody is pulling (`DagpaneWorkerAbsent`, or `DagpaneWorkerJobFailing` for a CronJob), a source is
failing (`DagpaneSourceFailing`), and the store refuses the workers (`DagpaneStoreErrors`).
`worker.yml` names your scrape job, and `worker-cronjob.yml` your CronJob, each with its namespace, so
edit them first, and load a copy of the file for each deployment that has a worker.
A replica's log repeats the worker's error for a source that fails. Watch the replicas as well as the
workers: rows that have lost or retyped a column the app holds are published all the same, with a
warning in the worker's log, and it is the replicas that refuse them. `dagpane_source_failing` is
then 1 on the replicas and 0 on the worker.

### Rolling out a change

A manifest named on the command line is read once, so a worker is restarted to see an edit. A
directory is read again every 15 seconds: a new manifest is pulled for, one taken away is dropped,
and one that no longer parses goes on as it last was, with a line in the log.

**A changed source is another source.** Its key is worked out from everything the manifest says of it
but its `name` and its `refresh_secs`: a new query, URL, `order_by` or declared column has no rows
until a worker has read it, and old and new replicas never mix the two. A change to the cells or the
panes needs nothing read. In this order nobody waits:

1. start a worker with the new manifest beside the old one, and wait for its `/readyz`;
2. roll the replicas;
3. stop the old worker.

The chart rolls both at once, and each by itself: an old pod goes when a new one of its own kind is
ready. The new replicas wait for the new worker, so nobody waits here either, but the old worker goes
at step 1 and not at step 3. From then on nobody reads a changed source as the old replicas know it.
Their pages keep its rows, and say that refreshing it fails after three or four minutes, or two to
three intervals and a minute of a source read less than once a minute. A rollout that goes through is
usually over before that. One whose new replicas do not start stays so: a cell that does not compile
stops them, and not the worker, which reads the sources and looks at nothing else. `helm rollback`
puts back a worker with the old manifest, and `dagpane check` before the upgrade finds such a cell.

Under `host`, with one directory for both, an app whose source changed answers `503` from the moment
the file is saved until the worker has read the new source: up to 15 seconds, and the time the read
takes.

A new version of dagpane is the same rollout, and nothing has to be done to the store.

### Clocks

Workers compare the store's own times with each other, so their clocks do not matter to who reads
what. A replica compares its clock with the time by which the worker said it would be back. Keep
the machines within two minutes of each other, which any machine running NTP is, or a replica says
that rows are late when they are not.

---

## Observability

Be realistic about what you get. There are metrics, under `serve`, `host` and `worker`. There is no
structured log, no request log and no trace exporter.

### Metrics

`GET /metrics` on the admin port answers in the text format Prometheus scrapes:

```yaml
scrape_configs:
  - job_name: dagpane
    static_configs:
      - targets: ["10.0.3.17:9787", "10.0.4.22:9787"]   # every replica, and every worker
```

[`monitoring/`](monitoring/README.md) has the alert rules and a Grafana dashboard for what
follows, and says when each alert fires. The [Helm chart](deploy/helm/dagpane/README.md) installs
both, with a `ServiceMonitor`, when you ask it to. `dagpane run` has no admin port, and so no
metrics, and neither has `dagpane worker --once`.

A scrape reads counters in memory: it asks no source for anything, and it is answered `200`
through a drain. Counters begin at 0 when the process starts. A series with fixed labels is there
from the first scrape, at 0, so a `rate()` sees its first event.

**Who is connected, and what it costs them.** Under `serve` and `host`.

| metric | type | labels | what it is |
|---|---|---|---|
| `dagpane_connections` | gauge | | pages connected now, one per open tab |
| `dagpane_connections_opened_total` | counter | | connections opened |
| `dagpane_connections_closed_total` | counter | `reason` | connections closed: `client_closed`, `connection_lost` (it ended and nobody said goodbye), `write_timeout` and `ping_timeout` (*A connection that stops reading*), `token_expired`, `lock_refused` (an embed whose lock the app would not honour), `going_away` (this process was stopping), `aborted` (a pass panicked) |
| `dagpane_requests_refused_total` | counter | `reason` | requests for a page or a socket turned away: `origin`, `unauthenticated`, `forbidden`, `embed`, and under `host` `unknown_app`, `outside_domains`, `compile_failed`, `digest_mismatch`, `over_budget`, and with `--snapshots` `unpublished` |
| `dagpane_passes_total` | counter | `kind` | passes run: `open` for a first render, `input` for a control moved, `refresh` for new rows, whether or not they moved a pane |
| `dagpane_pass_duration_seconds` | histogram | `kind` | how long a pass took, by the same `kind`: `open`, `input`, `refresh`. Not the network, and not the browser |
| `dagpane_cells_total` | counter | `outcome` | cells, by what a pass did with each: `evaluated`, `reused`, `set`, `failed`, `untouched`. The five add up to every cell of the app, once per pass |
| `dagpane_inputs_rejected_total` | counter | | messages from a page answered with a refusal: a value its control could not have produced, or a message that could not be read |
| `dagpane_sent_frames_total` | counter | | messages sent to pages |
| `dagpane_sent_bytes_total` | counter | | bytes in them, before WebSocket framing and TLS |

**How each source is doing.** `app` is the manifest's file name without `.toml`, and `source` is
the source's `name`. Under `host` an app has gauges while it is in memory. Its counters, and
when each of its sources was last checked, appear with the first request for it and stay.

| metric | type | labels | what it is |
|---|---|---|---|
| `dagpane_source_checks_total` | counter | `app`, `source`, `outcome` | times the source was asked: `unchanged`, `reloaded`, `failed`. The read an app starts with is one of them |
| `dagpane_source_failures_total` | counter | `app`, `source`, `reason` | checks that failed: `unreachable`, `unreadable`, `misconfigured`, `refused` (its rows no longer fit the app), `over_budget`, `internal` |
| `dagpane_source_failing` | gauge | `app`, `source` | 1 while the last check failed. The page goes on showing the rows it had |
| `dagpane_source_scheduled` | gauge | `app`, `source` | 1 while the source is being re-read on its schedule, which is while somebody is viewing it |
| `dagpane_source_rows` | gauge | `app`, `source` | rows in the frame being shown |
| `dagpane_source_data_timestamp_seconds` | gauge | `app`, `source` | when those rows were read, as Unix time |
| `dagpane_source_last_check_timestamp_seconds` | gauge | `app`, `source` | when the source last answered, moved or not |
| `dagpane_source_refresh_interval_seconds` | gauge | `app`, `source` | its `refresh_secs`; absent for a source that has none |

With a store of snapshots the same names mean this. On a **replica**, `data_timestamp` and
`last_check` are the worker's: when it read the rows and when it last asked the source, as written in
the store about once a minute. `failing` is 1 when the worker cannot read the source, when no worker
has checked it for too long, and when the store cannot be read. `checks` and `failures` count this
process's own looks at the store. On a **worker**, the gauges are there for the sources it holds, and
`scheduled` is 1 for each that has a `refresh_secs`, with viewers or without.

**What `host` holds**, and only under `host`.

| metric | type | labels | what it is |
|---|---|---|---|
| `dagpane_apps_resident` | gauge | | apps compiled and in memory |
| `dagpane_resident_bytes` | gauge | | what their sources hold: the figure `--budget-mb` is spent on |
| `dagpane_budget_bytes` | gauge | | `--budget-mb`, in bytes |
| `dagpane_apps_compiled_total` | counter | `outcome` | compiles, `ok` or `failed`. One that would not fit the budget is `failed`. With `--snapshots`, `unpublished` is one that had to wait for a worker |
| `dagpane_apps_evicted_total` | counter | `reason` | apps let go: `redeployed`, `over_budget`, `idle` |

**What a `worker` does**, and only under `worker`.

| metric | type | labels | what it is |
|---|---|---|---|
| `dagpane_worker_sources` | gauge | `state` | sources it was given: `held` by this worker, or `elsewhere`, which is by another or by nobody. One that several apps have counts once |
| `dagpane_worker_peers` | gauge | | workers with the same sources that are there now, this one included. 0 while it cannot reach the store |
| `dagpane_worker_pull_duration_seconds` | histogram | | how long a pull took: asking, reading if it moved, and publishing |
| `dagpane_worker_published_total` | counter | `app`, `source` | snapshots written |
| `dagpane_worker_published_bytes_total` | counter | `app`, `source` | bytes in them |
| `dagpane_worker_store_errors_total` | counter | `op` | requests the store refused or did not answer: `read`, `write`, `list`. A delete is a `write` |

**The process.**

| metric | type | labels | what it is |
|---|---|---|---|
| `dagpane_build_info` | gauge | `version`, `role` | always 1; `role` is `serve`, `host` or `worker` |
| `dagpane_ready` | gauge | | what `/readyz` says: 1, and 0 before a replica or a worker is ready and from the moment a drain begins |
| `process_start_time_seconds`, `process_resident_memory_bytes`, `process_open_fds` | gauge | | as every Prometheus client names them. On Linux only |
| `process_cpu_seconds_total` | counter | | the same |
| `dagpane_metrics_labels_dropped_total` | counter | | see below |

**What is not a label, on purpose.** Not the viewer, the `Host` asked for, a URL, a path, a
query, a manifest's digest, a control's value or the text of an error. Each would let requests,
or deploys, make series without end, or put on a port with no sign-in what belongs in the log. A
process keeps at most 500 pairs of app and source; checks of any further one are counted under
`app="other", source="other"`, and in `dagpane_metrics_labels_dropped_total`.

Four questions, as queries:

```promql
# How old are the rows people are looking at?
time() - dagpane_source_data_timestamp_seconds

# How long does moving a control take, at the 95th percentile?
histogram_quantile(0.95, sum by (le) (rate(dagpane_pass_duration_seconds_bucket{kind="input"}[5m])))

# What share of the cells does an interaction run?
sum(rate(dagpane_cells_total{outcome=~"evaluated|failed"}[5m])) / sum(rate(dagpane_cells_total[5m]))

# Which source is failing, on a page somebody has open?
dagpane_source_failing == 1 and dagpane_source_scheduled == 1
```

The second half of the last one matters. A replica asks a source only while somebody is viewing, so
what it last said stands after they have gone, and an alert on `dagpane_source_failing` alone
would go on for a page nobody has open. A worker asks with viewers or without, so there the same
query finds every failing source that has a `refresh_secs`. The shipped rules ask both. None of them fires on the age of the rows,
because only you know how old is too old for yours.

### What it prints

On start-up:

```
dagpane: Weekly business review — 14 cells, 9 panes
dagpane: heartbeat 25s — keep the idle timeout in front of this above that
dagpane: writes    30s per frame beyond what a 128 kbit/s link needs — a client that stops reading, or falls that far behind, is dropped
dagpane: answers   30s per ping beyond what a 128 kbit/s link needs — a client that stops reading, or goes, is dropped
dagpane: http://127.0.0.1:8787
```

…from `dagpane run`, plus the no-auth warning on a non-loopback bind. The three
lines in the middle are the liveness settings, which `serve` and `host` print as well, and each
says so when it is off. **The URL comes last, once its port is bound**, so only a process that
is listening prints one; `serve` and `host` print their addresses last for the same reason, and
a port that cannot be bound is an error naming the address instead (`docs/RUNBOOK.md` §2).
`--port 0` takes any free port, and the URL says which.

`dagpane host` prints the app count, the budget and the idle setting, then the names it answers
to, with one to try — before it binds, so with no scheme in it:

```
dagpane: names     <app>.localhost, <app>.example.com — e.g. ops.example.com; any other name, a bare <app> or an address gets 404
```

— and once bound, a line per app it found, at its `localhost` name
(`  http://sales.localhost:8787/   (sales.toml)`). Two warnings on stderr go with that `names`
line. A `--domain` that begins with one of the apps' names — `--domain sales.example.com`
beside `sales.toml` — is named before anything is bound: that app now answers at
`sales.sales.example.com`, and the warning suggests `--domain example.com`, which is almost
always what was meant. And a non-loopback bind with no `--domain` says, once bound, what that
leaves:

```
dagpane: warning — bound 0.0.0.0:8787 with no --domain, so each app answers only as
         <app>.localhost and every other name gets 404. A browser on another machine cannot
         open that name; any client that reaches this port can still send it. If these apps
         are published under a domain, pass --domain <that domain>.
```

With a front door configured you also get one line naming the key count, the issuer, the
audience and the access rule — which is worth reading, because it is the only confirmation that
the policy you meant is the policy that loaded.

**Almost nothing is printed per connection, per interaction or per error.** A cell that fails
sends its error to the pane that shows it and writes nothing to stdout. The exceptions are the
front door, the two deadlines, and a name `dagpane host` was not given. A **refused**
connection writes the reason to stderr, naming the app and the detail that is deliberately kept
out of the HTTP body:

```
dagpane: refused a connection to "sales": jane@example.com has no access to app "sales"
```

A connection **dropped** because its client stopped reading names the app and the deadline it
missed, and `docs/RUNBOOK.md` §13 and §14 have what to do about each:

```
dagpane: dropped a connection to sales: a frame waited 30.4s to be written, so its client had stopped reading or fallen behind
dagpane: dropped a connection to sales: a ping went 30.0s unanswered, so its client had stopped reading or gone
```

A **refused name** under `dagpane host` — a `Host` that is not `<app>.localhost` or
`<app>.<a --domain>` — gets its `404` and a line on stderr, so a forgotten `--domain` can be
read off the log rather than guessed from a page of `404`s (`docs/RUNBOOK.md` §15):

```
dagpane: refused Host "sales.example.com": no domain this host answers under contains it, so every name under "example.com" gets 404 (logged once per domain). If example.com is a domain you control and publish these apps under, pass --domain example.com
```

That is one line per **domain** — whatever follows the first dot — not per name, with one more
shared by every IP address and one shared by every bare name, and once 32 of those have been
logged the process logs no more of them: the name is chosen by whoever sent the request, and
they must not be able to choose how much this writes. For the same reason the hint is offered
only where what follows the dot could be declared, and always as *if you control it* — the name
in that line may be an attacker's.

An **accepted** connection is not logged, which is the audit gap `SECURITY.md` names. If you
need to know who opened what, that has to come from the layer in front.

`serve`, `host` and `worker` name the admin port as they start:

```
dagpane: probes    http://0.0.0.0:9787/healthz, /readyz, /metrics — do not publish this port
```

With `--snapshots`, `serve` says which sources it reads from the store, and what it waits for if one
is not there yet:

```
dagpane: snapshots bucket s3://acme-dash/prod — orders read from it, never from the origin
dagpane: waiting   up to 120 s for a worker to publish orders
dagpane:   orders — published
```

And a worker says who it is, what it holds, and each source once, when it first has it:

```
dagpane: worker    dagpane-worker-0-3f9c21d07ab4e865 — 3 source(s) of 2 app(s), at most 4 read at once
dagpane: holding 2 of 3 source(s); 1 other worker has the rest
dagpane: sales: orders — read in 4.1 s: 90210 row(s), published
```

After that it is quiet while all is well. A source that fails is one line when it starts and one when
it ends, and so is a store that does not answer, so the last line about a source is how it stands.

Two gaps that were in the source before 0.2.0 and are closed in it, stated because the sizing
advice that went with them was wrong. No release had either: `dagpane host` first ships in
0.2.0.

* **`dagpane host` now prints every eviction.** One line per app that leaves residency, naming
  the key, the reason and the bytes freed. The log was in memory and bounded and nothing in the
  binary read it, so an app disappearing was invisible from outside except as a slower next
  request. The reason is `Idle`, `OverBudget` or `Redeployed`. Up to 0.4.1 only `Idle` was
  printed; there, `/healthz` is where the other two show.

  ```
  dagpane: evicted orders@310de188b99091cf — OverBudget after 42 s idle, 1442864 byte(s) freed
  dagpane: evicted sales@732b83079d170591 — Idle after 3600 s idle, 23252 byte(s) freed
  ```
* **`--idle-minutes` now configures a sweep that runs.** `Host::sweep_idle` existed from the
  day `crates/host` did and was called only by that crate's own tests, so before the fix an app
  left residency on a redeploy or under budget pressure and **never for being idle** —
  whatever the flag said. The sweep runs at half the idle window, so an app leaves somewhere
  between `--idle-minutes` and one and a half times it. `--idle-minutes 0` turns it off, which
  is how `host` behaved before the fix.

  The old advice here was to *"size `--budget-mb` on the assumption that everything opened stays
  resident until the budget forces a choice."* That is no longer the assumption to size against,
  and it was the honest one only because the sweep was not running.

### What to watch

* **Liveness and readiness, under `dagpane serve`:** `GET /healthz` and `GET /readyz` on the
  admin port. These are the real ones — `/readyz` goes `503` the moment a drain begins, which
  is what takes a stopping replica out of the pool before its listener closes. `/healthz` also
  reports the digest of the manifest bytes this replica holds, which is how you check that a
  rollout finished rather than half-finished.
* **`dagpane host` answers the same two probes**, on its own `--admin-port`. `/readyz` is
  whether the process can compile and serve — not whether every app it holds is healthy, for
  the reason the endpoint section gives — and `/healthz` lists the resident apps with their
  digests and byte footprints, which is the fleet's version of the identity check above, and
  what each app's viewers hold, which is the memory the budget does not count.
* **Under `run` there are no probes**, and the best available substitute is
  `GET /` returning `200`. It is served from a static constant, so it proves the process is up
  and not that the graph is healthy.
* **A real readiness check before the port is open** is `dagpane check <manifest>` at start-up
  — as a container init step or a systemd `ExecStartPre`. Non-zero means do not promote. It is
  still worth having alongside the probes: it fails the rollout before anything is listening,
  where `/readyz` can only report a process that already compiled.
* **Whether an interaction is still cheap** is `dagpane explain --json` in CI, asserting on
  counts. That is the signal that catches a change making the page expensive, and it catches it
  before deployment rather than after. `examples/tools/verify.py` is a worked version.
* **Memory.** Given the profile in *Sizing*, RSS is the number most worth alerting on:
  `process_resident_memory_bytes`, or whatever already watches your processes.
* **Whether the data is moving**: `dagpane_source_failing`, `dagpane_source_scheduled` and the
  age of the rows, as above. A failing source leaves the old numbers on the page, so nobody
  reports it.
* **That there is a worker**, if you run one: `dagpane_build_info{role="worker"}` is there, and
  `dagpane_worker_store_errors_total` stands still. With none, the pages keep their last rows.
* **How many people are looking** is `dagpane_connections`, under `serve` and `host` both. For
  how many of them are on each app, `host`'s `/healthz` counts its sessions — one per viewer,
  from the upgrade until the server notices the socket has gone — and says what they hold. Under
  `run` nothing counts them.

If you need to see one interaction rather than their distribution, the `PassStats` the server
already sends every client is the data you want — it is on the wire, not in a log.

---

## Deployment shapes

**One person, one laptop.** `dagpane run app.toml`. Loopback, no proxy, nothing to configure.

**Several replicas behind a load balancer.** `dagpane serve app.toml --origin https://<name>`.
Every interface, probes on `9787`, and a drain before it stops. Replicas share nothing and
stick to nothing, so the count is yours to pick — what they must share is the same manifest
bytes and the same snapshot of the data, and `/healthz` is where you check the first of those.

**Several replicas, and one reader.** The same with `--snapshots <store>` on each, and
`dagpane worker app.toml --snapshots <store>` beside them, once or twice:
*[Pulling each source once](#pulling-each-source-once-dagpane-worker)*.

**A team, one host.** Run it as a systemd unit bound to loopback, and reach it over an SSH
tunnel or through an authenticating proxy that rewrites `Origin`. The bucket refresh loop can be
the unit's `ExecStart` directly. From 0.2.0 no `KillSignal=` is needed — `SIGTERM`, which is
what systemd sends by default, stops it gracefully; 0.1.1 needs `KillSignal=SIGINT`.

**Many apps, one process.** `dagpane host ./apps` routes on the `Host` header, and answers
only names it was given: `sales.toml` is served at `sales.localhost`, and at
`sales.example.com` once you pass `--domain example.com` — one label, the app, in front of a
declared domain. Any other name is a `404`, so behind a proxy on a real hostname `--domain` is
not optional. One port, one compiled graph per app however many viewers, and a byte budget
deciding what stays resident. This is also the shape where the `Origin` trap does not bite,
because the check compares against `Host` — see that section. Editing a manifest is the
deploy: the next request for it compiles the new bytes and evicts the graph it replaced, with
the other apps untouched. Put `dagpane check` in front of that edit, not after it.

**Containers.** The image is `scratch` plus one static musl binary — no shell, no package
manager, no libc — for `linux/amd64` and `linux/arm64` under one tag. There is nothing in it to
run a sync with, so mount the app directory rather than baking it in:

```sh
docker run --rm -p 8787:8787 -v "$PWD/app:/app:ro" \
  mancube/dagpane:0.5.0 serve /app/app.toml --origin http://localhost:8787
```

`serve` binds every interface already, which is what a container needs. The `--origin` is not
optional decoration: **without it the Origin allowlist is `http(s)://0.0.0.0:8787`, which no
browser sends**, so the socket is refused even over plain `localhost` and the page loads and
then does nothing. The start-up warning says so, and the upgrade probe from `docs/RUNBOOK.md`'s
*First five minutes* — `101` healthy, `403` refused — works as a deployment gate.

The no-auth warning still applies to any non-loopback bind without `--auth-jwks`. Pass it, or
put the authenticating layer in front, before the port is.

**It runs as user 65532, not root**, so it can read only what that user can. A manifest or a data
file that is not readable stops it at start-up with `Permission denied (os error 13)`: run the
container as whoever owns them, with `--user "$(id -u):$(id -g)"`, or give them to its user with
`sudo chown -R 65532:65532 app`. Both keep them private. `chmod -R a+rX app` works too, and lets every
user of the machine read what is in there: do that only when the rows are no secret and no manifest
has a password in its `dsn`. It writes nothing, so `--read-only` and `--cap-drop ALL` cost it
nothing. A worker with a directory for its store writes there, so mount that one writable, and give
it to user 65532 first, or to the one you named in `--user`. A named volume mounted at
`/var/lib/dagpane/snapshots` belongs to 65532 already.

**It can reach the network**, because the `http`, `sql` and `bucket` sources are compiled in. For
an image with no client in it, where policy asks for one, build it:
`docker build --build-arg FEATURES= -t dagpane:offline .` in this repository. It refuses a
manifest that names such a source.

**One machine, with monitoring.** [`deploy/compose`](deploy/compose/README.md) is a compose file
with a page and a worker, a demo to replace by your own app, and a Prometheus and a Grafana behind
`--profile monitoring`.

**Kubernetes.** [`deploy/helm/dagpane`](deploy/helm/dagpane/README.md) is a Helm chart: give it
the address people type and the manifests, and it writes the replicas, the probes, the two
Services, the Ingress, and a worker, the alerts and the dashboard if you want them.

```console
$ helm install sales deploy/helm/dagpane \
    --set 'origins={https://sales.example.com}' --set-file 'manifests.sales\.toml=sales.toml'
```

Without the chart, the shape depends on where the data is. An app whose sources are `http`, `sql`
or `bucket` needs its manifest in a ConfigMap and its credentials in the pod's environment, and
reads the rest itself. One that reads files needs them delivered: an init container syncs the
bucket into an `emptyDir` and runs `dagpane check` as its last step — a non-zero exit stops the
rollout and the previously running pods carry on serving — and the dagpane container mounts that
volume read-only. A new snapshot is then a rollout: a `CronJob` that syncs and then restarts the
Deployment. New rows in a source the app already reads need neither — name `refresh_secs` on it
and each pod re-reads it itself, as *Refreshing the data* describes, or a worker does for all of
them: a second Deployment of the same image with `args: ["worker", …]`, the same probes and no
Service. The credentials are then its alone. Set `runAsNonRoot`. The
image's user is 65532 and any other does as well; the binary is static and needs nothing from the
filesystem beyond the mounted app directory.

The image has no shell, so `exec` probes are not available — use HTTP probes against the admin
port, and **wire the two probes to the two different endpoints**:

```yaml
image: mancube/dagpane:0.5.0
args: ["serve", "/app/app.toml", "--origin", "https://panels.example.com",
       "--drain-seconds", "10"]
ports:
  - { name: http,  containerPort: 8787 }
  - { name: admin, containerPort: 9787 }   # NOT in the Service
startupProbe:                              # without --snapshots, the sources are read first
  httpGet: { path: /healthz, port: admin }
  periodSeconds: 2
  failureThreshold: 150
livenessProbe:
  httpGet: { path: /healthz, port: admin }
readinessProbe:
  httpGet: { path: /readyz,  port: admin }
  periodSeconds: 2
terminationGracePeriodSeconds: 30          # > drain-seconds, with room for in-flight work
```

`--drain-seconds` should exceed `periodSeconds × failureThreshold` — that product is how long
the kubelet may take to see the `503`. Pointing **both** probes at `/readyz` is the mistake
worth naming: the drain would then fail the liveness probe too, the kubelet would conclude the
process had hung, and it would `SIGKILL` the pod in the middle of the drain it asked for.

With `--snapshots` the admin port opens at once, and while the replica waits for its first rows
`/healthz` is `200` and `/readyz` `503`, so these probes are right for it as they are.

Leave the admin port out of the `Service` people reach and out of any `Ingress`. The kubelet
reaches a container port directly and does not need one. Prometheus can scrape the pods directly
too, or through a `ClusterIP` Service with nothing but that port, which is what the chart does. That
keeps it from the outside. Every pod in the cluster can still read it until a NetworkPolicy says who
may, and the chart writes one when `networkPolicy.enabled` is set.

---

## Upgrading and rolling back

The binary and the app are independent artefacts, and the app is the one that changes daily.

* **Rolling back the data** is `ln -sfn` at a previous snapshot plus a restart —
  `examples/bucket/serve.sh` keeps the last `KEEP` snapshots by content digest for this.
* **Rolling back the binary** is a tag change. There is no on-disk state and no schema — a worker's
  store can be emptied at any time, and is filled again — so moving between patch versions in
  either direction is just a restart. Rolling back across a
  minor version also needs a command line and a manifest the older binary accepts: 0.1.1 has
  only `check`, `graph`, `explain` and `run`, its `run` takes only `--port` and `--host`, and it
  refuses anything else — `serve`, `host`, `--origin`, `--auth-*` and the liveness flags
  included. It refuses manifest keys it does not know as well, so an app that uses anything
  0.2.0 added to the manifest does not load on it.
* **Before upgrading the binary**, run `dagpane check` and `dagpane explain --json` on your real
  manifests with the new binary and compare the counts. A change that alters what an
  interaction costs is exactly what those counts exist to catch — the project gates its own
  published counts the same way, in `.github/workflows/ci.yml`.

### Upgrading to 0.5.0

Every manifest key, command and flag of 0.4.1 is still there, and `dagpane worker` and
`--snapshots` are new and yours to leave alone: without them, every process reads its sources as
before. These behave differently.

**If you run the image**

* **It runs as user 65532, and 0.4.1 ran as root.** A manifest or a data file only root can read
  now stops the start: `dagpane: /app/app.toml: Permission denied (os error 13)`. `host` stops on a
  directory it cannot list, `cannot list /app: …`. It starts with a manifest it cannot read, warns
  of it in the log, and answers `404` for that app. Run the container as the files' owner with
  `--user "$(id -u):$(id -g)"`, or give them to its user: `sudo chown -R 65532:65532`. Where the
  files are no secret, `chmod -R a+rX` does as well: it lets every user of the machine read them.
* **It can reach the network.** 0.4.1's image refused a manifest with an `http`, `sql` or
  `bucket` source; this one reads it. Nothing is asked until a manifest names one. If that
  refusal was part of your policy, build the image with `--build-arg FEATURES=`.
* It is published for `linux/arm64` too, so a machine of that kind now pulls a native one.

**If a source is `sql`**, which until now took a build of your own

* **A query is stopped after 30 seconds. 0.4.1 waited for as long as it took.** A source whose
  query is slower than that fails at start-up, or keeps its old rows on a schedule, with *the
  database stopped the query after 30 s, the source's `timeout_secs`*. Time your queries first —
  including the one that asks whether anything moved, which is your query inside a `count(*)` —
  and give a slow source `timeout_secs = 120`, or whatever it needs. 0.4.1 refuses that key, so
  the manifest and the binary change together.
* **It runs in a read-only transaction.** A query that calls a function that writes — `nextval`,
  one of your own that logs — worked, and is now refused: *the query writes, and a source only
  reads*.
* **A connection is given up after 10 seconds**, unless the connection string says otherwise in
  `connect_timeout`. 0.4.1 waited as long as the system does. An app that is starting tries twice
  before it stops.
* **An encrypted connection works, and is always verified.** 0.4.1 spoke only plaintext, so a
  string with `sslmode=require` could not connect at all. One with no `sslmode`, or with
  `prefer`, still connects in plaintext: add `sslmode=require` if the server offers it.
* **A connection string that cannot be used says why**, and quotes none of itself. A password with
  an `@` that is not written `%40`, and an option dagpane does not take, `sslrootcert` for one, did
  not work in 0.4.1 either. The message now says what to write instead.

**If a source is a `bucket`**, likewise

* **Directories that begin with `_` or `.` are no longer read**, whatever `match` says: the
  `_temporary/` of a write under way was being counted. `_date=2026-12-01/` still is, being a
  partition. To read a hidden directory, name it in the `uri`.
* **`select = "all"` over a Delta Lake or Apache Iceberg table is refused.** It was read as loose
  files, with the rows the table had since deleted or replaced.
* **`select = "all"` over CSV objects joins their columns.** A column missing from one object is
  null in its rows, and a type is decided over all of them. 0.4.1 refused objects that differed.
* **`max_rows` holds for CSV**, one object or all of them. 0.4.1 ignored it there, so a source that
  is over the number it names is now refused.
* **`select = "all"` keeps the objects it fetched** and fetches only new ones, up to eight at a
  time. They are held beside the rows, up to the source's `max_bytes`. Give the process that much
  more memory, and see `--budget-mb` below.

**If a source is a file or a URL**

* **An `http` answer that is JSON needs `format = "json"`.** 0.4.1 read it as CSV, mostly as a table
  with no rows in it. It now stops the start, compressed or not, with the line to add.
* **`timeout_secs = 0` on an `http` source is refused.** It made every request time out.
* A CSV that begins with a byte-order mark loses it. If a manifest names its first column with
  the mark in front, to get around that, take it out.
* A file that is gzip or zstd is decompressed, whatever it is called. It was an error.
* Two failures changed their name on the page: a CSV that is not UTF-8 is now *unreadable* and
  not *unreachable*, and a response cut off half-way is the other way round.

**Under `host`**

* **The budget counts the objects a bucket source keeps** as well as its rows, so an app over
  many objects may be evicted, or refused, where it was not. Raise `--budget-mb`, or lower that
  source's `max_bytes`.
* Every eviction is a line on stdout, where 0.4.1 printed only the idle ones.

**On the admin port**

* **`/metrics` is new, on a port you may already have open.** It has no sign-in and names your
  apps and their sources. Check who can reach 9787 before you upgrade.
* The start-up line that names the port says `/healthz, /readyz, /metrics`, if anything reads it.

**If you give an app its first `chart` pane**

* **A page that was opened on 0.4.1 has to be reloaded once.** It comes back by itself after the
  upgrade, as it always did, but what draws a chart is in the page, and it has the old one. Until
  then it says *this client cannot draw a chart pane* where the chart goes, and the rest of it works.
  Remember the screens nobody sits at.

**In the log and in CI.** A TOML mistake inside a `[[source]]` is reported by its line's number
and not its text, because that line may hold a credential.

**Going back to 0.4.1** needs a manifest 0.4.1 accepts, and it refuses a key it does not know.
Those new in 0.5.0 are `timeout_secs`, `dsn_env`, `ca_file` and `max_rows` on `sql`, `header_env`,
`pages`, `oauth` and `body` on `http`, `credentials`, `last` and `partitions` on `bucket`, `select`,
`match` and `last` on `file`, `records`, `separator`, `decimal`, `changes`, the `json` formats, a `filter` in
quotes, `having` in a SQL cell, the aggregate `list`, a table's `browse` and `columns`, a pane's `chart` and a
theme's `palette`. It also refuses `max_rows` on a CSV read by `file` or `http`, and `max_bytes` on
one read by `file`. Keep the old manifest until you are sure. Nothing on disk has to be undone. If
you have started a worker, 0.4.1 has none: its replicas refuse `--snapshots`, and need the sources'
credentials again.

## See also

* `docs/RUNBOOK.md` — symptom first, when something is already wrong.
* `SECURITY.md` — the threat model and the full list of known weaknesses.
* `deploy/helm/dagpane/README.md` and `deploy/compose/README.md` — running it in Kubernetes, and
  on one machine.
* `monitoring/README.md` — the alerts and the dashboard.
* `BENCHMARKS.md` — where the sizing numbers came from, and how to reproduce them.
* `ARCHITECTURE.md` — why a source is one allocation however many viewers, §2 on what CI greps
  for, and §6 on the frame
  seam and its two backends.
* `docs/CUSTOMISING.md` — every manifest option, including which source forms need which
  build features.
* `examples/bucket/README.md` — the refresh loop, working.
