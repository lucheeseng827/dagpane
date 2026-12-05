#!/usr/bin/env python3
"""The upstream team, one act at a time: rewrites the orders an open page is following.

    python3 upstream.py reset                 # live/orders.csv from examples/data/orders.csv
    python3 upstream.py ACT                   # do ACT to live/orders.csv (the page sees it)
    python3 upstream.py ACT --to next.csv     # write what ACT would make, and leave live alone
    python3 upstream.py undo                  # put back the file the last ACT replaced

Each act starts from the live file as it is, so the acts are meant to be run in the README's
order. `--to` is how to price an act before doing it: `dagpane explain orders.toml
--replace-source orders=next.csv` reads that file the way the running page's next refresh would.

Standard library only, and every write is whole-file and deterministic: the same act on the same
file always writes the same bytes, which is what lets `examples/tools/verify.py` assert the counts
in the README.
"""

import argparse
import csv
import datetime
import io
import pathlib
import shutil
import sys

HERE = pathlib.Path(__file__).resolve().parent
BASE = HERE.parent / "data" / "orders.csv"
LIVE = HERE / "live" / "orders.csv"
PREVIOUS = HERE / "live" / "previous.csv"


def read(path):
    with open(path, newline="") as f:
        rows = list(csv.reader(f))
    return rows[0], rows[1:]


def render(header, body):
    out = io.StringIO()
    w = csv.writer(out, lineterminator="\n")
    w.writerow(header)
    w.writerows(body)
    return out.getvalue()


def at(header, name):
    return header.index(name)


# ── the acts ──────────────────────────────────────────────────────────────────────────────────


def reexport(header, body):
    """Act 1: last night's export, run again. The same rows, written again."""
    return header, body


def restamp(header, body):
    """Act 2: an audit job touches every row's `updated_at`. No cell reads it."""
    col = at(header, "updated_at")
    for row in body:
        row[col] = "2026-11-02T06:00:00Z"
    return header, body


def fix_order(header, body):
    """Act 3: one order that was stuck `pending` is marked `paid`."""
    col = at(header, "status")
    for row in body:
        if row[col] == "pending":
            row[col] = "paid"
            break
    return header, body


def rescale(header, body):
    """Act 4: `score` moves from a 0-100 scale to 0-100,000. The leaderboard ranks by it."""
    col = at(header, "score")
    for row in body:
        row[col] = f"{float(row[col]) * 1000:.1f}"
    return header, body


def unordered(header, body):
    """Act 5: the export loses its ORDER BY. The same rows, in another order."""
    return header, list(reversed(body))


def add_column(header, body):
    """Act 6a: a `channel` column appears. Nothing on the page reads it."""
    return header + ["channel"], [row + ["web"] for row in body]


def drop_column(header, body):
    """Act 6b: `fee` disappears. Two panes read it."""
    col = at(header, "fee")
    return header[:col] + header[col + 1:], [row[:col] + row[col + 1:] for row in body]


def new_day(header, body):
    """Act 7: a new day of 100 orders lands at the end of the file."""
    ids, days = at(header, "order_id"), at(header, "day")
    first = max(int(row[ids]) for row in body) + 1
    latest = datetime.date.fromisoformat(max(row[days] for row in body))
    day = (latest + datetime.timedelta(days=1)).isoformat()
    regions = ["north", "south", "east", "west"]
    for i in range(100):
        values = {
            "order_id": str(first + i),
            "day": day,
            "region": regions[i % 4],
            "status": "pending" if i % 5 == 0 else "paid",
            "amount": f"{50 + (i * 37) % 1500}.25",
            "fee": f"{1 + i % 20}.50",
            "score": f"{(i * 7) % 100}.5",
            "updated_at": day + "T23:00:00Z",
            "channel": "web",
        }
        body.append([values[name] for name in header])
    return header, body


ACTS = {
    "reexport": reexport,
    "restamp": restamp,
    "fix-order": fix_order,
    "rescale": rescale,
    "unordered": unordered,
    "add-column": add_column,
    "drop-column": drop_column,
    "new-day": new_day,
}


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("act", choices=["reset", "undo", *ACTS])
    parser.add_argument("--to", type=pathlib.Path, help="write here, and leave live alone")
    args = parser.parse_args()

    if args.act == "reset":
        LIVE.parent.mkdir(exist_ok=True)
        shutil.copyfile(BASE, LIVE)
        PREVIOUS.unlink(missing_ok=True)
        print(f"{LIVE.relative_to(HERE)}: {len(read(LIVE)[1])} orders")
        return 0
    if not LIVE.exists():
        sys.exit("no live/orders.csv yet: run `python3 upstream.py reset` first")
    if args.act == "undo":
        if not PREVIOUS.exists():
            sys.exit("nothing to undo")
        shutil.copyfile(PREVIOUS, LIVE)
        PREVIOUS.unlink()
        print(f"{LIVE.relative_to(HERE)}: put back")
        return 0

    header, body = ACTS[args.act](*read(LIVE))
    text = render(header, body)
    if args.to:
        args.to.write_text(text)
        print(f"{args.to}: {args.act} ({len(body)} orders); live/orders.csv unchanged")
    else:
        shutil.copyfile(LIVE, PREVIOUS)
        # Written beside the file and renamed over it, so a refresh never reads half of it.
        part = LIVE.with_suffix(".part")
        part.write_text(text)
        part.replace(LIVE)
        print(f"{LIVE.relative_to(HERE)}: {args.act} ({len(body)} orders)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
