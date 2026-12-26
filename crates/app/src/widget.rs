//! The controls that drive an app's source cells.
//!
//! A widget is a *description*, not a component: the server sends it once, the client draws
//! whatever it draws, and what comes back is a value for a source cell. That indirection is
//! why the same app definition can be rendered by the bundled client, by a different
//! front-end, or by a test that never opens a browser.

use std::collections::BTreeSet;

use dagpane_core::frame::Frame;
use dagpane_core::transform::is_day;
use dagpane_core::value::ColumnType;
use dagpane_core::Value;
use serde::{Deserialize, Serialize};

/// The most values a [`WidgetKind::MultiSelect`] holds at once.
///
/// What a viewer picked travels in the page's address and on the query string of a reconnect,
/// where [`crate::resume::MAX_ENCODED_BYTES`] is all there is room for. A pick that no longer
/// fitted would lose *every* control's value at the next reconnect, so it is refused here, one
/// at a time and with a reason. The page holds to the same number, and to that many bytes over
/// all its controls: fifty long names are more than fit.
pub const MAX_PICKS: usize = 50;

/// The most choices a control reads from the data. Past it a list is not something a person can
/// pick from, and it is sent to every viewer who connects.
pub const MAX_OPTIONS: usize = 1000;

/// The longest choice, and the longest value a control that reads its choices will take.
pub const MAX_OPTION_BYTES: usize = 256;

/// Where a control's choices come from, when it is the data: `options_from = { source, column }`.
///
/// The choices are the different values of the column, sorted, behind the ones the manifest
/// wrote. They are read when the app compiles and again whenever the source's rows are.
#[derive(Clone, Debug, PartialEq)]
pub struct OptionsFrom {
    /// The source, by name. A `[[source]]` and never a computed cell: a cell's rows are one
    /// viewer's, and these choices are every viewer's.
    pub source: String,
    /// Its column. Text, because that is what the control sets.
    pub column: String,
    /// The choices the manifest wrote, which come first.
    pub written: Vec<String>,
}

/// That a control's choices are read, and not where from.
fn only_that<S: serde::Serializer>(_: &Option<OptionsFrom>, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_bool(true)
}

impl OptionsFrom {
    /// The choices over `rows`.
    ///
    /// # Errors
    ///
    /// Why the column cannot be a list of choices: it is not there, is not text, or holds more
    /// different values, or a longer one, than a list is for.
    pub fn over(&self, rows: &dyn Frame) -> Result<Vec<String>, String> {
        let at = format!("the choices from `{}.{}`", self.source, self.column);
        let Some(idx) = rows.column_index(&self.column) else {
            let names: Vec<String> = rows
                .column_names()
                .iter()
                .map(|c| format!("`{c}`"))
                .collect();
            return Err(format!(
                "{at}: no such column; `{}` has {}",
                self.source,
                names.join(", ")
            ));
        };
        match rows.column_type(idx) {
            Some(ColumnType::Text) | None => {}
            Some(other) => {
                return Err(format!(
                    "{at}: the column is {other}, and a list of choices is text; declare it \
                     `text` in the source, or use a `slider` or a `number`"
                ))
            }
        }
        let written: BTreeSet<&str> = self.written.iter().map(String::as_str).collect();
        let mut found: BTreeSet<String> = BTreeSet::new();
        for row in 0..rows.rows() {
            let Value::Text { v } = rows.value_at(row, idx) else {
                continue; // a null is not a choice
            };
            if written.contains(v.as_str()) || found.contains(&v) {
                continue;
            }
            if v.len() > MAX_OPTION_BYTES {
                return Err(format!(
                    "{at}: one is {} bytes long, and a choice may be {MAX_OPTION_BYTES}",
                    v.len()
                ));
            }
            found.insert(v);
            if found.len() + written.len() > MAX_OPTIONS {
                return Err(format!(
                    "{at}: there are more than {MAX_OPTIONS} different ones, which is not a \
                     list to pick from; use a `text` control with a `contains` filter"
                ));
            }
        }
        let mut options = self.written.clone();
        options.extend(found);
        Ok(options)
    }
}

/// The kinds of control an app can declare, and the bounds each one promises.
///
/// The bounds are carried here rather than left to the client because they are checked on
/// the server by [`Widget::accepts`]. A browser is not trusted; these fields are what the
/// refusal is made of.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "widget", rename_all = "snake_case")]
pub enum WidgetKind {
    /// A bounded, stepped numeric control. Sets a `Float` cell.
    Slider {
        /// Lowest accepted value, inclusive.
        min: f64,
        /// Highest accepted value, inclusive.
        max: f64,
        /// The client's increment. Not enforced server-side — a value between two steps is
        /// still in range, and rejecting it would make the control's usability a correctness
        /// question.
        step: f64,
    },
    /// A free numeric entry, optionally bounded. Sets a `Float` cell.
    Number {
        /// Lowest accepted value, or unbounded below.
        min: Option<f64>,
        /// Highest accepted value, or unbounded above.
        max: Option<f64>,
    },
    /// A choice from a fixed list. Sets a `Text` cell.
    Select {
        /// The permitted values, in the order the client shows them. Anything else is
        /// refused, so a cell downstream can match on them exhaustively — unless they are read
        /// from the data, when see `from`.
        options: Vec<String>,
        /// Where the choices are read from, for a control that reads them. The page is told
        /// `"read": true` and never where.
        ///
        /// Such a control takes any text, not only a choice of the moment. The rows move under
        /// a viewer, a saved link and an embed's lock, and a value that has no rows today is an
        /// empty table and not a mistake.
        #[serde(
            rename = "read",
            default,
            skip_deserializing,
            skip_serializing_if = "Option::is_none",
            serialize_with = "only_that"
        )]
        from: Option<OptionsFrom>,
    },
    /// Any number of choices from a list, none included. Sets a `List` of `Text`, which the
    /// `in` filter reads.
    MultiSelect {
        /// The choices, as [`WidgetKind::Select`]'s.
        options: Vec<String>,
        /// Where they are read from, as [`WidgetKind::Select`]'s.
        #[serde(
            rename = "read",
            default,
            skip_deserializing,
            skip_serializing_if = "Option::is_none",
            serialize_with = "only_that"
        )]
        from: Option<OptionsFrom>,
    },
    /// Two days, either of which may be left open. Sets a `List` of two `Text`, each
    /// `YYYY-MM-DD` or empty, which the `between` filter reads.
    DateRange,
    /// A boolean toggle. Sets a `Bool` cell, and needs no bounds — both values are legal.
    Checkbox,
    /// Free text entry. Sets a `Text` cell.
    Text {
        /// Shown by the client when the field is empty. Presentation only: it is never a
        /// value, and an empty field sets an empty string.
        placeholder: String,
    },
}

/// One control, bound to one source cell by name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Widget {
    /// The source cell this control sets. Also its identity on the wire.
    pub cell: String,
    /// What the client shows beside the control. Presentation only — the cell name is the
    /// identity, so a label can be changed without breaking a client's state.
    pub label: String,
    /// The value the bound source cell starts at. Compiled into the graph as the source's
    /// initial value, so it is also what the cell holds before any client connects.
    pub default: Value,
    /// Which control this is, and its bounds.
    #[serde(flatten)]
    pub kind: WidgetKind,
}

impl Widget {
    /// Whether a value is one this control could have produced.
    ///
    /// The server checks it before touching the session. A client is not trusted — it is a
    /// browser — and a slider that reports 10^9 because someone edited the DOM should be
    /// refused at the edge with a message, not fed into somebody's compute function.
    pub fn accepts(&self, value: &Value) -> Result<(), String> {
        match (&self.kind, value) {
            (WidgetKind::Slider { min, max, .. }, v) => {
                let n = v.as_float().ok_or_else(|| {
                    format!(
                        "`{}` is a slider; {} is not a number",
                        self.cell,
                        v.type_name()
                    )
                })?;
                if n < *min || n > *max {
                    return Err(format!(
                        "`{}` is {n}, outside its range {min}..={max}",
                        self.cell
                    ));
                }
                Ok(())
            }
            (WidgetKind::Number { min, max }, v) => {
                let n = v.as_float().ok_or_else(|| {
                    format!("`{}` takes a number, got {}", self.cell, v.type_name())
                })?;
                if min.is_some_and(|m| n < m) || max.is_some_and(|m| n > m) {
                    return Err(format!("`{}` is {n}, outside its bounds", self.cell));
                }
                Ok(())
            }
            (WidgetKind::Select { options, from }, Value::Text { v }) => {
                self.has_option(options, from.is_some(), v)
            }
            (WidgetKind::MultiSelect { options, from }, Value::List { v }) => {
                if v.len() > MAX_PICKS {
                    return Err(format!(
                        "`{}` has {} values picked, and it holds {MAX_PICKS}",
                        self.cell,
                        v.len()
                    ));
                }
                let mut seen = BTreeSet::new();
                for item in v {
                    let Value::Text { v: name } = item else {
                        return Err(format!(
                            "`{}` takes a list of text, and one of these is {}",
                            self.cell,
                            item.type_name()
                        ));
                    };
                    self.has_option(options, from.is_some(), name)?;
                    if !seen.insert(name) {
                        return Err(format!("`{}` has `{name}` picked twice", self.cell));
                    }
                }
                Ok(())
            }
            (WidgetKind::MultiSelect { .. }, v) => Err(format!(
                "`{}` takes a list of its options, got {}",
                self.cell,
                v.type_name()
            )),
            (WidgetKind::DateRange, v) => self.is_range(v),
            (WidgetKind::Select { .. }, v) => Err(format!(
                "`{}` is a selection; {} is not one of its options",
                self.cell,
                v.type_name()
            )),
            (WidgetKind::Checkbox, Value::Bool { .. }) => Ok(()),
            (WidgetKind::Checkbox, v) => Err(format!(
                "`{}` is a checkbox, got {}",
                self.cell,
                v.type_name()
            )),
            (WidgetKind::Text { .. }, Value::Text { .. }) => Ok(()),
            (WidgetKind::Text { .. }, v) => {
                Err(format!("`{}` takes text, got {}", self.cell, v.type_name()))
            }
        }
    }

    fn has_option(&self, options: &[String], read: bool, v: &str) -> Result<(), String> {
        if options.iter().any(|o| o == v) || (read && v.len() <= MAX_OPTION_BYTES) {
            Ok(())
        } else if read {
            Err(format!(
                "`{}` is {} bytes long, and a choice may be {MAX_OPTION_BYTES}",
                self.cell,
                v.len()
            ))
        } else {
            Err(format!("`{}` has no option `{v}`", self.cell))
        }
    }

    fn is_range(&self, value: &Value) -> Result<(), String> {
        let ends = match value {
            Value::List { v } => match v.as_slice() {
                [Value::Text { v: from }, Value::Text { v: to }] => Some((from, to)),
                _ => None,
            },
            _ => None,
        };
        let Some((from, to)) = ends else {
            return Err(format!(
                "`{}` takes two days, `[\"2026-01-01\", \"2026-01-31\"]`, either of which may be \
                 empty",
                self.cell
            ));
        };
        for end in [from, to] {
            if !end.is_empty() && !is_day(end) {
                return Err(format!(
                    "`{}`: `{end}` is not a day written YYYY-MM-DD",
                    self.cell
                ));
            }
        }
        if !from.is_empty() && !to.is_empty() && from > to {
            return Err(format!(
                "`{}` runs from {from} to {to}, which is backwards",
                self.cell
            ));
        }
        Ok(())
    }

    /// Where this control reads its choices, if it does.
    pub fn options_from(&self) -> Option<&OptionsFrom> {
        match &self.kind {
            WidgetKind::Select { from, .. } | WidgetKind::MultiSelect { from, .. } => from.as_ref(),
            _ => None,
        }
    }

    /// This control with other choices, for one that reads them. Any other is returned as it is.
    pub fn with_options(&self, choices: Vec<String>) -> Widget {
        let mut other = self.clone();
        if let WidgetKind::Select { options, from } | WidgetKind::MultiSelect { options, from } =
            &mut other.kind
        {
            if from.is_some() {
                *options = choices;
            }
        }
        other
    }

    /// This control as an embed whose holder is locked to their own rows is sent it: with only
    /// the choices the manifest wrote. The ones read from the data are read from *everybody's*
    /// rows, and a list of every customer is what the lock is there to keep.
    pub fn without_read_options(&self) -> Widget {
        match self.options_from() {
            Some(from) => self.with_options(from.written.clone()),
            None => self.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slider() -> Widget {
        Widget {
            cell: "t".into(),
            label: "Threshold".into(),
            default: Value::float(1.0),
            kind: WidgetKind::Slider {
                min: 0.0,
                max: 10.0,
                step: 1.0,
            },
        }
    }

    #[test]
    fn a_slider_refuses_a_value_outside_its_range() {
        assert!(slider().accepts(&Value::float(5.0)).is_ok());
        let err = slider().accepts(&Value::float(1e9)).unwrap_err();
        assert!(err.contains("outside its range"), "{err}");
    }

    #[test]
    fn a_slider_takes_a_whole_number_from_a_browser() {
        assert!(slider().accepts(&Value::int(5)).is_ok());
    }

    #[test]
    fn a_select_refuses_an_option_it_does_not_have() {
        let w = Widget {
            cell: "r".into(),
            label: "Region".into(),
            default: Value::text("all"),
            kind: WidgetKind::Select {
                options: vec!["all".into(), "north".into()],
                from: None,
            },
        };
        assert!(w.accepts(&Value::text("north")).is_ok());
        assert!(w.accepts(&Value::text("mars")).is_err());
    }

    fn list(v: &[&str]) -> Value {
        Value::List {
            v: v.iter().map(|t| Value::text(*t)).collect(),
        }
    }

    fn control(kind: WidgetKind) -> Widget {
        Widget {
            cell: "c".into(),
            label: "C".into(),
            default: list(&[]),
            kind,
        }
    }

    #[test]
    fn a_multi_select_takes_any_of_its_options_and_nothing_else() {
        let w = control(WidgetKind::MultiSelect {
            options: vec!["north".into(), "south".into()],
            from: None,
        });
        for good in [&[][..], &["south"], &["south", "north"]] {
            w.accepts(&list(good)).unwrap();
        }
        let why = |v: Value| w.accepts(&v).unwrap_err();
        assert!(why(list(&["north", "mars"])).contains("no option `mars`"));
        assert!(why(list(&["north", "north"])).contains("twice"));
        assert!(why(Value::text("north")).contains("takes a list"));
        assert!(why(Value::List {
            v: vec![Value::int(1)]
        })
        .contains("one of these is int"));
    }

    #[test]
    fn a_full_multi_select_still_fits_the_state_a_page_carries() {
        // The reason for the cap, held to: fifty ordinary names must survive a reconnect.
        let w = control(WidgetKind::MultiSelect {
            options: Vec::new(),
            from: Some(OptionsFrom {
                source: "s".into(),
                column: "c".into(),
                written: Vec::new(),
            }),
        });
        let names: Vec<String> = (0..=MAX_PICKS)
            .map(|i| format!("a customer called {i:04}"))
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let full = list(&names[..MAX_PICKS]);
        w.accepts(&full).unwrap();
        let state = crate::resume::encode(&[("customers".to_string(), full)].into());
        assert!(
            state.len() < crate::resume::MAX_ENCODED_BYTES,
            "{}",
            state.len()
        );
        assert!(w
            .accepts(&list(&names))
            .unwrap_err()
            .contains("it holds 50"));
    }

    #[test]
    fn a_date_range_takes_days_in_order_with_either_end_open() {
        let w = control(WidgetKind::DateRange);
        for good in [
            ["", ""],
            ["2026-01-01", ""],
            ["", "2026-01-31"],
            ["2026-01-31", "2026-01-31"],
        ] {
            w.accepts(&list(&good)).unwrap();
        }
        let why = |v: Value| w.accepts(&v).unwrap_err();
        assert!(why(list(&["2026-02-01", "2026-01-31"])).contains("backwards"));
        assert!(why(list(&["2026-02-30", ""])).contains("not a day"));
        assert!(why(list(&["2026-02-01"])).contains("takes two days"));
        assert!(why(Value::text("2026-02-01")).contains("takes two days"));
    }

    #[test]
    fn choices_read_from_a_column_are_its_values_once_behind_the_written_ones() {
        use dagpane_core::value::{Column, Table};
        let from = |column: &str| OptionsFrom {
            source: "sales".into(),
            column: column.into(),
            written: vec!["all".into(), "south".into()],
        };
        let rows = |v: Vec<Option<String>>| {
            let n = v.len();
            Table::new(vec![
                Column::text("r", v),
                Column::int("n", vec![Some(1); n]),
            ])
            .unwrap()
        };
        let some = |v: &[&str]| rows(v.iter().map(|t| Some(t.to_string())).collect());
        let table = rows(vec![
            Some("west".into()),
            None,
            Some("east".into()),
            Some("south".into()),
            Some("west".into()),
        ]);
        assert_eq!(
            from("r").over(&table).unwrap(),
            ["all", "south", "east", "west"]
        );
        assert!(from("x").over(&table).unwrap_err().contains("`r`, `n`"));
        assert!(from("n").over(&table).unwrap_err().contains("is int"));
        let many: Vec<String> = (0..MAX_OPTIONS).map(|i| i.to_string()).collect();
        let fits: Vec<&str> = many[..MAX_OPTIONS - 2].iter().map(String::as_str).collect();
        assert_eq!(from("r").over(&some(&fits)).unwrap().len(), MAX_OPTIONS);
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(from("r")
            .over(&some(&many))
            .unwrap_err()
            .contains("more than 1000"));
        let long = "x".repeat(MAX_OPTION_BYTES + 1);
        assert!(from("r")
            .over(&some(&[&long]))
            .unwrap_err()
            .contains("257 bytes"));
    }

    #[test]
    fn where_choices_come_from_is_never_sent() {
        let w = control(WidgetKind::Select {
            options: vec!["north".into()],
            from: Some(OptionsFrom {
                source: "secret_source".into(),
                column: "customer".into(),
                written: Vec::new(),
            }),
        });
        let sent = serde_json::to_string(&w).unwrap();
        assert!(
            !sent.contains("secret_source") && !sent.contains("customer"),
            "{sent}"
        );
        assert!(sent.contains("\"read\":true"), "{sent}");
        assert!(w.accepts(&Value::text("not one today")).is_ok());
        assert!(w
            .accepts(&Value::text("x".repeat(MAX_OPTION_BYTES + 1)))
            .is_err());
        assert_eq!(
            w.without_read_options().kind,
            WidgetKind::Select {
                options: Vec::new(),
                from: w.options_from().cloned()
            }
        );
    }
}
