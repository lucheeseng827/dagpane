//! The colours of a chart, measured.
//!
//! Two series side by side have to look different to everybody, in the light and in the dark, and
//! nobody can tell that they do by looking. So the colours are read out of the page a browser is
//! sent and measured the way eyes measure them: distance in OKLab, times 100, as somebody with
//! full colour vision sees them and as somebody with either of the two common kinds of colour
//! blindness does. Changing a colour here is allowed; changing one that fails this is not.
//!
//! OKLab is Björn Ottosson's (2020). The colour-blind matrices are Machado, Oliveira and
//! Fernandes (2009) at full severity, on linear light. Contrast is WCAG 2's.

use dagpane_serve::CLIENT;

/// The colours series take, in the order they take them, and the one left-over things wear.
const NAMES: [&str; 8] = [
    "blue", "orange", "aqua", "yellow", "magenta", "green", "violet", "red",
];

type Triple = [f64; 3];

// ── reading them out of the page ──

/// The custom properties of the first rule with this selector: `("--ink", "#17181a")`, …
fn rule(selector: &str) -> Vec<(&'static str, &'static str)> {
    let start = CLIENT
        .find(&format!("{selector} {{"))
        .unwrap_or_else(|| panic!("the page has a `{selector}` rule"));
    let body = &CLIENT[start..];
    let body = &body[body.find('{').unwrap() + 1..body.find('}').unwrap()];
    let mut out = Vec::new();
    for part in body.split(';') {
        // A comment ends where its declaration begins.
        let part = part.rsplit("*/").next().unwrap().trim();
        if let Some((name, value)) = part.split_once(':') {
            if name.starts_with("--") {
                out.push((name.trim(), value.trim()));
            }
        }
    }
    assert!(out.len() > 10, "`{selector}` sets the page's colours");
    out
}

/// One theme: its colours by name, and the card they are drawn on.
struct Theme {
    name: &'static str,
    rule: Vec<(&'static str, &'static str)>,
}

impl Theme {
    fn both() -> [Theme; 2] {
        [
            Theme {
                name: "light",
                rule: rule(":root"),
            },
            Theme {
                name: "dark",
                rule: rule(":root[data-scheme=dark]"),
            },
        ]
    }

    fn colour(&self, property: &str) -> Triple {
        let (_, hex) = self
            .rule
            .iter()
            .find(|(name, _)| *name == property)
            .unwrap_or_else(|| panic!("{} has {property}", self.name));
        light(hex)
    }

    fn slot(&self, name: &str) -> Triple {
        self.colour(&format!("--c-{name}"))
    }

    fn slots(&self) -> Vec<Triple> {
        NAMES.iter().map(|n| self.slot(n)).collect()
    }
}

// ── measuring ──

/// `#rrggbb` as linear light.
fn light(hex: &str) -> Triple {
    let digits = hex.strip_prefix('#').expect("a hex colour");
    assert_eq!(digits.len(), 6, "{hex} is six digits");
    [0, 2, 4].map(|at| {
        let c = f64::from(u8::from_str_radix(&digits[at..at + 2], 16).unwrap()) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    })
}

fn times(m: [Triple; 3], v: Triple) -> Triple {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

fn oklab(linear: Triple) -> Triple {
    let cones = times(
        [
            [0.4122214708, 0.5363325363, 0.0514459929],
            [0.2119034982, 0.6806995451, 0.1073969566],
            [0.0883024619, 0.2817188376, 0.6299787005],
        ],
        linear,
    );
    times(
        [
            [0.2104542553, 0.7936177850, -0.0040720468],
            [1.9779984951, -2.4285922050, 0.4505937099],
            [0.0259040371, 0.7827717662, -0.8086757660],
        ],
        cones.map(f64::cbrt),
    )
}

/// Somebody without red cones, and somebody without green ones.
const COLOUR_BLIND: [[Triple; 3]; 2] = [
    [
        [0.152286, 1.052583, -0.204868],
        [0.114503, 0.786281, 0.099216],
        [-0.003882, -0.048116, 1.051998],
    ],
    [
        [0.367322, 0.860646, -0.227968],
        [0.280085, 0.672501, 0.047413],
        [-0.011820, 0.042940, 0.968881],
    ],
];

/// How far apart two OKLab colours are, times 100.
fn between(a: Triple, b: Triple) -> f64 {
    let square = |i: usize| (a[i] - b[i]).powi(2);
    100.0 * (square(0) + square(1) + square(2)).sqrt()
}

/// How far apart two colours are to full colour vision.
fn apart(a: Triple, b: Triple) -> f64 {
    between(oklab(a), oklab(b))
}

/// How far apart they are to whichever colour-blind eye sees them closer.
fn apart_colour_blind(a: Triple, b: Triple) -> f64 {
    let seen = |m, c| oklab(times(m, c).map(|v| v.clamp(0.0, 1.0)));
    COLOUR_BLIND
        .map(|m| between(seen(m, a), seen(m, b)))
        .into_iter()
        .fold(f64::INFINITY, f64::min)
}

fn contrast(a: Triple, b: Triple) -> f64 {
    let bright = |c: Triple| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2] + 0.05;
    let (a, b) = (bright(a), bright(b));
    a.max(b) / a.min(b)
}

// ── what must hold ──

#[test]
fn the_measurements_measure() {
    let hex = |a: &str, b: &str| (light(a), light(b));
    let (white, black) = hex("#ffffff", "#000000");
    assert!((contrast(white, black) - 21.0).abs() < 1e-9);
    assert!((apart(white, black) - 100.0).abs() < 0.01);
    // Red and green of one brightness: plain to most people, and nearly one colour to some.
    let (red, green) = hex("#b2402a", "#2b7a46");
    assert!(apart(red, green) > 20.0 && apart_colour_blind(red, green) < 8.0);
}

/// `prefers-color-scheme` and the viewer's own choice are two rules, because CSS has no way to
/// say "either". A colour changed in one of them is a page that looks different depending on how
/// it was made dark.
#[test]
fn the_dark_theme_is_the_same_however_it_was_asked_for() {
    assert_eq!(
        rule(":root:not([data-scheme=light])"),
        rule(":root[data-scheme=dark]")
    );
}

/// Paper is white, so a page read in the dark prints in the light theme's colours.
#[test]
fn a_printed_chart_wears_the_light_colours() {
    let light = rule(":root");
    let paper = rule(":root:root");
    let coloured = |(name, _): &&(&str, &str)| {
        name.starts_with("--c-") || ["--accent", "--warn", "--good", "--bad"].contains(name)
    };
    let of = |rule: &[(&'static str, &'static str)]| -> Vec<_> {
        rule.iter().filter(coloured).copied().collect()
    };
    assert_eq!(of(&paper), of(&light));
    assert_eq!(of(&paper).len(), 4 + NAMES.len() + 1);
}

/// The order is what was measured, so the page must hand the colours out in this one.
#[test]
fn series_take_the_colours_in_the_order_measured_here() {
    let quoted = NAMES.map(|n| format!("\"{n}\"")).join(", ");
    assert!(
        CLIENT.contains(&format!("const SLOTS = [{quoted}];")),
        "SLOTS in charts/frame.js is not {quoted}"
    );
}

#[test]
fn neighbours_are_told_apart_by_everybody() {
    for theme in Theme::both() {
        for (pair, names) in theme.slots().windows(2).zip(NAMES.windows(2)) {
            let (full, blind) = (
                apart(pair[0], pair[1]),
                apart_colour_blind(pair[0], pair[1]),
            );
            assert!(full >= 15.0, "{} {names:?}: {full:.1}", theme.name);
            assert!(
                blind >= 8.0,
                "{} {names:?}: {blind:.1} colour-blind",
                theme.name
            );
        }
    }
}

/// Most charts have two or three series, and any two of those may touch.
#[test]
fn any_two_of_the_first_three_are_told_apart() {
    for theme in Theme::both() {
        let slots = theme.slots();
        for (a, b) in [(0, 1), (0, 2), (1, 2)] {
            let blind = apart_colour_blind(slots[a], slots[b]);
            assert!(
                blind >= 8.0,
                "{} {} and {}: {blind:.1}",
                theme.name,
                NAMES[a],
                NAMES[b]
            );
        }
    }
}

/// No colour is a black or a white, and none is a grey: grey is what is left over.
#[test]
fn every_colour_is_a_colour_and_shows_on_the_card() {
    for theme in Theme::both() {
        let (darkest, lightest) = match theme.name {
            "light" => (0.43, 0.78),
            _ => (0.48, 0.70),
        };
        let card = theme.colour("--panel");
        for name in NAMES {
            let slot = theme.slot(name);
            let [lightness, a, b] = oklab(slot);
            assert!(
                (darkest..=lightest).contains(&lightness),
                "{} {name}: lightness {lightness:.2}",
                theme.name
            );
            let chroma = a.hypot(b);
            assert!(chroma >= 0.10, "{} {name}: chroma {chroma:.2}", theme.name);
            // Four light ones are under 3, which is why a chart always has a table and a legend.
            let shows = contrast(slot, card);
            assert!(shows >= 2.0, "{} {name}: contrast {shows:.2}", theme.name);
        }
        for name in ["--c-grey", "--accent"] {
            let shows = contrast(theme.colour(name), card);
            assert!(shows >= 3.0, "{} {name}: contrast {shows:.2}", theme.name);
        }
    }
}

/// "Other" is grey and comes last, so it stands beside the first colour in a ring, and after the
/// fourth, sixth or seventh series elsewhere.
#[test]
fn what_is_left_over_is_told_from_what_it_stands_beside() {
    for theme in Theme::both() {
        for name in ["blue", "magenta", "violet", "red"] {
            let blind = apart_colour_blind(theme.slot("grey"), theme.slot(name));
            assert!(blind >= 8.0, "{} grey and {name}: {blind:.1}", theme.name);
        }
    }
}

/// A waterfall's rise, fall and total.
#[test]
fn a_rise_a_fall_and_a_total_are_three_colours() {
    for theme in Theme::both() {
        let [rise, fall, total] = ["blue", "orange", "grey"].map(|n| theme.slot(n));
        for (a, b, what) in [
            (rise, fall, "rise and fall"),
            (rise, total, "rise and total"),
            (fall, total, "fall and total"),
        ] {
            let blind = apart_colour_blind(a, b);
            assert!(blind >= 8.0, "{} {what}: {blind:.1}", theme.name);
        }
    }
}

/// The five steps of a heatmap, mixed towards the card as the stylesheet would mix them.
#[test]
fn the_steps_of_a_ramp_are_told_apart() {
    const PERCENT: [f64; 5] = [14.0, 36.0, 57.0, 79.0, 100.0];
    let written = PERCENT.map(|p| p.to_string()).join(", ");
    assert!(
        CLIENT.contains(&format!("const steps = [{written}]")),
        "`ramp` in charts/frame.js mixes other shares than {written}"
    );
    for theme in Theme::both() {
        let card = oklab(theme.colour("--panel"));
        for hue in ["--accent", "--c-blue"] {
            let full = oklab(theme.colour(hue));
            let steps = PERCENT
                .map(|p| [0, 1, 2].map(|i| full[i] * p / 100.0 + card[i] * (1.0 - p / 100.0)));
            for pair in steps.windows(2) {
                let step = between(pair[0], pair[1]);
                assert!(step >= 9.0, "{} {hue}: {step:.1}", theme.name);
            }
        }
    }
}

/// A number in a heatmap is written on its cell, whatever colour an author gave that: black or
/// white, by the rule in the stylesheet. `charts/cells.mjs` reads what a browser made of it.
#[test]
fn black_or_white_can_be_read_on_any_colour() {
    assert!(
        CLIENT.contains("--white: calc((.179 - .2126 * r - .7152 * g - .0722 * b) * 9999)"),
        "the stylesheet chooses between them another way than is measured here"
    );
    for n in 0..16 * 16 * 16_u32 {
        let hex = format!(
            "#{0:x}{0:x}{1:x}{1:x}{2:x}{2:x}",
            n >> 8,
            (n >> 4) & 15,
            n & 15
        );
        let cell = light(&hex);
        let white = 0.179 - 0.2126 * cell[0] - 0.7152 * cell[1] - 0.0722 * cell[2] > 0.0;
        let plain = contrast(cell, if white { [1.0; 3] } else { [0.0; 3] });
        assert!(plain >= 4.5, "{hex}: {plain:.2}");
    }
}
