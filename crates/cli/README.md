# dagpane-cli — the `dagpane` binary

Ten commands, and the ordering of `check` to `run` is deliberate. Nothing is decided in this
crate: it parses arguments, calls `dagpane-app`, and formats. A number printed here is a number
some test in `dagpane-core` already asserted.

| command | what it answers |
|---|---|
| `new` | what does a dashboard over this file look like? Writes `<dir>/app.toml` from a CSV, JSON, NDJSON or Parquet file, compiled before it is written. `--records data.items` says where the rows are in a JSON file that is not all rows. |
| `check` | is this app well-formed? Exits non-zero and names what is wrong. Also reports the **cut**, for an app that placed any cell with `place = "client"`: how wide the frontier is, and how many controls would need no network. |
| `graph` | what will the runtime actually do — before it runs. `--format text\|mermaid\|json`. |
| `explain` | what did this one interaction cost? `--set`, and `--change-column` and `--replace-source` for what the *data* moving costs. |
| `run` | serve it, here, now. Loopback, a URL printed, and you to stop it. |
| `serve` | serve it as one replica of however many. Every interface, `/healthz`, `/readyz` and `/metrics` on a listener you do not publish, a drain that goes unready before it stops accepting, `SIGTERM`, and the origins you publish it at. |
| `refresh` | re-read the sources and print what that cost. `--force`, `--watch`. |
| `host` | serve every manifest in a directory from one process, routed by the `Host` header. Operated like `serve`: probes, metrics, a drain, and an idle sweep that actually runs. Readiness is whether this process can compile and serve — **not** whether every app it holds is healthy. |
| `worker` | read the `http`, `sql` and `bucket` sources of one or many manifests for everybody who serves them: on each one's `refresh_secs`, viewers or none, into the directory or bucket `--snapshots` names. `serve` and `host` with the same `--snapshots` show what is there and never ask the source. `--once` does it now and exits. |
| `export` | write it as static files with the engine compiled into the page — no server. |

`check` and `graph` are only possible because the edges are written down rather than
discovered while evaluating: a runtime that finds its dependencies mid-pass has no structure
to print, nothing to diff in review, and nothing for CI to assert on. Placement is the newest
thing that rides on it: whether a cut is admissible is a question about **edges**, so it is
decided by structure and never by data.

That is a statement about the *check*, not about the command. `check` compiles the app, and
compiling loads every source — so an unreadable CSV stops it before it reaches placement at
all. `graph` is the one that answers a structural question without executing a cell.

`check` says on every placed app that **no command here serves a split yet** — `run`, `serve`
and `export` evaluate every cell on their own side whatever `place` says. ADR-0008 says why that
is written down rather than quietly implied.

## Architecture

```mermaid
flowchart TD
    args["args — clap<br/>parsing only, nothing decided"]
    load["dagpane_app::load<br/>TOML in, a checked App out"]
    check["check<br/>counts and an exit code"]
    graphcmd["graph<br/>text · mermaid · json"]
    explain["explain<br/>one pass, printed"]
    run["run<br/>hands off to dagpane-serve"]

    args --> load
    load --> check
    load --> graphcmd
    load --> explain
    load --> run
    explain -->|"--json: the same Trace<br/>the server sends a browser"| ci["the CI gate that fails<br/>when the counts move"]
```

## Event flow

```mermaid
sequenceDiagram
    participant U as You
    participant E as explain
    participant A as AppSession
    participant T as Trace

    U->>E: dagpane explain app.toml --set min_amount=400
    E->>A: open, then full_views() — the first render
    E->>A: set every --set in ONE pass
    A->>T: commit()
    T-->>E: steps: set · ran · reused · failed
    E->>E: subtract the touched cells from the graph<br/>to name the ones never looked at
    E-->>U: the transcript, or --json for a gate
```

Everything printed is read out of a `Trace` and a patch. There is no instrumentation here and
no second code path.

## Quickstart

```console
$ dagpane check examples/sales.toml
dagpane: Sales explorer — 11 cells (2 inputs, 8 computed), 7 panes
  1 data source(s) loaded at start-up and shared by every session
  ok

$ dagpane explain examples/sales.toml --set min_amount=400
dagpane: Sales explorer — 11 cells, 7 panes
first render: 8 of 11 cells evaluated

set min_amount = 400
  epoch 2 — looked at 8 of 11 cells
    set      min_amount
    ran      filtered             changed
    ran      order_count          changed
    ran      region_totals        changed
    ran      channels             same value — nothing below it ran
    ran      top_orders           same value — nothing below it ran
    ran      revenue              changed
    reused   channel_count        its inputs had not moved
  3 cell(s) never looked at: sales, region, all_time_revenue
  patch: 3 of 7 panes — revenue, order_count, region_totals

$ dagpane run examples/sales.toml
dagpane: Sales explorer — 11 cells, 7 panes
dagpane: heartbeat 25s — keep the idle timeout in front of this above that
dagpane: writes    30s per frame beyond what a 128 kbit/s link needs — a client that stops reading, or falls that far behind, is dropped
dagpane: answers   30s per ping beyond what a 128 kbit/s link needs — a client that stops reading, or goes, is dropped
dagpane: http://127.0.0.1:8787
```

`--set` asks what a *control* costs. `--change-column CELL.COLUMN` asks what the **data**
moving costs — it rewrites one column of one source frame and reports the same figures:

```console
$ dagpane explain examples/apps/19-wide-telemetry.toml --change-column metrics.disk_sdb_write_ops
changed column `disk_sdb_write_ops` of `metrics` — 1 of 122 columns (a synthetic edit: every value in it nudged, the frame's shape held)
  epoch 2 — looked at 10 of 11 cells
  changed 1 column of a 122-column frame; recomputed 0 of 11 cells
  patch: 0 of 9 panes — nothing to send
```

The table changed and nothing ran, because no column any cell reads had moved. Give both and
the controls settle in their own pass first, so the column change is still the one thing
measured — which is how you ask what a data change costs at a threshold other than the
manifest's default:

```console
$ dagpane explain examples/apps/19-wide-telemetry.toml --set busy_cpu=40 --change-column metrics.cpu0_user
  changed 1 column of a 122-column frame; recomputed 0 of 11 cells

$ dagpane explain examples/apps/19-wide-telemetry.toml --set busy_cpu=35 --change-column metrics.cpu0_user
  changed 1 column of a 122-column frame; recomputed 4 of 11 cells
```

Three cells filter on `cpu0_user` and every value in it moved. At a floor of 40 the same 129
of 204 rows clear it before and after, so none of them can have a different answer; at 35,
three rows cross. A fourth cell *ranks* by that column and averages memory over the top ten;
it sleeps through both, because nudging every value leaves the ranking standing. The edit is synthetic — every value nudged, the frame's shape held — and the
output says so. A column that is entirely null is an error rather than a misleading zero.

`--replace-source CELL=FILE` asks the question an upstream team's rewrite poses: read FILE in
place of the source's own file, **the way a scheduled refresh reads it** — the same format,
the same columns, the same declaration and the same shape check — and report what it cost.
A file with the same data costs nothing; a column added upstream is dropped and named, as a
refresh drops it; and one a server would refuse — a column the app holds gone or retyped — is
refused here. FILE is relative to the current directory, not the manifest:

```console
$ dagpane explain examples/apps/21-orders-churn.toml --replace-source orders=orders-plus-one-row.csv
replaced `orders` with orders-plus-one-row.csv, read the way a scheduled refresh reads it
  read 20001 rows
  epoch 2 — looked at 8 of 9 cells
  ...
  patch: 0 of 7 panes — nothing to send

$ dagpane explain examples/apps/21-orders-churn.toml --replace-source orders=orders-with-a-channel.csv
  ignored 1 column(s) the app does not hold: channel
  read 20000 rows — the same data the app holds, so nothing was built and no cell ran; 0 of 7 panes were sent

$ dagpane explain examples/apps/21-orders-churn.toml --replace-source orders=orders-without-updated-at.csv
  not applied: ... column `updated_at` is missing — held text; ...
  the page keeps the rows it had; no cell ran, and 0 of 7 panes were sent
```

One appended row reran every cell — a row count is part of every cell's key — and sent
nothing, because nothing on the page changed. `--set` settles the controls first, as with
`--change-column`; the two data questions are one at a time.

A refusal is the answer being measured, so `explain` still exits 0. With `--json` the report's
`interaction.replaced_source` holds `cell`, `file`, `outcome` (`applied`, `same` or
`not_applied`), with `rows` and `ignored` (the columns dropped) for the first two and `reason`
for the last: a gate that must fail on a refused file asserts on `outcome`, not on the exit
status. A FILE that is not there fails the command.

`--json` emits the same figures for a CI gate to assert on; this repository's own CI does
exactly that and fails the build when they move.

`tests/e2e.rs` runs the commands as a user does and asserts on what they print: the one-shot
commands' text quoted here; no URL from a serving command that could not bind its port; and,
from one that could, an answer at every address it printed.
`tests/liveness.rs` starts `run`, `serve` and `host` for real and checks, over real sockets, that
`--heartbeat-seconds`, `--write-timeout-seconds` and `--ping-timeout-seconds` each reach the
server at the number given. What each setting does once it is there is `dagpane-serve`'s to
test. Its three tests take about six seconds when they can run at once, on three cores or more,
and about three times that on one.
`tests/worker.rs` runs `dagpane worker`, and `tests/snapshots.rs` runs `serve` and `host` over a store:
what each prints, what it waits for, what it exits with, and which mistakes in a command line are
refused. The feature is `snapshots`, on by default; a store in a bucket also needs `bucket`, which
the published image has.

```sh
cargo test -p dagpane-cli
```
