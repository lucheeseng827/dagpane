//! Named views: a set of control values a page offers in one click.
//!
//! The person who opens a dashboard every morning opens it to look at the same slice — their
//! region, their team, last week — and without a way to keep that, they rebuild it from the
//! controls every morning. A `[[view]]` is the author's answer: a name and the values it sets,
//! shown to everybody as a button above the panes. (A viewer can also keep views of their own,
//! which never leave their browser — see the client.)
//!
//! **A view is a set of inputs and nothing else.** Choosing one is exactly what moving those
//! controls by hand would have been: the page sends the same `set` it would have sent, and the
//! server checks it the same way. So a view can show nothing a viewer could not reach, and an
//! embed's locks hold against one as they hold against a hand on the control.
//!
//! Checked here, when the app compiles, against the controls it names — the same
//! [`Widget::accepts`] that checks a value from a browser — so a view that names a control that
//! is gone, or an option that was renamed, fails the build that broke it rather than the first
//! viewer who clicks it.

use std::collections::{BTreeMap, BTreeSet};

use dagpane_core::Value;
use serde::{Deserialize, Serialize};

use crate::widget::{Widget, WidgetKind};

/// The longest view name. A button label, not a description.
pub const MAX_NAME: usize = 60;

/// The most views an app may declare. A row of buttons, not a menu.
pub const MAX_VIEWS: usize = 24;

/// One `[[view]]` as written.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetSpec {
    /// The button's label, and the view's identity: two views may not share one.
    pub name: String,
    /// `set = { region = "north", min_amount = 100 }` — each control the view moves, by input
    /// name. A control it does not name is at its default: a view is a whole state, so choosing
    /// it after another view does not keep half of the other.
    #[serde(default)]
    pub set: BTreeMap<String, toml::Value>,
}

/// A checked view, as the page is sent it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    /// The button's label.
    pub name: String,
    /// The values it sets, by input cell, each one its control accepts. Inputs it does not name
    /// are at their defaults.
    pub set: BTreeMap<String, Value>,
}

/// Check every `[[view]]` against the controls and build the views the page is sent.
///
/// Every refusal is `(view name, reason)`. The reasons are the ones a viewer would otherwise
/// meet as a rejected click: an input that is not there, a value its control would refuse, two
/// views a viewer could not tell apart.
pub fn compile(specs: &[PresetSpec], widgets: &[Widget]) -> Result<Vec<Preset>, (String, String)> {
    if specs.len() > MAX_VIEWS {
        return Err((
            "[[view]]".into(),
            format!(
                "{} views; an app may declare at most {MAX_VIEWS}",
                specs.len()
            ),
        ));
    }
    let mut names = BTreeSet::new();
    let mut out = Vec::with_capacity(specs.len());
    for spec in specs {
        let name = spec.name.trim();
        let at = if name.is_empty() {
            "[[view]]".to_string()
        } else {
            format!("view `{name}`")
        };
        if name.is_empty() {
            return Err((at, "has no name".into()));
        }
        if name.chars().count() > MAX_NAME {
            return Err((at, format!("its name is longer than {MAX_NAME} characters")));
        }
        if !names.insert(name.to_lowercase()) {
            return Err((at, "another view has the same name".into()));
        }
        let mut set = BTreeMap::new();
        for (input, raw) in &spec.set {
            let Some(widget) = widgets.iter().find(|w| &w.cell == input) else {
                let known: Vec<String> = widgets.iter().map(|w| format!("`{}`", w.cell)).collect();
                return Err((
                    at,
                    format!(
                        "sets `{input}`, which is not an input; the inputs are {}",
                        if known.is_empty() {
                            "none".to_string()
                        } else {
                            known.join(", ")
                        }
                    ),
                ));
            };
            let value = value_for(widget, raw).map_err(|reason| (at.clone(), reason))?;
            widget
                .accepts(&value)
                .map_err(|reason| (at.clone(), reason))?;
            set.insert(input.clone(), value);
        }
        out.push(Preset {
            name: name.to_string(),
            set,
        });
    }
    Ok(out)
}

/// A TOML value as the value `widget` sets: a number for a slider or a number box — written
/// `100` or `100.0`, both a float, as a moved slider sends — text for a selection or a text
/// box, and a boolean for a checkbox.
fn value_for(widget: &Widget, raw: &toml::Value) -> Result<Value, String> {
    let wrong = |wants: &str| {
        format!(
            "sets `{}` to a {}; it takes {wants}",
            widget.cell,
            raw.type_str()
        )
    };
    match (&widget.kind, raw) {
        (WidgetKind::Slider { .. } | WidgetKind::Number { .. }, toml::Value::Integer(i)) => {
            Ok(Value::float(*i as f64))
        }
        // TOML has `nan` and `inf`. NaN is outside no range — every comparison with it is false
        // — and an infinity is inside an unbounded one, so neither would be caught by
        // `Widget::accepts`; and no control a viewer could move produces either.
        (WidgetKind::Slider { .. } | WidgetKind::Number { .. }, toml::Value::Float(f))
            if !f.is_finite() =>
        {
            Err(format!(
                "sets `{}` to {f}, which is not a number a control can hold",
                widget.cell
            ))
        }
        (WidgetKind::Slider { .. } | WidgetKind::Number { .. }, toml::Value::Float(f)) => {
            Ok(Value::float(*f))
        }
        (WidgetKind::Slider { .. } | WidgetKind::Number { .. }, _) => Err(wrong("a number")),
        (WidgetKind::Select { .. } | WidgetKind::Text { .. }, toml::Value::String(s)) => {
            Ok(Value::text(s.clone()))
        }
        (WidgetKind::Select { .. } | WidgetKind::Text { .. }, _) => Err(wrong("text")),
        (WidgetKind::MultiSelect { .. } | WidgetKind::DateRange, toml::Value::Array(items)) => {
            let v = items
                .iter()
                .map(|item| item.as_str().map(Value::text))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| wrong("a list of text"))?;
            Ok(Value::List { v })
        }
        (WidgetKind::MultiSelect { .. }, _) => Err(wrong("a list of its options")),
        (WidgetKind::DateRange, _) => Err(wrong("two days, `[\"2026-01-01\", \"2026-01-31\"]`")),
        (WidgetKind::Checkbox, toml::Value::Boolean(b)) => Ok(Value::bool(*b)),
        (WidgetKind::Checkbox, _) => Err(wrong("`true` or `false`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn widgets() -> Vec<Widget> {
        vec![
            Widget {
                cell: "region".into(),
                label: "Region".into(),
                default: Value::text("all"),
                kind: WidgetKind::Select {
                    options: vec!["all".into(), "north".into(), "south".into()],
                    from: None,
                },
            },
            Widget {
                cell: "floor".into(),
                label: "Floor".into(),
                default: Value::float(0.0),
                kind: WidgetKind::Slider {
                    min: 0.0,
                    max: 500.0,
                    step: 10.0,
                },
            },
        ]
    }

    fn spec(name: &str, set: &str) -> PresetSpec {
        PresetSpec {
            name: name.into(),
            set: toml::from_str(set).unwrap(),
        }
    }

    #[test]
    fn a_view_is_checked_against_the_controls_it_sets() {
        let views = compile(
            &[
                spec("North, big orders", "region = \"north\"\nfloor = 200"),
                spec("Everything", ""),
            ],
            &widgets(),
        )
        .unwrap();
        assert_eq!(views[0].set["region"], Value::text("north"));
        assert_eq!(
            views[0].set["floor"],
            Value::float(200.0),
            "an integer is a float here"
        );
        assert!(views[1].set.is_empty(), "a view of the defaults is a view");
    }

    #[test]
    fn what_a_click_would_be_refused_for_fails_the_build() {
        let refused = |name: &str, set: &str| compile(&[spec(name, set)], &widgets()).unwrap_err();
        let (at, why) = refused("x", "regoin = \"north\"");
        assert_eq!(at, "view `x`");
        assert!(
            why.contains("`regoin`") && why.contains("`region`"),
            "{why}"
        );
        assert!(refused("x", "region = \"east\"")
            .1
            .contains("no option `east`"));
        assert!(refused("x", "floor = 900").1.contains("outside its range"));
        assert!(refused("x", "floor = \"high\"")
            .1
            .contains("takes a number"));
        for odd in ["nan", "inf", "-inf"] {
            let why = refused("x", &format!("floor = {odd}")).1;
            assert!(
                why.contains("`floor`") && why.contains("not a number a control can hold"),
                "{why}"
            );
        }
        assert!(refused("  ", "").1.contains("no name"));
        let long = "x".repeat(MAX_NAME + 1);
        assert!(refused(&long, "").1.contains("longer than"));
    }

    #[test]
    fn two_views_a_viewer_could_not_tell_apart_are_refused() {
        let (at, why) = compile(&[spec("North", ""), spec("north ", "")], &widgets()).unwrap_err();
        assert_eq!(at, "view `north`");
        assert!(why.contains("same name"), "{why}");
    }
}
