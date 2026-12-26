//! `dagpane new`, through the binary: what it writes is a dashboard that `check` passes and an
//! interaction runs on, for every dataset this repository ships — and it never overwrites one.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn dagpane(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dagpane"))
        .args(args)
        .output()
        .expect("the binary was built by the test harness")
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn examples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

#[test]
fn every_bundled_dataset_becomes_a_dashboard_check_passes() {
    let mut files = vec![examples().join("sales.csv")];
    let mut data: Vec<PathBuf> = std::fs::read_dir(examples().join("data"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    data.sort();
    files.extend(data);
    assert!(files.len() > 10, "the sweep found the datasets");
    for extension in ["csv", "json", "ndjson"] {
        assert!(
            files
                .iter()
                .any(|f| f.extension().is_some_and(|e| e == extension)),
            "the sweep found a .{extension}"
        );
    }

    let dir = tempfile::tempdir().unwrap();
    for file in &files {
        let name = file.file_stem().unwrap().to_str().unwrap();
        let app_dir = dir.path().join(name);
        let mut args = vec![
            "new",
            app_dir.to_str().unwrap(),
            "--from",
            file.to_str().unwrap(),
        ];
        // An API's answer, whose rows are inside it: the one file `new` has to be told of.
        if name == "support_tickets" {
            args.extend(["--records", "data.tickets"]);
        }
        let made = dagpane(&args);
        assert!(
            made.status.success(),
            "new failed on {name}:\n{}",
            said(&made)
        );
        let app = app_dir.join("app.toml");
        let checked = dagpane(&["check", app.to_str().unwrap()]);
        assert!(
            checked.status.success(),
            "check failed on the dashboard made from {name}:\n{}\n{}",
            said(&checked),
            std::fs::read_to_string(&app).unwrap()
        );
    }
}

#[test]
fn the_sales_dashboard_has_what_its_data_suggests_and_its_controls_work() {
    let dir = tempfile::tempdir().unwrap();
    let app_dir = dir.path().join("dash");
    let made = dagpane(&[
        "new",
        app_dir.to_str().unwrap(),
        "--from",
        examples().join("sales.csv").to_str().unwrap(),
        "--title",
        "Daily \"sales\"",
    ]);
    let printed = said(&made);
    assert!(made.status.success(), "{printed}");
    assert!(
        printed.contains("control: Region (region, 4 values)"),
        "{printed}"
    );
    assert!(
        printed.contains("control: Minimum amount (amount,"),
        "{printed}"
    );
    assert!(
        printed.contains("--watch"),
        "it says what to do next: {printed}"
    );

    let app = app_dir.join("app.toml");
    let text = std::fs::read_to_string(&app).unwrap();
    for want in [
        r#"title = "Daily \"sales\"""#,
        "refresh_secs = 300",
        r#"line = { x_column = "day", y_column = "total" }"#,
        r#"bar = { label_column = "region", value_column = "total" }"#,
        "[[section]]",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }

    // A real interaction on what it wrote: the dropdown it made filters, and the pass is cheap.
    let explained = dagpane(&["explain", app.to_str().unwrap(), "--set", "region=north"]);
    let out = said(&explained);
    assert!(explained.status.success(), "{out}");
    assert!(out.contains("evaluated"), "{out}");
}

#[test]
fn an_existing_manifest_is_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("app.toml"), "mine").unwrap();
    let out = dagpane(&[
        "new",
        dir.path().to_str().unwrap(),
        "--from",
        examples().join("sales.csv").to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    assert!(said(&out).contains("never overwrites"), "{}", said(&out));
    assert_eq!(
        std::fs::read_to_string(dir.path().join("app.toml")).unwrap(),
        "mine"
    );
}

#[test]
fn a_csv_that_cannot_be_read_is_said_and_nothing_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let out = dagpane(&[
        "new",
        dir.path().join("dash").to_str().unwrap(),
        "--from",
        dir.path().join("missing.csv").to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    assert!(said(&out).contains("missing.csv"), "{}", said(&out));
    assert!(!dir.path().join("dash/app.toml").exists());
}
