//! How a page looks: the theme an app opens with, and where each pane sits.
//!
//! **Presentation only, and that is a boundary rather than a description.** Nothing here
//! reaches the graph, a session, a trace or a patch. A pane's width does not change which
//! cells a slider wakes, and a dark theme does not change which views go on the wire, so
//! the product claim — an interaction recomputes what depends on it, and sends what changed
//! — is untouched by anything an author or a viewer does to the look of a page.
//!
//! There are two layers, and they compose in one direction:
//!
//!   * **The author's defaults**, written in the manifest as `[app.theme]` and a pane's
//!     `layout`, checked when the app compiles and sent once in the opening frame.
//!   * **The viewer's own changes**, made in the page and kept in that browser. They sit on
//!     top of the author's and never travel back to the server: one analyst widening a table
//!     must not rearrange it for everybody else looking at the same app.
//!
//! Every value is a closed vocabulary or a checked number, never free text. That matters more
//! than it looks: a colour lands in a CSS custom property, and a property that accepted any
//! string would accept `url(https://…)` — a page that fetches from wherever an app author, or
//! a forged frame, pointed it. [`Color`] admits `#rgb` and `#rrggbb` and nothing else, on
//! parse and on the wire alike, and the client checks again before it applies one.

use serde::{Deserialize, Serialize};

use crate::chart::{Paint, COLORS};

/// The narrowest a pane can be, in columns of the page's twelve-column grid.
pub const MIN_COLUMNS: u8 = 1;
/// The widest: the full width of the page.
pub const MAX_COLUMNS: u8 = 12;
/// The shortest a pane may be made, in CSS pixels. Below this a title and one row of a table
/// no longer fit, and a pane that cannot show its own name is a pane nobody can find.
pub const MIN_HEIGHT: u16 = 80;
/// The tallest, in CSS pixels — a ceiling on a typo, not on taste. `height = 20000` is far
/// more likely to be a missing decimal point than a pane somebody wants to scroll through.
pub const MAX_HEIGHT: u16 = 2000;

/// The theme an app opens with. Every field has a default, so `[app.theme]` names only what
/// it changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Theme {
    /// Light, dark, or whichever the viewer's system prefers.
    #[serde(default, skip_serializing_if = "is_default")]
    pub scheme: Scheme,
    /// How much room the page gives each control and pane.
    #[serde(default, skip_serializing_if = "is_default")]
    pub density: Density,
    /// The colour of bars, lines, emphasis and the repaint flash. `None` keeps the page's
    /// own, which is chosen to read in both schemes; one colour chosen for a light page can
    /// disappear on a dark one, which is a reason to leave this out rather than a bug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<Color>,
    /// The colours the series of a chart take, in the order they take them, in place of the
    /// page's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub palette: Option<Palette>,
}

impl Theme {
    /// Whether this theme says nothing a default page does not already do. A manifest that
    /// writes `[app.theme]` with nothing under it compiles to no theme at all, so its opening
    /// frame is byte-identical to one from an app that never mentioned a theme.
    pub fn is_default(&self) -> bool {
        self == &Theme::default()
    }
}

/// Light, dark, or the viewer's own preference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scheme {
    /// Follow the viewer's system setting. The default, because an author picking dark on a
    /// laptop is choosing for a viewer on a projector they have never seen.
    #[default]
    Auto,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

/// How tightly the page is set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Density {
    /// The page as it has always been.
    #[default]
    Comfortable,
    /// Less padding and smaller type, for a wall of panes an analyst wants to see at once.
    Compact,
}

/// Where one pane sits, and how it is drawn. Every field is optional: a pane with no layout
/// keeps the page's own choice, which is full width for a table, a line or a custom drawing
/// and a card for everything else.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaneLayout {
    /// Width, in columns of a twelve-column grid. A narrow window stacks every pane to the
    /// full width whatever this says, because six columns of a phone is not a pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub columns: Option<Columns>,
    /// Height in CSS pixels. Content taller than this scrolls inside the pane rather than
    /// being cut off, so a short table pane never hides rows without saying so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<Height>,
    /// This pane's own accent, over the theme's — for the one pane on a page that has to
    /// stand out, such as an error rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<Color>,
}

impl PaneLayout {
    /// Whether this layout sets nothing. An empty `layout = {}` compiles to no layout, for the
    /// same byte-identical-frame reason as [`Theme::is_default`].
    pub fn is_empty(&self) -> bool {
        self == &PaneLayout::default()
    }
}

/// A width in grid columns, [`MIN_COLUMNS`] to [`MAX_COLUMNS`]. Checked when it is parsed, so
/// a manifest that says `columns = 13` is refused with a line number, and a frame off the
/// wire that says it does not deserialize.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct Columns(u8);

impl Columns {
    /// The width, in columns.
    pub fn get(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for Columns {
    type Error = String;
    fn try_from(n: u8) -> Result<Self, String> {
        if (MIN_COLUMNS..=MAX_COLUMNS).contains(&n) {
            Ok(Columns(n))
        } else {
            Err(format!(
                "a pane is {MIN_COLUMNS} to {MAX_COLUMNS} columns wide, not {n}"
            ))
        }
    }
}

impl From<Columns> for u8 {
    fn from(c: Columns) -> u8 {
        c.0
    }
}

/// A height in CSS pixels, [`MIN_HEIGHT`] to [`MAX_HEIGHT`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct Height(u16);

impl Height {
    /// The height, in CSS pixels.
    pub fn get(self) -> u16 {
        self.0
    }
}

impl TryFrom<u16> for Height {
    type Error = String;
    fn try_from(n: u16) -> Result<Self, String> {
        if (MIN_HEIGHT..=MAX_HEIGHT).contains(&n) {
            Ok(Height(n))
        } else {
            Err(format!(
                "a pane is {MIN_HEIGHT} to {MAX_HEIGHT} pixels tall, not {n}"
            ))
        }
    }
}

impl From<Height> for u16 {
    fn from(h: Height) -> u16 {
        h.0
    }
}

/// A colour, written `#rgb` or `#rrggbb`, kept lower-case.
///
/// The narrowness is the point; see the module docs. A named colour, `rgb()`, `var()` or
/// anything else a stylesheet would accept is refused, because the set of strings a stylesheet
/// accepts includes ones that make the page load something.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Color(String);

impl Color {
    /// The colour as written, lower-cased: `#2f6f4f`.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Color {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        let hex = s.strip_prefix('#').unwrap_or("");
        let well_formed = matches!(hex.len(), 3 | 6) && hex.bytes().all(|b| b.is_ascii_hexdigit());
        if well_formed {
            Ok(Color(s.to_ascii_lowercase()))
        } else {
            Err(format!(
                "{s:?} is not a colour: write `#rgb` or `#rrggbb`, such as \"#2f6f4f\""
            ))
        }
    }
}

impl From<Color> for String {
    fn from(c: Color) -> String {
        c.0
    }
}

/// One to eight different colours for the series of a chart: names of the page's own eight, or hex.
/// The slots it leaves out keep the page's colours, less the ones it named.
///
/// The names that mean something — `accent`, `good`, `bad` and `grey` — are not for a series that
/// has nobody's word for it that it is good, or left over.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<Paint>", into = "Vec<Paint>")]
pub struct Palette(Vec<Paint>);

impl Palette {
    /// The colours, in the order series take them.
    pub fn colors(&self) -> &[Paint] {
        &self.0
    }
}

impl TryFrom<Vec<Paint>> for Palette {
    type Error = String;
    fn try_from(paints: Vec<Paint>) -> Result<Self, String> {
        // The colours told apart from each other, in the order series take them.
        let slots = &COLORS[..8];
        if !(1..=slots.len()).contains(&paints.len()) {
            return Err(format!(
                "a palette is one to {} colours, not {}",
                slots.len(),
                paints.len()
            ));
        }
        for (i, paint) in paints.iter().enumerate() {
            let name = paint.as_str();
            if !name.starts_with('#') && !slots.contains(&name) {
                return Err(format!(
                    "`{name}` has a meaning of its own, so no series takes it unasked: a palette \
                     is of `#rrggbb`, `{}`",
                    slots.join("`, `")
                ));
            }
            if paints[..i]
                .iter()
                .any(|other| other.in_full() == paint.in_full())
            {
                return Err(format!(
                    "`{name}` is in the palette twice, and two series would look the same"
                ));
            }
        }
        Ok(Palette(paints))
    }
}

impl From<Palette> for Vec<Paint> {
    fn from(palette: Palette) -> Vec<Paint> {
        palette.0
    }
}

/// `[app.layout]` — how the page shows its sections.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageLayout {
    /// Stacked one after another, or as tabs.
    #[serde(default, skip_serializing_if = "is_default")]
    pub sections: SectionMode,
}

/// How sections are drawn. A viewer can switch between the two for themselves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionMode {
    /// One after another down the page, each with a heading a viewer can collapse. The
    /// default, because it shows every pane without a click.
    #[default]
    Stacked,
    /// One section at a time, chosen from a row of tabs — for a page too long to scroll.
    Tabs,
}

/// A named group of panes, in the order it lists them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    /// Stable identity: what a viewer's saved choices for the section are kept under. Given
    /// in the manifest or derived from the title, and always `[a-z0-9_-]`.
    pub id: String,
    /// The heading, or the tab's label.
    pub title: String,
    /// The ids of its panes, in the order the section draws them.
    pub panes: Vec<String>,
    /// Whether it opens collapsed. Stacked sections only; a tab is open when it is chosen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub collapsed: bool,
}

/// The page's sections and how they are shown. `None` on an app that declares no section,
/// whose page is one grid as it always was.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Arrangement {
    /// Stacked or tabs.
    #[serde(default, skip_serializing_if = "is_default")]
    pub mode: SectionMode,
    /// The sections, in page order. A pane no section lists is still drawn — after the
    /// last section, under "Other" — so forgetting a pane in a list never makes it vanish.
    pub sections: Vec<Section>,
}

/// One `[[section]]` as written, before it is checked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SectionSpec {
    /// The section's id; derived from `title` when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The heading, or the tab's label.
    pub title: String,
    /// The panes it holds, by pane id, in order.
    pub panes: Vec<String>,
    /// Open collapsed (stacked sections only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collapsed: Option<bool>,
}

/// The longest section id, which also bounds a derived one.
pub const MAX_SECTION_ID: usize = 64;

/// Check sections against the panes that exist and build the page's arrangement.
///
/// Every refusal names the section, because the alternative failures are silent ones: a pane
/// listed under a misspelt id would simply not be in its section, and a pane listed twice
/// would be drawn in whichever section a client happened to reach first.
///
/// # Errors
///
/// `(section, reason)` for an empty or unreadable id or title, a repeated section id, a
/// section with no panes, a pane id that is not one of `panes`, a pane in two sections, or
/// a `layout` that asks for tabs with no section to make them from.
pub fn arrange(
    specs: &[SectionSpec],
    layout: Option<&PageLayout>,
    panes: &[&str],
) -> Result<Option<Arrangement>, (String, String)> {
    if specs.is_empty() {
        return match layout {
            Some(l) if l.sections != SectionMode::Stacked => Err((
                "[app.layout]".into(),
                "`sections = \"tabs\"` needs at least one [[section]] to make tabs from".into(),
            )),
            _ => Ok(None),
        };
    }
    let known: std::collections::BTreeSet<&str> = panes.iter().copied().collect();
    let mut ids = std::collections::BTreeSet::new();
    let mut placed: std::collections::BTreeMap<&str, String> = Default::default();
    let mut sections = Vec::with_capacity(specs.len());
    for spec in specs {
        let title = spec.title.trim();
        if title.is_empty() {
            return Err(("[[section]]".into(), "a section needs a `title`".into()));
        }
        let id = match &spec.id {
            Some(id) => id.clone(),
            None => slug(title),
        };
        let at = format!("section `{id}`");
        let well_formed = !id.is_empty()
            && id.len() <= MAX_SECTION_ID
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
        if !well_formed {
            return Err((
                format!("section {title:?}"),
                format!(
                    "{id:?} is not a section id: lower-case letters, digits, `-` and `_`, \
                     1 to {MAX_SECTION_ID} of them — give the section an `id`"
                ),
            ));
        }
        if !ids.insert(id.clone()) {
            return Err((at, "two sections have this id".into()));
        }
        if spec.panes.is_empty() {
            return Err((at, "a section lists at least one pane".into()));
        }
        for pane in &spec.panes {
            if !known.contains(pane.as_str()) {
                return Err((at, format!("there is no pane with id `{pane}`")));
            }
            if let Some(first) = placed.insert(pane.as_str(), id.clone()) {
                return Err((
                    at,
                    format!("pane `{pane}` is already in section `{first}`; a pane is in one"),
                ));
            }
        }
        sections.push(Section {
            id,
            title: title.to_string(),
            panes: spec.panes.clone(),
            collapsed: spec.collapsed.unwrap_or(false),
        });
    }
    Ok(Some(Arrangement {
        mode: layout.map(|l| l.sections).unwrap_or_default(),
        sections,
    }))
}

/// A title as an id: lower-case ASCII letters and digits, every other run of characters one
/// `-`. "Revenue & Orders" is `revenue-orders`. A title with nothing ASCII in it — "Ventes"
/// is fine, "売上" is not — has to be given an `id`, which `arrange` says.
fn slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    out.chars()
        .take(MAX_SECTION_ID)
        .collect::<String>()
        .trim_end_matches('-')
        .to_string()
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    v == &T::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_colour_is_hex_and_nothing_else() {
        for ok in ["#abc", "#AABBCC", "#2f6f4f"] {
            assert!(Color::try_from(ok.to_string()).is_ok(), "{ok}");
        }
        assert_eq!(
            Color::try_from("#AABBCC".to_string()).unwrap().as_str(),
            "#aabbcc"
        );
        // Each of these is a value a stylesheet would accept, and the last two would make the
        // page reach a network. None of them is a colour here.
        for bad in [
            "",
            "#",
            "#abcd",
            "#ggg",
            "red",
            "rgb(1,2,3)",
            "var(--x)",
            "url(https://example.com/x.png)",
            "#fff;background:url(https://example.com)",
        ] {
            assert!(Color::try_from(bad.to_string()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn widths_and_heights_are_bounded_at_both_ends() {
        assert!(Columns::try_from(0).is_err());
        assert!(Columns::try_from(1).is_ok());
        assert!(Columns::try_from(12).is_ok());
        assert!(Columns::try_from(13).is_err());
        assert!(Height::try_from(79).is_err());
        assert!(Height::try_from(80).is_ok());
        assert!(Height::try_from(2000).is_ok());
        assert!(Height::try_from(2001).is_err());
    }

    #[test]
    fn the_wire_refuses_what_the_manifest_refuses() {
        // A forged opening frame must not get past the check a manifest gets: the client is
        // the last thing between a colour and a stylesheet.
        let forged = r#"{"accent":"url(https://example.com)"}"#;
        assert!(serde_json::from_str::<PaneLayout>(forged).is_err());
        let wide = r#"{"columns":40}"#;
        assert!(serde_json::from_str::<PaneLayout>(wide).is_err());
    }

    fn spec(id: Option<&str>, title: &str, panes: &[&str]) -> SectionSpec {
        SectionSpec {
            id: id.map(str::to_string),
            title: title.to_string(),
            panes: panes.iter().map(|p| p.to_string()).collect(),
            collapsed: None,
        }
    }

    #[test]
    fn a_section_id_comes_from_its_title_when_not_given() {
        assert_eq!(slug("Revenue & Orders"), "revenue-orders");
        assert_eq!(slug("  Q3 — Ops  "), "q3-ops");
        assert_eq!(slug("売上"), "");
        let a = arrange(&[spec(None, "Revenue & Orders", &["a"])], None, &["a"])
            .unwrap()
            .unwrap();
        assert_eq!(a.sections[0].id, "revenue-orders");
        // Nothing ASCII to derive from: refused, and told to give an id.
        let err = arrange(&[spec(None, "売上", &["a"])], None, &["a"]).unwrap_err();
        assert!(err.1.contains("give the section an `id`"), "{err:?}");
    }

    #[test]
    fn every_way_a_section_can_be_wrong_is_refused_by_name() {
        let panes = ["a", "b"];
        let cases: Vec<(Vec<SectionSpec>, &str)> = vec![
            (vec![spec(None, "  ", &["a"])], "needs a `title`"),
            (
                vec![spec(Some("Bad Id"), "T", &["a"])],
                "is not a section id",
            ),
            (
                vec![spec(Some("x"), "T", &["a"]), spec(Some("x"), "U", &["b"])],
                "two sections have this id",
            ),
            (vec![spec(Some("x"), "T", &[])], "at least one pane"),
            (vec![spec(Some("x"), "T", &["zz"])], "no pane with id `zz`"),
            (
                vec![spec(Some("x"), "T", &["a"]), spec(Some("y"), "U", &["a"])],
                "already in section `x`",
            ),
        ];
        for (specs, want) in cases {
            let err = arrange(&specs, None, &panes).unwrap_err();
            assert!(err.1.contains(want), "wanted {want:?}, got {err:?}");
        }
    }

    #[test]
    fn tabs_with_nothing_to_make_tabs_from_are_refused_and_stacked_is_no_arrangement() {
        let tabs = PageLayout {
            sections: SectionMode::Tabs,
        };
        assert!(arrange(&[], Some(&tabs), &["a"]).is_err());
        assert_eq!(arrange(&[], Some(&PageLayout::default()), &["a"]), Ok(None));
        assert_eq!(arrange(&[], None, &["a"]), Ok(None));
    }

    #[test]
    fn defaults_encode_to_nothing() {
        assert_eq!(serde_json::to_string(&Theme::default()).unwrap(), "{}");
        assert_eq!(serde_json::to_string(&PaneLayout::default()).unwrap(), "{}");
        let t = Theme {
            scheme: Scheme::Dark,
            density: Density::Comfortable,
            accent: None,
            palette: None,
        };
        assert_eq!(serde_json::to_string(&t).unwrap(), r#"{"scheme":"dark"}"#);
    }
}
