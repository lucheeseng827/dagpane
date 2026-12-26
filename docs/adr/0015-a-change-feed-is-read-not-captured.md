# ADR-0015: a change feed is read as files and folded in memory, and nothing is captured

**Status:** accepted.

## Context

People keep the tables they want on a dashboard in databases that dagpane should not be let near:
a production Postgres, a MySQL, something behind a firewall. Many of them already run a tool that
follows such a database and writes what happened to it somewhere cheaper. Debezium and AWS DMS are
two of those tools, and a common place they write is a bucket.

What lands there is not a table. It is a row for every insert, update and delete, so a source that
read those objects as they are would count a customer once for each time the customer changed, and
would still count the ones that were deleted. The options were:

1. **Follow the database.** Open a logical replication slot, or read a Kafka topic, and keep the
   table up to date as changes arrive.
2. **Leave it to the writer.** Tell people to fold the feed into a table before dagpane reads it.
   That works, and is still the right answer for a large feed; it is also a pipeline between
   somebody and their first dashboard.
3. **Read the feed as the files it is and fold it at each read.** A source says that its rows are
   changes, and the app sees the rows they leave.

## Decision

### 1. dagpane reads a feed that something else captured, and captures none

`changes` is a key on a source, beside `file`, `http`, `bucket` or `sql`. It opens nothing: the
source is read as it would be without the key, and what it read is folded.

```toml
[[source]]
name = "customers"
bucket = { uri = "s3://acme-cdc/public.customers/", select = "all", credentials = "ambient" }
changes = { preset = "debezium-postgres", key = ["id"] }
refresh_secs = 60
```

A replication slot is the option this declines, and the reason is what a slot does when its reader
stops: the database keeps every change since, on its own disk, until the slot is read or dropped. A
dashboard is stopped all the time — a rollout, a laptop lid, an app nobody has opened since March —
and none of those may be able to fill the disk of the database it reports on. It would also need a
role that may replicate, where everything else dagpane asks of a database is a `SELECT` in a
read-only transaction. A Kafka or SQS consumer has no such effect on a database, but it has a
position to keep, and a process with a position is one that has to be recovered. Both are what
Debezium is for, and it is good at them.

### 2. The fold remembers nothing between two reads

The rows are **a function of the rows read**, and of nothing else: no position, no state file, no
"last seen". The same objects give the same table in any process, on any replica, after any
restart.

This is the part to defend. Keeping the folded table and applying only the new changes would be
faster, and it is what a stream processor does; it is also a second copy of somebody's table which
is right only if every change was seen once and in order, with nothing in the process able to
notice when it was not. Here a late object, a rewritten one or a replica that started a minute ago
needs no case of its own.

What it costs is stated rather than hidden: a read that finds a change reads **the whole feed**.
Under `select = "all"` the objects that did not change are not fetched again, but they are parsed
and folded again. With several replicas a `dagpane worker` does that once for all of them, and
publishes the table and not the feed
([ADR-0014](0014-one-worker-reads-and-every-replica-reads-what-it-published.md)). What it keeps
between two reads is the objects it fetched, never the folded rows, so the rule stands.

### 3. The latest change of a key is the row, by the feed's own version and not by arrival

For each `key`, the change greatest by `order_by` stands, and on a tie, or with no `order_by`, the
one read later. Objects in a bucket are read in key order, and a tool may write them in another
order than the changes happened in, so arrival is not evidence.

* A column of versions is compared as what it writes when **every** value in it is a whole number,
  a Postgres log position or a time in UTC. As text, `9` comes after `10`.
* A row of the tool's first snapshot is older than every change, whatever its version says: a tool
  may stamp its snapshot with the time or the position it was taken at, not the row's own.
* An update whose key is not the key the row had before removes the row under the old key.

### 4. What cannot be folded correctly is refused, by row or by name

A wrong total is worse than no total, and a fold has many quiet ways to be wrong:

* a change with no key, or with no version where `order_by` names one;
* an operation that no list names, once `insert` or `update` is given, an empty list included;
* two operations listed apart that a reader has made one value of, as it makes one number of `01`
  and `1`;
* a **truncate**. It says that every row is gone and names none of them, so a fold by key cannot
  apply it. The refusal names Debezium's `skipped.operations`;
* a key or version that a float has rounded, from 2^53 up, where two ids may have become one. The
  refusal says to declare the column `text`, or, for a version that is not a column of the row, to
  order by another one;
* `changes` on a `push` source, whose window drops the oldest batches: a row whose insert has been
  dropped would vanish from the table while it still exists.

A key declared `text` is read as text on both sides of a change, so `007` finds the row `007`.

### 5. A preset is a table of names, not a connector

`debezium-postgres`, `debezium-mysql` and `dms` fill in which column holds the operation, which
words mean what, where the row is and what orders it. Every one of those can be set by hand, and
what is set beside a preset wins, so a tool with no preset is spelled out rather than unsupported.
Two things come only with a preset: which operation marks a row of the first snapshot, and which is
a truncate. Spelled out, a snapshot's rows are listed as inserts and ordered by their version like
any other, and a truncate is an operation nobody listed. `dms` has no order of its own to offer — it
adds a timestamp column only when the task is told to — so it must be given one.

## How it is checked

The fold is tested beside itself, in `crates/connect/src/changes.rs`:
`the_greatest_version_wins_however_the_feed_was_shuffled`,
`a_seed_is_older_than_every_change_and_the_later_of_two_seeds_stands`,
`text_that_writes_a_number_or_a_log_position_is_compared_as_one`,
`an_update_that_changes_the_key_leaves_no_row_under_the_old_one`,
`a_truncate_is_refused_by_name_unless_it_is_listed` and
`a_number_a_float_would_round_is_refused_as_a_key_and_as_a_version` hold sections 3 and 4.

`crates/app/tests/changes.rs` holds the manifest: `an_app_over_a_feed_sees_the_rows_as_they_stand`
reads the same feed through a preset and spelled out, `a_refresh_folds_the_feed_as_it_has_grown`
replaces the feed under a compiled app, and `a_pushed_source_cannot_be_a_feed` is the refusal. An
exported page folds with the same code: `a_feed_of_changes_is_folded_in_the_page_too`, in
`crates/wasm/src/engine.rs`.

Section 2 has no test of its own, because it is a signature: the fold takes a frame and returns a
frame, and there is nowhere for it to keep anything.

## Consequences

* **Compacting a feed is its writer's job.** A feed grows for as long as the table is changed, and
  so does each read of it. `last` cannot trim one: it drops the oldest objects, and with them every
  row that has not changed since. When a feed is too large, write a fresh snapshot to a new prefix
  and point the source there, or fold it where the capture runs.
* **A source's limits hold the feed, not the table.** `max_rows = 100000` on a table of a thousand
  customers is reached by the hundred thousandth change.
* **A feed that has lost its beginning has lost rows, and nothing says so.** A lifecycle rule that
  expires objects after ninety days takes every row that has not changed in ninety days with it.
  This is the new way to misconfigure a deployment. A deleted row stays deleted, but a row whose
  only record was its insert cannot be told from one that never existed.
* **A partial row is not completed.** Debezium stands a placeholder in for a large Postgres value
  an update did not touch, and that placeholder is what the app sees. A table whose
  `REPLICA IDENTITY` is `FULL` has the value logged, and then the tool writes it.
* **An exported dashboard carries the feed**, deleted rows included, since the page is what folds
  it. Export a table instead if a deleted row must not be in the file.

### What is not built

* **Any capture**: a replication slot, a Kafka or SQS consumer, a poll of a table for its changed
  rows. ROADMAP.md lists it by name, with what would reopen it.
* **State between reads**: applying only the changes that are new. ADR-0013 asks for the oracle
  before a fold that depends on its own past, and this would be one.
* **Merging a partial change into the row before it.** It needs the same state, and the tool that
  wrote the change can be told to write all of it.
