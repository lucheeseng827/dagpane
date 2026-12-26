# ADR-0013: an append is read as a tail, and folded only once the oracle can check it

**Status:** accepted. Nothing below is built yet.

## Context

The commonest change a dashboard's data sees is a new day at the end of the file. Today it
costs what a rewrite of the whole file costs: the refresh reads every row, digests every
column, and every cell the source reaches runs again over every row — to find what the tail
changed. `examples/workshop/` shows it as act 7, named as the known limit, and ROADMAP item 8
asks for it to be measured and decided before anything is built.

`BENCHMARKS.md` ("What an append costs, by size") measures it on
`examples/apps/21-orders-churn.toml`, split into the three parts a fix could remove:

| rows | read | weigh | pass | total |
|---:|---:|---:|---:|---:|
| 20,000 | 43 ms | 5 ms | 31 ms | 79 ms |
| 200,000 | 401 ms | 52 ms | 341 ms | 794 ms |
| 1,000,000 | 1,929 ms | 262 ms | 1,984 ms | 4,176 ms |

A one-row tail and a hundred-row tail cost the same within noise. Every part is linear in the
rows already there. Read and pass are roughly half each — read a little ahead at small sizes
(54% and 39% at 20 thousand rows), even at a million (46% and 48%) — and weigh is 6–7%.

Three options were on the table:

1. **Column digests taken in row chunks**, so "the old prefix plus a tail" is recognisable
   without hashing the prefix again. It removes part of *weigh*: at most 6%.
2. **Reading only the tail** — a CSV byte offset behind a check that the prefix is unchanged,
   new Parquet row groups, a SQL `watch >` watermark — and appending its rows to the frame the
   app holds. It removes most of *read*: about half. The frame handed to cells is the same full
   frame it would have been, so nothing about a pass changes.
3. **Folding only the tail into mergeable aggregates** — `count`, `sum`, `min`, `max`, `mean`
   as sum and count, and a `group_by` of those — so a cell over the whole column updates from
   its previous value and the tail. It removes most of *pass*: the other half. It also changes
   the sentence the engine is built on, *a pass is a pure function of the values in the
   session*: a folded cell's value is a function of its previous value too.

## Decision

### 1. Read the tail; build it next

Option 2 comes first. It halves an append's cost at every size measured, and it changes only
how a source's rows arrive, not what a cell is handed or what a pass does — so the differential
oracle (`crates/core/tests/oracle.rs`) and every count in `crates/app/tests/churn.rs` stand as
they are. The prefix check is the whole of its risk and is stated plainly: a tail is read only
when the bytes (CSV), row groups (Parquet) or watermark (SQL) before it are provably the ones
held; anything else — a rewrite, a truncation, a prefix that cannot be checked — is read whole,
as today. The direction a mistake can go is a wasted read, never a stale value, which is the
rule `Version` already holds itself to.

### 2. Fold the tail only behind the oracle

Option 3 is worth the other half, and is not built until the oracle can check it: random
graphs, random appends interleaved with control changes, and a folded session agreeing cell for
cell with one opened from scratch on the same rows. A cell folds only when every step from the
source to it is one of the mergeable ones above; anything else — a `sort`, a `limit`, an
expression, a filter on a parameter that moved — recomputes as today. The oracle comes before
the fold, in the same change, or the fold does not ship.

### 3. Chunked digests: not built

Option 1 is declined on the measurement: it removes at most 6% of an append, and the cost of
reading and running dwarfs it. It is reconsidered if option 2 lands and weigh becomes the
largest part left.

## Consequences

* An append's cost will fall to roughly the pass's share once option 2 lands — about 2 s of
  4.2 s at a million rows on the machine measured — with no change to what any count reports.
* The appends harness (`crates/app/tests/appends.rs`) is how both changes are judged: each lands
  with a run beside the table above, on the same machine, in the same session.
* The workshop's act 7 keeps its line naming the limit until option 3 lands, since option 2
  does not change how many cells run.

### What is not built

All three. This ADR is the decision, made from the measurement, inside the cut; the builds are
ROADMAP item 8's "Appends, built" box, in the order above.

## Amendment, 2026-12: one kind of append is no longer fetched whole

None of the three options is built, and the table above still stands for a file. One source stopped
paying part of the *read* by another route: a bucket source with `select = "all"` keeps the objects
it fetched and finds each again by its key, ETag, size and time, so a new day that arrives as a new
object is one `GET` beside the listing.

It is not option 2. The objects that did not change are parsed again, and the frame is built whole,
digested whole and passed over whole; what is saved is the network. It meets the rule section 1
sets for a tail all the same: an object is taken from memory only when the listing says it is the
one held, and anything else is fetched. `crates/connect/tests/bucket_refresh.rs` counts the
requests.
