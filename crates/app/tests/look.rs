//! How a page looks is presentation only. These tests hold that line from both sides: what an
//! author writes reaches the opening frame, checked, and nothing they write reaches the
//! engine.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use dagpane_app::{compile, manifest, App, AppSession, ManifestError, ServerMessage};
use dagpane_core::Value;

fn examples() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

fn sales_text() -> String {
    std::fs::read_to_string(examples().join("sales.toml")).expect("the bundled example")
}

/// The bundled example with a theme, and a layout on two of its panes. Nothing else changes.
/// The theme goes at the end: TOML allows `[app.theme]` anywhere after `[app]`.
fn styled_text() -> String {
    let theme = "\n[app.theme]\nscheme = \"dark\"\ndensity = \"compact\"\naccent = \"#B4532A\"\n";
    (sales_text() + theme)
        .replacen(
            "cell = \"revenue\"\n",
            "cell = \"revenue\"\nlayout = { columns = 4, accent = \"#2f6f4f\" }\n",
            1,
        )
        .replacen(
            "cell = \"region_totals\"\n",
            "cell = \"region_totals\"\nlayout = { columns = 8, height = 320 }\n",
            1,
        )
}

fn compile_text(text: &str) -> Result<App, ManifestError> {
    compile(&manifest::parse(text)?, &examples())
}

fn init_json(app: &Arc<App>) -> serde_json::Value {
    let (mut s, trace) = AppSession::open(Arc::clone(app));
    let init = s.init_message(&trace, None);
    serde_json::to_value(&init).unwrap()
}

#[test]
fn the_fixture_really_does_style_two_panes() {
    // A guard on the fixture: if the example's panes were renamed, the replacements above
    // would silently do nothing and every test below would pass on an unstyled app.
    let app = compile_text(&styled_text()).expect("the styled example compiles");
    let laid_out: Vec<&str> = app
        .panes
        .iter()
        .filter(|p| p.layout.is_some())
        .map(|p| p.id.as_str())
        .collect();
    assert_eq!(laid_out, vec!["revenue", "region_totals"]);
    assert!(app.theme.is_some());
}

#[test]
fn the_theme_and_layouts_reach_the_opening_frame() {
    let app = Arc::new(compile_text(&styled_text()).unwrap());
    let init = init_json(&app);
    assert_eq!(
        init["theme"],
        serde_json::json!({"scheme": "dark", "density": "compact", "accent": "#b4532a"}),
        "the accent is lower-cased on the way in"
    );
    let panes = init["panes"].as_array().unwrap();
    let revenue = panes.iter().find(|p| p["id"] == "revenue").unwrap();
    assert_eq!(
        revenue["layout"],
        serde_json::json!({"columns": 4, "accent": "#2f6f4f"})
    );
    let totals = panes.iter().find(|p| p["id"] == "region_totals").unwrap();
    assert_eq!(
        totals["layout"],
        serde_json::json!({"columns": 8, "height": 320})
    );
}

#[test]
fn an_app_that_styles_nothing_sends_the_frame_it_always_sent() {
    let app = Arc::new(compile_text(&sales_text()).unwrap());
    let init = init_json(&app);
    assert!(init.get("theme").is_none(), "no `theme` key at all");
    for pane in init["panes"].as_array().unwrap() {
        assert!(pane.get("layout").is_none(), "no `layout` key on {pane}");
    }
}

#[test]
fn an_empty_theme_or_layout_is_the_same_as_none() {
    let text = sales_text().replacen(
        "cell = \"revenue\"\n",
        "cell = \"revenue\"\nlayout = {}\n",
        1,
    ) + "\n[app.theme]\n";
    let app = Arc::new(compile_text(&text).unwrap());
    assert!(app.theme.is_none());
    assert!(app.panes.iter().all(|p| p.layout.is_none()));
    let init = init_json(&app);
    assert!(init.get("theme").is_none());
}

#[test]
fn styling_changes_nothing_the_engine_does() {
    // The boundary, asserted rather than described: the same interaction on the plain and
    // the styled app visits, runs and sends exactly the same things.
    let interact = |app: Arc<App>| {
        let (mut s, first) = AppSession::open(app);
        s.full_views();
        let mut values = BTreeMap::new();
        values.insert("min_amount".to_string(), Value::float(400.0));
        s.set(&values).unwrap();
        let (trace, patch) = s.commit();
        (first.summary(), trace.summary(), patch)
    };
    let plain = interact(Arc::new(compile_text(&sales_text()).unwrap()));
    let styled = interact(Arc::new(compile_text(&styled_text()).unwrap()));
    assert_eq!(plain, styled);
}

#[test]
fn a_colour_that_is_not_hex_is_refused_with_its_line() {
    let text = sales_text() + "\n[app.theme]\naccent = \"url(https://example.com/x)\"\n";
    let err = manifest::parse(&text).unwrap_err().to_string();
    assert!(err.contains("not a colour"), "{err}");
    assert!(err.contains("line"), "toml points at the line: {err}");
}

#[test]
fn a_pane_wider_than_the_grid_is_refused() {
    let text = sales_text().replacen(
        "cell = \"revenue\"\n",
        "cell = \"revenue\"\nlayout = { columns = 13 }\n",
        1,
    );
    let err = manifest::parse(&text).unwrap_err().to_string();
    assert!(err.contains("1 to 12 columns"), "{err}");
}

#[test]
fn an_unknown_theme_key_is_refused_rather_than_ignored() {
    let text = sales_text() + "\n[app.theme]\naccnet = \"#fff\"\n";
    assert!(manifest::parse(&text).is_err());
    let text = sales_text() + "\n[app.theme]\nscheme = \"sepia\"\n";
    assert!(manifest::parse(&text).is_err());
}

#[test]
fn the_theme_survives_the_manifest_round_trip_a_split_app_depends_on() {
    // A split app re-emits the parsed manifest for the browser half to compile. A theme that
    // did not survive that would leave the page's own half looking different from the app.
    let parsed = manifest::parse(&styled_text()).unwrap();
    let again = toml::to_string(&parsed).unwrap();
    let reparsed = manifest::parse(&again).unwrap();
    assert_eq!(parsed.app.theme, reparsed.app.theme);
    let layouts =
        |m: &dagpane_app::Manifest| -> Vec<_> { m.pane.iter().map(|p| p.layout.clone()).collect() };
    assert_eq!(layouts(&parsed), layouts(&reparsed));
}

#[test]
fn a_forged_frame_with_an_unsafe_colour_does_not_decode() {
    // The client is the last thing between a colour and a stylesheet; this is the check before
    // it, on the same types the server encodes.
    let forged = r##"{"type":"init","title":"t","widgets":[],"panes":[],"views":[],
        "theme":{"accent":"red;background:url(https://example.com)"},
        "stats":{"epoch":0,"total_cells":0,"visited":0,"evaluated":0,"reused":0,"changed":0,"untouched":0}}"##;
    assert!(serde_json::from_str::<ServerMessage>(forged).is_err());
    // The control: the same frame with a real colour decodes, so the refusal above is the
    // colour's and not some other field this fixture forgot.
    let honest = forged.replace("red;background:url(https://example.com)", "#b4532a");
    serde_json::from_str::<ServerMessage>(&honest).expect("the honest frame decodes");
}

/// The bundled example with this `palette`, which is all its theme says.
fn painted(palette: &str) -> Result<App, ManifestError> {
    compile_text(&format!(
        "{}\n[app.theme]\npalette = {palette}\n",
        sales_text()
    ))
}

#[test]
fn a_palette_reaches_the_opening_frame_in_the_order_it_was_written() {
    let app = painted(r##"["violet", "#0F62FE", "red"]"##).unwrap();
    assert_eq!(
        init_json(&Arc::new(app))["theme"],
        serde_json::json!({"palette": ["violet", "#0f62fe", "red"]})
    );
    let eight = r##"["#000", "#111", "#222", "#333", "#444", "#555", "#666", "#777"]"##;
    painted(eight).expect("as many as a chart has series");
}

#[test]
fn a_palette_that_could_not_tell_series_apart_is_refused() {
    for (palette, said) in [
        ("[]", "a palette is one to 8 colours, not 0"),
        (
            r##"["#000", "#111", "#222", "#333", "#444", "#555", "#666", "#777", "#888"]"##,
            "a palette is one to 8 colours, not 9",
        ),
        (
            r##"["red", "#0F62FE", "#0f62fe"]"##,
            "`#0f62fe` is in the palette twice, and two series would look the same",
        ),
        // One colour, written two ways.
        (
            r##"["#abc", "red", "#AABBCC"]"##,
            "`#aabbcc` is in the palette twice, and two series would look the same",
        ),
        (
            r#"["red", "bad"]"#,
            "`bad` has a meaning of its own, so no series takes it unasked",
        ),
        (r#"["violett"]"#, "did you mean `violet`?"),
        (r#"["url(https://example.com/x)"]"#, "is not a colour"),
    ] {
        let told = painted(palette).expect_err(palette).to_string();
        assert!(told.contains(said), "{palette}: {told}");
        assert!(told.contains("line"), "toml points at it: {told}");
    }
}

#[test]
fn a_palette_survives_the_round_trip_and_a_forged_one_does_not_decode() {
    let text = sales_text() + "\n[app.theme]\npalette = [\"aqua\", \"#0f62fe\"]\n";
    let parsed = manifest::parse(&text).unwrap();
    let again = manifest::parse(&toml::to_string(&parsed).unwrap()).unwrap();
    assert!(parsed.app.theme.as_ref().unwrap().palette.is_some());
    assert_eq!(parsed.app.theme, again.app.theme);

    let forged = r##"{"type":"init","title":"t","widgets":[],"panes":[],"views":[],
        "theme":{"palette":["red;background:url(https://example.com)"]},
        "stats":{"epoch":0,"total_cells":0,"visited":0,"evaluated":0,"reused":0,"changed":0,"untouched":0}}"##;
    assert!(serde_json::from_str::<ServerMessage>(forged).is_err());
    let honest = forged.replace("red;background:url(https://example.com)", "red");
    serde_json::from_str::<ServerMessage>(&honest).expect("the honest frame decodes");
}

#[test]
fn a_refresh_keeps_the_theme() {
    // `App::with_sources` rebuilds the app from itself when a source's rows change — every
    // scheduled refresh goes through it. A theme dropped there would vanish for every viewer
    // who opened the page after the first refresh, while the panes' layouts (cloned with the
    // panes) stayed: half a look, and only after the data had moved once.
    use dagpane_app::refresh::{read, RefreshOutcome};
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sales.toml"), styled_text()).unwrap();
    let csv = std::fs::read_to_string(examples().join("sales.csv")).unwrap();
    std::fs::write(dir.path().join("sales.csv"), &csv).unwrap();
    let app = dagpane_app::load(&dir.path().join("sales.toml")).unwrap();
    assert!(app.theme.is_some());

    // Fewer rows: a real change, so a new app is built.
    let shorter: Vec<&str> = csv.lines().collect();
    std::fs::write(
        dir.path().join("sales.csv"),
        shorter[..shorter.len() - 1].join("\n") + "\n",
    )
    .unwrap();
    let versions = app
        .sources
        .iter()
        .map(|b| (b.cell.clone(), b.loaded_version))
        .collect();
    let reading = read(
        &app,
        &versions,
        RefreshOutcome::Force,
        |_| true,
        dagpane_app::source_builder,
    );
    let next = app
        .with_sources(&reading)
        .unwrap()
        .expect("one row fewer is new rows");
    assert_eq!(next.theme, app.theme, "the refreshed app lost its theme");
    let init = init_json(&Arc::new(next));
    assert_eq!(init["theme"]["scheme"], "dark");
}

/// The bundled example in two sections, shown as tabs. `channels` and `top_orders` are left
/// out on purpose: a pane no section lists must still be drawn.
fn sectioned_text() -> String {
    sales_text()
        + r#"
[app.layout]
sections = "tabs"

[[section]]
title = "Headline"
panes = ["revenue", "all_time_revenue", "order_count", "channel_count"]

[[section]]
id = "by-region"
title = "By region"
panes = ["region_totals"]
collapsed = true
"#
}

#[test]
fn sections_reach_the_opening_frame() {
    let app = Arc::new(compile_text(&sectioned_text()).unwrap());
    let init = init_json(&app);
    assert_eq!(
        init["arrangement"],
        serde_json::json!({
            "mode": "tabs",
            "sections": [
                {"id": "headline", "title": "Headline",
                 "panes": ["revenue", "all_time_revenue", "order_count", "channel_count"]},
                {"id": "by-region", "title": "By region", "panes": ["region_totals"],
                 "collapsed": true},
            ]
        })
    );
}

#[test]
fn an_app_without_sections_sends_no_arrangement() {
    let app = Arc::new(compile_text(&sales_text()).unwrap());
    assert!(init_json(&app).get("arrangement").is_none());
    // `[app.layout]` saying the default, with no sections, is no arrangement either.
    let text = sales_text() + "\n[app.layout]\nsections = \"stacked\"\n";
    let app = Arc::new(compile_text(&text).unwrap());
    assert!(init_json(&app).get("arrangement").is_none());
}

#[test]
fn sections_change_nothing_the_engine_does() {
    let interact = |app: Arc<App>| {
        let (mut s, first) = AppSession::open(app);
        s.full_views();
        let mut values = BTreeMap::new();
        values.insert("min_amount".to_string(), Value::float(400.0));
        s.set(&values).unwrap();
        let (trace, patch) = s.commit();
        (first.summary(), trace.summary(), patch)
    };
    let plain = interact(Arc::new(compile_text(&sales_text()).unwrap()));
    let sectioned = interact(Arc::new(compile_text(&sectioned_text()).unwrap()));
    assert_eq!(plain, sectioned);
}

#[test]
fn a_section_naming_a_pane_that_does_not_exist_fails_check() {
    let text = sales_text() + "\n[[section]]\ntitle = \"T\"\npanes = [\"revnue\"]\n";
    let err = compile_text(&text).unwrap_err().to_string();
    assert_eq!(err, "section `t`: there is no pane with id `revnue`");
}

#[test]
fn tabs_without_sections_fail_check() {
    let text = sales_text() + "\n[app.layout]\nsections = \"tabs\"\n";
    let err = compile_text(&text).unwrap_err().to_string();
    assert!(err.contains("needs at least one [[section]]"), "{err}");
}

#[test]
fn sections_survive_the_manifest_round_trip_and_a_refresh() {
    let parsed = manifest::parse(&sectioned_text()).unwrap();
    let again = manifest::parse(&toml::to_string(&parsed).unwrap()).unwrap();
    assert_eq!(parsed.section, again.section);
    assert_eq!(parsed.app.layout, again.app.layout);

    // And a refresh keeps them — the theme taught this one.
    use dagpane_app::refresh::{read, RefreshOutcome};
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sales.toml"), sectioned_text()).unwrap();
    let csv = std::fs::read_to_string(examples().join("sales.csv")).unwrap();
    std::fs::write(dir.path().join("sales.csv"), &csv).unwrap();
    let app = dagpane_app::load(&dir.path().join("sales.toml")).unwrap();
    let lines: Vec<&str> = csv.lines().collect();
    std::fs::write(
        dir.path().join("sales.csv"),
        lines[..lines.len() - 1].join("\n") + "\n",
    )
    .unwrap();
    let versions = app
        .sources
        .iter()
        .map(|b| (b.cell.clone(), b.loaded_version))
        .collect();
    let reading = read(
        &app,
        &versions,
        RefreshOutcome::Force,
        |_| true,
        dagpane_app::source_builder,
    );
    let next = app.with_sources(&reading).unwrap().expect("new rows");
    assert!(next.arrangement.is_some());
    assert_eq!(next.arrangement, app.arrangement);
}
