//! What a text source's columns turn out to be, decided over every row before one is kept.
//!
//! CSV and JSON are both read twice. The first pass folds every value into a [`ColumnProbe`] and
//! keeps none of them; what each column is, how many rows there are and how much text they hold
//! is a [`Planned`] column, and the second pass parses straight into a builder begun with those.
//! Several texts — the objects under a bucket's prefix — are folded into the same probes, which
//! is all it takes for a column to be decided over all of them.

use std::collections::BTreeSet;

use dagpane_core::frame::{ColumnHint, FrameBuilder, Layout};
use dagpane_core::ColumnType;

/// Above this many distinct values a column is never dictionary-encoded, so counting further
/// buys nothing and the set is dropped. Matches the backend's own ceiling.
pub(crate) const DISTINCT_CAP: usize = 4096;

/// Which types a value could be read as. Everything can be text.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Reads {
    pub(crate) int: bool,
    pub(crate) float: bool,
    pub(crate) boolean: bool,
}

impl Reads {
    pub(crate) const INT: Reads = Reads {
        int: true,
        float: true,
        boolean: false,
    };
    pub(crate) const FLOAT: Reads = Reads {
        int: false,
        float: true,
        boolean: false,
    };
    pub(crate) const BOOL: Reads = Reads {
        int: false,
        float: false,
        boolean: true,
    };
    pub(crate) const TEXT: Reads = Reads {
        int: false,
        float: false,
        boolean: false,
    };
}

/// What a column could still be, after everything seen so far.
///
/// Each flag starts true and only ever falls, so the fold is order-independent and one row
/// can never resurrect a possibility an earlier row ruled out.
#[derive(Clone, Debug)]
pub(crate) struct ColumnProbe {
    /// Any non-null value at all. A column of nothing but nulls is text, the choice that loses
    /// the least.
    filled: bool,
    could: Reads,
    /// Distinct non-null values, abandoned once there are more than a backend could use.
    ///
    /// Counted here because this pass already visits every value, and a streaming builder
    /// has to choose a physical layout before it sees any. Carrying the count forward is
    /// cheaper than the alternatives: guessing wrong makes a wide column larger, and
    /// counting later means buffering the file again.
    distinct: Option<BTreeSet<String>>,
    /// Bytes of the values as text, and of the distinct ones.
    bytes: u64,
    distinct_bytes: u64,
}

impl ColumnProbe {
    pub(crate) fn new() -> ColumnProbe {
        ColumnProbe {
            filled: false,
            could: Reads {
                int: true,
                float: true,
                boolean: true,
            },
            distinct: Some(BTreeSet::new()),
            bytes: 0,
            distinct_bytes: 0,
        }
    }

    /// What no value so far has ruled out.
    pub(crate) fn could(&self) -> Reads {
        self.could
    }

    /// One value that is not null, as the text it was written as.
    pub(crate) fn see(&mut self, value: &str, reads: Reads) {
        self.filled = true;
        self.could.int &= reads.int;
        self.could.float &= reads.float;
        self.could.boolean &= reads.boolean;
        self.bytes = self.bytes.saturating_add(value.len() as u64);

        // Bounded: past the cap no backend would encode the column anyway, so the set is
        // dropped rather than grown into a second copy of it.
        if let Some(seen) = &mut self.distinct {
            if seen.len() > DISTINCT_CAP {
                self.distinct = None;
            } else if !seen.contains(value) {
                seen.insert(value.to_string());
                self.distinct_bytes += value.len() as u64;
            }
        }
    }

    /// Int, then float, then bool, then text. Order matters — `1` could be both an integer and
    /// a float, and the column is an integer.
    fn decide(&self) -> ColumnType {
        if !self.filled {
            ColumnType::Text
        } else if self.could.int {
            ColumnType::Int
        } else if self.could.float {
            ColumnType::Float
        } else if self.could.boolean {
            ColumnType::Bool
        } else {
            ColumnType::Text
        }
    }

    /// The column this is, under `name`: what its values decide, or text when a manifest said so.
    pub(crate) fn planned(&self, name: String, as_text: bool) -> Planned {
        Planned {
            name,
            ty: if as_text {
                ColumnType::Text
            } else {
                self.decide()
            },
            distinct: self.distinct.as_ref().map(BTreeSet::len),
            bytes: self.bytes,
            distinct_bytes: self.distinct_bytes,
        }
    }
}

/// A column as the second pass fills it.
#[derive(Clone, Debug)]
pub(crate) struct Planned {
    pub(crate) name: String,
    pub(crate) ty: ColumnType,
    distinct: Option<usize>,
    bytes: u64,
    distinct_bytes: u64,
}

impl Planned {
    /// A column of a source that holds no rows, as its manifest declares it.
    pub(crate) fn empty(name: String, ty: ColumnType) -> Planned {
        Planned {
            name,
            ty,
            distinct: None,
            bytes: 0,
            distinct_bytes: 0,
        }
    }

    /// A column whose values each stand for many rows: `runs` is every value that is not null and
    /// how many rows have it.
    #[cfg_attr(not(feature = "bucket"), allow(dead_code))]
    pub(crate) fn repeated<'v>(
        name: String,
        ty: ColumnType,
        runs: impl Iterator<Item = (&'v str, u64)>,
    ) -> Planned {
        let mut distinct = BTreeSet::new();
        let (mut bytes, mut distinct_bytes) = (0u64, 0u64);
        for (value, rows) in runs.filter(|(_, rows)| *rows > 0) {
            bytes = bytes.saturating_add(rows.saturating_mul(value.len() as u64));
            if distinct.insert(value) {
                distinct_bytes += value.len() as u64;
            }
        }
        Planned {
            name,
            ty,
            distinct: Some(distinct.len()),
            bytes,
            distinct_bytes,
        }
    }

    /// Whether a columnar backend keeps this column's text once a distinct value: its own rule,
    /// which a test holds this to.
    fn is_dictionary(&self, rows: u64) -> bool {
        self.distinct
            .is_some_and(|d| d <= DISTINCT_CAP && (d as u64).saturating_mul(2) <= rows)
    }

    /// The bytes of text this column holds, beside a slot a row.
    fn text(&self, rows: u64, layout: Layout) -> u64 {
        if self.ty != ColumnType::Text {
            0
        } else if layout == Layout::Columnar && self.is_dictionary(rows) {
            self.distinct_bytes
        } else {
            self.bytes
        }
    }
}

/// What `rows` rows of these columns hold in memory under `layout`: a slot a cell, null or not,
/// and the text. A few keys on many rows of otherwise different ones make a table far larger
/// than the text it came from, so this is asked before anything is allocated.
pub(crate) fn held(columns: &[Planned], rows: u64, layout: Layout) -> u64 {
    let (number, boolean, text) = match layout {
        Layout::Columnar => (8, 1, 4),
        Layout::PerCell {
            number,
            boolean,
            text,
        } => (number as u64, boolean as u64, text as u64),
    };
    columns
        .iter()
        .map(|c| {
            let slot = match c.ty {
                ColumnType::Int | ColumnType::Float => number,
                ColumnType::Bool => boolean,
                ColumnType::Text => text,
            };
            rows.saturating_mul(slot)
                .saturating_add(c.text(rows, layout))
        })
        .fold(0, u64::saturating_add)
}

/// Begin every column. `sized` tells the backend how much text each will receive; without it
/// the backend makes its own guess, as it always has for a plain CSV.
pub(crate) fn begin(columns: &[Planned], rows: u64, sized: bool, builder: &mut dyn FrameBuilder) {
    let layout = builder.layout();
    for column in columns {
        builder.begin_column(
            &column.name,
            column.ty,
            ColumnHint {
                rows: usize::try_from(rows).ok(),
                // Only meaningful for text; harmless elsewhere, since a backend only consults
                // it when choosing a text layout.
                distinct: column.distinct,
                bytes: sized
                    .then(|| usize::try_from(column.text(rows, layout)).ok())
                    .flatten(),
            },
        );
    }
}

/// A null in column `col`, which is a `ty`.
pub(crate) fn push_null(builder: &mut dyn FrameBuilder, col: usize, ty: ColumnType) {
    match ty {
        ColumnType::Int => builder.push_int(col, None),
        ColumnType::Float => builder.push_float(col, None),
        ColumnType::Bool => builder.push_bool(col, None),
        ColumnType::Text => builder.push_text(col, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dagpane_frame_arrow::ArrowFrameBuilder;

    /// What is counted before a load is what the Arrow backend then holds, plus the padding of
    /// its buffers: the dictionary rule here is the backend's.
    #[test]
    fn what_is_counted_is_what_the_backend_holds() {
        let rows = 10_000u64;
        // Few distinct values, then exactly half, then one over half, then all distinct.
        for distinct in [3u64, 4_096, 4_097, 10_000] {
            let mut probe = ColumnProbe::new();
            let value = |i: u64| format!("value-{:020}", i % distinct);
            for i in 0..rows {
                probe.see(&value(i), Reads::TEXT);
            }
            let columns = [probe.planned("c".to_string(), false)];
            let mut builder: Box<dyn FrameBuilder> = Box::new(ArrowFrameBuilder::new());
            let counted = held(&columns, rows, builder.layout());
            begin(&columns, rows, true, &mut *builder);
            for i in 0..rows {
                builder.push_text(0, Some(&value(i)));
            }
            let holds = builder.finish().memory_size() as u64;
            assert!(
                holds >= counted && holds < counted + counted / 5 + 4_096,
                "{distinct} distinct: counted {counted}, held {holds}"
            );
        }
    }
}
