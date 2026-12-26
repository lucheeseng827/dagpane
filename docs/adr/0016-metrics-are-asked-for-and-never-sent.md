# ADR-0016: metrics are asked for and never sent, and only the image carries network clients

**Status:** accepted.

## Context

ADR-0009 ended with a plain statement: there are no metrics. `/healthz` and `/readyz` say whether
a process is alive and which bytes it holds, and everything else an operator asks — is a source
failing, how old are the rows on that wall, is anybody connected, why was that app evicted — was
answered by reading stderr on the machine it happened on, if it was written there at all. That
is enough for one process and somebody watching it. It is not enough for six replicas at night.

The second question looks separate and was asked by the same people. The published image could read
only files mounted into it. `http`, `sql` and `bucket` were build features, off by default, so a
cluster whose data is in a bucket or a database had to build its own image before the first
dashboard could load.

Both touch the same promise, that **this process does not call out unless somebody told it to**,
and both could be answered in a way that breaks it: metrics by pushing them to a collector, and
the image by turning the clients on for everyone. This record is how each was answered instead.

## Decision

### 1. The process is asked, and sends nothing

`GET /metrics` answers in the Prometheus text format. There is no push gateway, no OTLP exporter
and no address to configure, so there is nothing that could be pointed at the wrong place, and a
process nobody scrapes behaves as it did before. A scraper reads its own copy when it wants one.

It is not usage reporting. Nothing about an installation is sent to whoever wrote dagpane, by this
or by anything else.

### 2. It is on the probe listener, beside the probes

ADR-0009 gave the probes a port of their own so that "do not publish this" is a port left out of a
`Service` rather than a routing rule somebody has to write. The same reasons hold for metrics, and
one more: the page names the apps and the sources this process has read. The app's port still
answers four endpoints and no others.

`dagpane run` has no probe listener, so it has no metrics either. It is a person at a terminal.

### 3. What happened is counted where it happens; how things stand is asked at the scrape

A connection, a pass, a frame sent: each is an atomic add on the task it happened on. Whether a
source is failing, how many rows it holds, whether anything is checking it: none of those is kept.
Whoever knows is asked when the scrape arrives.

A gauge that is set from every place that changes what it measures is wrong from the first place
somebody forgets, and stays wrong. Asking has no such place. It also bounds the cost: a scrape
reads what the process already holds, and no scrape reads a source, so a scrape every five seconds
is not a poll of anybody's database.

### 4. A label is an app, a source, or a word this repository chose

Reasons and outcomes come from closed lists, and are written out at zero before anything happens,
so an alert on one has a series to start from. Never in a label: who a viewer is, what they chose,
the `Host` they sent, an address, a path, a manifest's digest, or the text of an error. A
monitoring system keeps its pages for years and shows them to people who may not open the app; and
a label whose values a *sender* picks is a way to fill that system's memory from outside.

Five hundred app and source pairs get series of their own. The next is counted under `other`, with
every other like it, and `dagpane_metrics_labels_dropped_total` says that is happening. The cap is
a bound on a mistake — manifests that are being generated — and not a size to plan for.

### 5. The page is written by hand

The format is lines of text, and what makes a page valid is short enough to be a test. A client
library's registry hands out series by name while the process runs, which is how a label nobody
meant to publish is published; and it would be one more dependency in every build, for `HELP`,
`TYPE` and a number.

### 6. The image has the network sources compiled in, and a plain build does not

The two have different readers. Somebody who links a crate, or runs `cargo install`, should not
carry a client nobody asked for, so `crates/connect`'s `default` is still empty and a default build
still resolves no HTTP client and no database driver. Somebody who runs the image is deploying a
dashboard over data that is somewhere else, and an image that cannot reach it is not useful
to them.

**Compiled in is not switched on.** A request goes out for a source that a manifest names, or for
the credentials that source says to find where it runs (`credentials = "ambient"`), and for nothing
else: no version check, no telemetry, no discovery.

An installation that must be able to show there is no client builds one:

```sh
docker build --build-arg FEATURES= -t dagpane:offline .
```

What a manifest names is now worth more to whoever can write one, since the image will go where it
says. That was true of any build with the sources in it, and the image is that build now. It runs
as user 65532 and not as root, on the same reasoning: more in the image, less it may do.

## How it is checked

`crates/serve/tests/metrics.rs` reads every page through a parser stricter than Prometheus's
(`crates/serve/tests/support/exposition.rs`): a family split in two, a series written twice or a
histogram that does not add up fails the test.

* `a_first_scrape_has_every_family_with_every_reason_at_nought` — section 4's closed lists;
* `the_page_is_on_the_probe_listener_in_the_text_format_to_be_read_and_not_written`, with
  `the_app_port_serves_four_endpoints_and_the_probes_are_not_among_them` in
  `crates/serve/tests/replica.rs` for the other half — section 2;
* `a_connection_is_open_until_it_ends_and_ends_once_by_whichever_way_it_went` — a counter is
  added to once however a connection ends;
* `a_source_is_shown_as_it_stands_while_it_is_watched_moved_lost_and_left` and
  `a_source_never_read_has_no_rows_and_no_age_rather_than_none_of_each` — section 3.

The image is checked by running it. `scripts/image-smoke.sh` asks it for one source of each kind on
a port nothing listens on, and reads which way it fails: "could not be reached" from a binary that
holds the client, "compiled without" from one that does not. It runs on both architectures on every
push. `NO_CLIENT=1` asks the offline image the opposite question. The rule for a default build is a
step in `.github/workflows/ci.yml`, *a network client lives in one place and is never in a default build*, which
reads the resolved tree and not the manifests.

## Consequences

* **The probe port says more than it did.** Anyone who can reach it can read the names of the apps
  and their sources, how many rows each has and how many pages are connected. It still has no
  sign-in and checks no `Host` (ADR-0012). It was a port not to publish; that now matters more.
* **A source that nobody is viewing is not checked, and the metrics say so rather than looking
  late.** `dagpane_source_scheduled` is 0 for it, and an alert on a source's age has to ask for 1,
  or it fires for every dashboard that nobody has open. A `dagpane worker` is the exception: it
  checks with nobody looking, so there the gauge is 1 for every source that has an interval
  ([ADR-0014](0014-one-worker-reads-and-every-replica-reads-what-it-published.md)).
* **Counts are one process's.** They start at zero with it. What six replicas did is a sum that the
  monitoring system does.
* **A manifest that names a network source starts in the image**, where it used to be refused with
  "compiled without". Anyone who relied on that refusal to keep a container from calling out should
  build with `FEATURES=`, or say so in a network policy, which is the better place for it.
* **A mounted file that only root can read is refused.** `--user "$(id -u):$(id -g)"` runs the
  container as whoever owns it.

If section 1 is reversed, "this process does not call out" becomes a setting somebody has to check.
If section 6 is reversed for the crates, everybody who links dagpane links a client; for the image,
the first thing a cluster does is build its own.

### What is not built

* **Tracing, and structured logs.** `dagpane explain` is still where one interaction's cost is
  looked at, and stderr is still text for a person.
* **Anything per viewer.** The page counts connections, not people, and no label could tell one
  from another.
* **A sign-in on the probe port.** A scraper would then need a token, and the supervisor's probes
  beside it cannot send one.
* **Metrics for `dagpane run`**, or a flag that moves the page to the app's port.
