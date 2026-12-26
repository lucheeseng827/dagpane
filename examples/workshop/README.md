# Workshop: a page whose data keeps changing

Twenty minutes. One page, 20,000 orders, and an upstream team that keeps rewriting the file
under it, the ways upstream teams do. For each of seven acts you will see three things:

* **what the team did** — one command, `python3 upstream.py <act>`;
* **what it costs** — `dagpane explain --replace-source`, which reads the new file the way the
  running page's next refresh will, and prints the cells that ran and the panes it would send;
* **what the open page does** — watch it, two seconds after each act.

Every count below is asserted by `examples/tools/verify.py` in CI, in this order, against this
manifest. If one of them ever moves, the build fails before this page goes stale.

## Set up

You need `dagpane` on your `PATH` (`cargo install --locked --path crates/cli` from the repository
root, or a release binary) and Python 3. From this directory:

```console
$ python3 upstream.py reset
live/orders.csv: 20000 orders

$ dagpane run orders.toml
dagpane: Orders, as the upstream team changes them — 9 cells, 7 panes
dagpane: http://127.0.0.1:8787
```

Open the address. Seven panes, each reading the orders through different columns: two counts,
a revenue total and a bar chart over an amount floor, a pending count, fees for two regions,
and a top-ten table ranked by `score`. Each pane says *as of* the time its rows were read. The
page re-reads `live/orders.csv` every two seconds (`refresh_secs = 2`).

Keep it open. Run everything below in a second terminal, in this directory.

Each act is two steps. First price it without touching the page:

```console
$ python3 upstream.py <act> --to next.csv
$ dagpane explain orders.toml --replace-source orders=next.csv
```

then do it, and watch:

```console
$ python3 upstream.py <act>
```

## Act 1 — the team re-runs last night's export

```console
$ python3 upstream.py reexport --to next.csv
$ dagpane explain orders.toml --replace-source orders=next.csv
  read 20000 rows — the same data the app holds, so nothing was built and no cell ran; 0 of 7 panes were sent
```

**The page:** nothing moves. The file is new — its timestamp moved, so it is read — and every
value in it is one the page already holds, so the read ends there: **0 cells, 0 panes.**

## Act 2 — an audit job restamps `updated_at` on every row

```console
$ python3 upstream.py restamp --to next.csv
$ dagpane explain orders.toml --replace-source orders=next.csv --json   # ran 0, sent 0
```

**The page:** nothing moves. Every row changed, in a column no pane reads. The engine weighs
each column separately, so the new `updated_at` wakes nobody: **0 cells, 0 panes.**

## Act 3 — one order stuck at `pending` is marked `paid`

```console
$ python3 upstream.py fix-order --to next.csv
$ dagpane explain orders.toml --replace-source orders=next.csv
  read 20000 rows
  ...
  patch: 1 of 7 panes — pending_count
```

**The page:** the *Pending* pane changes, and no other. Only one cell reads `status`:
**1 cell, 1 pane.**

## Act 4 — `score` changes unit, 0–100 to 0–100,000

```console
$ python3 upstream.py rescale --to next.csv
$ dagpane explain orders.toml --replace-source orders=next.csv     # patch: 0 of 7 panes
```

**The page:** nothing moves. Every score is a thousand times bigger, and the top-ten table
ranks by it — but a ranking that does not change cannot change the ten rows it picks, and the
table shows ids, regions and amounts, not scores: **0 cells, 0 panes.**

## Act 5 — the export loses its `ORDER BY`

```console
$ python3 upstream.py unordered --to next.csv
$ dagpane explain orders.toml --replace-source orders=next.csv
  read 20000 rows
  ...
  patch: 5 of 7 panes — revenue, region_totals, fees_north, fees_south, top_orders
```

The same rows, in reverse. **7 cells, 5 panes**, for answers that did not change: a float sum
taken in another order differs in its last bits, which is a different value to anything
comparing bytes, and the top ten keeps orders tied on `score` in the order the file gave them.
Do not apply it yet. Instead, add one line to
the manifest: uncomment `order_by` in `orders.toml`,

```toml
order_by = ["order_id"]
```

stop the page (Ctrl-C) and run it again (`dagpane run orders.toml`). Every read of the source
is now sorted by `order_id` before anything weighs it. Price the act again, then do it:

```console
$ dagpane explain orders.toml --replace-source orders=next.csv
  read 20000 rows — the same data the app holds, so nothing was built and no cell ran; 0 of 7 panes were sent
$ python3 upstream.py unordered
```

**The page:** nothing moves: **0 cells, 0 panes.** `dagpane check orders.toml` now says
`orders: every read is sorted by order_id`, and would warn if `order_id` were not unique.

## Act 6 — a column appears, then one disappears

```console
$ python3 upstream.py add-column --to next.csv
$ dagpane explain orders.toml --replace-source orders=next.csv
  ignored 1 column(s) the app does not hold: channel
  read 20000 rows — the same data the app holds, so nothing was built and no cell ran; 0 of 7 panes were sent
$ python3 upstream.py add-column
```

**The page:** nothing moves. A column nobody reads is not a new shape: the rows are put in the
shape the page was built for, `channel` is dropped — `explain` names it — and what is left is
the data the page already holds: **0 cells, 0 panes.** (Before this, a refresh refused any
change of columns, and the page silently stopped following its data until a redeploy.)

Now the team drops `fee`, which two panes read:

```console
$ python3 upstream.py drop-column --to next.csv
$ dagpane explain orders.toml --replace-source orders=next.csv
  not applied: ... its rows were refused: ... column `fee` is missing — held float; ...
  the page keeps the rows it had; no cell ran, and 0 of 7 panes were sent
$ python3 upstream.py drop-column
```

**The page:** every pane keeps its number, dims, and says *showing the rows from 14:02 ·
refresh failing since 14:05: sent rows missing a column this page reads, or with one changed*.
Nothing on it is wrong; it is old, and it says so. The server's log names the column. Put the
file back the way the team would, by fixing the export:

```console
$ python3 upstream.py undo
```

and the label clears at the next read.

## Act 7 — a new day lands

```console
$ python3 upstream.py new-day --to next.csv
$ dagpane explain orders.toml --replace-source orders=next.csv
  read 20100 rows
  ...
  patch: 6 of 7 panes — order_count, revenue, region_totals, pending_count, fees_north, fees_south
$ python3 upstream.py new-day
```

**The page:** six panes repaint, and they should — a hundred new orders changed six of the
seven answers. The top-ten table does not, because none of the new orders ranks in it.

But read the cost: **7 cells**, every one. A new day is the commonest change a dashboard
sees, and today it reruns every cell over all 20,100 rows to find what 100 of them changed.
That is the known limit, and it is on the roadmap by name — *Appends, measured and decided* in
`ROADMAP.md`'s item 8: what a tail costs at 20 thousand, 200 thousand and a million rows, and
a decision about reading, digesting or folding in only the tail. That decision is
`docs/adr/0013-an-append-is-read-as-a-tail.md`: read the tail first, which halves the cost, then
fold it.

## What you saw

| Act | The team… | Cells | Panes | The page |
|---|---|---|---|---|
| 1 | re-ran the export | 0 | 0 | nothing moves |
| 2 | restamped an unread column | 0 | 0 | nothing moves |
| 3 | fixed one order | 1 | 1 | the one pane that reads it |
| 4 | rescaled the ranking column | 0 | 0 | nothing moves |
| 5 | dropped its `ORDER BY` | 7 → 0 | 5 → 0 | one line of manifest, then nothing moves |
| 6 | added a column; dropped one | 0; refused | 0; 0 | says a column was ignored; keeps its rows and says why |
| 7 | landed a new day | 7 | 6 | repaints what moved; every cell ran — the known limit |

`python3 upstream.py reset` starts again from the committed orders; comment `order_by` out of
`orders.toml` again to see act 5 the first way.
