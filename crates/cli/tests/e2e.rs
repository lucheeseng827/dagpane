//! The binary, run as a user runs it.
//!
//! These assert on the exact text the commands print, because the README quotes that text
//! and a README whose transcripts drift is a README nobody trusts twice.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/sales.toml")
}

fn dagpane(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dagpane"))
        .args(args)
        .output()
        .expect("the binary was built by the test harness")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn check_accepts_the_bundled_example() {
    let out = dagpane(&["check", example().to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);
    assert!(text.contains("Sales explorer — 11 cells"), "{text}");
    assert!(text.ends_with("  ok\n"), "{text}");
}

#[test]
fn check_reports_a_broken_app_and_exits_non_zero() {
    // Target-scoped AND process-unique: `CARGO_TARGET_TMPDIR` alone is shared by every
    // process in a run, so two concurrent invocations would race on the same broken.toml.
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("broken-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("broken.toml");
    std::fs::write(
        &path,
        "[app]\ntitle = \"t\"\n[[cell]]\nname = \"a\"\nfrom = \"ghost\"\n",
    )
    .unwrap();

    let out = dagpane(&["check", path.to_str().unwrap()]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("`ghost`"), "{err}");
}

/// The image does not run as root, so a directory only root may list is an ordinary mistake.
#[cfg(unix)]
#[test]
fn a_directory_host_may_not_list_is_not_called_an_empty_one() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let mode = |mode| std::fs::set_permissions(dir.path(), PermissionsExt::from_mode(mode));
    mode(0o000).unwrap();
    // Root lists it all the same, and is told the truth: it is empty.
    let listed = std::fs::read_dir(dir.path()).is_ok();
    let out = dagpane(&["host", dir.path().to_str().unwrap()]);
    mode(0o700).unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    let says = if listed {
        "holds no app"
    } else {
        "cannot list"
    };
    assert!(said.contains(says), "{said}");
}

#[test]
fn check_says_what_a_declaration_refuses_and_fails_on_data_that_breaks_it() {
    let dir =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("declared-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("app.toml");
    std::fs::write(
        &path,
        "[app]\ntitle = \"Declared\"\n\n[[source]]\nname = \"sales\"\ncsv = \"sales.csv\"\n\n\
         [[source.column]]\nname = \"region\"\ntype = \"text\"\n\n\
         [[source.column]]\nname = \"revenue\"\ntype = \"float\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("sales.csv"), "region,revenue,channel\nn,1.5,web\n").unwrap();

    let out = dagpane(&["check", path.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);
    assert!(
        text.contains(
            "  sales: declares 2 column(s); a read missing one, or holding one as another type, \
             is refused\n  sales: dropped 1 undeclared column(s): channel\n"
        ),
        "{text}"
    );

    std::fs::write(dir.join("sales.csv"), "region\nn\n").unwrap();
    let out = dagpane(&["check", path.to_str().unwrap()]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("source `sales`: what it read is not what it declares: column `revenue` is missing — declared float"),
        "{err}"
    );
}

/// `order_by` is a rule every read is held to, so `check` says so — and warns when the key
/// leaves rows in the file's order, naming how many.
#[test]
fn check_says_what_order_by_sorts_and_warns_when_the_key_ties() {
    let dir =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("order-by-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("sales.csv"),
        "id,region,revenue\n3,n,1\n1,s,2\n2,n,3\n",
    )
    .unwrap();
    let manifest = |key: &str| {
        let path = dir.join(format!("{key}.toml"));
        std::fs::write(
            &path,
            format!(
                "[app]\ntitle = \"Ordered\"\n\n[[source]]\nname = \"sales\"\n\
                 csv = \"sales.csv\"\norder_by = [\"{key}\"]\n"
            ),
        )
        .unwrap();
        dagpane(&["check", path.to_str().unwrap()])
    };

    let out = manifest("id");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);
    assert!(
        text.contains("  sales: every read is sorted by id\n"),
        "{text}"
    );
    assert!(!text.contains("warning"), "{text}");

    let out = manifest("region");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);
    assert!(
        text.contains("  warning: sales: 2 of 3 rows share their region with another row"),
        "{text}"
    );

    let out = manifest("channel");
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(
            "order_by names `channel`, which its rows do not have; they have: id, region, revenue"
        ),
        "{err}"
    );
}

/// A scheduled `sql` source with nothing to watch is warned about before anything is read, so the
/// warning is there even where the database is not reachable — here, nowhere.
#[test]
fn check_warns_on_a_scheduled_sql_source_with_nothing_to_watch() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("watch-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("app.toml");
    std::fs::write(
        &path,
        "[app]\ntitle = \"Orders\"\n\n[[source]]\nname = \"orders\"\nrefresh_secs = 60\n\
         sql = { dsn = \"postgres://ro@127.0.0.1:1/shop\", query = \"select 1 as n\" }\n",
    )
    .unwrap();
    let out = dagpane(&["check", path.to_str().unwrap()]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("warning") && err.contains("source `orders` is re-read on its schedule only"),
        "{err}"
    );
}

/// A pushed source is written to rather than read, so `check` says what bounds it and that
/// nothing in the binary is what writes to it.
#[test]
fn check_says_what_bounds_a_pushed_source_and_what_fills_it() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("pushed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("app.toml");
    std::fs::write(
        &path,
        "[app]\ntitle = \"Live\"\n\n[[source]]\nname = \"orders\"\n\
         push = { window = \"24h\", max_rows = 5000, coalesce = \"2s\" }\n\n\
         [[source.column]]\nname = \"amount\"\ntype = \"float\"\n",
    )
    .unwrap();

    let out = dagpane(&["check", path.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);
    assert!(
        text.contains(
            "  orders: pushed; holds at most 5000 rows, and a batch leaves once one arrives more \
             than 1d after it; brought up to date every 2 s while anyone is viewing the app\n  \
             orders: nothing in this binary appends to it; a program embedding dagpane does, \
             through `App::push`\n  orders: declares 1 column(s)"
        ),
        "{text}"
    );
}

/// `check` reads every source now. A scheduled source that declares its columns may start
/// without rows under `run` — but a check that passed over a source it could not read would
/// pass a deploy whose panes open on "never loaded", so `check` fails, naming it.
#[test]
fn check_fails_on_a_source_it_cannot_read_that_run_would_start_without() {
    let dir = std::env::temp_dir().join(format!("dagpane-unread-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("app.toml");
    std::fs::write(
        &path,
        "[app]\ntitle = \"Unread\"\n\n[[source]]\nname = \"sales\"\ncsv = \"missing.csv\"\n\
         refresh_secs = 60\n\n[[source.column]]\nname = \"region\"\ntype = \"text\"\n",
    )
    .unwrap();
    let out = dagpane(&["check", path.to_str().unwrap()]);
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(!out.status.success(), "{}", stdout(&out));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("source `sales` could not be read:")
            && err
                .contains("`run` and `serve` would start without its rows and read it every 60 s"),
        "{err}"
    );
}

/// A bundle reads every source once, as it is written, and has no schedule to read one later:
/// `export` refuses a source it could not read rather than write a page that never loads it.
#[test]
fn export_refuses_a_source_it_cannot_read() {
    let dir = std::env::temp_dir().join(format!("dagpane-unread-export-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("app.toml");
    std::fs::write(
        &path,
        "[app]\ntitle = \"Unread\"\n\n[[source]]\nname = \"sales\"\ncsv = \"missing.csv\"\n\
         refresh_secs = 60\n\n[[source.column]]\nname = \"region\"\ntype = \"text\"\n",
    )
    .unwrap();
    let out_dir = dir.join("bundle");
    let out = dagpane(&[
        "export",
        path.to_str().unwrap(),
        "--out",
        out_dir.to_str().unwrap(),
    ]);
    let written = out_dir.exists();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(!out.status.success(), "{}", stdout(&out));
    assert!(
        !written,
        "a bundle was written for a source it could not read"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("source `sales` could not be read:")
            && err.contains("a bundle reads it once, as it is written")
            && !err.contains("its panes say so"),
        "{err}"
    );
}

/// `check --embed-lock`: the bundled app's `all_time_revenue` sums every region for every
/// holder, so locking `region` fails, naming it and the way in — in the words the README quotes.
#[test]
fn an_embed_lock_that_leaves_a_pane_open_fails_the_check_naming_it() {
    let out = dagpane(&[
        "check",
        example().to_str().unwrap(),
        "--embed-lock",
        "region",
    ]);
    assert!(!out.status.success(), "{}", stdout(&out));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(
            "error: pane `all_time_revenue` is not downstream of locked input `region`\n  \
             all_time_revenue ← sales   (no path through `region`)\n  an embed that locks \
             `region` would show this pane the same to every holder"
        ),
        "{err}"
    );
    assert!(!err.contains("pane `revenue`"), "{err}");
    let text = stdout(&out);
    assert!(
        text.contains(
            "  note: `filtered` skips its filter on `region` when it is \"all\" — a lock of \
             `region` to \"all\" would skip it too, and may show its holder rows that filter \
             keeps out; `embed::admits` refuses such a lock, for whatever issues tokens to call\n"
        ),
        "{text}"
    );

    // A lock named twice is checked, and noted, once.
    let out = dagpane(&[
        "check",
        example().to_str().unwrap(),
        "--embed-lock",
        "region",
        "--embed-lock",
        "region",
    ]);
    assert_eq!(stdout(&out).matches("note: `filtered`").count(), 1);
    assert_eq!(
        String::from_utf8_lossy(&out.stderr)
            .matches("pane `all_time_revenue`")
            .count(),
        1
    );

    let out = dagpane(&[
        "check",
        example().to_str().unwrap(),
        "--embed-lock",
        "sales",
    ]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("`sales` is not an input of this app"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn an_embed_lock_every_pane_passes_through_is_said_and_passes() {
    let dir = std::env::temp_dir().join(format!("dagpane-lock-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("sales.csv"), "region,amount\nnorth,10\nsouth,20\n").unwrap();
    let path = dir.join("app.toml");
    std::fs::write(
        &path,
        "[app]\ntitle = \"Locked\"\n\n[[source]]\nname = \"sales\"\ncsv = \"sales.csv\"\n\n\
         [[input]]\nname = \"region\"\nselect = { options = [\"north\", \"south\"], default = \
         \"north\" }\n\n[[cell]]\nname = \"mine\"\nfrom = \"sales\"\n[[cell.step]]\nfilter = { \
         column = \"region\", op = \"eq\", param = \"region\" }\n\n[[pane]]\ncell = \"mine\"\n\
         table = {}\n",
    )
    .unwrap();
    let out = dagpane(&["check", path.to_str().unwrap(), "--embed-lock", "region"]);
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);
    assert!(
        text.ends_with(
            "  embed lock `region`: every pane showing a source's rows (1) passes through it\n  \
             ok\n"
        ),
        "{text}"
    );
}

/// The rows of other customers are kept back and the names an author wrote are not, so the check
/// that a page is fit for one customer says which those are.
#[test]
fn an_embed_lock_says_which_names_in_a_chart_it_does_not_keep_back() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("sales.csv"),
        "region,amount\nnorth,10\nsouth,20\n",
    )
    .unwrap();
    let path = dir.path().join("app.toml");
    let app = "[app]\ntitle = \"Locked\"\n[[source]]\nname = \"sales\"\ncsv = \"sales.csv\"\n\
               [[input]]\nname = \"region\"\ntext = { default = \"north\" }\n[[cell]]\nname = \
               \"mine\"\nfrom = \"sales\"\n[[cell.step]]\nfilter = { column = \"region\", op = \
               \"eq\", param = \"region\" }\n[[pane]]\ncell = \"mine\"\n";
    let said = |chart: &str, locked: &[&str]| {
        std::fs::write(&path, format!("{app}chart = {{ {chart} }}\n")).unwrap();
        let out = dagpane(&[&["check", path.to_str().unwrap()], locked].concat());
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        stdout(&out)
    };
    let lock = ["--embed-lock", "region"];
    let plain = r#"kind = "bar", x = "region", y = "amount""#;
    let named =
        format!(r#"{plain}, order = ["south"], marks = [{{ x = "north", label = "Acme" }}]"#);
    let note =
        "  note: the names in `order`, `marks` of pane `mine` are sent to every holder of an \
                embed, whatever it is locked to\n";
    assert!(said(&named, &lock).contains(note));
    assert!(!said(&named, &[]).contains("note:"));
    let bridge = r#"kind = "waterfall", x = "region", y = "amount", totals = ["south"]"#;
    assert!(said(bridge, &lock).contains("  note: the names in `totals` of pane `mine` are sent"));
    assert!(!said(plain, &lock).contains("note:"));
}

#[test]
fn explain_prints_the_interaction_and_names_what_was_never_looked_at() {
    let out = dagpane(&[
        "explain",
        example().to_str().unwrap(),
        "--set",
        "min_amount=400",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);

    assert!(text.contains("looked at 8 of 11 cells"), "{text}");
    assert!(text.contains("reused   channel_count"), "{text}");
    assert!(text.contains("same value — nothing below it ran"), "{text}");
    assert!(
        text.contains("3 cell(s) never looked at: sales, region, all_time_revenue"),
        "{text}"
    );
    assert!(
        text.contains("patch: 3 of 7 panes — revenue, order_count, region_totals"),
        "{text}"
    );
    assert!(
        !text.lines().any(|l| l.ends_with(' ')),
        "no line may end in whitespace; a README quoting this would carry it"
    );
}

#[test]
fn explain_with_nothing_set_says_so_rather_than_printing_an_empty_pass() {
    let out = dagpane(&["explain", example().to_str().unwrap()]);
    assert!(out.status.success());
    assert!(stdout(&out).contains("nothing was set"), "{}", stdout(&out));
}

#[test]
fn explain_reports_a_no_op_interaction_as_a_no_op() {
    // The dropdown already reads "all". Setting it there again must not report a pass.
    let out = dagpane(&[
        "explain",
        example().to_str().unwrap(),
        "--set",
        "region=all",
    ]);
    let text = stdout(&out);
    assert!(text.contains("nothing changed"), "{text}");
}

#[test]
fn explain_sets_several_inputs_in_one_pass() {
    let out = dagpane(&[
        "explain",
        example().to_str().unwrap(),
        "--set",
        "min_amount=100",
        "--set",
        "region=north",
    ]);
    let text = stdout(&out);
    assert!(
        text.contains("set min_amount = 100, region = north"),
        "{text}"
    );
    assert!(text.contains("epoch 2"), "one pass, not two:\n{text}");
}

#[test]
fn explain_takes_a_list_with_commas_between_or_as_json() {
    let dir = tempfile::tempdir().unwrap();
    let app = dir.path().join("app.toml");
    std::fs::write(
        dir.path().join("sales.csv"),
        "city,n\nOslo,1\n\"Washington, DC\",2\n,4\n",
    )
    .unwrap();
    std::fs::write(
        &app,
        r#"
[app]
title = "Cities"
[[source]]
name = "sales"
csv = "sales.csv"
[[input]]
name = "cities"
multi_select = { options = ["Oslo", "Bergen", "Washington, DC", ""] }
[[cell]]
name = "picked"
from = "sales"
[[cell.step]]
filter = { column = "city", op = "in", param = "cities", skip_when = [] }
[[pane]]
cell = "picked"
table = {}
"#,
    )
    .unwrap();
    let set = |cities: &str| {
        let arg = format!("cities={cities}");
        dagpane(&["explain", app.to_str().unwrap(), "--set", &arg])
    };
    for good in ["Oslo,Bergen", r#"["Washington, DC", ""]"#, "Oslo"] {
        let out = set(good);
        assert!(
            out.status.success(),
            "{good}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let out = set("Washington, DC");
    assert!(!out.status.success(), "a comma is between two names");
}

#[test]
fn explain_rejects_a_value_a_widget_could_not_produce() {
    let out = dagpane(&[
        "explain",
        example().to_str().unwrap(),
        "--set",
        "min_amount=99999",
    ]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("outside its range"), "{err}");
}

#[test]
fn explain_json_carries_the_same_numbers_as_the_text() {
    let out = dagpane(&[
        "explain",
        example().to_str().unwrap(),
        "--set",
        "min_amount=400",
        "--json",
    ]);
    let json: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("valid JSON");
    let trace = &json["interaction"]["trace"];
    assert_eq!(trace["total_cells"], 11);
    assert_eq!(trace["steps"].as_array().unwrap().len(), 8);
    assert_eq!(
        json["interaction"]["panes_sent"].as_array().unwrap().len(),
        3
    );
}

/// `examples/apps/21-orders-churn.toml`, and a rewrite of its orders this test owns.
fn orders_rewritten(name: &str, rewrite: impl FnOnce(&str) -> String) -> (PathBuf, PathBuf) {
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("replace-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let orders = std::fs::read_to_string(examples.join("data/orders.csv")).unwrap();
    let file = dir.join("orders.csv");
    std::fs::write(&file, rewrite(&orders)).unwrap();
    (examples.join("apps/21-orders-churn.toml"), file)
}

fn replace(app: &Path, file: &Path, json: bool) -> Output {
    let spec = format!("orders={}", file.display());
    let mut args = vec!["explain", app.to_str().unwrap(), "--replace-source", &spec];
    if json {
        args.push("--json");
    }
    dagpane(&args)
}

#[test]
fn explain_replace_source_with_the_same_rows_costs_nothing() {
    let (app, file) = orders_rewritten("same", str::to_string);
    let out = replace(&app, &file, false);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);
    assert!(text.contains("the same data the app holds"), "{text}");
    assert!(text.contains("0 of 7 panes were sent"), "{text}");
}

#[test]
fn explain_replace_source_prices_an_appended_row_and_a_reorder() {
    // One row appended that changes nothing shown: every cell reruns (the row count is in
    // every key) and nothing is sent.
    let (app, file) = orders_rewritten("append", |o| {
        format!("{o}20001,2026-10-31,east,paid,100.00,5.00,0.0001,2026-11-01T00:00:00Z\n")
    });
    let out = replace(&app, &file, false);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);
    assert!(text.contains("read 20001 rows"), "{text}");
    assert!(text.contains("looked at 8 of 9 cells"), "{text}");
    assert!(text.contains("patch: 0 of 7 panes"), "{text}");

    // A FILE that is not there fails the command rather than reading as "not applied".
    let out = replace(&app, &file.with_file_name("ordrs.csv"), true);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("is not a file"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // The same rows in another order.
    let (app, file) = orders_rewritten("reversed", |o| {
        let mut lines: Vec<&str> = o.lines().collect();
        lines[1..].reverse();
        lines.join("\n") + "\n"
    });
    let out = replace(&app, &file, true);
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let i = &json["interaction"];
    assert_eq!(i["replaced_source"]["outcome"], "applied");
    assert_eq!(i["replaced_source"]["rows"], 20000);
    assert_eq!(i["panes_sent"].as_array().unwrap().len(), 5, "{i}");
}

#[test]
fn explain_replace_source_ignores_an_added_column_and_refuses_a_dropped_one() {
    let (app, file) = orders_rewritten("added", |o| {
        let mut out = String::new();
        for (n, line) in o.lines().enumerate() {
            out.push_str(line);
            out.push_str(if n == 0 { ",channel\n" } else { ",web\n" });
        }
        out
    });
    // A column added upstream is not a new shape: it is dropped and named, and the rest is the
    // data the app holds.
    let out = replace(&app, &file, false);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);
    assert!(
        text.contains("ignored 1 column(s) the app does not hold: channel"),
        "{text}"
    );
    assert!(text.contains("the same data the app holds"), "{text}");

    // A column the app holds that is gone is: refused, by name, and the page keeps its rows.
    let (_, dropped) = orders_rewritten("dropped", |o| {
        o.lines()
            .map(|line| line.rsplit_once(',').unwrap().0.to_string() + "\n")
            .collect()
    });
    let out = replace(&app, &dropped, false);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = stdout(&out);
    assert!(text.contains("not applied"), "{text}");
    assert!(
        text.contains("column `updated_at` is missing — held text"),
        "{text}"
    );
    assert!(text.contains("the page keeps the rows it had"), "{text}");

    // A cell that is not a source, and two measurements at once, are refused outright.
    let out = dagpane(&[
        "explain",
        app.to_str().unwrap(),
        "--replace-source",
        &format!("revenue={}", file.display()),
    ]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no source `revenue`"));

    let out = dagpane(&[
        "explain",
        app.to_str().unwrap(),
        "--change-column",
        "orders.amount",
        "--replace-source",
        &format!("orders={}", file.display()),
    ]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("--change-column") && err.contains("cannot be used with"),
        "{err}"
    );
}

/// A file swapped in for a feed of changes is a feed too: what the app would see of it is what it
/// folds to, not the changes themselves.
#[test]
fn explain_replace_source_folds_a_feed_of_changes() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("feed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let app = dir.join("app.toml");
    std::fs::write(
        &app,
        "[app]\ntitle = \"Orders\"\n\n[[source]]\nname = \"orders\"\ncsv = \"feed.csv\"\n\
         changes = { preset = \"debezium-postgres\", key = [\"id\"] }\n\n\
         [[cell]]\nname = \"n\"\nfrom = \"orders\"\n[[cell.step]]\ncount = true\n\n\
         [[pane]]\ncell = \"n\"\nmetric = { label = \"Orders\" }\n",
    )
    .unwrap();
    let feed = "op,source.lsn,before.id,after.id,after.amount\nc,1,,1,10\nc,2,,2,20\n";
    std::fs::write(dir.join("feed.csv"), feed).unwrap();
    let out = dagpane(&["check", app.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // An order that came and went leaves the rows the app holds, so nothing reruns.
    let next = dir.join("next.csv");
    std::fs::write(&next, format!("{feed}c,3,,3,30\nd,4,3,,\n")).unwrap();
    let out = replace(&app, &next, true);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let same: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("valid JSON");
    std::fs::write(&next, format!("{feed}d,3,1,,\n")).unwrap();
    let out = replace(&app, &next, true);
    let less: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("valid JSON");
    let sent =
        |json: &serde_json::Value| json["interaction"]["panes_sent"].as_array().map(Vec::len);
    assert_eq!(sent(&same), Some(0), "{same}");
    assert_eq!(sent(&less), Some(1), "{less}");
}

#[test]
fn graph_prints_every_cell_in_height_order() {
    let out = dagpane(&["graph", example().to_str().unwrap()]);
    let text = stdout(&out);
    let heights: Vec<u32> = text
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter_map(|h| h.parse().ok())
        .collect();
    assert_eq!(heights.len(), 11);
    assert!(
        heights.windows(2).all(|w| w[0] <= w[1]),
        "heights are not ascending: {heights:?}"
    );
}

#[test]
fn graph_mermaid_is_a_flowchart_with_one_edge_per_declared_input() {
    let out = dagpane(&["graph", example().to_str().unwrap(), "--format", "mermaid"]);
    let text = stdout(&out);
    assert!(text.starts_with("flowchart TD\n"), "{text}");
    // Node ids are synthetic and positional; the author's name only ever appears inside a
    // quoted label, so a cell called `a"]; b[[evil` cannot reshape the diagram.
    assert!(text.contains("c0[(\"sales\")]"), "{text}");
    assert!(text.contains("c1([\"min_amount\"])"), "{text}");
    assert!(text.contains("c3[\"filtered\"]"), "{text}");
    assert!(
        text.contains("c0 --> c3") && text.contains("c1 --> c3"),
        "{text}"
    );
    assert_eq!(
        text.matches(" --> ").count(),
        10,
        "one arrow per declared edge:\n{text}"
    );
}

#[test]
fn graph_json_describes_the_structure_a_tool_would_want() {
    let out = dagpane(&["graph", example().to_str().unwrap(), "--format", "json"]);
    let json: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("valid JSON");
    let cells = json["cells"].as_array().unwrap();
    assert_eq!(cells.len(), 11);
    let filtered = cells.iter().find(|c| c["name"] == "filtered").unwrap();
    assert_eq!(filtered["kind"], "cell");
    assert_eq!(filtered["inputs"].as_array().unwrap().len(), 3);
}

/// The binary, run until it exits on its own, for a command expected to stop at start-up.
///
/// Killed after `within` and failed rather than waited on: a server that was meant to stop and
/// is still running is listening on something, and `output()` would wait on it for ever.
fn dagpane_exiting(args: &[&str], within: Duration) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_dagpane"))
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the binary was built by the test harness");
    let until = Instant::now() + within;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= until {
            let _ = child.kill();
            let out = child.wait_with_output().unwrap();
            panic!(
                "dagpane {args:?} was still running after {within:?}:\n{}{}",
                stdout(&out),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

/// Both listeners on loopback, at these ports.
fn on<'a>(port: &'a str, admin_port: &'a str) -> [&'a str; 8] {
    [
        "--bind",
        "127.0.0.1",
        "--port",
        port,
        "--admin-bind",
        "127.0.0.1",
        "--admin-port",
        admin_port,
    ]
}

#[test]
fn a_server_whose_port_is_taken_prints_no_url_and_names_the_address() {
    // Each serving command prints its address once the port is bound, so a URL on screen is
    // something listening on it. A port that is taken stops the command before that line, with
    // an error naming the address it could not bind: the app's or the probes'.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    let app = example();
    let app = app.to_str().unwrap();
    let apps = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let apps = apps.to_str().unwrap();
    let commands: Vec<Vec<&str>> = vec![
        vec!["run", app, "--port", &port],
        ["serve", app].into_iter().chain(on(&port, "0")).collect(),
        ["serve", app].into_iter().chain(on("0", &port)).collect(),
        ["host", apps].into_iter().chain(on(&port, "0")).collect(),
        ["host", apps].into_iter().chain(on("0", &port)).collect(),
    ];
    for args in commands {
        let out = dagpane_exiting(&args, Duration::from_secs(30));
        let printed = stdout(&out);
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{args:?} succeeded");
        assert!(
            !printed.contains("http://"),
            "{args:?} printed a URL it was not listening on:\n{printed}"
        );
        assert!(
            said.contains(&format!("dagpane: 127.0.0.1:{port}: ")),
            "{args:?} did not name the address it could not bind: {said}"
        );
    }
    drop(taken);
}

/// Everything `pipe` says, a line at a time as it says it.
fn collect(pipe: impl Read + Send + 'static) -> Arc<Mutex<String>> {
    let text = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&text);
    std::thread::spawn(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            let mut text = sink.lock().unwrap();
            text.push_str(&line);
            text.push('\n');
        }
    });
    text
}

/// A serving command, killed when the test lets go of it, and what it has printed.
struct Serving {
    child: Child,
    stdout: Arc<Mutex<String>>,
    stderr: Arc<Mutex<String>>,
}

impl Drop for Serving {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Serving {
    fn start(args: &[&str]) -> Serving {
        let mut child = Command::new(env!("CARGO_BIN_EXE_dagpane"))
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the binary was built by the test harness");
        Serving {
            stdout: collect(child.stdout.take().unwrap()),
            stderr: collect(child.stderr.take().unwrap()),
            child,
        }
    }

    /// The first line it printed containing `needle`, waiting up to 30 s for it.
    fn printed(&self, needle: &str) -> String {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            let found = self
                .stdout
                .lock()
                .unwrap()
                .lines()
                .find(|line| line.contains(needle))
                .map(str::to_owned);
            if let Some(line) = found {
                return line;
            }
            assert!(
                Instant::now() < until,
                "it never printed {needle:?}:\n{}{}",
                self.stdout.lock().unwrap(),
                self.stderr.lock().unwrap()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// The port in the first URL on `line`: `http://127.0.0.1:41234`,
/// `http://sales.localhost:41234/` or `http://127.0.0.1:41234/healthz, /readyz`.
fn port_in(line: &str) -> u16 {
    line.split("http://")
        .nth(1)
        .and_then(|rest| rest.split(['/', ' ']).next())
        .and_then(|authority| authority.rsplit_once(':'))
        .and_then(|(_, port)| port.parse().ok())
        .unwrap_or_else(|| panic!("no port in a URL on {line:?}"))
}

/// The status of `GET path` from what is listening on loopback at `port`, addressed to `host`.
fn get(port: u16, host: &str, path: &str) -> u16 {
    fetch(port, host, path).0
}

/// [`get`], and everything after the status line: the headers and the body.
fn fetch(port: u16, host: &str, path: &str) -> (u16, String) {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port))
        .unwrap_or_else(|e| panic!("nothing is listening on the port printed, {port}: {e}"));
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut stream = BufReader::new(stream);
    let mut status = String::new();
    stream.read_line(&mut status).unwrap();
    let code = status
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("not an HTTP status line: {status:?}"));
    let mut rest = String::new();
    stream.read_to_string(&mut rest).unwrap();
    (code, rest)
}

#[test]
fn every_address_a_server_prints_is_listening() {
    // The other half of the test above. An address is printed once its listener is bound, and
    // read from the listener: asked for port 0, each command prints the port the kernel picked,
    // and the app answers on it, and the probes on theirs.
    let app = example();
    let app = app.to_str().unwrap();
    let apps = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let apps = apps.to_str().unwrap();

    let run = Serving::start(&["run", app, "--port", "0"]);
    let port = port_in(&run.printed("dagpane: http://"));
    assert_eq!(get(port, &format!("127.0.0.1:{port}"), "/"), 200, "run");

    let serve = Serving::start(&[["serve", app].as_slice(), &on("0", "0")].concat());
    let port = port_in(&serve.printed("dagpane: app "));
    let probes = port_in(&serve.printed("dagpane: probes "));
    assert_eq!(get(port, &format!("127.0.0.1:{port}"), "/"), 200, "serve");
    let health = get(probes, &format!("127.0.0.1:{probes}"), "/healthz");
    assert_eq!(health, 200, "serve's probes");

    let host = Serving::start(&[["host", apps].as_slice(), &on("0", "0")].concat());
    let port = port_in(&host.printed("http://sales.localhost:"));
    let probes = port_in(&host.printed("dagpane: probes "));
    assert_eq!(
        get(port, &format!("sales.localhost:{port}"), "/"),
        200,
        "host"
    );
    let health = get(probes, &format!("127.0.0.1:{probes}"), "/healthz");
    assert_eq!(health, 200, "host's probes");
}

#[test]
fn host_prints_an_eviction_the_budget_or_a_redeploy_made() {
    // Only the idle sweep used to print, so an app the budget put away left without a word.
    let dir = tempfile::tempdir().unwrap();
    let rows: String = (0..50_000).map(|i| format!("{i},{i}.5\n")).collect();
    let publish = |app: &str, title: &str| {
        let manifest = format!(
            "[app]\ntitle = \"{title}\"\n[[source]]\nname = \"rows\"\ncsv = \"rows.csv\"\n\
             [[cell]]\nname = \"n\"\nfrom = \"rows\"\n[[cell.step]]\ncount = true\n\
             [[pane]]\ncell = \"n\"\nmetric = {{ label = \"Rows\" }}\n"
        );
        std::fs::write(dir.path().join(format!("{app}.toml")), manifest).unwrap();
    };
    std::fs::write(dir.path().join("rows.csv"), format!("id,amount\n{rows}")).unwrap();
    publish("first", "First");
    publish("second", "Second");

    // Either app fits in a megabyte, and the two do not.
    let apps = dir.path().to_str().unwrap();
    let args = [["host", apps, "--budget-mb", "1"].as_slice(), &on("0", "0")].concat();
    let host = Serving::start(&args);
    let port = port_in(&host.printed("http://first.localhost:"));
    let open = |app: &str| assert_eq!(get(port, &format!("{app}.localhost:{port}"), "/"), 200);

    open("first");
    open("second");
    let line = host.printed("dagpane: evicted first@");
    assert!(line.contains("OverBudget"), "{line}");

    publish("second", "Second, again");
    open("second");
    let line = host.printed("dagpane: evicted second@");
    assert!(line.contains("Redeployed"), "{line}");
}

#[test]
fn metrics_name_the_command_and_the_version_the_binary_gives() {
    let app = example();
    let app = app.to_str().unwrap();
    let apps = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let apps = apps.to_str().unwrap();
    let version = dagpane(&["--version"]);
    let version = String::from_utf8(version.stdout).unwrap();
    let version = version.trim().strip_prefix("dagpane ").unwrap();

    for (role, target) in [("serve", app), ("host", apps)] {
        let server = Serving::start(&[[role, target].as_slice(), &on("0", "0")].concat());
        let line = server.printed("dagpane: probes ");
        // Printed among the addresses, because it is on the listener an operator has to reach
        // and has to keep to themselves.
        assert!(line.contains("/metrics"), "{line}");
        let (status, page) = fetch(port_in(&line), "prometheus", "/metrics");
        assert_eq!(status, 200, "{role}");
        let build = format!("dagpane_build_info{{version=\"{version}\",role=\"{role}\"}} 1\n");
        assert!(page.contains(&build), "no {build} in:\n{page}");
        // The name the app is known by in every label is its file's, which `serve` takes from the
        // path it was given.
        let rows = "dagpane_source_rows{app=\"sales\",source=\"sales\"} 600\n";
        assert_eq!(page.contains(rows), role == "serve", "{role}:\n{page}");
    }
}

impl Serving {
    /// Everything it has written to stderr, once `needle` is in it, waiting up to 30 s.
    fn said(&self, needle: &str) -> String {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            let said = self.stderr.lock().unwrap().clone();
            if said.contains(needle) {
                return said;
            }
            assert!(Instant::now() < until, "it never said {needle:?}:\n{said}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn host_answers_only_the_names_it_was_given() {
    // `dagpane host` routes `<app>.localhost` and `<app>.<--domain>`, and nothing else: a name
    // anyone else's DNS answers for is the name a rebinding page sends, as Host and as Origin.
    let apps = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let apps = apps.to_str().unwrap();
    let host = Serving::start(
        &[
            ["host", apps, "--domain", "example.com"].as_slice(),
            &on("0", "0"),
        ]
        .concat(),
    );
    let names = host.printed("dagpane: names ");
    assert!(
        names.contains("<app>.localhost, <app>.example.com"),
        "{names}"
    );
    let port = port_in(&host.printed("http://sales.localhost:"));

    for name in ["sales.localhost", "sales.example.com"] {
        assert_eq!(get(port, &format!("{name}:{port}"), "/"), 200, "{name}");
    }
    for name in ["sales.attacker.example", "sales", "127.0.0.1"] {
        assert_eq!(get(port, &format!("{name}:{port}"), "/"), 404, "{name}");
    }

    // Said once per domain, however many names under it are tried: a forgotten --domain is one
    // line to read, and a scanner choosing names cannot choose how much this writes. A name
    // under something that could never be declared (`com`) is said without the hint.
    assert_eq!(get(port, &format!("ops.attacker.example:{port}"), "/"), 404);
    assert_eq!(get(port, &format!("sales.com:{port}"), "/"), 404);
    // One label too deep under the domain that IS declared: said as that, never as a name under
    // no answered domain, and the hint to declare it is conditional on its being a zone.
    assert_eq!(get(port, &format!("x.sales.example.com:{port}"), "/"), 404);
    // Last, under a key of its own: the collector reads stderr in order, so once this line is
    // in, any line the requests before it caused is in too — including one that should not be.
    assert_eq!(get(port, &format!("x.sentinel.example:{port}"), "/"), 404);
    let said = host.said("refused Host \"x.sentinel.example\"");
    assert_eq!(
        said.matches("refused Host").count(),
        6,
        "attacker.example, the bare name, the address, com, sales.example.com and the sentinel, \
         once each:\n{said}"
    );
    assert!(
        said.contains("refused Host \"sales.attacker.example\""),
        "{said}"
    );
    assert!(
        !said.contains("refused Host \"ops.attacker.example\""),
        "{said}"
    );
    assert!(
        said.contains("If attacker.example is a domain you control"),
        "{said}"
    );
    let com = said
        .lines()
        .find(|line| line.contains("refused Host \"sales.com\""))
        .expect("sales.com was refused and said");
    assert!(!com.contains("pass --domain"), "{com}");
    let deep = said
        .lines()
        .find(|line| line.contains("refused Host \"x.sales.example.com\""))
        .expect("x.sales.example.com was refused and said");
    assert!(deep.contains("one label in front of example.com"), "{deep}");
    assert!(!deep.contains("no domain this host answers"), "{deep}");
    assert!(
        deep.contains("If sales.example.com is a zone of its own"),
        "{deep}"
    );
}

#[test]
fn a_domain_that_begins_with_an_app_is_warned_about_at_start_up() {
    let apps = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let apps = apps.to_str().unwrap();
    let host = Serving::start(
        &[
            ["host", apps, "--domain", "sales.example.com"].as_slice(),
            &on("0", "0"),
        ]
        .concat(),
    );
    let said = host.said("begins with sales");
    assert!(
        said.contains("--domain sales.example.com begins with sales"),
        "{said}"
    );
    assert!(said.contains("pass --domain example.com"), "{said}");
}

#[test]
fn a_domain_that_is_a_url_is_refused_at_start_up() {
    let apps = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
    let apps = apps.to_str().unwrap();
    let out = dagpane_exiting(
        &[
            ["host", apps, "--domain", "https://example.com/"].as_slice(),
            &on("0", "0"),
        ]
        .concat(),
        Duration::from_secs(30),
    );
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(said.contains("write `example.com`"), "{said}");
    assert!(!stdout(&out).contains("http://"), "{}", stdout(&out));
}

/// The status a WebSocket upgrade at `port` gets with this `Origin`, or with none: `101` when it
/// upgrades. Written by hand, as `get` is, so the headers are the test's.
fn upgrade(port: u16, host: &str, origin: Option<&str>) -> u16 {
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port))
        .unwrap_or_else(|e| panic!("nothing is listening on the port printed, {port}: {e}"));
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let origin = origin
        .map(|o| format!("Origin: {o}\r\n"))
        .unwrap_or_default();
    write!(
        stream,
        "GET /ws HTTP/1.1\r\nHost: {host}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n{origin}\r\n"
    )
    .unwrap();
    let mut status = String::new();
    BufReader::new(stream).read_line(&mut status).unwrap();
    status
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or_else(|| panic!("not an HTTP status line: {status:?}"))
}

#[test]
fn serve_takes_the_origins_it_is_given_in_place_of_the_bound_address() {
    // Through the binary rather than the library: `--origin` reaches the server, and it
    // REPLACES the allowlist derived from the bound address rather than adding to it — so
    // behind a proxy, the address the process happens to bind is not an origin a page may use
    // either. A wildcard bind left alone allows only `http(s)://0.0.0.0:<port>`, which no
    // browser sends; that is how the documented container served a page with dead controls.
    let app = example();
    let app = app.to_str().unwrap();
    let serve = Serving::start(
        &[
            // Repeatable, and each one written as an operator might: the second is the form
            // a browser never sends, which the server receives as the form it does.
            [
                "serve",
                app,
                "--origin",
                "https://dash.example",
                "--origin",
                "HTTPS://Second.Example:443",
            ]
            .as_slice(),
            &on("0", "0"),
        ]
        .concat(),
    );
    let port = port_in(&serve.printed("dagpane: app "));
    let host = format!("127.0.0.1:{port}");

    assert_eq!(upgrade(port, &host, Some("https://dash.example")), 101);
    assert_eq!(upgrade(port, &host, Some("https://second.example")), 101);
    assert_eq!(upgrade(port, &host, Some("https://evil.example")), 403);
    // Exact, not a prefix: a name that merely begins with a declared one is somebody else's.
    assert_eq!(
        upgrade(port, &host, Some("https://dash.example.evil.example")),
        403
    );
    assert_eq!(
        upgrade(port, &host, Some(&format!("http://127.0.0.1:{port}"))),
        403,
        "the bound address is still allowed beside --origin"
    );
    // No Origin at all is a non-browser client, which the check is not about.
    assert_eq!(upgrade(port, &host, None), 101);
}
