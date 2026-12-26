#!/usr/bin/env python3
"""Compile every example app and assert that one interaction on it is actually cheap.

    python3 examples/tools/verify.py                  # uses ./target/release/dagpane
    DAGPANE=/usr/local/bin/dagpane python3 examples/tools/verify.py

This is a gate, not a demo. `dagpane check` alone proves an app compiles; it does not prove
the app is worth building this way. So for each app this runs one representative interaction
through `dagpane explain --json` and asserts both halves of the claim the examples are here
to make:

  * something was SKIPPED — at least one cell downstream of nothing that moved was never
    looked at, and fewer panes went on the wire than the app has;
  * something was SHOWN  — at least one pane did go on the wire, because an interaction that
    changes nothing visible is a broken example, not an efficient one.

An app that fails the first assertion is one where every cell hangs off every control, which
is a page that would have been honest as a full rerun. An app that fails the second has a
control wired to nothing. Both are example bugs, and both are silent without this script.

Exits non-zero on the first failure, so it can be a CI step.
"""

import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
APPS = ROOT / "apps"
DAGPANE = os.environ.get("DAGPANE") or str(ROOT.parent / "target" / "release" / "dagpane")

# One representative interaction per app: the control a reader of the guide would reach for
# first. Keep these in step with the `[[input]]` names — a typo here is a hard error from the
# binary rather than a silently skipped check.
INTERACTIONS = {
    "01-funnel.toml": ["device=mobile"],
    "02-experiment.toml": ["cohort=2026-07"],
    "03-cohort.toml": ["funnel_step=subscribe"],
    "04-campaigns.toml": ["min_spend=400"],
    "05-pipeline-freshness.toml": ["late_after_hours=4"],
    "06-data-quality.toml": ["max_null_pct=2"],
    "07-warehouse-spend.toml": ["min_scanned_gb=10"],
    "08-schema-drift.toml": ["name_like=account"],
    "09-deploys.toml": ["environment=staging"],
    "10-slo-burn.toml": ["min_burn_pct=50"],
    "11-ci-builds.toml": ["min_seconds=300"],
    "12-capacity.toml": ["cpu_ceiling=60"],
    "13-weekly-review.toml": ["region=north"],
    "14-team-throughput.toml": ["kind=incident"],
    "15-unit-economics.toml": ["plan=scale"],
    # The margin floor rather than the plan, deliberately: it is the interaction that shows
    # the per-row arithmetic staying put while the judgement over it moves.
    "16-margins.toml": ["target_margin=70"],
    # The deploy side rather than the SLO side: it is the interaction that shows one control
    # reaching one half of a join and provably not the other.
    "17-service-risk.toml": ["environment=staging"],
    # The deploy side again, and for the same reason: it is the control that reaches one half
    # of a join written in SQL and provably not the other.
    "18-team-load.toml": ["environment=staging"],
    "19-wide-telemetry.toml": ["busy_cpu=40"],
    # Placed, and checked here for the same reason as every other app: a cut changes WHERE
    # cells run and must not change WHAT they compute. `dagpane explain` runs the whole graph
    # in one process whatever the placement says, so these counts are the undivided ones —
    # which is the point. If a `place` line ever started changing them, this row would move.
    "20-placed.toml": ["min_amount=400"],
    "21-orders-churn.toml": ["min_amount=800"],
    "22-orders-feed.toml": ["region=north"],
    # The plan rather than the tag: it is the control the comparison between plans is fenced
    # off from.
    "23-support-tickets.toml": ["plan=business"],
    "24-chart-gallery.toml": ["region=north"],
    "25-click-through.toml": ["regions=north,south"],
    "26-account-book.toml": ["plan=scale"],
    # The app every number in the top-level README is measured on. Included so a change to
    # the engine that breaks the headline example fails here too.
    "../sales.toml": ["min_amount=400"],
}


# The workshop's acts, in order, each with the counts `examples/workshop/README.md` prints: what
# `explain --replace-source` reports for the file the act writes, against the live file as the
# acts before it left it. (act, manifest, outcome, cells run, panes sent, columns ignored, apply).
# `ordered.toml` is `orders.toml` with act 5's one line uncommented; `undo` puts back the file the
# act before it replaced, as the README's reader does after watching the page refuse it.
WORKSHOP = [
    ("reexport", "orders.toml", "same", 0, 0, [], True),
    ("restamp", "orders.toml", "applied", 0, 0, [], True),
    ("fix-order", "orders.toml", "applied", 1, 1, [], True),
    ("rescale", "orders.toml", "applied", 0, 0, [], True),
    ("unordered", "orders.toml", "applied", 7, 5, [], False),
    ("unordered", "ordered.toml", "same", 0, 0, [], True),
    ("add-column", "ordered.toml", "same", 0, 0, ["channel"], True),
    ("drop-column", "ordered.toml", "not_applied", 0, 0, None, True),
    ("undo", None, None, None, None, None, True),
    ("new-day", "ordered.toml", "applied", 7, 6, [], True),
]


# The changes `examples/README.md` has its reader append to 22-orders-feed's file, in order, each
# with what it says they cost: (what, line, outcome, rows left, cells run, panes sent).
_DELIVERED = (
    '{"op":"u","source":{"lsn":27000000},"after":{"id":54,"region":"east",'
    '"status":"delivered","amount":454.59,"placed_at":"2026-08-04T07:12:00Z"}}'
)
_DELETED = '{"op":"d","source":{"lsn":27000001},"before":{"id":54}}'
FEED = [
    ("delivered", _DELIVERED, "applied", 59, 6, 4),
    ("deleted", _DELETED, "applied", 58, 5, 3),
    # The first line again, after the delete: an older change, so the order stays deleted.
    ("late", _DELIVERED, "same", 58, 0, 0),
]


def feed():
    """Append the README's changes to a copy of the feed and check what each one costs."""
    print("\ndagpane: the change feed, line by line\n")
    failures = []
    readme = (ROOT / "README.md").read_text(encoding="utf-8")
    with tempfile.TemporaryDirectory() as tmp:
        tmp = pathlib.Path(tmp)
        (tmp / "apps").mkdir()
        (tmp / "data").mkdir()
        app = tmp / "apps" / "22-orders-feed.toml"
        live = tmp / "data" / "orders_changes.ndjson"
        shutil.copyfile(APPS / app.name, app)
        shutil.copyfile(ROOT / "data" / live.name, live)
        for what, line, *want in FEED:
            if line not in readme:
                failures.append(f"feed {what}: README.md no longer has the line `{line}`")
            grown = tmp / "next.ndjson"
            grown.write_text(live.read_text(encoding="utf-8") + line + "\n", encoding="utf-8")
            out = run(["explain", str(app), "--replace-source", f"orders={grown}", "--json"])
            if out is None:
                failures.append(f"feed {what}: explain failed")
                continue
            i = json.loads(out)["interaction"]
            ran = sum(1 for s in i["trace"]["steps"] if s["outcome"] == "evaluated")
            got = [i["replaced_source"]["outcome"], i["replaced_source"].get("rows"), ran,
                   len(i["panes_sent"])]
            print(f"  {what:<12} {got[0]:<12} rows {got[1]}  ran {ran}  sent {got[3]}")
            if got != want:
                failures.append(f"feed {what}: README says {want}, explain says {got}")
            grown.replace(live)
    return failures


def workshop():
    """Walk the workshop's acts in a copy of it and check each count its README prints."""
    print("\ndagpane: the workshop, act by act\n")
    failures = []
    with tempfile.TemporaryDirectory() as tmp:
        tmp = pathlib.Path(tmp)
        (tmp / "data").mkdir()
        shutil.copyfile(ROOT / "data" / "orders.csv", tmp / "data" / "orders.csv")
        shutil.copytree(ROOT / "workshop", tmp / "workshop", ignore=shutil.ignore_patterns("live"))
        here = tmp / "workshop"
        manifest = (here / "orders.toml").read_text()
        line = '# order_by = ["order_id"]'
        if line not in manifest:
            return [f"workshop: orders.toml no longer has act 5's line `{line}`"]
        (here / "ordered.toml").write_text(manifest.replace(line, line[2:]))

        def upstream(*args):
            subprocess.run([sys.executable, str(here / "upstream.py"), *args], check=True,
                           capture_output=True)

        upstream("reset")
        for act, app, outcome, ran, sent, ignored, apply in WORKSHOP:
            if act == "undo":
                upstream("undo")
                continue
            upstream(act, "--to", str(here / "next.csv"))
            out = run(["explain", str(here / app), "--replace-source",
                       f"orders={here / 'next.csv'}", "--json"])
            if out is None:
                failures.append(f"workshop {act}: explain failed")
                continue
            i = json.loads(out)["interaction"]
            got_outcome = i["replaced_source"]["outcome"]
            got_ran = sum(1 for s in i["trace"]["steps"] if s["outcome"] == "evaluated")
            got_sent = len(i["panes_sent"])
            got_ignored = i["replaced_source"].get("ignored")
            print(f"  {act:<12} {app:<13} {got_outcome:<12} ran {got_ran}  sent {got_sent}"
                  + (f"  ignored {', '.join(got_ignored)}" if got_ignored else ""))
            want = (outcome, ran, sent, ignored)
            if (got_outcome, got_ran, got_sent, got_ignored) != want:
                failures.append(
                    f"workshop {act} on {app}: README says {want}, "
                    f"explain says {(got_outcome, got_ran, got_sent, got_ignored)}"
                )
            if apply:
                upstream(act)
    return failures


def run(args):
    """Run `dagpane` with `args`; return stdout, or None having printed why it failed."""
    proc = subprocess.run([DAGPANE, *args], capture_output=True, text=True)
    if proc.returncode != 0:
        print(f"    ! dagpane {' '.join(args)} exited {proc.returncode}")
        print("     ", (proc.stderr or proc.stdout).strip().replace("\n", "\n      "))
        return None
    return proc.stdout


def main():
    """Check and probe every app, print the table, and return a non-zero exit on any failure."""
    if not pathlib.Path(DAGPANE).exists():
        sys.exit(
            f"no dagpane binary at {DAGPANE}\n"
            "build one with `cargo build --release -p dagpane-cli`, or point DAGPANE at yours"
        )

    print(f"dagpane: verifying {len(INTERACTIONS)} example apps with {DAGPANE}\n")
    print(f"  {'app':<28} {'cells':>5} {'ran':>4} {'skipped':>8} {'panes':>6} {'sent':>5}")
    print(f"  {'-' * 28} {'-' * 5} {'-' * 4} {'-' * 8} {'-' * 6} {'-' * 5}")

    failures = []
    for name, sets in INTERACTIONS.items():
        app = APPS / name
        label = pathlib.Path(name).name

        if run(["check", str(app)]) is None:
            failures.append(f"{label}: check failed")
            continue

        args = ["explain", str(app), "--json"]
        for s in sets:
            args += ["--set", s]
        out = run(args)
        if out is None:
            failures.append(f"{label}: explain failed")
            continue

        trace = json.loads(out)
        interaction = trace["interaction"]
        cells = interaction["trace"]["total_cells"]
        ran = sum(1 for s in interaction["trace"]["steps"] if s["outcome"] == "evaluated")
        untouched = len(interaction["untouched"])
        panes_total = interaction["panes_total"]
        panes_sent = len(interaction["panes_sent"])

        print(f"  {label:<28} {cells:>5} {ran:>4} {untouched:>8} {panes_total:>6} {panes_sent:>5}")

        if untouched == 0:
            failures.append(f"{label}: every cell was visited — nothing is fenced off from the controls")
        if panes_sent >= panes_total:
            failures.append(f"{label}: all {panes_total} panes repainted — the graph bought nothing")
        if panes_sent == 0:
            failures.append(f"{label}: no pane changed — `{sets[0]}` is wired to nothing")

    failures += feed()
    failures += workshop()

    print()
    if failures:
        print("FAILED")
        for f in failures:
            print(f"  - {f}")
        return 1
    print(f"ok — {len(INTERACTIONS)} apps compile, and every one of them skipped work; the "
          f"feed's {len(FEED)} counts and the workshop's {len(WORKSHOP) - 1} are the ones their "
          "READMEs print.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
