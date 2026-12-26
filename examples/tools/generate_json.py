#!/usr/bin/env python3
"""Regenerate the two files under `examples/data/` that are not CSVs.

    python3 examples/tools/generate_json.py

`orders_changes.ndjson` is a change feed, for `22-orders-feed.toml`; `support_tickets.json` is
an API's answer, for `23-support-tickets.toml`. Standard library only, and seeded, for the
reasons `generate_data.py` gives. It is a script of its own because that one's functions share a
generator, and because running it is also how you put the feed back after appending to it.

Everything is made up: no tool wrote the feed and no service answered with the tickets. The feed
has the shape Debezium's Postgres connector writes with `schemas.enable=false`.
"""

import datetime as dt
import json
import random
import sys

# No `__pycache__` beside the scripts for having imported one of them.
sys.dont_write_bytecode = True

from generate_data import DATA, DAY_ZERO  # noqa: E402

SEED = 20261222
REGIONS = ("north", "south", "east", "west")
STAGES = ("placed", "packed", "shipped", "delivered")


def write(name, lines):
    """Write one file under `data/`, a string to a line, and report what it wrote."""
    path = DATA / name
    with path.open("w", newline="", encoding="utf-8") as fh:
        fh.writelines(f"{line}\n" for line in lines)
    print(f"  {path.relative_to(DATA.parent.parent)}  {len(lines)} lines")


def stamp(at):
    """A time in UTC, the way Debezium writes a `timestamptz`."""
    return at.strftime("%Y-%m-%dT%H:%M:%SZ")


def orders_changes(rng):
    """`22-orders-feed.toml` — an `orders` table, as the changes made to it.

    The 40 orders the table held when the connector started (`op` is `r`), then what happened to
    it: orders placed (`c`), orders moving on a stage at a time (`u`), and one deleted (`d`) with
    the `null` a Kafka topic holds after a delete, its tombstone.
    """
    clock = dt.datetime.combine(DAY_ZERO, dt.time(8), dt.timezone.utc)
    lsn = 26_000_000
    table = {}
    lines = []

    def change(op, before, after):
        """Append one change, in the envelope a Debezium connector puts round it."""
        ms = int(clock.timestamp() * 1000)
        source = {
            "version": "3.0.0.Final", "connector": "postgresql", "name": "shop", "ts_ms": ms,
            "snapshot": "true" if op == "r" else "false", "db": "shop", "schema": "public",
            "table": "orders", "txId": None if op == "r" else 700 + len(lines), "lsn": lsn,
        }
        lines.append(json.dumps(
            {"before": before, "after": after, "source": source, "op": op, "ts_ms": ms + 240},
            separators=(",", ":"),
        ))

    def order(n, stage):
        return {
            "id": n, "region": rng.choice(REGIONS), "status": stage,
            "amount": round(rng.uniform(15.0, 900.0), 2), "placed_at": stamp(clock),
        }

    for n in range(1, 41):
        table[n] = order(n, rng.choice(STAGES))
        change("r", None, table[n])
        clock += dt.timedelta(minutes=rng.randint(5, 40))

    for n in range(41, 61):
        lsn += rng.randint(200, 4_000)
        clock += dt.timedelta(minutes=rng.randint(5, 40))
        table[n] = order(n, "placed")
        change("c", None, table[n])
        for _ in range(3):
            moving = [o for o in table.values() if o["status"] != "delivered" and o["id"] != n]
            was = rng.choice(moving)
            lsn += rng.randint(200, 4_000)
            clock += dt.timedelta(minutes=rng.randint(1, 9))
            table[was["id"]] = now = {**was, "status": STAGES[STAGES.index(was["status"]) + 1]}
            # With Postgres's default replica identity an update has no `before` unless it changed
            # the key, and a delete's is the key and nothing else.
            change("u", None, now)
        if n == 52:
            lsn += rng.randint(200, 4_000)
            clock += dt.timedelta(minutes=2)
            gone = min(i for i, o in table.items() if o["status"] == "placed")
            del table[gone]
            change("d", {"id": gone}, None)
            lines.append("null")

    write("orders_changes.ndjson", lines)


def support_tickets(rng):
    """`23-support-tickets.toml` — one saved answer of a helpdesk's API.

    The rows are inside it, at `data.tickets`, and hold objects of their own. A ticket nobody has
    answered has `"first_reply": null`, and `tags` is a list.
    """
    clock = dt.datetime.combine(DAY_ZERO, dt.time(8), dt.timezone.utc)
    target = {"free": 480, "team": 240, "business": 60}
    tickets = []
    for n in range(1, 121):
        clock += dt.timedelta(minutes=rng.randint(4, 90))
        plan = rng.choices(("free", "team", "business"), weights=(45, 35, 20))[0]
        # The later a ticket came, the likelier it is still waiting when the answer was saved.
        waiting = rng.random() < (0.45 if n > 90 else 0.06)
        minutes = max(2, int(rng.gauss(0.7, 0.35) * target[plan]))
        status = "new" if waiting else rng.choice(("open", "closed", "closed"))
        tickets.append({
            "id": 7000 + n,
            "opened_at": stamp(clock),
            "status": status,
            "customer": {"plan": plan, "region": rng.choice(("eu", "us", "apac"))},
            "first_reply": None if waiting else {
                "minutes": minutes, "in_target": minutes <= target[plan],
            },
            "tags": sorted(rng.sample(("export", "login", "mobile", "payments", "speed"),
                                      rng.randint(1, 2))),
        })
    rows = [json.dumps(t, separators=(", ", ": ")) for t in tickets]
    write("support_tickets.json", [
        "{",
        f'"meta": {{"generated_at": "{stamp(clock)}", "total": {len(rows)}, "next": null}},',
        '"data": {"tickets": [',
        *(row + "," for row in rows[:-1]),
        rows[-1],
        "]}",
        "}",
    ])


def main():
    """Regenerate both files, each from a generator of its own, so neither moves the other."""
    print("dagpane: regenerating the example feed and the example answer")
    orders_changes(random.Random(SEED))
    support_tickets(random.Random(SEED + 1))
    print("done")


if __name__ == "__main__":
    main()
