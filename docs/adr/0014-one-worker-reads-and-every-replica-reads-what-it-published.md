# ADR-0014: one worker reads the origin, and every replica reads what it published

**Status:** accepted.

## Context

A replica of `dagpane serve` holds its app's rows and reads them for itself. ADR-0009 said what
that costs, *N replicas is N × the sources*, and ADR-0011 added the condition: a source is checked
while somebody is looking, and not otherwise. For one process over a file that is right. For six
replicas over a warehouse it has four consequences that nobody asked for:

* the warehouse answers the same query six times an interval, and more when a deployment scales out;
* the first person in the morning opens on rows that are a night old, and waits for new ones;
* every process people can reach holds the credentials of every origin;
* a replica that starts while an origin is down has nothing to show, although five others hold the
  rows.

The options were:

1. **Let the replicas talk to each other**, and have one of them read for all.
2. **Put a cache in front of the origins**, and leave dagpane as it is.
3. **Give the reading to a process of its own**, and have it leave the rows where the replicas can
   find them.

## Decision

### 1. The rows go through a store, and the store is files

`dagpane worker` reads the sources and writes them to a **store**: a directory, or a prefix of an S3
bucket. `dagpane serve` and `dagpane host` read them from there.

```sh
dagpane worker sales.toml --snapshots s3://acme-dash/prod    # any number of these
dagpane serve  sales.toml --snapshots s3://acme-dash/prod    # any number of these
```

Neither side knows the other's address, or needs it to be up. A worker that is gone leaves the rows
it read; a replica that starts finds them. Both take the same manifest, and nothing is written in it
about any of this: where rows are read from is a fact about a deployment, and not about a dashboard.

A bucket is what a cluster already has and already backs up, watches and gives out roles for. A
database or a cache server would do the same work and be one more thing to run.

### 2. A snapshot is all of a source's rows in a file that never changes

```text
v1/workers/<set>/<worker>                      a heartbeat
v1/sources/<key>/status.json                   what is known of the source, and which file is current
v1/sources/<key>/<when read>-<digest>.parquet  its rows
```

A file is written first and named by the status afterwards. The status is the only object of a
source that is written twice, and it is small, so a reader finds the old rows whole or the new rows
whole. The digest is the engine's own, so rows that are the same are not published again, and a
replica that has them does not fetch them.

**A store is a copy, and can be deleted.** The rows are still where they came from. A worker that
finds the store empty fills it.

### 3. A source is found by what the manifest says of it, not by its name

The key is a digest of the source as it is written, without its `name` and its `refresh_secs`. The
same query in ten apps is read once, as often as the most impatient of them asks. A query that was
changed is another source: during a rollout the old replicas go on with the old rows and the new
ones wait for the new, and neither can load the other's.

A password in a DSN is not part of it. Neither is the *value* of a variable that a manifest names,
since a store is no place for a digest of a secret. So staging and production, with one manifest and
two values of `DATABASE_URL`, are one key, and **need a prefix each**.

### 4. Workers share the sources out by arithmetic, and elect nobody

A worker writes a heartbeat every 15 seconds and lists the others'. One that was heard from in the
last 45 is there. For each source, every worker computes which of those has it, by rendezvous
hashing, and all of them get the same answer from the same list. Nobody holds a lock and nobody is
in charge, so there is nothing to hand over: a worker that is told to stop is replaced within about
15 seconds, and one that is killed within a minute.

Ages are told by the store's clock alone, a worker's against its own last heartbeat, so the clocks
of the machines do not vote. A worker counts only those that were given the same sources at the same
intervals. During a rollout the old workers and the new are therefore two groups, each reads all of
its own, and no source is left to a worker that has never heard of it.

### 5. Two readers cost a read, and never a wrong row

That arithmetic is not mutual exclusion. For some seconds after a change two workers may both think
that a source is theirs. The design allows it and makes it harmless:

* a file is named by its time and its rows, so two workers never write one file differently;
* before a worker names a file it reads the status again. If that names another file than it did when
  the read began, the rows are dropped, since somebody has published in the meantime;
* a worker whose heartbeat has not reached the store for 45 seconds gives everything up, a read in
  progress included, before it does anything else. That is the one that was paused, or cut off.

Where the store can refuse a write that is not over the version expected, that is used too, and
nothing depends on it. What is left, on a store that cannot, is a status that arrives late: rows one
interval older than they might be, whole, until the next check. A source with no `refresh_secs` has
none, and keeps them until something reads it again.

This is the trade the record is about. Reading twice now and then is cheap. A lock that makes sure
of once has to be right when the process that holds it is paused, and the price of its being wrong is
a source that nobody reads.

### 6. The worker follows the interval, with viewers or without

ADR-0011 stops a schedule when the last viewer leaves, because a replica cannot know that another is
being looked at. A worker is asked for by whoever runs it, and its reads are one per interval however
many replicas there are, so it does not stop.

When a source fails, its last snapshot stays and the status says since when and why. The page shows
the rows with that beside them, as it does for a source it reads itself. The next tries come at
growing intervals, five minutes apart at most.

### 7. A replica with a store asks no origin, ever

There is no falling back. A replica that went to the origin when the store was silent would do it
together with every other replica, on the worst day; and it would need the credentials that this
takes away from it. `dagpane serve` waits two minutes for a first snapshot, or as long as it is told
to, says what it waits for, and then exits with an error for its supervisor to start it again.
`dagpane host` starts at once, and answers 503 for the app whose rows are not there. After that a
replica keeps the rows it has.

Rows that a file holds, and rows that are pushed, are not published. A file is mounted where it is
needed, and pushed rows arrive at a replica.

### 8. All of it is in the open runtime

One worker for each source with the others standing by, and the store between them and the replicas,
are what a deployment needs to hold up. They are not a paid feature.

## What was refused

* **A leader, or a lease.** One worker that reads everything is as large as all the sources, and
  while it is being replaced nothing is read. A lease on each source has to be renewed, expires on
  somebody's clock, and still does not stop a paused holder from writing when it wakes; section 5 is
  needed with it or without. The Kubernetes lease API would also have made this work in Kubernetes
  alone.
* **A queue.** Something would have to put the work in, and that is the scheduler again; and a queue
  has to be run, watched and drained. The work here is not a stream of tasks. It is a list, known in
  advance, that every worker reads from the same manifests.
* **Replicas that read through a proxy, or through one another.** A caching proxy knows HTTP and not
  a database's protocol; it reads nothing while nobody asks; the replicas still hold the credentials;
  and a replica that starts during an outage finds what the cache happened to keep. A replica that
  reads for the others has to be found, and be up.
* **Publishing only what changed.** A delta is right for a reader that has every one before it. It
  needs a base, an order, a way to notice a gap and a way to start again, in the store and in every
  replica. A whole file needs none of that. What it costs is the size of the source at every change,
  and a source fits in a replica's memory by definition.
* **Iceberg or Delta as the format.** They solve what a snapshot does not have: many writers,
  history, partitions, tables larger than a machine. They would bring a catalogue or a log to keep
  tidy, and a table that looks like one of yours. The file is Parquet because dagpane reads that
  already, and not for other tools to open: nothing promises them the layout, and the `v1` in the
  path is there so that it can change.
* **A general scheduler.** A worker runs no query that is not a source of a manifest it was given,
  no transformation, no script, and nothing after something else. It writes to its own store and
  never to a table of yours. Whoever has pipelines has a scheduler, and `--once` is for it to call.

## How it is checked

`crates/serve/src/worker/tests.rs` runs workers on a clock and a store that the test holds, so that
minutes pass at once and a write can be late, lost or refused:

* section 4: `three_workers_share_the_reads_through_one_being_killed_and_one_being_added`,
  `a_worker_that_stops_in_order_is_replaced_at_the_next_heartbeat` and
  `two_releases_on_one_store_each_read_a_source_they_share_and_do_not_fight_over_it`; with
  `every_release_agrees_on_who_holds_what` in `rules.rs`, which fixes the arithmetic, since two
  releases have to agree on it;
* section 5: `two_workers_that_both_think_a_source_is_theirs_cost_a_read_and_no_rows`,
  `a_worker_that_was_paused_in_a_read_writes_nothing_when_it_comes_back`,
  `a_worker_cut_off_from_the_store_gives_its_sources_up_and_takes_them_again` and
  `a_status_that_arrives_late_shows_older_rows_for_one_interval_and_never_wrong_ones`;
* section 2: `everything_in_the_store_can_be_deleted_while_a_worker_runs`.

`crates/app/tests/published.rs` holds the key, `a_key_is_what_it_was_in_every_release_before_this_one`
and `every_setting_but_the_name_and_the_interval_is_in_the_key`, and the replica's side,
`a_refresh_reads_the_next_publish_whatever_state_the_origin_is_in`. A page follows a worker through a
failure and a lost store in `crates/serve/tests/published.rs`. Both kinds of store pass one test,
`every_store_keeps_the_same_promises` in `crates/connect/tests/snapshots.rs`, and
`crates/cli/tests/worker.rs` runs the command.

## Consequences

* **Memory is still N ×.** Every replica holds the rows it shows. What the replicas now share is the
  reading, and not the holding.
* **Rows are at rest in one more place.** Whoever can read the store can read them, and whoever can
  write to it decides what the dashboards show. The replicas have to read it, and never to write it.
* **A prefix that two environments share shows one the other's rows.** That is the new way to
  misconfigure a deployment, and nothing in the store can tell.
* **An expiry by age breaks it slowly.** A source that does not change keeps one file for as long as
  that is true, and a rule that deletes files after thirty days deletes the current one. The worker
  asks about once a minute whether the file is there, and writes it again. A replica that has the
  rows keeps them; one that is started in between waits, and says which file is missing.
* **A change of query needs a worker with the new manifest.** A new replica of `dagpane serve` is not
  ready until the new query has been read once, so a query that never worked stops a rollout, and the
  old replicas go on. Old sources stay in the store until somebody empties it.
* **`dagpane_source_failing` on a replica may be the worker's news.** It is 1 when the origin fails,
  when the store does, and when no worker has said anything for about three intervals, or for a few
  minutes where the interval is under one. That last is the one place where a replica holds a
  worker's time against its own clock, so clocks that are minutes apart can make it say so wrongly.
  The rows are right either way.

If section 5 is reversed, and something is built on a source being read exactly once, every pause of
a process becomes a possible wrong number. If section 7 is, the origin is asked by every replica at
the moment it is least able to answer.

### What is not built

* **A worker for `dagpane run`.** One process with one person has nobody to share with.
* **Stores other than a directory and S3's protocol.** Where there is no S3, a volume that every pod
  can mount is a store.
* **A replica that reads part of a snapshot.** It would hold less than its app's rows, and the engine
  has no such graph.
* **A sweep of sources no manifest has any more.** A worker cannot tell a source that was removed
  from one that another deployment reads. Emptying the prefix is safe, and is the way.
