"""Rows as JSON, and the table they are, read by something that is not this crate.

    python3 make.py                 # rewrites the three `events` files beside this and their table
    python3 make.py DIR COUNT       # writes COUNT more, each from its own seed, into DIR

`tests/fixtures.rs` reads the files with `FileSource` and compares every cell with the table, in
this directory or in the one `DAGPANE_FIXTURES` names. The rules here are written from the module documentation of `dagpane_connect::json`, not from its code.
"""

import gzip
import json
import pathlib
import random
import re
import sys


class Number(str):
    """A number, as the text it was written as."""


def dump(value, ascii):
    if isinstance(value, Number):
        return str(value)
    if isinstance(value, dict):
        fields = (json.dumps(k, ensure_ascii=ascii) + ": " + dump(v, ascii) for k, v in value.items())
        return "{" + ", ".join(fields) + "}"
    if isinstance(value, list):
        return "[" + ", ".join(dump(v, ascii) for v in value) + "]"
    return json.dumps(value, ensure_ascii=ascii)


# ── the rows ──

WORDS = ["north", "süd", "", "true", "12", "a,b", 'say "hi"', "line\nbreak", "\U0001f600", "tab\t", "\\", " null "]


def integer(r):
    return Number(r.choice([r.randint(-5, 5), r.randint(-(10**12), 10**12), 2**63 - 1, -(2**63)]))


def decimal(r):
    return Number(r.choice(["0.1", "-2.50", "1e3", "3E-4", "1.7976931348623157e308", "5e-324", "-0.0", repr(r.random() * 1e6)]))


def row(r, kinds):
    scalar = {
        "int": lambda: integer(r),
        "number": lambda: r.choice([integer, decimal])(r),
        "bool": lambda: r.random() < 0.5,
        "word": lambda: r.choice(WORDS),
        "id": lambda: Number(r.choice([r.randint(0, 9), 2**63 + r.randint(0, 2**60), -(2**70)])),
        "huge": lambda: Number(r.choice(["1e400", "1.5"])),
        "mixed": lambda: r.choice([r.choice(WORDS), integer(r), decimal(r), True, [Number("1"), "x"]]),
        "null": lambda: None,
        "list": lambda: r.choice([[], [Number("1"), Number("2.50")], [{"k": "é"}, None, False]]),
    }

    def of(shape):
        out = {}
        for key, kind in r.sample(list(shape.items()), len(shape)):
            if r.random() < 0.15:
                continue
            if r.random() < 0.1:
                out[key] = None
            elif isinstance(kind, dict):
                out[key] = of(kind)
            else:
                out[key] = scalar[kind]()
        return out

    return of(kinds)


EVENTS = {
    "id": "int",
    "amount": "number",
    "ok": "bool",
    "région": "word",
    "account": "id",
    "ratio": "huge",
    "either": "mixed",
    "never": "null",
    "tags": "list",
    "user": {"country": "word", "age": "int", "plan": {"name": "word", "seats": "number"}},
    "dotted.name": "bool",
}


def shape(r):
    """A shape of its own for each seed: names, and what each holds, objects inside objects."""
    kinds = ["int", "number", "bool", "word", "id", "huge", "mixed", "null", "list"]

    def of(depth):
        out = {}
        for i in range(r.randint(1, 6)):
            nested = depth < 3 and r.random() < 0.3
            out[r.choice(["a", "b", "ключ", 'q"', "x y"]) + str(i)] = of(depth + 1) if nested else r.choice(kinds)
        return out

    return of(0)


# ── the table ──


def table(text, ascii):
    """What the rows in `text`, one a line, are as a table."""
    columns, rows = [], []

    def flat(value, prefix, out):
        for key, v in value.items():
            name = prefix + key
            if isinstance(v, dict):
                flat(v, name + ".", out)
            else:
                out[name] = v
                if name not in columns:
                    columns.append(name)

    for line in text.splitlines():
        out = {}
        flat(json.loads(line, parse_int=Number, parse_float=Number), "", out)
        rows.append(out)
    # A name that is an object in some row was never a column of nulls in the others.
    columns = [c for c in columns if not any(o.startswith(c + ".") for o in columns)]

    def kind(v):
        if isinstance(v, bool):
            return "bool"
        if not isinstance(v, Number):
            return "text"
        if re.fullmatch(r"-?[0-9]+", v):
            return "int" if -(2**63) <= int(v) < 2**63 else "text"
        return "float" if abs(float(v)) != float("inf") else "text"

    def cell(v, ty):
        if v is None:
            return None
        if ty == "int":
            return str(int(v))
        if ty == "float":
            return repr(float(v))
        return v if isinstance(v, str) else dump(v, ascii)

    types = []
    for c in columns:
        kinds = {kind(r[c]) for r in rows if r.get(c) is not None}
        if kinds == {"int", "float"}:
            kinds = {"float"}
        types.append(kinds.pop() if len(kinds) == 1 else "text")
    return {
        "columns": [list(pair) for pair in zip(columns, types)],
        "rows": [[cell(r.get(c), ty) for c, ty in zip(columns, types)] for r in rows],
    }


def write(directory, name, seed, kinds, count):
    r = random.Random(seed)
    rows = [row(r, kinds(r)) for _ in range(count)]
    # A last row with a value in it, so that no seed is rows of nothing.
    rows.append({"last": True})
    ascii = r.random() < 0.5
    lines = [dump(v, ascii) for v in rows]
    # One a line; an array; and back to back in two gzip members, under a name that does not say so.
    text = "\n".join(lines) + "\n"
    (directory / f"{name}.ndjson").write_bytes(text.encode())
    (directory / f"{name}.array.json").write_bytes(("[\n" + ",\n".join(lines) + "\n]\n").encode())
    half = len(lines) // 2
    members = ["".join(lines[:half]), "".join(lines[half:])]
    packed = b"".join(gzip.compress(m.encode(), mtime=0) for m in members)
    (directory / f"{name}.packed.json").write_bytes(packed)
    out = json.dumps(table(text, ascii), ensure_ascii=False, separators=(",", ":"))
    (directory / f"{name}.table").write_text(out + "\n", encoding="utf-8")


if __name__ == "__main__":
    if len(sys.argv) == 3:
        for seed in range(int(sys.argv[2])):
            kinds = shape(random.Random(seed))
            write(pathlib.Path(sys.argv[1]), f"seed{seed}", seed, lambda r: kinds, 1 + seed % 40)
    else:
        write(pathlib.Path(__file__).parent, "events", 80, lambda r: EVENTS, 40)
