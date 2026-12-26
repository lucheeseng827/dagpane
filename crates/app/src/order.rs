//! `order_by` on a source: its rows sorted at load, before anything weighs them.
//!
//! A source's digest is taken over its rows in the order they arrive, so the same rows exported
//! in another order are, to the engine, other data: every cell reruns, and any float summed
//! over them can come out different in its last bits and repaint its pane. `order_by` takes
//! the order out of the producer's hands. Every read of the source — the compile and each
//! refresh — is sorted by the named columns before it is held to anything, so two files with
//! the same rows in any order hand the app the same frame.
//!
//! Opt-in, because it is a sort on every read. Stable, so rows the key does not separate keep
//! the order they arrived in — which is the very thing `order_by` is there to remove, and why
//! [`ties`] exists: `dagpane check` says when the key is not unique.

use std::cmp::Ordering;
use std::sync::Arc;

use dagpane_core::frame::Frame;
use dagpane_core::ColumnType;

/// `rows` sorted by the columns in `by`, ascending, each null after every value, rows the key
/// does not separate in the order they arrived.
///
/// A frame already in that order is returned as it is, without a copy of its rows, so a producer
/// that already sorts pays for one pass over the key (and, for a float key, a copy of that one
/// column) and nothing else.
///
/// # Errors
///
/// A column in `by` the frame does not have, named, with the columns it does.
pub fn sorted(rows: Arc<dyn Frame>, by: &[String]) -> Result<Arc<dyn Frame>, String> {
    if by.is_empty() {
        return Ok(rows);
    }
    let key = columns(rows.as_ref(), by)?;
    let n = rows.rows();
    let in_order = (1..n).all(|r| compare(rows.as_ref(), &key, r - 1, r) != Ordering::Greater);
    if in_order {
        return Ok(rows);
    }
    let mut order: Vec<usize> = (0..n).collect();
    // `sort_by` is stable: rows the key calls equal keep the order they arrived in.
    order.sort_by(|&a, &b| compare(rows.as_ref(), &key, a, b));
    Ok(rows.take_rows(&order))
}

/// How many rows share their `by` key with another row: the rows whose relative order is still
/// the producer's. Zero when the key is unique.
///
/// # Errors
///
/// As [`sorted`].
pub fn ties(rows: &dyn Frame, by: &[String]) -> Result<usize, String> {
    if by.is_empty() {
        return Ok(0);
    }
    let key = columns(rows, by)?;
    let mut order: Vec<usize> = (0..rows.rows()).collect();
    order.sort_by(|&a, &b| compare(rows, &key, a, b));
    let mut tied = 0;
    let mut run = 1;
    for pair in order.windows(2) {
        if compare(rows, &key, pair[0], pair[1]) == Ordering::Equal {
            run += 1;
        } else {
            if run > 1 {
                tied += run;
            }
            run = 1;
        }
    }
    if run > 1 {
        tied += run;
    }
    Ok(tied)
}

/// One column of the key: where it is, and, for a float column, its values taken out once —
/// a sort compares `n log n` times, and building a [`dagpane_core::Value`] for each side of each
/// comparison is the cost a large source would notice.
type KeyColumn = (usize, Option<Vec<f64>>);

/// The key's columns, or the column that is not there.
fn columns(rows: &dyn Frame, by: &[String]) -> Result<Vec<KeyColumn>, String> {
    let schema = rows.schema();
    by.iter()
        .map(|name| {
            let col = rows.column_index(name).ok_or_else(|| {
                let have: Vec<&str> = schema.iter().map(|(n, _)| n.as_str()).collect();
                format!(
                    "order_by names `{name}`, which its rows do not have; they have: {}",
                    have.join(", ")
                )
            })?;
            let floats = (schema[col].1 == ColumnType::Float).then(|| {
                (0..rows.rows())
                    .map(|row| match rows.value_at(row, col).as_float() {
                        Some(v) if !v.is_nan() => v,
                        // One NaN, and a positive one. `total_cmp` puts a negative one before
                        // every number, and the sign of a computed NaN is the machine's: `0.0 /
                        // 0.0` has it set on x86-64 and clear on arm64.
                        _ => f64::NAN.copysign(1.0),
                    })
                    .collect()
            });
            Ok((col, floats))
        })
        .collect()
}

/// Two rows by the key: column by column, a null after every value and equal to another null.
///
/// A total order, which a sort needs and a float's own ordering is not: NaN compares with
/// nothing, so a key holding one could order the same rows two ways — or make the sort panic.
/// Floats are compared with [`f64::total_cmp`], which puts the one NaN that [`columns`] leaves after
/// every number.
fn compare(rows: &dyn Frame, key: &[KeyColumn], a: usize, b: usize) -> Ordering {
    for (col, floats) in key {
        let col = *col;
        let ord = match (rows.is_null(a, col), rows.is_null(b, col)) {
            (true, true) => Ordering::Equal,
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => match floats {
                Some(v) => v[a].total_cmp(&v[b]),
                None => rows.compare_in_column(col, a, b),
            },
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}

#[cfg(test)]
mod tests {
    use super::*;
    use dagpane_core::{Column, Digestible, Table, Value};

    fn frame(ids: &[Option<i64>], names: &[&str]) -> Arc<dyn Frame> {
        Arc::new(
            Table::new(vec![
                Column::int("id", ids.to_vec()),
                Column::text(
                    "name",
                    names.iter().map(|n| Some((*n).to_string())).collect(),
                ),
            ])
            .unwrap(),
        )
    }

    fn names(rows: &dyn Frame) -> Vec<String> {
        (0..rows.rows())
            .map(|r| match rows.value_at(r, 1) {
                Value::Text { v } => v,
                other => panic!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn the_same_rows_in_any_order_digest_alike_once_sorted() {
        let by = vec!["id".to_string()];
        let one = sorted(frame(&[Some(1), Some(2), Some(3)], &["a", "b", "c"]), &by).unwrap();
        let two = sorted(frame(&[Some(3), Some(1), Some(2)], &["c", "a", "b"]), &by).unwrap();
        assert_eq!(names(one.as_ref()), ["a", "b", "c"]);
        assert_eq!(Value::frame(one).digest(), Value::frame(two).digest());
    }

    #[test]
    fn nulls_go_last_and_ties_keep_the_order_they_came_in() {
        let by = vec!["id".to_string()];
        let rows = frame(&[None, Some(2), Some(1), Some(2)], &["n", "x", "a", "y"]);
        let rows = sorted(rows, &by).unwrap();
        assert_eq!(names(rows.as_ref()), ["a", "x", "y", "n"]);
    }

    #[test]
    fn a_second_column_separates_what_the_first_does_not() {
        let by = vec!["id".to_string(), "name".to_string()];
        let rows = frame(&[Some(2), Some(1), Some(2)], &["y", "a", "x"]);
        assert_eq!(names(sorted(rows, &by).unwrap().as_ref()), ["a", "x", "y"]);
    }

    #[test]
    fn rows_already_in_order_are_not_copied() {
        let rows = frame(&[Some(1), Some(2)], &["a", "b"]);
        let out = sorted(Arc::clone(&rows), &["id".to_string()]).unwrap();
        assert!(Arc::ptr_eq(&rows, &out));
    }

    #[test]
    fn ties_counts_every_row_whose_key_another_row_shares() {
        let by = vec!["id".to_string()];
        let rows = frame(&[Some(1), Some(2), Some(2), None, None, Some(3)], &["a"; 6]);
        assert_eq!(ties(rows.as_ref(), &by).unwrap(), 4);
        let unique = frame(&[Some(1), Some(2)], &["a", "b"]);
        assert_eq!(ties(unique.as_ref(), &by).unwrap(), 0);
    }

    #[test]
    fn a_key_column_that_is_not_there_is_named() {
        let err = sorted(frame(&[Some(1)], &["a"]), &["nope".to_string()]).unwrap_err();
        assert!(err.contains("`nope`") && err.contains("id, name"), "{err}");
    }

    /// A NaN in a float key is ordered, after every number: the same rows in any order still
    /// sort to one frame, and the sort cannot be handed a comparison that is not an order.
    #[test]
    fn a_float_key_holding_nan_still_sorts_one_way() {
        let rows = |keys: &[f64], names: &[&str]| -> Arc<dyn Frame> {
            Arc::new(
                Table::new(vec![
                    Column::float("score", keys.iter().map(|k| Some(*k)).collect()),
                    Column::text("name", names.iter().map(|n| Some(n.to_string())).collect()),
                ])
                .unwrap(),
            )
        };
        let by = vec!["score".to_string()];
        let nan = f64::NAN;
        let one = sorted(
            rows(&[2.0, nan, 1.0, nan, 0.5], &["c", "n", "b", "m", "a"]),
            &by,
        );
        let two = sorted(
            rows(&[nan, 0.5, nan, 1.0, 2.0], &["n", "a", "m", "b", "c"]),
            &by,
        );
        let (one, two) = (one.unwrap(), two.unwrap());
        assert_eq!(&names(one.as_ref())[..3], ["a", "b", "c"]);
        // The two NaNs tie, so they keep the order each file gave them; everything else is
        // in one order whatever order it came in.
        assert_eq!(names(two.as_ref())[..3], names(one.as_ref())[..3]);
        assert_eq!(ties(one.as_ref(), &by).unwrap(), 2);

        // Nor does it matter what sign a NaN has, which is the machine's that computed it. A
        // digest does not see one either, so two reads that differ in it are the same rows.
        let signed = rows(&[-nan, 0.5, nan, 1.0, 2.0], &["n", "a", "m", "b", "c"]);
        let signed = sorted(signed, &by).unwrap();
        assert_eq!(names(signed.as_ref()), names(two.as_ref()));
        assert_eq!(ties(signed.as_ref(), &by).unwrap(), 2);
    }
}
