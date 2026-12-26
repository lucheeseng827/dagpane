//! A chart: the words an author writes, which word goes with which, and the small table a page draws.
//!
//! [`Chart`] is one struct used three times. The manifest parses into it, the page is told it once
//! in the opening frame, and a split app's manifest is written back from it. [`rules`] is one table
//! that says which kind takes which key and how much each kind draws. [`Chart::check`] is one check:
//! the compiler asks it with the columns it worked out, and [`Chart::view`] asks it again with the
//! table it was handed, so a mistake reads the same in `dagpane check` and on the page.
//!
//! [`Chart::view`] turns a cell's rows into a [`ChartView`]: a row per place along `x` and a column
//! per series, whatever the kind. It decides everything that depends on the data — the order, what
//! is added up as "Other (n)", what is left out — and says what it left out in `note`. The page
//! decides only what depends on the room it has.
//!
//! **The bytes are the same on every machine.** A server and a page's own half both make views, so
//! nothing here walks a `HashMap`, and nothing takes a logarithm, a power or a sine, whose last bit
//! is each platform's own.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;

use dagpane_core::expr::nearest;
use dagpane_core::frame::Frame;
use dagpane_core::{ColumnType, Value};
use serde::{de, Deserialize, Deserializer, Serialize, Serializer};

use crate::look::Color;
use crate::view::{format_scalar, group_digits, iso_seconds, NumberFormat};

mod cells;
mod flow;
mod spread;
mod stack;
#[cfg(test)]
mod tests;

/// `a`, `b`, `c`, each in backticks.
fn list<S: AsRef<str>>(words: &[S]) -> String {
    let quoted: Vec<String> = words.iter().map(|w| format!("`{}`", w.as_ref())).collect();
    quoted.join(", ")
}

/// " — did you mean `…`?", or nothing.
fn hint<'a>(word: &str, among: impl IntoIterator<Item = &'a str>) -> String {
    nearest(word, among)
        .map(|n| format!(" — did you mean `{n}`?"))
        .unwrap_or_default()
}

// ── the words ──────────────────────────────────────────────────────────────────────────

/// A closed list of words. Written out rather than derived so that a misspelt one is answered with
/// the nearest.
macro_rules! words {
    ($(#[$meta:meta])* $name:ident { $($variant:ident = $word:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name {
            $(#[doc = concat!("`\"", $word, "\"`")] $variant),+
        }

        impl $name {
            /// Every one, in the order the documents list them.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// The word an author writes.
            pub fn word(self) -> &'static str {
                match self {
                    $(Self::$variant => $word),+
                }
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.word())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let said = String::deserialize(d)?;
                let all = [$($word),+];
                Self::ALL.iter().copied().find(|v| v.word() == said).ok_or_else(|| {
                    de::Error::custom(format!(
                        "`{said}` is not one of {}{}",
                        list(&all),
                        hint(&said, all)
                    ))
                })
            }
        }
    };
}

/// `true`, `false`, or a word: `stack = true`, `stack = "percent"`, `legend = false`.
macro_rules! switch {
    ($(#[$meta:meta])* $name:ident { $($variant:ident = $word:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name {
            /// `false`
            Off,
            /// `true`
            On,
            $(#[doc = concat!("`\"", $word, "\"`")] $variant),+
        }

        impl $name {
            /// The words beside `true` and `false`, in the quotes they are written in.
            const QUOTED: &'static [&'static str] = &[$(concat!("\"", $word, "\"")),+];
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                match self {
                    Self::Off => s.serialize_bool(false),
                    Self::On => s.serialize_bool(true),
                    $(Self::$variant => s.serialize_str($word)),+
                }
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct Switch;

                impl de::Visitor<'_> for Switch {
                    type Value = $name;

                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        write!(f, "`true`, `false`, {}", list($name::QUOTED))
                    }

                    fn visit_bool<E>(self, on: bool) -> Result<$name, E> {
                        Ok(if on { $name::On } else { $name::Off })
                    }

                    fn visit_str<E: de::Error>(self, said: &str) -> Result<$name, E> {
                        match said {
                            $($word => Ok($name::$variant),)+
                            _ => Err(E::custom(format!(
                                "\"{said}\" is not one of `true`, `false`, {}{}",
                                list($name::QUOTED),
                                hint(said, [$($word),+])
                            ))),
                        }
                    }
                }

                d.deserialize_any(Switch)
            }
        }
    };
}

words!(
    /// Which picture. Changing only this word changes the chart: they all read `x` and `y`.
    ChartKind {
        // trends
        Line = "line",
        Area = "area",
        // comparisons
        Column = "column",
        Bar = "bar",
        Combo = "combo",
        // parts and progress
        Pie = "pie",
        Donut = "donut",
        Radial = "radial",
        Gauge = "gauge",
        // spread
        Scatter = "scatter",
        Histogram = "histogram",
        Waterfall = "waterfall",
        // cells
        Heatmap = "heatmap",
        Calendar = "calendar",
        // shapes of their own
        Radar = "radar",
        Funnel = "funnel",
        Treemap = "treemap",
        Sankey = "sankey",
    }
);

impl ChartKind {
    /// Whether each mark stands for one value of `x`, so that a click on one can set a control to
    /// it. A histogram's is a range, a scatter's a point, a sankey's a flow, a gauge's the only
    /// one, and a waterfall's a step of a sum.
    pub fn marks_stand_for_x(self) -> bool {
        !matches!(
            self,
            Self::Histogram | Self::Scatter | Self::Sankey | Self::Gauge | Self::Waterfall
        )
    }
}

words!(
    /// How a line gets from one point to the next.
    Curve { Linear = "linear", Smooth = "smooth", Step = "step" }
);

words!(
    /// What a shape is filled with.
    Fill { Solid = "solid", Gradient = "gradient", Hatched = "hatched", Dotted = "dotted" }
);

words!(
    /// Which column is drawn at full strength, with the others faded.
    Highlight { Max = "max", Last = "last" }
);

switch!(
    /// Whether series are piled up, as amounts or as shares of 100.
    Stack { Percent = "percent" }
);

switch!(
    /// Which points of a line are marked with a dot.
    Dots { Last = "last" }
);

switch!(
    /// Whether a legend is shown, and on which side. `true` lets the page choose the side.
    Legend { Top = "top", Right = "right", Bottom = "bottom" }
);

/// Reads one kind of value, saying in a manifest's words what should have been there: serde's own are
/// `u8`, `f64` and "a sequence".
macro_rules! read {
    ($(#[$meta:meta])* $name:ident($ty:ty) is $what:literal { $($visit:item)+ }) => {
        $(#[$meta])*
        struct $name($ty);

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct Reading;

                impl<'de> de::Visitor<'de> for Reading {
                    type Value = $name;

                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str($what)
                    }

                    $($visit)+
                }

                d.deserialize_any(Reading)
            }
        }
    };
}

read!(
    /// A whole number of any size: `check_scale` says which are allowed, and in better words.
    Whole(i64) is "a whole number" {
        fn visit_i64<E>(self, v: i64) -> Result<Whole, E> {
            Ok(Whole(v))
        }

        fn visit_u64<E>(self, v: u64) -> Result<Whole, E> {
            Ok(Whole(i64::try_from(v).unwrap_or(i64::MAX)))
        }
    }
);

read!(
    Real(f64) is "a number" {
        fn visit_f64<E>(self, v: f64) -> Result<Real, E> {
            Ok(Real(v))
        }

        fn visit_i64<E>(self, v: i64) -> Result<Real, E> {
            Ok(Real(v as f64))
        }

        fn visit_u64<E>(self, v: u64) -> Result<Real, E> {
            Ok(Real(v as f64))
        }
    }
);

read!(
    Listed(Vec<String>) is "a list of names" {
        fn visit_seq<A: de::SeqAccess<'de>>(self, seq: A) -> Result<Listed, A::Error> {
            each_once(seq).map(Listed)
        }
    }
);

read!(
    Marks(Vec<Mark>) is "a list of marks: `marks = [{ y = 5000 }]`" {
        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Marks, A::Error> {
            let mut out = Vec::new();
            while let Some(mark) = seq.next_element()? {
                out.push(mark);
            }
            Ok(Marks(out))
        }
    }
);

/// A list of names with none in it twice: the second would do nothing, or undo the first.
fn each_once<'de, A: de::SeqAccess<'de>>(mut seq: A) -> Result<Vec<String>, A::Error> {
    let mut out: Vec<String> = Vec::new();
    while let Some(name) = seq.next_element::<String>()? {
        if out.contains(&name) {
            return Err(de::Error::custom(format!("`{name}` is listed twice")));
        }
        out.push(name);
    }
    Ok(out)
}

/// One column, or several. One is written back as a string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Names(pub Vec<String>);

impl Serialize for Names {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match &self.0[..] {
            [one] => s.serialize_str(one),
            many => many.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for Names {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Columns;

        impl<'de> de::Visitor<'de> for Columns {
            type Value = Names;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a column, or a list of columns")
            }

            fn visit_str<E>(self, one: &str) -> Result<Names, E> {
                Ok(Names(vec![one.to_string()]))
            }

            fn visit_seq<A: de::SeqAccess<'de>>(self, seq: A) -> Result<Names, A::Error> {
                let out = each_once(seq)?;
                if out.is_empty() {
                    return Err(de::Error::custom("name at least one column"));
                }
                Ok(Names(out))
            }
        }

        d.deserialize_any(Columns)
    }
}

/// The names a manifest may use for a colour. Each is a light and a dark value on the page: eight
/// told apart from each other, then four that mean something.
pub const COLORS: [&str; 12] = [
    "blue", "orange", "aqua", "yellow", "magenta", "green", "violet", "red", "grey", "accent",
    "good", "bad",
];

/// One of [`COLORS`], or `#rgb` / `#rrggbb` — and nothing else a stylesheet would accept, for the
/// reason [`Color`] gives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Paint(String);

impl Paint {
    /// The colour as written, lower-cased.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The same colour in the one way to write it: `#abc` is `#aabbcc`.
    pub(crate) fn in_full(&self) -> String {
        match self.0.strip_prefix('#') {
            Some(hex) if hex.len() == 3 => {
                let twice = hex.chars().flat_map(|c| [c, c]);
                std::iter::once('#').chain(twice).collect()
            }
            _ => self.0.clone(),
        }
    }
}

impl TryFrom<String> for Paint {
    type Error = String;

    fn try_from(said: String) -> Result<Self, String> {
        if COLORS.contains(&said.as_str()) {
            return Ok(Paint(said));
        }
        Color::try_from(said.clone())
            .map(|hex| Paint(hex.into()))
            .map_err(|_| {
                format!(
                    "\"{said}\" is not a colour{}: write `#rrggbb`, or one of {}",
                    hint(&said, COLORS),
                    list(&COLORS)
                )
            })
    }
}

impl From<Paint> for String {
    fn from(paint: Paint) -> String {
        paint.0
    }
}

/// One colour, or two to four for a gradient along the mark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paints(pub Vec<Paint>);

impl Serialize for Paints {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match &self.0[..] {
            [one] => one.serialize(s),
            many => many.serialize(s),
        }
    }
}

/// Reads [`Paints`], here and where a series is only its colour.
struct Painting;

impl<'de> de::Visitor<'de> for Painting {
    type Value = Paints;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a colour, or a list of two to four for a gradient")
    }

    fn visit_str<E: de::Error>(self, one: &str) -> Result<Paints, E> {
        Paint::try_from(one.to_string())
            .map(|paint| Paints(vec![paint]))
            .map_err(E::custom)
    }

    fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Paints, A::Error> {
        let mut out = Vec::new();
        while let Some(paint) = seq.next_element()? {
            out.push(paint);
        }
        if !(2..=4).contains(&out.len()) {
            return Err(de::Error::custom(format!(
                "a gradient is two to four colours, not {}",
                out.len()
            )));
        }
        Ok(Paints(out))
    }
}

impl<'de> Deserialize<'de> for Paints {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Painting)
    }
}

/// How one series looks: `series.north = "blue"`, or a table of the four.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Look {
    /// Its colour.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<Paints>,
    /// What the legend, the tooltip and the table call it, in place of its name in the data.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// What it is filled with, in place of the chart's own `fill`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill: Option<Fill>,
    /// Whether its line is dashed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dashed: Option<bool>,
}

impl<'de> Deserialize<'de> for Look {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Table {
            color: Option<Paints>,
            label: Option<String>,
            fill: Option<Fill>,
            dashed: Option<bool>,
        }

        struct Looking;

        fn painted(color: Paints) -> Look {
            Look {
                color: Some(color),
                ..Look::default()
            }
        }

        impl<'de> de::Visitor<'de> for Looking {
            type Value = Look;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(
                    "a colour, a list of two to four, or a table of `color`, `label`, `fill`, \
                     `dashed`",
                )
            }

            fn visit_str<E: de::Error>(self, one: &str) -> Result<Look, E> {
                Painting.visit_str(one).map(painted)
            }

            fn visit_seq<A: de::SeqAccess<'de>>(self, seq: A) -> Result<Look, A::Error> {
                Painting.visit_seq(seq).map(painted)
            }

            fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<Look, A::Error> {
                let table = Table::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(Look {
                    color: table.color,
                    label: table.label,
                    fill: table.fill,
                    dashed: table.dashed,
                })
            }
        }

        d.deserialize_any(Looking)
    }
}

/// A place on an axis.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged, expecting = "a number, or a date or a name in quotes")]
pub enum At {
    /// A number.
    Number(f64),
    /// A date, or a name on an axis of names.
    Text(String),
}

impl fmt::Display for At {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            At::Number(v) => f.write_str(&said(&Value::float(*v))),
            At::Text(text) => f.write_str(text),
        }
    }
}

impl At {
    /// As a manifest has it, a date or a name in its quotes.
    fn as_written(&self) -> String {
        match self {
            At::Number(_) => self.to_string(),
            At::Text(text) => format!("\"{text}\""),
        }
    }
}

/// A place, or a stretch from one to another.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    untagged,
    expecting = "a number, a date or a name in quotes, or a pair of them"
)]
pub enum Place {
    /// One place: a line.
    One(At),
    /// From one place to another: a band.
    Span([At; 2]),
}

impl Place {
    fn ends(&self) -> &[At] {
        match self {
            Place::One(at) => std::slice::from_ref(at),
            Place::Span(pair) => pair,
        }
    }
}

/// A goal, a moment, or a band.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(
    deny_unknown_fields,
    expecting = "a mark: `{ y = 5000, label = \"Goal\" }`"
)]
pub struct Mark {
    /// A level, or a pair of them. Exactly one of `y` and `x` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<Place>,
    /// A moment or a name, or a pair of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<Place>,
    /// What it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Its colour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<Paint>,
}

/// Declares [`Chart`] with its keys listed once: the fields, [`Chart::KEYS`], which of them are set,
/// and the reader that answers a misspelt one with the nearest. `as` names the [`read!`] of a key
/// whose type says too little by itself.
macro_rules! chart {
    (@next $map:ident) => { $map.next_value()? };
    (@next $map:ident $reader:ident) => { $map.next_value::<$reader>()?.0 };
    ($($(#[$meta:meta])* $key:ident : $ty:ty $(as $reader:ident)?),+ $(,)?) => {
        /// What `chart = { … }` holds. Every key but `kind` is an option, so what was written is what
        /// is sent to the page and what a split app's manifest is written back as.
        #[derive(Clone, Debug, PartialEq, Serialize)]
        pub struct Chart {
            /// Which picture.
            pub kind: ChartKind,
            $(
                $(#[$meta])*
                #[serde(skip_serializing_if = "Option::is_none")]
                pub $key: Option<$ty>
            ),+
        }

        impl Chart {
            /// Every key beside `kind`.
            pub const KEYS: &'static [&'static str] = &[$(stringify!($key)),+];

            /// A chart with nothing but its kind.
            pub fn new(kind: ChartKind) -> Chart {
                Chart { kind, $($key: None),+ }
            }

            /// The keys that were written, in the order of [`Chart::KEYS`].
            fn set(&self) -> Vec<&'static str> {
                let mut out = Vec::new();
                $(if self.$key.is_some() {
                    out.push(stringify!($key));
                })+
                out
            }
        }

        impl<'de> Deserialize<'de> for Chart {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct Table;

                impl<'de> de::Visitor<'de> for Table {
                    type Value = Chart;

                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str(
                            "a table with a `kind`: `chart = { kind = \"line\", x = …, y = … }`",
                        )
                    }

                    fn visit_map<A: de::MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<Chart, A::Error> {
                        let mut kind = None;
                        let mut out = Chart::new(ChartKind::Line);
                        while let Some(key) = map.next_key::<String>()? {
                            match key.as_str() {
                                "kind" => kind = Some(map.next_value()?),
                                $(stringify!($key) => {
                                    out.$key = Some(chart!(@next map $($reader)?))
                                })+
                                other => return Err(de::Error::custom(no_key(other))),
                            }
                        }
                        out.kind = kind.ok_or_else(|| {
                            let all: Vec<&str> =
                                ChartKind::ALL.iter().map(|k| k.word()).collect();
                            de::Error::custom(format!(
                                "a chart needs `kind`, one of {}",
                                list(&all)
                            ))
                        })?;
                        Ok(out)
                    }
                }

                d.deserialize_map(Table)
            }
        }
    };
}

/// What is said of a key no chart has. Most are misspelt; some are right, and in the wrong place.
fn no_key(key: &str) -> String {
    let instead = match key {
        "id" | "cell" | "title" | "layout" => {
            ": it is the pane's, and goes above `[pane.chart]`".to_string()
        }
        "height" | "columns" => {
            ": it is part of the pane's `layout`, which goes above `[pane.chart]`".to_string()
        }
        // What `bar` and `line` panes call them.
        "x_column" | "label_column" => " — did you mean `x`?".to_string(),
        "y_column" | "value_column" => " — did you mean `y`?".to_string(),
        _ => hint(key, Chart::KEYS.iter().copied()),
    };
    format!("a chart has no `{key}`{instead}")
}

chart! {
    // which column does what
    /// What the values are laid out along. Two or more columns only for a `sankey`.
    x: Names,
    /// The column of numbers, or several, each a series of its own.
    y: Names,
    /// The column that splits `y` into a series for each of its values.
    by: String,
    /// The columns a `combo` draws as a line.
    line: Names,
    /// The column giving the area of each point of a `scatter`.
    size: String,
    /// The column saying what each point of a `scatter` is called.
    name: String,

    // what is done with the rows
    /// Whether series are piled up.
    stack: Stack,
    /// How many to keep, with the rest added up as "Other (n)".
    top: i64 as Whole,
    /// About how many ranges a `histogram` has.
    bins: i64 as Whole,
    /// The rows of a `waterfall` that state a total rather than a change.
    totals: Vec<String> as Listed,
    /// The order of names on the axis and of series. Those not listed follow.
    order: Vec<String> as Listed,
    /// The last row is not finished: drawn dashed or hatched.
    provisional: bool,

    // the scale
    /// How low the axis must at least reach.
    min: f64 as Real,
    /// How high the axis must at least reach, or the value a full turn stands for.
    max: f64 as Real,
    /// Goals, moments and bands.
    marks: Vec<Mark> as Marks,

    // words and numbers
    /// The title of the `x` axis.
    x_title: String,
    /// The title of the `y` axis, or the caption under a donut's or a gauge's number.
    y_title: String,
    /// How digits are written, as on a metric.
    format: NumberFormat,
    /// Decimal places, as on a metric.
    decimals: i64 as Whole,
    /// Written before every number.
    prefix: String,
    /// Written after every number.
    suffix: String,

    // the look
    /// The colour of a chart with one series.
    color: Paints,
    /// How a series looks, by its name in the data.
    series: BTreeMap<String, Look>,
    /// How a line gets from one point to the next.
    curve: Curve,
    /// What shapes are filled with.
    fill: Fill,
    /// Which points of a line are marked.
    dots: Dots,
    /// Which column stands out.
    highlight: Highlight,
    /// A soft light behind lines.
    glow: bool,

    // the parts
    /// Whether a legend is shown, and where. Left out, it is shown when it says something.
    legend: Legend,
    /// Whether the grid is drawn.
    grid: bool,
    /// Whether the axes are drawn.
    axes: bool,
    /// Whether the number is written on each mark.
    labels: bool,
    /// Whether a strip under the plot zooms into it.
    brush: bool,
    /// Whether the chart arrives with a movement.
    animate: bool,
}

// ── the rules ──────────────────────────────────────────────────────────────────────────

/// What `x` may be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum X {
    /// Numbers or dates on a scale, or names.
    Any,
    /// Always names, whatever the column holds.
    Names,
    /// Names, but numbers and dates run upward.
    Sorted,
    /// Numbers.
    Number,
    /// Numbers or dates.
    Scale,
    /// Dates.
    Date,
    /// Two or more columns of names, in the order things flow.
    Stages,
    /// Nothing: the cell holds one number.
    None,
}

/// What happens to rows past the limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Over {
    /// Thinned in steps, keeping the lowest and the highest of each.
    Thin,
    /// The newest on a scale, the first of names.
    Newest,
    /// The first, in the cell's order.
    First,
    /// Every nth.
    Sample,
    /// The smallest added up as "Other (n)".
    Fold,
    /// Refused, because a part of it is a different answer.
    Refuse,
}

/// What one kind takes, and how much of it is drawn.
pub(crate) struct Rules {
    /// The keys it cannot do without, each with what it is for.
    pub needs: &'static [(&'static str, &'static str)],
    /// The keys it has a use for, in groups several kinds share.
    pub takes: &'static [&'static [&'static str]],
    /// What `x` may be.
    pub x: X,
    /// Whether it draws several series, by `by` or by several `y`.
    pub many: bool,
    /// Whether zero is always on the scale, because the length is the number.
    pub zero: bool,
    /// Whether it can draw a number below zero.
    pub signed: bool,
    /// The most rows it draws.
    pub rows: usize,
    /// What happens to the rest.
    pub over: Over,
}

const NUMBER: &str = "the column of numbers it draws";
const PLACE: &str = "the column its values are laid out along";
const NAMED: &str = "the column of names";
const FULL: &str = "the value a full one stands for: scaled to its own largest value, it always \
                    looks complete";
const SHADE: &str = "the column of numbers its colours stand for";
const STAGES: &str = "two or more columns in the order things flow: `x = [\"channel\", \"plan\"]`";

/// The keys every kind takes: how a number is written, and whether the chart arrives moving.
const EVERY: &[&str] = &["format", "decimals", "prefix", "suffix", "animate"];
/// What a chart with two axes takes.
const PLOT: &[&str] = &["max", "marks", "x_title", "y_title", "grid", "axes"];
/// What a chart with a line takes.
const TRACE: &[&str] = &["curve", "dots"];
/// What a chart of several series takes.
const SERIES: &[&str] = &["by", "order", "series", "color", "legend"];

/// The one place a kind's keys and limits are said. The check, the sentences it writes, the limits
/// [`Chart::view`] keeps to and the table in the documents all come from here.
pub(crate) fn rules(kind: ChartKind) -> Rules {
    use ChartKind as K;

    // Most kinds with axes differ from this in a line or two.
    const AXES: Rules = Rules {
        needs: &[("x", PLACE), ("y", NUMBER)],
        takes: &[],
        x: X::Any,
        many: true,
        zero: true,
        signed: true,
        rows: 200,
        over: Over::Newest,
    };
    // And most that show parts of a whole from this.
    const PARTS: Rules = Rules {
        needs: &[("x", NAMED), ("y", NUMBER)],
        takes: &[],
        x: X::Names,
        many: false,
        zero: true,
        signed: false,
        rows: 5,
        over: Over::Fold,
    };

    match kind {
        K::Line => Rules {
            takes: &[
                PLOT,
                TRACE,
                SERIES,
                &["labels", "min", "provisional", "glow", "brush"],
            ],
            zero: false,
            rows: 1000,
            over: Over::Thin,
            ..AXES
        },
        K::Area => Rules {
            takes: &[
                PLOT,
                TRACE,
                SERIES,
                &["labels", "stack", "fill", "provisional", "glow", "brush"],
            ],
            rows: 1000,
            over: Over::Thin,
            ..AXES
        },
        K::Column => Rules {
            takes: &[
                PLOT,
                SERIES,
                &[
                    "labels",
                    "stack",
                    "fill",
                    "highlight",
                    "provisional",
                    "brush",
                ],
            ],
            ..AXES
        },
        K::Bar => Rules {
            needs: &[("x", "the column of names it compares"), ("y", NUMBER)],
            takes: &[
                PLOT,
                SERIES,
                &["labels", "stack", "fill", "highlight", "top"],
            ],
            x: X::Names,
            rows: 50,
            over: Over::First,
            ..AXES
        },
        K::Combo => Rules {
            needs: &[
                ("x", PLACE),
                ("y", "the column its columns draw"),
                ("line", "the column its line draws"),
            ],
            takes: &[
                PLOT,
                TRACE,
                &[
                    "labels",
                    "legend",
                    "series",
                    "order",
                    "stack",
                    "fill",
                    "provisional",
                    "brush",
                ],
            ],
            ..AXES
        },
        K::Pie => Rules {
            takes: &[&["top", "order", "series", "legend", "labels"]],
            ..PARTS
        },
        K::Donut => Rules {
            takes: &[&["top", "order", "series", "legend", "labels", "y_title"]],
            ..PARTS
        },
        K::Radial => Rules {
            needs: &[("x", NAMED), ("y", NUMBER), ("max", FULL)],
            takes: &[&["order", "series", "legend", "labels"]],
            rows: 8,
            over: Over::First,
            ..PARTS
        },
        K::Gauge => Rules {
            needs: &[("max", FULL)],
            takes: &[&["min", "marks", "y_title", "color"]],
            x: X::None,
            signed: true,
            rows: 1,
            over: Over::Refuse,
            ..PARTS
        },
        K::Scatter => Rules {
            needs: &[
                ("x", "the column of numbers or dates it is laid out along"),
                ("y", NUMBER),
            ],
            takes: &[PLOT, SERIES, &["min", "size", "name"]],
            x: X::Scale,
            many: false,
            zero: false,
            rows: 1000,
            over: Over::Sample,
            ..AXES
        },
        K::Histogram => Rules {
            needs: &[("x", "the column of numbers it counts")],
            takes: &[PLOT, &["labels", "bins", "fill", "color"]],
            x: X::Number,
            many: false,
            rows: 60,
            over: Over::Refuse,
            ..AXES
        },
        K::Waterfall => Rules {
            needs: &[
                ("x", "the column naming each step"),
                ("y", "the column holding each change"),
            ],
            takes: &[PLOT, &["labels", "totals", "series"]],
            x: X::Names,
            many: false,
            rows: 40,
            over: Over::Refuse,
            ..AXES
        },
        K::Heatmap => Rules {
            needs: &[
                ("x", "the column its columns are named from"),
                ("by", "the column its rows are named from"),
                ("y", SHADE),
            ],
            takes: &[&["min", "max", "order", "color", "axes", "labels", "legend"]],
            x: X::Sorted,
            many: false,
            zero: false,
            rows: 366,
            ..AXES
        },
        K::Calendar => Rules {
            needs: &[("x", "the column of dates"), ("y", SHADE)],
            takes: &[&["min", "max", "color", "axes", "legend"]],
            x: X::Date,
            many: false,
            zero: false,
            rows: 731,
            ..AXES
        },
        K::Radar => Rules {
            needs: &[("x", "the column naming each spoke"), ("y", NUMBER)],
            takes: &[SERIES, &["max", "grid", "axes"]],
            many: true,
            rows: 12,
            over: Over::First,
            ..PARTS
        },
        K::Funnel => Rules {
            needs: &[("x", "the column naming each step"), ("y", NUMBER)],
            takes: &[&["order", "color", "labels"]],
            rows: 20,
            over: Over::Refuse,
            ..PARTS
        },
        K::Treemap => Rules {
            takes: &[&["by", "top", "order", "series", "legend", "labels"]],
            rows: 39,
            ..PARTS
        },
        K::Sankey => Rules {
            needs: &[("x", STAGES), ("y", NUMBER)],
            takes: &[&["order", "series", "labels"]],
            x: X::Stages,
            rows: 60,
            over: Over::Refuse,
            ..PARTS
        },
    }
}

/// Whether `kind` has a use for `key`.
fn takes(kind: ChartKind, key: &str) -> bool {
    let rule = rules(kind);
    EVERY.contains(&key)
        || rule.needs.iter().any(|(k, _)| *k == key)
        || rule.takes.iter().any(|group| group.contains(&key))
}

/// Whether `kind` draws a line that could be dashed.
fn dashes(kind: ChartKind) -> bool {
    takes(kind, "curve") || kind == ChartKind::Radar
}

/// "a `line`", "an `area`".
fn an(kind: ChartKind) -> String {
    let word = kind.word();
    let article = if word.starts_with('a') { "an" } else { "a" };
    format!("{article} `{word}`")
}

/// Whether a column holds numbers.
fn number(ty: ColumnType) -> bool {
    matches!(ty, ColumnType::Int | ColumnType::Float)
}

/// The most series a chart draws side by side, and the most rows a heatmap has.
const MOST_SERIES: usize = 8;
const MOST_HEATMAP_ROWS: usize = 60;

/// What a cell holds, as far as whoever asks can tell.
pub(crate) enum Holds<'a> {
    /// A table with these columns, and whether one of them reads as text only because there is no
    /// value in it.
    Table(&'a [(String, ColumnType)], &'a dyn Fn(&str) -> bool),
    /// One value, of this type.
    One(&'a str),
    /// Not knowable before the app runs.
    Unknown,
}

impl Chart {
    /// Every column drawn as numbers: `y`, then a combo's `line`.
    fn ys(&self) -> Vec<&str> {
        let columns = self.y.iter().chain(&self.line);
        columns
            .flat_map(|names| names.0.iter().map(String::as_str))
            .collect()
    }

    fn xs(&self) -> &[String] {
        self.x.as_ref().map(|names| &names.0[..]).unwrap_or(&[])
    }

    /// Everything that can be wrong with a chart before its rows are read. The compiler asks with
    /// the schema it worked out, and [`Chart::view`] again with the table it was handed, so a
    /// mistake is said in the same words whenever it is found.
    pub(crate) fn check(&self, cell: &str, holds: Holds<'_>) -> Result<(), String> {
        self.check_keys()?;
        self.check_columns()?;
        self.check_scale()?;
        self.check_marks()?;
        self.check_series()?;
        self.check_cell(cell, holds)
    }

    /// Every key this kind has no use for, then every key it cannot do without.
    fn check_keys(&self) -> Result<(), String> {
        let (kind, rule, set) = (self.kind, rules(self.kind), self.set());
        for key in &set {
            if takes(kind, key) {
                continue;
            }
            if *key == "min" && rule.zero && takes(kind, "max") {
                return Err(format!(
                    "{} starts at zero, because its length is the number, so it has no `min`; a \
                     `line` may start anywhere",
                    an(kind)
                ));
            }
            return Err(does_nothing(key, kind, |k| takes(k, key)));
        }
        match rule.needs.iter().find(|(key, _)| !set.contains(key)) {
            Some((key, why)) => Err(format!("{} needs `{key}`, {why}", an(kind))),
            None => Ok(()),
        }
    }

    /// How many columns there are of each, and none drawn twice.
    fn check_columns(&self) -> Result<(), String> {
        let (kind, rule, xs, ys) = (self.kind, rules(self.kind), self.xs(), self.ys());
        // A manifest is refused one as it is read. This is for a `Chart` that was built in Rust.
        for (key, names) in [("x", &self.x), ("y", &self.y), ("line", &self.line)] {
            if names.as_ref().is_some_and(|names| names.0.is_empty()) {
                return Err(format!("`{key}` names no column"));
            }
        }
        if rule.x == X::Stages {
            if xs.len() < 2 {
                return Err(format!("{} needs `x`, {STAGES}", an(kind)));
            }
        } else if xs.len() > 1 {
            return Err(format!("{} takes one `x`, not {}", an(kind), xs.len()));
        }
        if ys.len() > 1 && !rule.many {
            return Err(format!("{} takes one `y`, not {}", an(kind), ys.len()));
        }
        if ys.len() > MOST_SERIES {
            return Err(format!(
                "{} columns to draw; a chart has at most {MOST_SERIES} series",
                ys.len()
            ));
        }
        // Each list was read without repeats, so a repeat is one column in both.
        if let Some((_, twice)) = ys.iter().enumerate().find(|(i, y)| ys[..*i].contains(y)) {
            return Err(format!(
                "`{twice}` is in both `y` and `line`: it is drawn one way or the other"
            ));
        }
        if self.by.is_some() && ys.len() > 1 {
            return Err(format!(
                "`by` splits one `y` column into several and `y` names {}: use one or the other",
                ys.len()
            ));
        }
        Ok(())
    }

    /// The numbers: where the axis ends, how many are kept, how many places are written.
    fn check_scale(&self) -> Result<(), String> {
        let (kind, rule) = (self.kind, rules(self.kind));
        // TOML has `nan` and `inf`; an axis has to end somewhere.
        for (key, value) in [("min", self.min), ("max", self.max)] {
            if value.is_some_and(|v| !v.is_finite()) {
                return Err(format!("`{key}` must be a finite number"));
            }
        }
        match (self.min, self.max) {
            (Some(min), Some(max)) if min >= max => {
                return Err(format!("`min` ({min}) must be below `max` ({max})"))
            }
            (None, Some(max)) if rule.zero && max <= 0.0 => {
                return Err(format!("`max` ({max}) must be above zero"))
            }
            _ => {}
        }
        if self.max.is_some() && self.stack == Some(Stack::Percent) {
            return Err(
                "`max` does nothing to `stack = \"percent\"`, which always ends at 100%".into(),
            );
        }
        let most_kept = match kind {
            ChartKind::Pie | ChartKind::Donut => 8,
            _ => 50,
        };
        for (key, value, most) in [("top", self.top, most_kept), ("bins", self.bins, 60)] {
            match value {
                Some(n) if n < 1 || n > most => {
                    return Err(format!("`{key}` on {} is 1 to {most}, not {n}", an(kind)))
                }
                _ => {}
            }
        }
        match self.decimals {
            Some(places) if !(0..=10).contains(&places) => {
                Err(format!("`decimals` is 0 to 10, not {places}"))
            }
            _ => Ok(()),
        }
    }

    fn check_marks(&self) -> Result<(), String> {
        let gauge = self.kind == ChartKind::Gauge;
        for mark in self.marks.iter().flatten() {
            let (key, place) = match (&mark.y, &mark.x) {
                (Some(level), None) => ("y", level),
                (None, Some(moment)) => ("x", moment),
                _ => {
                    return Err(
                        "a mark has exactly one of `y`, a level, or `x`, a moment or a name".into(),
                    )
                }
            };
            if key == "x" && gauge {
                return Err("a `gauge` has one scale: its marks are `y`".into());
            }
            for end in place.ends() {
                match end {
                    At::Text(text) if key == "y" => {
                        return Err(format!("a mark's `y` is a number, not \"{text}\""))
                    }
                    At::Number(v) if !v.is_finite() => {
                        return Err(format!("a mark's `{key}` must be a finite number"))
                    }
                    _ => {}
                }
            }
            if let (true, Some((off, end))) = (gauge, self.off_the_gauge(place)) {
                return Err(format!(
                    "a mark at {off} is not on this `gauge`, which {end}: it would not be seen"
                ));
            }
            let Place::Span(pair) = place else { continue };
            let backwards = match pair {
                // Names are in the order of the cell, which may be either.
                _ if key == "x" && rules(self.kind).x == X::Names => false,
                [At::Number(from), At::Number(to)] => from > to,
                [At::Text(from), At::Text(to)] => match (iso_seconds(from), iso_seconds(to)) {
                    (Some(from), Some(to)) => from > to,
                    _ => false,
                },
                _ => false,
            };
            let [from, to] = pair.each_ref().map(At::as_written);
            if backwards {
                return Err(format!(
                    "a band runs upward: `{key} = [{to}, {from}]`, not `[{from}, {to}]`"
                ));
            }
            // Along `x` a pair of one place is the width of its column.
            if key == "y" && from == to {
                return Err(format!(
                    "a band needs two different ends: for one level write `y = {from}`"
                ));
            }
            if gauge && mark.label.is_none() {
                return Err(
                    "a band on a `gauge` needs a `label`: colour alone cannot say what it means"
                        .into(),
                );
            }
        }
        Ok(())
    }

    /// The end of a mark that is past an end of the gauge, and that end in words, when none of the
    /// mark is on it.
    fn off_the_gauge(&self, place: &Place) -> Option<(f64, String)> {
        let end = |at: Option<&At>| match at {
            Some(At::Number(v)) => Some(*v),
            _ => None,
        };
        let (from, to) = (end(place.ends().first())?, end(place.ends().last())?);
        let (min, max) = (self.min.unwrap_or(0.0), self.max?);
        if from > max {
            Some((from, format!("ends at {max}")))
        } else if to < min {
            Some((to, format!("starts at {min}")))
        } else {
            None
        }
    }

    /// `color`, and what is said of each series.
    fn check_series(&self) -> Result<(), String> {
        let (kind, ys) = (self.kind, self.ys());
        // A heatmap's `by` names its rows, and its one colour is a scale.
        let several = self.by.is_some() || ys.len() > 1;
        if self.color.is_some() && several && kind != ChartKind::Heatmap {
            return Err(
                "`color` paints a chart with one series, and this one has several: give each its \
                 own, as in `series.north = \"blue\"`"
                    .into(),
            );
        }
        for (name, look) in self.series.iter().flatten() {
            if look.fill.is_some() && !takes(kind, "fill") {
                let key = format!("series.{name}.fill");
                return Err(does_nothing(&key, kind, |k| takes(k, "fill")));
            }
            if look.dashed.is_some() && !dashes(kind) {
                let key = format!("series.{name}.dashed");
                return Err(does_nothing(&key, kind, dashes));
            }
            self.check_combo_look(name)?;
        }
        // The names in `series` are known here when they are columns. When they are values, only the
        // rows can say, and `view` does.
        let known = if kind == ChartKind::Waterfall {
            vec!["rise", "fall", "total"]
        } else if self.by.is_none() && (rules(kind).many || kind == ChartKind::Scatter) {
            ys
        } else {
            return Ok(());
        };
        for name in self.series.iter().flat_map(BTreeMap::keys) {
            if !known.contains(&name.as_str()) {
                return Err(format!(
                    "`series.{name}` names no series{}; the series here are {}",
                    hint(name, known.iter().copied()),
                    list(&known)
                ));
            }
        }
        Ok(())
    }

    /// The cell: a table or one number, and the columns the chart names in it.
    fn check_cell(&self, cell: &str, holds: Holds<'_>) -> Result<(), String> {
        let (kind, rule, xs, ys) = (self.kind, rules(self.kind), self.xs(), self.ys());
        let one = rule.x == X::None;
        let (schema, empty) = match holds {
            Holds::Unknown => return Ok(()),
            Holds::One("text" | "bool" | "list") if one => {
                return Err(format!(
                    "{} draws one number, and cell `{cell}` does not produce one",
                    an(kind)
                ))
            }
            Holds::One(_) if one => return Ok(()),
            Holds::One(ty) => {
                return Err(format!(
                    "{} draws a table, and cell `{cell}` produces one {ty}; a `gauge` draws one \
                     number",
                    an(kind)
                ))
            }
            Holds::Table(..) if one => {
                return Err(format!(
                    "{} draws one number, and cell `{cell}` produces a table: end the cell with \
                     `scalar`",
                    an(kind)
                ))
            }
            Holds::Table(schema, empty) => (schema, empty),
        };
        // What the column is said to be is not what its author sees in it, so say why, and the way
        // out: a declaration is of every column, since the others are left out of a declared source.
        let why = |name: &str| {
            if !empty(name) {
                return String::new();
            }
            format!(
                " (a column with no values in it is read as text; list the source's columns to say \
                 what each holds: `column = [{{ name = \"{name}\", type = \"float\" }}, …]`)"
            )
        };
        let find = |name: &str| {
            let found = schema.iter().find(|(column, _)| column == name);
            found.map(|(_, ty)| *ty).ok_or_else(|| {
                let all: Vec<&str> = schema.iter().map(|(column, _)| column.as_str()).collect();
                format!(
                    "no column `{name}`{}; the table here has {}",
                    hint(name, all.iter().copied()),
                    if all.is_empty() {
                        "no columns".to_string()
                    } else {
                        list(&all)
                    }
                )
            })
        };
        for name in xs {
            let ty = find(name)?;
            if rule.x == X::Number && !number(ty) {
                return Err(format!(
                    "column `{name}` is {ty}, and a `{}` counts numbers{}",
                    kind.word(),
                    why(name)
                ));
            }
            let dated = ty == ColumnType::Text;
            if (rule.x == X::Date && !dated) || (rule.x == X::Scale && !dated && !number(ty)) {
                return Err(format!(
                    "column `{name}` is {ty}, and {} needs a date along `x`",
                    an(kind)
                ));
            }
        }
        for name in ys.iter().copied().chain(self.size.as_deref()) {
            let ty = find(name)?;
            if number(ty) {
                continue;
            }
            let reason = format!(
                "column `{name}` is {ty}, and a chart draws numbers{}",
                why(name)
            );
            // The commonest way to get here: a bar lies down, so its axes look the other way round.
            if let (ChartKind::Bar, [x], [y]) = (kind, xs, &ys[..]) {
                if number(find(x)?) {
                    return Err(format!(
                        "{reason}. `x` is what is compared and `y` is the number, whichever way \
                         the bars point: `x = \"{y}\", y = \"{x}\"`"
                    ));
                }
            }
            return Err(reason);
        }
        for name in self.by.iter().chain(&self.name) {
            find(name)?;
        }
        Ok(())
    }
}

/// "`curve` does nothing to a `bar`; it is for `line`, `area`": the kinds are those `fits` picks.
fn does_nothing(key: &str, kind: ChartKind, fits: impl Fn(ChartKind) -> bool) -> String {
    let who: Vec<&str> = ChartKind::ALL
        .iter()
        .filter(|k| fits(**k))
        .map(|k| k.word())
        .collect();
    format!(
        "`{key}` does nothing to {}; it is for {}",
        an(kind),
        list(&who)
    )
}

// ── what is sent ───────────────────────────────────────────────────────────────────────

/// A number as short as JSON writes it: `131`, never `131.0`. `None` is `null`: a gap in a line, a
/// missing bar, and never a zero.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Num(pub Option<f64>);

impl Serialize for Num {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            None => s.serialize_none(),
            Some(v) if v.fract() == 0.0 && v.abs() < 1e15 => s.serialize_i64(v as i64),
            Some(v) => s.serialize_f64(v),
        }
    }
}

impl<'de> Deserialize<'de> for Num {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Option::<f64>::deserialize(d).map(Num)
    }
}

/// Where each row sits.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Axis {
    /// Names, in the order they are drawn.
    Names(Vec<String>),
    /// Numbers on a scale.
    Numbers(Vec<Num>),
    /// The edges of ranges: one more than there are rows.
    Edges(Vec<Num>),
    /// Days since 1970-01-01, each the first of a month.
    Months(Vec<i64>),
    /// Days since 1970-01-01.
    Days(Vec<i64>),
    /// Seconds since 1970-01-01T00:00:00Z.
    Seconds(Vec<Num>),
}

/// One column of numbers, as long as the axis.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Series {
    /// Its name in the data: a column, or a value of `by`.
    pub name: String,
    /// Its numbers.
    pub y: Vec<Num>,
    /// Where the cell has no row for this series, between two of its numbers: a line goes on over
    /// these. The other nulls are rows with no number in them, and it stops there. Only sent to a
    /// chart that draws a line.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub absent: Vec<usize>,
}

/// What a scatter's points have beside a place.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Points {
    /// What each is called.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
    /// How large each is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub size: Vec<Num>,
    /// The groups there are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    /// Which of them each is in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group: Vec<usize>,
}

/// A sankey's flows. The axis holds every node, one stage after another.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Flow {
    /// How many nodes each stage has.
    pub stages: Vec<usize>,
    /// From, to and how much.
    pub links: Vec<(usize, usize, Num)>,
    /// What goes into each node, what goes out of it, and how much of the one is not in the other.
    pub through: Vec<(Num, Num, Num)>,
}

/// One small table, shaped from the cell. What to do with it rides on the pane, once.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChartView {
    /// Where each row sits.
    pub x: Axis,
    /// The numbers, a column for each series.
    pub series: Vec<Series>,
    /// A scatter's groups, names and sizes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub points: Option<Points>,
    /// A sankey's flows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow: Option<Flow>,
    /// The last row is the rest added up, and is drawn grey.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub other_row: bool,
    /// The last series is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub other_series: bool,
    /// What is not drawn, in a sentence or two. Absent when everything is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

// ── from rows to the view ──────────────────────────────────────────────────────────────

/// A series on its way to the view.
#[derive(Clone, Debug)]
struct Column {
    name: String,
    /// A number or nothing, for each row.
    y: Vec<Option<f64>>,
    /// Whether a row with nothing is one this series is not in at all, and not a missing number.
    absent: Vec<bool>,
}

/// What the values of `x` are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Laid {
    Names,
    Numbers,
    Months,
    Days,
    Seconds,
}

/// Where each row of the cell sits along `x`.
struct Along {
    laid: Laid,
    /// The number, or a date's seconds; anything at all for a name. `None` for a row with no `x`.
    at: Vec<Option<f64>>,
}

/// One place along `x`.
struct Spot {
    /// The value as the cell has it, for an axis of names and for a sentence.
    label: String,
    at: f64,
    /// An int as it is: two either side of 2^53 can be one `f64` and are still two places.
    whole: i64,
}

/// The cell as places along `x` and series, before anything is put in order or left out.
struct Gathered {
    spots: Vec<Spot>,
    names: Vec<String>,
    /// Which spot, which series, how much, in the cell's order. A list and not a grid: a `by` with a
    /// value for every row would make a grid of the square of the rows.
    cells: Vec<(usize, usize, f64)>,
    /// Which spot of which series has a row and no number.
    gaps: Vec<(usize, usize)>,
    /// How many rows had no `x`.
    blank: usize,
}

/// A value as a name.
fn said(value: &Value) -> String {
    match value {
        // Rust writes -0.0 as "-0".
        Value::Float { v } if *v == 0.0 => "0".to_string(),
        other => format_scalar(other),
    }
}

fn count(n: usize) -> String {
    group_digits(&n.to_string())
}

/// How many rows have nothing in these columns, and so no place in the chart.
fn no_value<S: AsRef<str>>(rows: usize, columns: &[S]) -> String {
    format!(
        "{} row{} with no {} left out.",
        count(rows),
        if rows == 1 { "" } else { "s" },
        list(columns)
    )
}

/// What is said under the chart, if anything is.
fn note(sentences: Vec<String>) -> Option<String> {
    (!sentences.is_empty()).then(|| sentences.join(" "))
}

/// The refusal of more than a chart can show, where leaving some out would not be the same chart.
fn too_many(n: usize, what: &str, kind: ChartKind, most: usize) -> String {
    format!(
        "{} {what}, and {} draws at most {most}: part of it would be a different answer",
        count(n),
        an(kind)
    )
}

fn column(frame: &dyn Frame, name: &str) -> Result<usize, String> {
    frame
        .column_index(name)
        .ok_or_else(|| format!("no column `{name}`"))
}

impl Chart {
    /// What the page draws for this value of `cell`.
    ///
    /// # Errors
    ///
    /// A sentence for the reader of the page: what [`Chart::check`] says, or something only the rows
    /// can show, such as two of them in one place.
    pub(crate) fn view(&self, cell: &str, value: &Value) -> Result<ChartView, String> {
        let Some(frame) = value.as_frame() else {
            if *value == Value::Null && rules(self.kind).x != X::None {
                return Err(format!(
                    "cell `{cell}` has no rows yet: what it is made from has not been read"
                ));
            }
            self.check(cell, Holds::One(value.type_name()))?;
            return Ok(self.one(cell, value));
        };
        self.check(cell, Holds::Table(&self.schema(frame), &|_| false))?;
        self.shape(frame)
    }

    /// A cell holding one number, for a gauge.
    fn one(&self, cell: &str, value: &Value) -> ChartView {
        let number = value.as_float();
        plain(
            Axis::Names(vec![cell.to_string()]),
            vec![Series {
                name: cell.to_string(),
                y: vec![self.shown(number, self.height(&[]))],
                absent: Vec::new(),
            }],
        )
    }

    /// The table's columns, as [`Chart::check`] is to read them. A column of numbers with no number
    /// in it reads as text from a CSV; at run time that is a chart of gaps and not a mistake.
    fn schema(&self, frame: &dyn Frame) -> Vec<(String, ColumnType)> {
        let mut numbers = self.ys();
        if rules(self.kind).x == X::Number {
            numbers.extend(self.xs().iter().map(String::as_str));
        }
        let mut schema = frame.schema();
        for (c, (name, ty)) in schema.iter_mut().enumerate() {
            let drawn = numbers.contains(&name.as_str()) || self.size.as_ref() == Some(name);
            let empty = |c| (0..frame.rows()).all(|r| frame.value_at(r, c) == Value::Null);
            if drawn && *ty == ColumnType::Text && empty(c) {
                *ty = ColumnType::Float;
            }
        }
        schema
    }

    /// The rows as a [`ChartView`]: placed along `x`, gathered into series, put in order, held to
    /// what the kind draws, and rounded to what it shows.
    fn shape(&self, frame: &dyn Frame) -> Result<ChartView, String> {
        match self.kind {
            ChartKind::Histogram => return spread::histogram(self, frame),
            ChartKind::Scatter => return spread::scatter(self, frame),
            ChartKind::Sankey => return flow::sankey(self, frame),
            _ => {}
        }
        let rule = rules(self.kind);
        let along = self.place(frame)?;
        let table = self.gather(frame, &along)?;
        let (mut rows, mut series) = self.arrange(&table, along.laid);
        let mut notes: Vec<String> = Vec::new();

        let all_rows = rows.len();
        if self.kind == ChartKind::Calendar {
            cells::recent(&mut rows, &table.spots, rule.rows);
            if rows.len() < all_rows {
                notes.push(newest(along.laid, rows.len(), all_rows));
            }
        }
        let on_a_scale = along.laid != Laid::Names;
        let kept = match self.top {
            Some(top) => Some(usize::try_from(top).unwrap_or(rule.rows)),
            None => (rule.over == Over::Fold).then_some(rule.rows),
        };
        if kept.is_none() && rows.len() > rule.rows {
            match rule.over {
                Over::Refuse => return Err(too_many(all_rows, "rows", self.kind, rule.rows)),
                // Below, once there are numbers to find the peaks of.
                Over::Thin if on_a_scale => {}
                Over::Newest if on_a_scale => {
                    rows.drain(..all_rows - rule.rows);
                    notes.push(newest(along.laid, rows.len(), all_rows));
                }
                _ => {
                    rows.truncate(rule.rows);
                    notes.push(format!("The first {} of {}.", rows.len(), count(all_rows)));
                }
            }
        }

        let all_series = series.len();
        if rows.len() < all_rows && self.by.is_some() {
            // Last year's versions have nothing in the rows that are left, and would take the
            // places of those that have.
            let here = table.seen_in(&rows);
            series.retain(|s| here[*s]);
        }
        let most = match self.kind {
            ChartKind::Heatmap => MOST_HEATMAP_ROWS,
            _ => MOST_SERIES,
        };
        let mut other_series = Vec::new();
        if series.len() > most {
            if self.piled() || self.kind == ChartKind::Treemap {
                // By everything the cell holds of each, and not by the rows that are left.
                other_series = fold(&mut series, &table.series_sums(), most - 1);
            } else {
                series.truncate(most);
                notes.push(format!("{most} of {} series.", count(all_series)));
            }
        }
        // Last, because the largest rows are the largest of what is drawn.
        let other_rows = match kept {
            Some(kept) => {
                let drawn: Vec<usize> = series.iter().chain(&other_series).copied().collect();
                fold(&mut rows, &table.row_sums(&drawn), kept)
            }
            None => Vec::new(),
        };

        let mut columns = table.columns(&rows, &other_rows, &series, &other_series);
        if rule.over == Over::Thin && rows.len() > rule.rows {
            let drawn = if self.piled() {
                thin(&self.outline(&columns), rule.rows)
            } else {
                thin(&columns, rule.rows)
            };
            for column in &mut columns {
                column.y = drawn.iter().map(|r| column.y[*r]).collect();
                column.absent = drawn.iter().map(|r| column.absent[*r]).collect();
            }
            rows = drawn.iter().map(|r| rows[*r]).collect();
            let (drawn, all) = (drawn.len(), count(all_rows));
            notes.insert(
                0,
                format!("Drawn from {drawn} of {all} points, every peak kept."),
            );
        }

        let spots: Vec<&Spot> = rows.iter().map(|r| &table.spots[*r]).collect();
        let mut labels: Vec<String> = spots.iter().map(|s| s.label.clone()).collect();
        if !other_rows.is_empty() {
            labels.push(other(other_rows.len()));
        }
        let at: Vec<f64> = spots.iter().map(|s| s.at).collect();
        notes.extend(self.left_out(&table, along.laid, &labels, &at));
        notes.extend(self.of_the_sums(&columns, &labels));
        if self.kind == ChartKind::Radar {
            flow::spokes(self, labels.len())?;
        }
        if self.kind == ChartKind::Waterfall {
            columns = spread::waterfall(self, &mut labels, columns)?;
        }

        let laid = match rule.x {
            X::Sorted => Laid::Names,
            _ => along.laid,
        };
        let height = self.height(&columns);
        let mut sent: Vec<Vec<Num>> = columns
            .iter()
            .map(|column| column.y.iter().map(|v| self.shown(*v, height)).collect())
            .collect();
        if self.piled() {
            self.settle(&columns, height, &mut sent);
        }
        let series = columns
            .into_iter()
            .zip(sent)
            .map(|(column, y)| Series {
                absent: if !takes(self.kind, "curve") {
                    Vec::new()
                } else if self.in_pile(&column.name) {
                    // A pile goes on without a part it has no row for, at its ends as well.
                    (0..y.len()).filter(|r| column.absent[*r]).collect()
                } else {
                    column.passed_over()
                },
                name: column.name,
                y,
            })
            .collect();
        Ok(ChartView {
            other_row: !other_rows.is_empty(),
            other_series: !other_series.is_empty(),
            note: note(notes),
            ..plain(axis(laid, labels, &at), series)
        })
    }

    /// Whether the series are piled on each other.
    fn piled(&self) -> bool {
        matches!(self.stack, Some(Stack::On | Stack::Percent))
    }

    /// Where each row sits along `x`: numbers are a scale, and so is text when every value of it is a
    /// date. Text with no date in it is names, and a mixture is refused.
    fn place(&self, frame: &dyn Frame) -> Result<Along, String> {
        let rule = rules(self.kind);
        let name = self.xs().first().map(String::as_str).unwrap_or_default();
        let c = column(frame, name)?;
        let values = || (0..frame.rows()).map(|r| frame.value_at(r, c));
        let names = || Along {
            laid: Laid::Names,
            at: values()
                .map(|v| (v != Value::Null).then_some(0.0))
                .collect(),
        };
        let ty = frame.column_type(c);
        if rule.x != X::Names && ty.is_some_and(number) {
            return Ok(Along {
                laid: Laid::Numbers,
                at: values()
                    .map(|v| v.as_float().filter(|v| v.is_finite()))
                    .collect(),
            });
        }
        if rule.x == X::Names || ty != Some(ColumnType::Text) {
            return Ok(names());
        }

        let (mut at, mut dated, mut stray) = (Vec::with_capacity(frame.rows()), false, None);
        // Months until a day is named, days until an hour is.
        let mut laid = Laid::Months;
        for (r, value) in values().enumerate() {
            let text = value.as_text();
            let seconds = text.and_then(iso_seconds);
            at.push(seconds);
            match (text, seconds) {
                (Some(text), Some(_)) => {
                    dated = true;
                    // `iso_seconds` reads `2026-11`, `2026-11-09`, and that with a time after it.
                    laid = match text.trim().len() {
                        7 => laid,
                        10 if laid != Laid::Seconds => Laid::Days,
                        _ => Laid::Seconds,
                    };
                }
                (Some(text), None) if stray.is_none() => stray = Some((r, text.to_string())),
                _ => {}
            }
        }
        match stray {
            Some((r, text)) if dated => Err(format!(
                "column `{name}` holds dates, and in row {r} `{text}`, which is not one (a date is \
                 2026-11-09, 2026-11 or 2026-11-09T12:00:00Z)"
            )),
            Some((r, text)) if matches!(rule.x, X::Scale | X::Date) => Err(format!(
                "column `{name}` is text, and {} needs a date along `x`: row {r} is `{text}`",
                an(self.kind)
            )),
            Some(_) => Ok(names()),
            None if rule.x == X::Date => cells::days(name, Along { laid, at }),
            None => Ok(Along { laid, at }),
        }
    }

    /// The rows as places and series, both in the order they are first seen.
    fn gather(&self, frame: &dyn Frame, along: &Along) -> Result<Gathered, String> {
        let x = column(
            frame,
            self.xs().first().map(String::as_str).unwrap_or_default(),
        )?;
        let by = self.by.as_deref().map(|n| column(frame, n)).transpose()?;
        let ys = self.ys();
        let mut out = Gathered {
            spots: Vec::new(),
            names: match by {
                Some(_) => Vec::new(),
                None => ys.iter().map(|name| name.to_string()).collect(),
            },
            cells: Vec::new(),
            gaps: Vec::new(),
            blank: 0,
        };
        let ys = ys
            .into_iter()
            .map(|name| column(frame, name))
            .collect::<Result<Vec<usize>, String>>()?;
        // Looked up and never walked.
        let mut spot_of: HashMap<String, usize> = HashMap::new();
        let mut series_of: HashMap<String, usize> = HashMap::new();
        let mut taken: HashSet<(usize, usize)> = HashSet::new();

        for (r, at) in along.at.iter().enumerate() {
            let Some(at) = *at else {
                out.blank += 1;
                continue;
            };
            let value = frame.value_at(r, x);
            let label = said(&value);
            // One moment can be written two ways, so a date is known by its seconds. A number is
            // known by its digits, which an int past 2^53 keeps and an `f64` of it does not.
            let key = match along.laid {
                Laid::Names | Laid::Numbers => label.clone(),
                Laid::Months | Laid::Days | Laid::Seconds => at.to_string(),
            };
            let spot = *spot_of.entry(key).or_insert_with(|| {
                out.spots.push(Spot {
                    label: label.clone(),
                    at,
                    whole: match value {
                        Value::Int { v } => v,
                        _ => 0,
                    },
                });
                out.spots.len() - 1
            });
            let split = by.map(|c| said(&frame.value_at(r, c)));
            let first = match &split {
                None => 0,
                Some(name) => *series_of.entry(name.clone()).or_insert_with(|| {
                    out.names.push(name.clone());
                    out.names.len() - 1
                }),
            };
            for (i, c) in ys.iter().enumerate() {
                let number = frame.value_at(r, *c).as_float();
                let Some(v) = number.filter(|v| v.is_finite()) else {
                    out.gaps.push((spot, first + i));
                    continue;
                };
                if v < 0.0 {
                    self.below_zero(&label, v, &out.names[first + i])?;
                }
                if !taken.insert((spot, first + i)) {
                    return Err(self.twice(&out.spots[spot].label, &label, split.as_deref()));
                }
                out.cells.push((spot, first + i, v));
            }
        }
        Ok(out)
    }

    /// Refuses a number this chart has no way to show.
    fn below_zero(&self, label: &str, v: f64, series: &str) -> Result<(), String> {
        let piled = self.in_pile(series);
        let who = if !rules(self.kind).signed {
            an(self.kind)
        } else if self.stack == Some(Stack::Percent) && piled {
            "a stack of shares".to_string()
        } else if self.kind == ChartKind::Area && piled {
            "a stacked `area`".to_string()
        } else {
            return Ok(());
        };
        Err(format!(
            "`{label}` is {v}: {who} has no way to show a number below zero. A `bar` draws one"
        ))
    }

    /// Two numbers for one place, which its first row called `first`.
    fn twice(&self, first: &str, label: &str, series: Option<&str>) -> String {
        if first != label && self.kind == ChartKind::Calendar {
            return cells::one_day(first, label);
        }
        if first != label {
            // Grouping would not help: it goes by the text.
            return format!(
                "`{first}` and `{label}` are the same moment, and a chart draws one number for \
                 each: write the dates in one way"
            );
        }
        let place = match series {
            Some(name) => format!("`{label}` and `{name}`"),
            None => format!("`{label}`"),
        };
        let by: Vec<String> = self
            .xs()
            .iter()
            .chain(&self.by)
            .map(|name| format!("\"{name}\""))
            .collect();
        format!(
            "two rows for {place}: a chart draws one number for each. Group the cell first: \
             `group_by = {{ by = [{}], … }}`",
            by.join(", ")
        )
    }

    /// The rows and the series in the order they are drawn: a scale runs upward, names keep the
    /// cell's order, and `order` sorts names and series.
    fn arrange(&self, table: &Gathered, laid: Laid) -> (Vec<usize>, Vec<usize>) {
        let listed: HashMap<&str, usize> = self
            .order
            .iter()
            .flatten()
            .enumerate()
            .map(|(i, name)| (name.as_str(), i))
            .collect();
        let rank = |name: &str| listed.get(name).copied().unwrap_or(usize::MAX);

        let mut rows: Vec<usize> = (0..table.spots.len()).collect();
        if laid == Laid::Names {
            rows.sort_by_key(|r| rank(&table.spots[*r].label));
        } else {
            rows.sort_by(|a, b| {
                let (a, b) = (&table.spots[*a], &table.spots[*b]);
                a.at.total_cmp(&b.at).then(a.whole.cmp(&b.whole))
            });
        }
        let mut series: Vec<usize> = (0..table.names.len()).collect();
        series.sort_by_key(|s| rank(&table.names[*s]));
        (rows, series)
    }

    /// What an author wrote that these rows have no place for, in sentences.
    fn left_out(&self, table: &Gathered, laid: Laid, labels: &[String], at: &[f64]) -> Vec<String> {
        let mut out = Vec::new();
        if table.blank > 0 {
            out.push(no_value(table.blank, self.xs()));
        }
        if labels.is_empty() {
            return out;
        }

        // `series.nroth` names a value, so only the rows can show it is misspelt. A name that is
        // simply not here is not a mistake: a control may have filtered it out.
        let split: Vec<&str> = table.names.iter().map(String::as_str).collect();
        let along: Vec<&str> = table.spots.iter().map(|s| s.label.as_str()).collect();
        let none: Vec<&str> = Vec::new();
        let by = self.by.is_some();
        let one_each = !by && !rules(self.kind).many && self.kind != ChartKind::Waterfall;
        let looks: Vec<&str> = self
            .series
            .iter()
            .flat_map(BTreeMap::keys)
            .map(String::as_str)
            .collect();
        let order: Vec<&str> = self.order.iter().flatten().map(String::as_str).collect();
        // Which list, of what, and the names it could have meant. `order` sorts the axis as well.
        let x = format!("`{}`", self.xs().join("`, `"));
        let lists = [
            (&looks, "series", if by { &split } else { &none }),
            (&looks, &x, if one_each { &along } else { &none }),
            (&order, "series", if by { &split } else { &none }),
            (&order, &x, if laid == Laid::Names { &along } else { &none }),
        ];
        let mut told = BTreeSet::new();
        for (list, what, here) in lists {
            for name in list {
                if split.contains(name) && by || along.contains(name) || told.contains(name) {
                    continue;
                }
                // Nor is one that was meant already.
                let meant = here.iter().find(|n| slip(name, n) && !list.contains(n));
                if let Some(meant) = meant {
                    told.insert(*name);
                    out.push(format!(
                        "No {what} named `{name}` — did you mean `{meant}`?"
                    ));
                }
            }
        }

        // Where an end of a mark is on a scale, in the scale's own numbers.
        let placed = |end: &At| match (laid, end) {
            (Laid::Numbers, At::Number(v)) => Some(*v),
            (Laid::Months | Laid::Days | Laid::Seconds, At::Text(date)) => iso_seconds(date),
            _ => None,
        };
        let on_the_axis = |ends: &[At]| {
            if laid == Laid::Names {
                return ends.iter().all(|end| labels.contains(&end.to_string()));
            }
            // An axis goes from its first row to its last, and a band that touches it is on it.
            let Some(ends) = ends.iter().map(placed).collect::<Option<Vec<f64>>>() else {
                return false;
            };
            ends.first() <= at.last() && ends.last() >= at.first()
        };
        for mark in self.marks.iter().flatten() {
            let Some(place) = &mark.x else { continue };
            if on_the_axis(place.ends()) {
                continue;
            }
            let name = mark.label.clone().unwrap_or_else(|| {
                let ends: Vec<String> = place.ends().iter().map(At::to_string).collect();
                ends.join(" to ")
            });
            out.push(format!("The mark `{name}` is not on this axis."));
        }
        out
    }

    /// How much the value axis must at least cover: the numbers, piled up when they are, zero where
    /// it is always shown, and what the author asked it to reach.
    fn height(&self, columns: &[Column]) -> f64 {
        let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
        let mut reach = |v: f64| {
            low = low.min(v);
            high = high.max(v);
        };
        if rules(self.kind).zero {
            reach(0.0);
        }
        if self.piled() {
            self.pile_ends(columns).into_iter().for_each(&mut reach);
        }
        columns
            .iter()
            .filter(|column| !self.in_pile(&column.name))
            .flat_map(|column| column.y.iter().flatten())
            .for_each(|v| reach(*v));
        self.min.into_iter().chain(self.max).for_each(&mut reach);
        for level in self.marks.iter().flatten().filter_map(|m| m.y.as_ref()) {
            for end in level.ends() {
                if let At::Number(v) = end {
                    reach(*v);
                }
            }
        }
        high - low
    }

    /// `v` in the digits this chart shows of it: those its text writes, or those a thousandth of the
    /// chart's height needs, whichever is finer. So a change nobody could see is not sent at all, and
    /// a page is sent no more than it draws, which can be more than its text says.
    fn shown(&self, v: Option<f64>, height: f64) -> Num {
        Num(v
            .map(|v| rounded(v, self.digits(v), height))
            .filter(|v| v.is_finite()))
    }

    /// The places after the point that the text of `v` has.
    fn digits(&self, v: f64) -> i32 {
        match self.decimals {
            // Past a thousand trillion there is no larger unit, and a metric writes them whole.
            _ if self.format == Some(NumberFormat::Compact) && v.abs() >= 10_000.0 => {
                three_digits(v).max(-12)
            }
            Some(places) => places as i32,
            None => written(v),
        }
    }
}

impl Gathered {
    /// What [`Chart::left_out`] reads of a table that is not drawn a place and a series at a time.
    fn loose(names: Vec<String>, blank: usize) -> Gathered {
        Gathered {
            spots: Vec::new(),
            names,
            cells: Vec::new(),
            gaps: Vec::new(),
            blank,
        }
    }

    /// Which series have a number in any of these rows.
    fn seen_in(&self, rows: &[usize]) -> Vec<bool> {
        let mut kept = vec![false; self.spots.len()];
        rows.iter().for_each(|r| kept[*r] = true);
        let mut seen = vec![false; self.names.len()];
        for (r, s, _) in &self.cells {
            seen[*s] |= kept[*r];
        }
        seen
    }

    /// What each series adds up to.
    fn series_sums(&self) -> Vec<f64> {
        let cells = self.cells.iter();
        sums(self.names.len(), cells.map(|(_, s, v)| (*s, *v)))
    }

    /// What each place adds up to over these series.
    fn row_sums(&self, series: &[usize]) -> Vec<f64> {
        let mut drawn = vec![false; self.names.len()];
        series.iter().for_each(|s| drawn[*s] = true);
        let cells = self.cells.iter().filter(|(_, s, _)| drawn[*s]);
        sums(self.spots.len(), cells.map(|(r, _, v)| (*r, *v)))
    }

    /// These rows of these series, with what was folded added up in a last row and a last series.
    fn columns(
        &self,
        rows: &[usize],
        other_rows: &[usize],
        series: &[usize],
        other_series: &[usize],
    ) -> Vec<Column> {
        // Where each one goes; the rest go nowhere.
        let slots = |all: usize, kept: &[usize], folded: &[usize]| {
            let mut slot = vec![None; all];
            for (i, k) in kept.iter().enumerate() {
                slot[*k] = Some(i);
            }
            for k in folded {
                slot[*k] = Some(kept.len());
            }
            slot
        };
        let row_slot = slots(self.spots.len(), rows, other_rows);
        let series_slot = slots(self.names.len(), series, other_series);
        let height = rows.len() + usize::from(!other_rows.is_empty());

        let mut names: Vec<String> = series.iter().map(|s| self.names[*s].clone()).collect();
        if !other_series.is_empty() {
            names.push(other(other_series.len()));
        }
        let mut out: Vec<Column> = names
            .into_iter()
            .map(|name| Column {
                name,
                y: vec![None; height],
                absent: vec![true; height],
            })
            .collect();
        for (r, s, v) in &self.cells {
            if let (Some(r), Some(s)) = (row_slot[*r], series_slot[*s]) {
                let sum = &mut out[s].y[r];
                *sum = Some(sum.unwrap_or(0.0) + v);
                out[s].absent[r] = false;
            }
        }
        for (r, s) in &self.gaps {
            if let (Some(r), Some(s)) = (row_slot[*r], series_slot[*s]) {
                out[s].absent[r] = false;
            }
        }
        out
    }
}

impl Column {
    /// The rows a line of this series is drawn over: those it is not in, between two that it is.
    fn passed_over(&self) -> Vec<usize> {
        let first = self.y.iter().position(Option::is_some).unwrap_or(0);
        let last = self.y.iter().rposition(Option::is_some).unwrap_or(0);
        (first..last).filter(|r| self.absent[*r]).collect()
    }
}

/// What each of `n` things adds up to, of which `parts` says a part of one at a time. One with no
/// part at all is not zero but nothing, and comes after every loss.
fn sums(n: usize, parts: impl Iterator<Item = (usize, f64)>) -> Vec<f64> {
    let mut out: Vec<Option<f64>> = vec![None; n];
    for (i, v) in parts {
        out[i] = Some(out[i].unwrap_or(0.0) + v);
    }
    out.into_iter()
        .map(|sum| sum.unwrap_or(f64::NEG_INFINITY))
        .collect()
}

/// Whether `said` is `meant` with a slip of the finger in it: two letters that changed places, or one
/// wrong, missing or too many in a name of five or more. The reader of the page is told, and not
/// the author, so in doubt it is not: `2025` and `2026`, `p95` and `p99`, `team-a` and `team-b` or
/// `eu-west` and `us-west` differ by as little and are different things.
fn slip(said: &str, meant: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (said.chars().collect(), meant.chars().collect());
    let short = a.len().min(b.len());
    let alike =
        |pairs: &mut dyn Iterator<Item = (&char, &char)>| pairs.take_while(|(x, y)| x == y).count();
    let head = alike(&mut a.iter().zip(&b));
    let tail = alike(&mut a.iter().rev().zip(b.iter().rev())).min(short - head);
    let (x, y) = (&a[head..a.len() - tail], &b[head..b.len() - tail]);
    let slipped = match (x, y) {
        ([p, q], [r, s]) => p == s && q == r,
        ([_], [_]) | ([_], []) | ([], [_]) => short >= 5,
        _ => false,
    };
    // How long the part of a name is that they differ in: what is between two hyphens or spaces.
    let part = |name: &[char]| {
        let word = |c: &&char| c.is_alphanumeric();
        name[..head].iter().rev().take_while(word).count()
            + name[head..].iter().take_while(word).count()
    };
    slipped && x.iter().chain(y).all(|c| c.is_alphabetic()) && part(&a) > 2 && part(&b) > 2
}

/// A view with nothing left out of it.
fn plain(x: Axis, series: Vec<Series>) -> ChartView {
    ChartView {
        x,
        series,
        points: None,
        flow: None,
        other_row: false,
        other_series: false,
        note: None,
    }
}

fn other(folded: usize) -> String {
    format!("Other ({})", count(folded))
}

/// The rows at the end of a scale: a number is no newer than another, as a date is.
fn newest(laid: Laid, drawn: usize, all: usize) -> String {
    let which = if laid == Laid::Numbers {
        "last"
    } else {
        "newest"
    };
    format!("The {which} {} of {}.", count(drawn), count(all))
}

/// Takes the smallest out of `list`, leaving the `keep` largest in the order they were in; of two
/// alike the earlier stays. Takes nothing when it would be only one: "Other" always stands for two
/// or more.
fn fold(list: &mut Vec<usize>, sums: &[f64], keep: usize) -> Vec<usize> {
    if list.len() <= keep + 1 {
        return Vec::new();
    }
    let mut ranked = list.clone();
    ranked.sort_by(|a, b| sums[*b].total_cmp(&sums[*a]));
    let folded = ranked.split_off(keep);
    let out: BTreeSet<usize> = folded.iter().copied().collect();
    list.retain(|i| !out.contains(i));
    folded
}

/// Which rows to draw of more than `most`: the first, the last, and in each of equal steps the row
/// of every series' lowest value and of its highest, so no peak is lost. The room left, a third of
/// it at least, goes to rows with no value where a line would otherwise be drawn over a gap: the
/// widest gaps first, so if any are drawn over they are the narrowest there are.
fn thin(columns: &[Column], most: usize) -> Vec<usize> {
    let rows = columns.first().map_or(0, |column| column.y.len());
    // Where each series' gaps begin, and how many of its rows each lasts.
    let gaps: Vec<Vec<(usize, usize)>> = columns
        .iter()
        .map(|column| {
            let mut runs: Vec<(usize, usize)> = Vec::new();
            let mut open = false;
            for r in (0..rows).filter(|r| !column.absent[*r]) {
                match runs.last_mut() {
                    _ if column.y[r].is_some() => open = false,
                    Some((_, long)) if open => *long += 1,
                    _ => {
                        runs.push((r, 1));
                        open = true;
                    }
                }
            }
            runs
        })
        .collect();
    let mut kept = peaks(columns, rows, (most - 2) / (3 * columns.len().max(1)));
    kept.insert(0);
    // A row kept for one series can be the start of a line over another's gap, hence the rounds.
    loop {
        // The widest gap each line passes over: how many rows it lasts, and where it begins.
        let mut over: Vec<(usize, usize)> = Vec::new();
        for (column, gaps) in columns.iter().zip(&gaps) {
            let mut from = None;
            for to in kept.iter().filter(|r| !column.absent[**r]) {
                if let (Some(from), Some(_)) = (from, column.y[*to]) {
                    let first = gaps.partition_point(|(start, _)| *start < from);
                    let under = gaps[first..].iter().take_while(|(start, _)| start < to);
                    over.extend(under.map(|(start, long)| (*long, *start)).max());
                }
                from = column.y[*to].map(|_| *to);
            }
        }
        over.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        let before = kept.len();
        for (_, row) in over {
            if kept.len() < most {
                kept.insert(row);
            }
        }
        if kept.len() == before {
            return kept.into_iter().collect();
        }
    }
}

/// The last row, and in each of `steps` equal steps between it and the first the row of every
/// series' lowest value and of its highest.
fn peaks(columns: &[Column], rows: usize, steps: usize) -> BTreeSet<usize> {
    let mut out = BTreeSet::from([rows - 1]);
    // In 64 bits, because a page's own half has 32 and has to cut at the same rows.
    let edge = |step: usize| 1 + ((rows - 2) as u64 * step as u64 / steps as u64) as usize;
    for step in 0..steps {
        let (from, to) = (edge(step), edge(step + 1));
        for column in columns {
            let (mut low, mut high) = (None, None);
            let numbers = column.y[from..to].iter().enumerate();
            for (r, v) in numbers.filter_map(|(i, v)| Some((from + i, (*v)?))) {
                if low.is_none_or(|(_, least)| v < least) {
                    low = Some((r, v));
                }
                if high.is_none_or(|(_, most)| v > most) {
                    high = Some((r, v));
                }
            }
            out.extend(low.into_iter().chain(high).map(|(r, _)| r));
        }
    }
    out
}

/// The axis under `labels`, whose places are `at`, in order.
fn axis(laid: Laid, labels: Vec<String>, at: &[f64]) -> Axis {
    let width = match (at.first(), at.last()) {
        (Some(first), Some(last)) => last - first,
        _ => 0.0,
    };
    // `iso_seconds` puts a date at the midnight it begins with, so this is a whole number.
    let days = || at.iter().map(|s| (s / 86_400.0) as i64).collect();
    match laid {
        Laid::Names => Axis::Names(labels),
        Laid::Numbers => {
            // A place is written with all its digits, like the name it is: 99.999 is not 100. Only
            // the noise at the end of a sum goes, unless it is what tells two places apart.
            let mut clean: Vec<f64> = at.iter().map(|v| fifteen_digits(*v)).collect();
            if clean.windows(2).any(|pair| pair[0] == pair[1]) {
                clean = at.to_vec();
            }
            Axis::Numbers(clean.into_iter().map(|v| Num(Some(v))).collect())
        }
        Laid::Months => Axis::Months(days()),
        Laid::Days => Axis::Days(days()),
        Laid::Seconds => Axis::Seconds(
            at.iter()
                .map(|s| Num(Some(rounded(*s, 0, width))))
                .collect(),
        ),
    }
}

/// The power of ten a number begins at: 2 for 131, -1 for 0.5. Read off its decimal text, because a
/// logarithm is not the same number on every machine.
fn power(v: f64) -> Option<i32> {
    let text = format!("{v:e}");
    text.split_once('e')?.1.parse().ok()
}

/// `v` in the fifteen digits any number written by hand survives in: 0.3 for 0.1 + 0.2.
fn fifteen_digits(v: f64) -> f64 {
    if v.fract() == 0.0 {
        // Whole, and an `f64` may have sixteen digits of it right. Never the "-0" of -0.0.
        return v + 0.0;
    }
    format!("{v:.14e}").parse().unwrap_or(v)
}

/// The places after the point three significant digits take, or before it when negative.
fn three_digits(v: f64) -> i32 {
    2 - power(v).unwrap_or(0)
}

/// The places a number is written with when nobody said: two, or three digits under 1.
fn written(v: f64) -> i32 {
    if v.abs() >= 1.0 {
        2
    } else {
        three_digits(v)
    }
}

/// `v` to the `text` places it is written with, or to a thousandth of `span` if that is finer.
///
/// All of it through decimal text and whole numbers, so the result is the number somebody would
/// write — `589693.59`, not `589693.5900000001` — and is the same on every machine.
fn rounded(v: f64, text: i32, span: f64) -> f64 {
    /// Past this, whole numbers are further apart than one.
    const TWO_53: f64 = 9_007_199_254_740_992.0;

    if v == 0.0 || !v.is_finite() {
        // -0.0 is zero, and written as it.
        return v + 0.0;
    }
    let places = match power(span) {
        Some(p) if span > 0.0 => text.max(3 - p),
        _ => text,
    };
    // `v` as a whole number of units of 10^-places.
    let parse = |digits: String| digits.parse::<f64>().unwrap_or(v);
    let units = if places >= 0 {
        parse(format!("{:.*}", places as usize, v.abs()).replace('.', ""))
    } else {
        let exact = v.abs() / parse(format!("1e{}", -places));
        if exact.fract() == 0.5 {
            // Which way a tie goes is for whoever writes it: a metric rounds 12.25M to 12.2M, and
            // would be beside a 12.3M if it had gone up here.
            return v;
        }
        exact.round()
    };
    if units >= TWO_53 {
        // It has no digits as fine as that.
        return v;
    }
    let mut units = units as i64;
    let back = |units: i64| parse(format!("{units}e{}", -places));

    // The page rounds what it is sent once more, to write it. A number that landed exactly halfway
    // between two texts could then be written as the wrong one: 45.45 is "45", and the 45.5 it is
    // drawn at is "46". So it goes to the near side of halfway instead, one unit away.
    let finer = u32::try_from(places - text).unwrap_or(0);
    if let Some(step) = 10_i64.checked_pow(finer).filter(|step| *step > 1) {
        if units % step == step / 2 {
            if v.abs() < back(units) {
                units -= 1;
            } else if v.abs() > back(units) {
                units += 1;
            }
        }
    }
    let out = back(units);
    if v < 0.0 && out != 0.0 {
        -out
    } else {
        out
    }
}
