//! The command line. Parsing only — nothing here decides anything.

use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "dagpane",
    version,
    about = "A reactive runtime for data apps: an interaction recomputes the cells that depend on it, and nothing else."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start a dashboard from a file: writes `<DIR>/app.toml` with controls, headline numbers,
    /// a breakdown, a trend when there is a date column, and the rows, in sections — chosen
    /// from the data's columns. Compiled before it is written; never overwrites a manifest.
    New {
        /// Where to write `app.toml`. Created if it does not exist.
        dir: PathBuf,
        /// The CSV, JSON, NDJSON or Parquet file to build it from; CSV and JSON may be gzip or
        /// zstd. Referenced, not copied, so a file a pipeline rewrites is what the dashboard
        /// shows.
        #[arg(long = "from", value_name = "FILE")]
        from: PathBuf,
        /// The dashboard's title. Defaults to the file's name.
        #[arg(long)]
        title: Option<String>,
        /// Where the rows are in a JSON file that is not all rows: `--records data.items` for
        /// `{"data": {"items": [{…}, {…}]}}`. Written into the manifest.
        #[arg(long, value_name = "PATH")]
        records: Option<String>,
    },

    /// Compile an app and report what is wrong with it. Exits non-zero on any error.
    Check {
        /// The app manifest. Paths inside it resolve against its own directory.
        app: PathBuf,
        /// An input an embed token will lock — and the check that every pane showing a
        /// source's rows is kept to the holder's value: every way a source reaches the pane
        /// passes through an `eq` filter on it. Repeat it for each input a token locks; each is
        /// checked on its own. Exits non-zero, naming the pane and the way around, when one is
        /// not.
        #[arg(long = "embed-lock", value_name = "INPUT")]
        embed_lock: Vec<String>,
    },

    /// Print the dependency graph. The structure the runtime will actually use, before it
    /// runs — which is the point of declaring edges rather than discovering them.
    Graph {
        app: PathBuf,
        #[arg(long, value_enum, default_value_t = GraphFormat::Text)]
        format: GraphFormat,
    },

    /// Run one interaction and print exactly what it cost.
    ///
    /// This is the product claim in a terminal. No socket, no browser, no timing noise —
    /// just which cells ran, which served a cached value, which were never looked at, and
    /// which panes would have gone on the wire.
    Explain {
        app: PathBuf,
        /// `name=value`, repeatable. Everything given is applied in one pass, the way a
        /// client that moved two controls in one gesture would send them.
        #[arg(long = "set", value_name = "NAME=VALUE")]
        set: Vec<String>,
        /// `CELL.COLUMN` — rewrite one column of one source frame and report what that
        /// cost, the way `--set` reports what turning a control costs.
        ///
        /// This is the measurement behind sub-node invalidation: a source's data moving in
        /// one column is what a refresh of a wide table usually is, and the number worth
        /// knowing is how many cells had to run because of it. The edit is synthetic — every
        /// value in that column is nudged — and the output says so.
        #[arg(long = "change-column", value_name = "CELL.COLUMN")]
        change_column: Option<String>,
        /// `CELL=FILE` — read FILE in place of the source `CELL`'s own file, the way a
        /// scheduled refresh reads it, and report what that cost.
        ///
        /// What an upstream team rewriting the file costs an open page: the same format, the
        /// same columns read, the same declaration and the same shape check as a refresh, so a
        /// file a refresh would refuse is refused here too, and one with the same data costs
        /// nothing. With `--set`, the controls settle first, in their own pass. A csv or file
        /// source only. FILE is a path as the shell gives it: relative to the current
        /// directory, not to the manifest. A refusal is an answer, not a failure, so the exit
        /// is 0 — a gate reads `replaced_source.outcome` in `--json`.
        #[arg(
            long = "replace-source",
            value_name = "CELL=FILE",
            conflicts_with = "change_column"
        )]
        replace_source: Option<String>,
        /// Machine-readable, for a CI gate that asserts on the numbers.
        #[arg(long)]
        json: bool,
    },

    /// Write the app as a directory of static files, with the engine compiled into the page.
    ///
    /// The same client, the same manifest and the same nine verbs, with `dagpane-wasm` in
    /// place of a server. What you get is a folder for any static host — **served over
    /// `http://`, not opened with `file://`**, because a browser refuses to load modules and
    /// WebAssembly from a file URL's opaque origin. `python3 -m http.server` in the folder is
    /// enough.
    ///
    /// An app that has no server also has no front door, no scheduled refresh, and no HTTP, SQL
    /// or bucket sources: those are things a server was doing. A Parquet file is refused as well,
    /// because an exported page carries its data as text.
    Export {
        app: PathBuf,
        /// Where to write. Created if it is not there; existing files of the same names are
        /// overwritten and nothing else is touched.
        #[arg(long, default_value = "dist")]
        out: PathBuf,
        /// The wasm module. The default is `target/wasm32-unknown-unknown/release/` **as a
        /// relative path**, so it only finds anything when this runs from a dagpane
        /// workspace that has just built it. An installed `dagpane` needs this flag.
        #[arg(long)]
        wasm: Option<PathBuf>,
    },

    /// Serve the app.
    Run {
        app: PathBuf,
        #[arg(long, default_value_t = 8787)]
        port: u16,
        /// The address to bind. Defaults to loopback; binding anything else with no
        /// `--auth-jwks` prints a warning saying who can reach it.
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        /// Reload on save: when the manifest, a renderer it loads or a local file a source
        /// reads changes and still compiles, open pages show the new version within a second,
        /// keeping their filters and layout. A save that does not compile is printed and the
        /// last version that did keeps serving.
        #[arg(long)]
        watch: bool,
        #[command(flatten)]
        liveness: LivenessArgs,
        #[command(flatten)]
        auth: AuthArgs,
    },

    /// Serve the app as one replica of however many.
    ///
    /// The same app `run` serves, deployed the other way. `run` is a person and a laptop: it
    /// binds loopback, prints a URL, and stops when that person stops it. This is one process
    /// of several behind a load balancer, where something else decides when it starts, when it
    /// stops, and whether traffic goes to it — and decides those by asking. So every default
    /// that `run` sets for the laptop, this one sets for the fleet:
    ///
    /// * **binds every interface**, because a container that binds loopback is a container
    ///   nothing can reach;
    /// * **answers probes** on a second listener you do not publish — `/healthz` for liveness,
    ///   `/readyz` for whether to send it work — and gives a Prometheus its page there too, at
    ///   `/metrics`;
    /// * **drains before it stops**: goes unready, waits for the balancer to notice, and only
    ///   then closes the listener;
    /// * **stops on `SIGTERM`**, which is the signal every supervisor actually sends;
    /// * **takes the origins you publish it at**, because the allowlist derived from a
    ///   wildcard bind is one no browser ever sends.
    ///
    /// Replicas do not talk to each other and no viewer has to come back to the same one, so the
    /// count is yours to pick. What they must share is the same manifest bytes, and `/healthz` reports the digest of the ones
    /// this replica holds so a rollout can check that they agree.
    Serve {
        app: PathBuf,
        #[arg(long, default_value_t = 8787)]
        port: u16,
        /// The address to bind. Every interface by default — the opposite of `run`, and for
        /// the opposite reason.
        #[arg(long, default_value = "0.0.0.0")]
        bind: String,
        /// The port of the listener that answers `/healthz`, `/readyz` and `/metrics`. Not the
        /// app's, and **not one to publish**: leave it out of the Service, the target group or
        /// the upstream, and let only the supervisor and whatever scrapes it reach it. Keeping it
        /// off the app's port is also what keeps that port's four endpoints four.
        #[arg(long, default_value_t = 9787)]
        admin_port: u16,
        /// The address the probe listener binds. Every interface, because a supervisor probes
        /// the pod's own address and not its loopback.
        #[arg(long, default_value = "0.0.0.0")]
        admin_bind: String,
        /// A public origin this app is reached at — scheme, host and port, no trailing slash.
        /// Repeatable.
        ///
        /// **A wildcard bind needs this or the app is inert.** The `Origin` allowlist is
        /// otherwise derived from the address bound, so `0.0.0.0:8787` allows exactly
        /// `http(s)://0.0.0.0:8787` — an origin no browser sends. The page then loads with
        /// `200` and the socket is refused with `403`, so the controls do nothing and nothing
        /// says why.
        #[arg(long = "origin", value_name = "URL")]
        origins: Vec<String>,
        /// Seconds to answer `/readyz` with `503` before the listener closes.
        ///
        /// Make it longer than the balancer's health interval times its unhealthy threshold:
        /// that product is how long the balancer may take to notice, and this is the window it
        /// has to notice in. Too short and the last connections routed here are reset; too long
        /// and every rollout pays it per replica.
        #[arg(long, value_name = "SECONDS", default_value_t = 5)]
        drain_seconds: u64,
        #[command(flatten)]
        snapshots: SnapshotsArgs,
        /// Seconds to wait at start-up for a worker to publish what this app cannot start without.
        ///
        /// Meanwhile `/healthz` answers `200` and `/readyz` `503`, naming the sources waited for,
        /// so a supervisor neither kills this replica nor sends it anybody. Past it the command
        /// fails and says why each was not there. A source that declares its columns and has a
        /// `refresh_secs` is not waited for: its panes say that it has not been loaded, and fill
        /// when it is published. A store that cannot be used at all, a bucket that does not exist
        /// or a key it does not know, is an error at once. `0` looks once and does not wait.
        #[arg(
            long,
            value_name = "SECONDS",
            default_value_t = 120,
            requires = "snapshots"
        )]
        snapshots_wait_seconds: u64,
        #[command(flatten)]
        liveness: LivenessArgs,
        #[command(flatten)]
        auth: AuthArgs,
    },

    /// Re-read the app's sources and print exactly what that cost.
    ///
    /// Two filters decide the answer, and the command shows both. A source's own cheap
    /// staleness check — a file's mtime and length, an `ETag`, a row count — decides whether
    /// it is read at all. The engine's digest of what came back decides whether any cell
    /// recomputes. So a source that was rewritten with identical content is read and then
    /// repaints nothing, and the pass reports `visited: 0` either way.
    Refresh {
        app: PathBuf,
        /// Read every source whatever its staleness check says. For the cases that check
        /// cannot cover — a file rewritten within its filesystem's timestamp granularity at
        /// the same length, a server that sends no validator, a table whose row count did
        /// not move.
        #[arg(long)]
        force: bool,
        /// Keep re-reading every this many seconds until interrupted, printing each pass that
        /// found something moved.
        ///
        /// Without it the command reads once — and on a freshly compiled app that is
        /// *always* the unchanged case, because compiling it read the sources a moment ago.
        /// That single reading proves the cheap path costs nothing and proves nothing about
        /// the other one. Watching is how a person sees a source actually move: edit the
        /// file, and the next pass names the cells that recomputed.
        #[arg(long, value_name = "SECONDS")]
        watch: Option<u64>,
        /// Machine-readable, for a CI gate that asserts on the numbers. One object per pass
        /// under `--watch`, newline-delimited.
        #[arg(long)]
        json: bool,
    },

    /// Serve every app in a directory from one process, routed by the `Host` header.
    ///
    /// `sales.toml` becomes the app `sales`, reachable at `sales.localhost` and, for each
    /// `--domain example.com`, at `sales.example.com` — exactly one label in front of a
    /// declared domain. Any other name, a bare `Host: sales` and an IP address get 404 before
    /// anything is read, because a `Host` header is whatever a DNS-rebinding page makes it.
    /// One process, one port, one compiled graph per app however many viewers, and an explicit
    /// byte budget deciding which apps stay resident.
    ///
    /// Editing a manifest on disk changes its digest, so the next request compiles the new
    /// one and the old graph is evicted. There is no deploy step.
    ///
    /// Operated like `serve`: probes on a port of their own, a drain that goes unready before
    /// it stops accepting, and `SIGTERM`. **Readiness is whether this process can compile and
    /// serve, not whether every app it holds is healthy** — one broken manifest among four
    /// hundred is that app's error and not this replica's, and failing the probe on it would
    /// pull a working replica out of the pool to report a fault every replica shares.
    Host {
        /// A directory of `*.toml` manifests. A name that is not a DNS label is skipped and
        /// reported at start-up.
        dir: PathBuf,
        #[arg(long, default_value_t = 8787)]
        port: u16,
        /// The address to bind. Same warning as `run`, and it matters more here: this one
        /// serves several apps at once.
        #[arg(long, default_value = "127.0.0.1")]
        bind: String,
        /// A domain these apps are published under: with `--domain example.com`, `sales.toml`
        /// also answers at `sales.example.com`. Repeatable. `*.example.com` means the same;
        /// either way it is exactly one label, the app, in front of it.
        ///
        /// **Without it every app answers only at `<app>.localhost`**, so a proxy forwarding a
        /// real hostname gets 404 for every app, and stderr names the refused domain once.
        /// Name a zone whose DNS you control: this trusts every name directly under it. Never a
        /// shared wildcard service (`localtest.me`, `lvh.me`, `nip.io`, `sslip.io`) or a
        /// public suffix (`duckdns.org`, `github.io`, `co.uk`). `.local` is refused: any machine
        /// on the network answers for it.
        #[arg(long = "domain", value_name = "DOMAIN")]
        domains: Vec<String>,
        /// How many megabytes of loaded source data to hold across every app. Past it, the
        /// least recently opened app is evicted; an app larger than the whole budget is
        /// refused rather than admitted at every other app's expense.
        ///
        /// What viewers hold is not in it, and it can be the larger term: a viewer of a
        /// pipeline that keeps rows holds about those rows again. `/healthz` on the admin port
        /// reports it per app, beside this budget. Nothing is evicted or refused on it.
        #[arg(long, default_value_t = 512)]
        budget_mb: u64,
        /// How many minutes an app may go unopened before the idle sweep drops it.
        ///
        /// The sweep runs at half this, so an app leaves somewhere between this and one and a
        /// half times it. `0` turns the sweep off, and then an app leaves residency only on a
        /// redeploy or under budget pressure.
        #[arg(long, default_value_t = 60)]
        idle_minutes: u64,
        /// The probe listener's port. Not the app port, and **not one to publish** — see
        /// `dagpane serve --help`.
        #[arg(long, default_value_t = 9787)]
        admin_port: u16,
        /// The address the probe listener binds.
        #[arg(long, default_value = "0.0.0.0")]
        admin_bind: String,
        /// Seconds to answer `/readyz` with `503` before the listener closes.
        #[arg(long, value_name = "SECONDS", default_value_t = 5)]
        drain_seconds: u64,
        #[command(flatten)]
        snapshots: SnapshotsArgs,
        #[command(flatten)]
        liveness: LivenessArgs,
        #[command(flatten)]
        auth: AuthArgs,
    },

    /// Pull the sources of apps into a store of snapshots, on their schedules, so that the
    /// replicas serving them do not read the origins.
    ///
    /// Every `http`, `sql` and `bucket` source of the manifests is read every `refresh_secs`,
    /// viewers or none, and published when its rows have changed. `dagpane serve` and `dagpane
    /// host`, given the same manifests and the same `--snapshots`, show what was published: an
    /// origin is asked once an interval however many replicas there are, and they need none of
    /// its credentials. A source several apps have is read once, as often as the most impatient
    /// of them asks. Files are not pulled: they are read by whoever serves the app.
    ///
    /// **Start as many as you like.** Workers given the same sources and the same store share
    /// them out by themselves, with no leader and nothing to configure. One that is stopped is
    /// replaced within 15 seconds, one that is killed within a minute.
    ///
    /// **The apps are not compiled**, only their sources: a cell that does not work, or a pane
    /// over a column that is not there, is not noticed here. `dagpane check` finds it, before the
    /// manifest is deployed.
    ///
    /// `/healthz` on the admin port says which worker holds each source, and which directory of the
    /// store it is in. `/readyz` answers `200` once every source has rows in the store, so a
    /// rollout does not go on past a query that has never worked. A store or an origin that does
    /// not answer is tried again, for as long as it takes. Exits `0` on `SIGTERM` or `SIGINT`, and
    /// `1` at once for a manifest named here that is not good or a `--snapshots` that is no store.
    Worker(WorkerArgs),
}

/// What `worker` is given. A type of its own so that the arm that runs it is one line.
#[derive(Clone, Debug, clap::Args)]
pub struct WorkerArgs {
    /// The app manifests, and directories of `*.toml` manifests, in any mixture.
    ///
    /// A manifest named by itself is read once, when the worker starts. A directory is read again
    /// every 15 seconds: a manifest added to it is pulled for, one taken away is not, and one that
    /// no longer parses goes on as it last was, and is reported.
    #[arg(value_name = "APP|DIR", required = true)]
    pub apps: Vec<PathBuf>,
    /// Where to publish: `s3://bucket/prefix`, or a directory that is there already and that
    /// whoever serves the apps can reach too. One of them for each environment.
    ///
    /// Everything in it can be deleted at any time, and is read again. For a bucket the
    /// credentials are those of where this runs, the region is `AWS_REGION`, and the endpoint, when
    /// it is not AWS's, `AWS_ENDPOINT_URL_S3`. It takes `s3:GetObject`, `s3:PutObject` and
    /// `s3:DeleteObject` on the prefix and `s3:ListBucket` on the bucket.
    #[arg(long, value_name = "STORE")]
    pub snapshots: String,
    /// Read every source once, now, whoever else is pulling it, and exit: `1` if any failed. For a
    /// CronJob, a CI step, or a refresh somebody is waiting for.
    ///
    /// It takes no share of the sources and opens no probe listener, so it can run beside the
    /// workers that do. Nobody promises to come again, so a dashboard does not call its rows late.
    #[arg(long)]
    pub once: bool,
    /// How many origins to read at once. Every one of them is held in memory while it is read, and
    /// none between reads.
    #[arg(long, value_name = "N", default_value_t = 4, value_parser = clap::value_parser!(u16).range(1..))]
    pub parallel: u16,
    /// The probe listener's port. **Not one to publish** — see `dagpane serve --help`.
    #[arg(long, default_value_t = 9787)]
    pub admin_port: u16,
    /// The address the probe listener binds.
    #[arg(long, default_value = "0.0.0.0")]
    pub admin_bind: String,
    /// Seconds to let the reads under way finish once told to stop. What has not finished by then
    /// is dropped, and read again by whichever worker takes the source over. Keep it below the
    /// time a supervisor allows before it kills.
    #[arg(long, value_name = "SECONDS", default_value_t = 5)]
    pub drain_seconds: u64,
}

/// Where the rows of sources that somewhere else holds come from, shared by `serve` and `host`.
///
/// Not `run`'s: a person at a laptop has the credentials of what they are looking at, and a store
/// between the two would be one more thing to start.
#[derive(Clone, Debug, clap::Args)]
pub struct SnapshotsArgs {
    /// Read every `http`, `sql` and `bucket` source from this store, where `dagpane worker`
    /// publishes them, and never from its origin: a directory that both can reach, or
    /// `s3://bucket/prefix`.
    ///
    /// The origins are then read once however many replicas there are, and a replica needs none of
    /// their credentials. It looks for newer rows every 30 seconds while somebody is viewing, or
    /// at a source's `refresh_secs` when that is less; what a page says of how old its rows are,
    /// and whether they can still be read, is the worker's word. Files are read as always.
    ///
    /// For a bucket the credentials are those of where this runs, the region is `AWS_REGION`, and
    /// the endpoint, when it is not AWS's, `AWS_ENDPOINT_URL_S3`. Nothing is written: it takes
    /// `s3:GetObject` on the prefix, and `s3:ListBucket` on the bucket, without which S3 will not
    /// say of an object that it is not there.
    #[arg(long, value_name = "STORE")]
    pub snapshots: Option<String>,
}

/// What keeps a connection alive and what gives up on it, shared by `run`, `serve` and `host`:
/// how often a quiet connection is pinged, how long a frame may take to be written, and how long
/// a ping may go unanswered.
///
/// One group rather than three copies, so the three commands cannot disagree about a default
/// or a flag's name, and so one function turns it into what the server takes. The defaults are
/// the server's own, so a flag left out asks for exactly what the server would choose.
#[derive(Clone, Copy, Debug, clap::Args)]
pub struct LivenessArgs {
    /// Seconds between pings on a connection that has gone quiet. `0` sends none.
    ///
    /// A load balancer reclaims a connection it has seen no bytes on — 60 seconds by
    /// default for an AWS ALB, an nginx `proxy_read_timeout` and most ingress
    /// controllers. **A dashboard nobody is clicking is the ordinary case, not an idle
    /// one**, so without this the page goes quiet after a minute of being read, with no
    /// error anywhere to say why. Raise the balancer's timeout as well, not instead.
    #[arg(long, value_name = "SECONDS", default_value_t = dagpane_serve::HEARTBEAT.as_secs())]
    pub heartbeat_seconds: u64,
    /// Seconds one frame may take to be written, beyond what a 128 kbit/s link needs for
    /// it, before its connection is dropped. `0` waits forever.
    ///
    /// A client that stops reading — a wedged tab, a proxy that stopped forwarding, or a
    /// client doing it on purpose — leaves a connection that has something to send it
    /// waiting in that send, holding its session and, for a scheduled source, the rows it
    /// had when it stopped. A client reading over a slow link is given the time each frame
    /// needs on top, so one large frame does not get it taken for one that stopped; a
    /// client sent more than its link carries can still fall far enough behind to be
    /// dropped the same way.
    #[arg(long, value_name = "SECONDS", default_value_t = dagpane_serve::WRITE_TIMEOUT.as_secs())]
    pub write_timeout_seconds: u64,
    /// Seconds a client has to answer a ping, beyond what a 128 kbit/s link needs for what
    /// it was sent since its last answer, before its connection is dropped. `0` waits
    /// forever, and with `--heartbeat-seconds 0` there is no ping to answer.
    ///
    /// The case the write deadline cannot see: a client that has stopped reading on a
    /// connection with nothing to send it, or gone without a word — a laptop shut, a phone
    /// off the network, a NAT that forgot the connection. No write waits on it, the pings
    /// keep the balancer's idle timeout from firing, and TCP takes a quarter of an hour to
    /// give up on a peer that stopped acknowledging, and never on one whose kernel still
    /// does. A desktop browser answers pings with no JavaScript involved, so a page in a
    /// background tab, or busy in its script, keeps answering.
    #[arg(long, value_name = "SECONDS", default_value_t = dagpane_serve::PING_TIMEOUT.as_secs())]
    pub ping_timeout_seconds: u64,
}

/// The front door's flags, shared by `run` and `host`.
///
/// Flat rather than nested under one `--auth` value: OIDC genuinely has this many inputs,
/// and a single opaque string would hide which one an operator got wrong.
#[derive(Clone, Debug, clap::Args)]
pub struct AuthArgs {
    /// The provider's JWKS document, as a FILE.
    ///
    /// Giving this turns authentication on. It is a file and not a URL on purpose: this
    /// runtime asks nobody but the sources a manifest names, so there is no discovery to fail at
    /// start-up, nothing to redirect, and an air-gapped install works. Rotating keys is a
    /// copy and a restart.
    #[arg(long, value_name = "FILE")]
    pub auth_jwks: Option<String>,

    /// The `iss` every token must carry.
    #[arg(long, value_name = "URL")]
    pub auth_issuer: Option<String>,

    /// The `aud` every token must carry. Your provider mints tokens for every service you
    /// run; without this, any of them opens this one.
    #[arg(long, value_name = "AUD")]
    pub auth_audience: Option<String>,

    /// Signature algorithms to accept, comma-separated. Asymmetric only — `HS*` and `none`
    /// are not spellable here.
    #[arg(long, value_name = "LIST", default_value = "RS256,ES256")]
    pub auth_alg: String,

    /// A claim listing the app ids its holder may open; `*` means all of them.
    #[arg(long, value_name = "CLAIM")]
    pub auth_apps_claim: Option<String>,

    /// Let any valid token open anything this process serves. The right answer for a single
    /// app behind a door that already decided who may reach it.
    #[arg(long)]
    pub auth_any_app: bool,

    /// Clock skew allowed on `exp` and `nbf`, in seconds.
    #[arg(long, value_name = "SECONDS", default_value_t = 5)]
    pub auth_leeway_secs: u64,

    /// Where to send a viewer to sign in. With the two below, the bundled page runs the
    /// PKCE flow itself; without them it says a token must arrive another way.
    #[arg(long, value_name = "URL")]
    pub auth_authorize_url: Option<String>,

    /// Where the page exchanges its code for a token.
    #[arg(long, value_name = "URL")]
    pub auth_token_url: Option<String>,

    /// This deployment's client id at the provider. Public: PKCE exists so a page needs no
    /// secret.
    #[arg(long, value_name = "ID")]
    pub auth_client_id: Option<String>,

    /// Scopes to ask for.
    #[arg(long, value_name = "SCOPES", default_value = "openid profile email")]
    pub auth_scope: String,

    /// The JWKS of the service that mints embed tokens, which turns embedding on: an app framed
    /// inside another site's page, with inputs fixed by the token. `dagpane host` only, and only
    /// beside `--auth-jwks` — an app framed with its inputs locked must not open unlocked to
    /// anyone without a token.
    #[arg(long, value_name = "FILE")]
    pub embed_jwks: Option<String>,

    /// The `iss` an embed token must carry: the minting service.
    #[arg(long, value_name = "URL")]
    pub embed_issuer: Option<String>,

    /// The `aud` an embed token must carry. Make it one no sign-in token carries.
    #[arg(long, value_name = "AUD")]
    pub embed_audience: Option<String>,

    /// Algorithms an embed token may be signed with [default: ES256].
    ///
    /// No clap default, so a flag given where it does nothing is seen and refused.
    #[arg(long, value_name = "LIST")]
    pub embed_alg: Option<String>,

    /// How far from now an embed token's `exp` may be [default: 900]. A token good for longer
    /// is refused.
    #[arg(long, value_name = "SECONDS")]
    pub embed_max_lifetime_secs: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum GraphFormat {
    /// Indented, one cell per line, in evaluation order.
    Text,
    /// A `flowchart` block, for pasting into a document that renders one.
    Mermaid,
    /// Cells, edges and heights, for a tool.
    Json,
}
