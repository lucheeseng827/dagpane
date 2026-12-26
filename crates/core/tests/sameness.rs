//! One answer, whatever computes it.
//!
//! Two servers of one app may be of two architectures: rows are published by a process on one and
//! compared by digest on the other, and a viewer whose connection moves is answered by the second
//! from then on. A page may compute in wasm32 what a server computes natively. So nothing here is
//! compared with a value this same process computed: each expectation is written down, and the same
//! file runs on every architecture CI has.
//!
//! What differs between machines and must not reach an answer: the sign of a computed NaN, which of
//! two zeros `f64::min` returns, whether a product and a sum are rounded once or twice, the width of
//! a `usize`, and the order of a `HashMap`, which is another in every process.

use std::hint::black_box;
use std::sync::Arc;

use dagpane_core::expr::Expr;
use dagpane_core::frame::{frame_digest, Frame};
use dagpane_core::transform::{derive, group_by, join, sort, Agg, AggSpec, GroupBy, How, Join};
use dagpane_core::{Column, Digestible, Table, Value};

/// NaN as this machine computes it: its sign bit is set on x86-64 and clear on arm64. `black_box`
/// keeps the compiler from working it out instead.
fn computed_nan() -> f64 {
    black_box(0.0) / black_box(0.0)
}

/// Floats that are easy to get wrong, one to a row.
fn awkward() -> Vec<Option<f64>> {
    vec![
        Some(black_box(0.1) + black_box(0.2)),
        Some(-0.0),
        Some(computed_nan()),
        Some(f64::INFINITY),
        Some(f64::NEG_INFINITY),
        Some(5e-324),
        Some(f64::MAX),
        Some(black_box(1.0) / black_box(3.0)),
        Some(1e-7),
        None,
    ]
}

/// The digests are those of a second implementation, forty lines of Python written from the
/// documentation of `digest.rs` and `digest_frame`.
#[test]
fn a_digest_is_the_one_written_down_whatever_computed_it() {
    for (value, digest) in [
        (black_box(0.1) + 0.2, "ba0d696d9e03b972154cd43bede5491f"),
        (-0.0, "502c9d9abf03ba89723d717aedeaa67a"),
        (0.0, "502c9d9abf03ba89723d717aedeaa67a"),
        (computed_nan(), "135db48f0f03bac42f3416dba4db194d"),
        (-computed_nan(), "135db48f0f03bac42f3416dba4db194d"),
        (f64::INFINITY, "6182d5a91703bac40d09cb982bacacb5"),
        (f64::NEG_INFINITY, "698fc29e1703b81f2716a2c743e52935"),
        (5e-324, "502c9d9ac003ba89723d717aedeaa7b5"),
        (f64::MAX, "c65c6aaf2b03bac3ce0cbaf150be1b22"),
        (black_box(1.0) / 3.0, "1740a9024b03b9720cad7364786e7088"),
        (1e-7, "16d46d4d9b03b96c419cf1c41b2427d6"),
    ] {
        assert_eq!(Value::float(value).digest().to_hex(), digest, "{value:?}");
    }

    let text = |t: &str| Some(t.to_string());
    let frame = Table::new(vec![
        Column::int(
            "id",
            [i64::MIN, -1, 0, (1 << 53) + 1, i64::MAX, 1, 2, 3, 4]
                .into_iter()
                .map(Some)
                .chain([None])
                .collect(),
        ),
        Column::float("amount", awkward()),
        Column::text(
            "note",
            vec![
                text(""),
                text("\u{e9}"),
                text("e\u{301}"),
                text("\u{1f980}"),
                text("\0"),
                None,
                text("007"),
                text("NaN"),
                text("-0"),
                text("\u{202e}"),
            ],
        ),
        Column::bool(
            "ok",
            [Some(true), Some(false), None]
                .into_iter()
                .cycle()
                .take(10)
                .collect(),
        ),
    ])
    .unwrap();
    assert_eq!(
        frame_digest(&frame).to_hex(),
        "d35901c72c9b70862f3c198f6a3929ae"
    );
}

/// `x * 1.1 + 0.3` is the one to watch: a compiler that fused it into one instruction, which arm64
/// has and the x86-64 this is built for does not, would round once where the other rounds twice, and
/// two of these eight rows would differ in their last bit.
#[test]
fn arithmetic_rounds_the_same_everywhere() {
    let xs = [0.1, 0.7, 1.1, -2.5, 1e16, 3.3, -0.5, 123456.789];
    let mut rows: Arc<dyn Frame> =
        Arc::new(Table::new(vec![Column::float("x", xs.map(Some).to_vec())]).unwrap());
    for (name, expr) in [
        ("line", "x * 1.1 + 0.3"),
        ("third", "x / 3"),
        ("rest", "x % 0.7"),
        ("round", "round(x)"),
    ] {
        rows = derive(&rows, name, &Expr::parse(expr).unwrap(), &[]).unwrap();
    }
    let bits = |name: &str| -> Vec<u64> {
        let col = rows.column_index(name).unwrap();
        (0..rows.rows())
            .map(|r| rows.value_at(r, col).as_float().unwrap().to_bits())
            .collect()
    };
    assert_eq!(
        bits("line"),
        [
            0x3fda_3d70_a3d7_0a3e,
            0x3ff1_1eb8_51eb_851f,
            0x3ff8_28f5_c28f_5c2a,
            0xc003_9999_9999_999a,
            0x4343_8a38_8a43_c000,
            0x400f_70a3_d70a_3d70,
            0xbfd0_0000_0000_0001,
            0x4100_93d6_24a8_c155,
        ]
    );
    assert_eq!(
        frame_digest(&*rows).to_hex(),
        "5ff9b442ffca991c3a0ea33e587ad565"
    );

    let total = |agg| aggregate(&[0.1; 1000], agg);
    assert_eq!(format!("{}", total(Agg::Sum)), "99.9999999999986");
    assert_eq!(format!("{}", total(Agg::Mean)), "0.09999999999999859");
}

/// One column, aggregated whole.
fn aggregate(values: &[f64], agg: Agg) -> f64 {
    let column = Column::float("x", values.iter().copied().map(Some).collect());
    let out = group_by(
        &Table::new(vec![column]).unwrap(),
        &GroupBy {
            by: vec![],
            aggs: vec![AggSpec {
                column: "x".into(),
                agg,
                as_name: "y".into(),
            }],
        },
    )
    .unwrap();
    out.value_at(0, 0).as_float().unwrap()
}

/// `f64::max(0.0, -0.0)` is `-0.0` on x86-64 and `0.0` on arm64. A digest calls them equal, so no
/// comparison would ever have shown it; the wire and `1 / x` do.
#[test]
fn of_two_zeros_an_aggregate_keeps_the_first() {
    let bits = |values: &[f64], agg| aggregate(values, agg).to_bits();
    for agg in [Agg::Min, Agg::Max] {
        assert_eq!(bits(&[0.0, -0.0], agg), 0.0f64.to_bits(), "{agg}");
        assert_eq!(bits(&[-0.0, 0.0], agg), (-0.0f64).to_bits(), "{agg}");
        // And a NaN among numbers is passed over wherever it is, whatever its sign.
        for nan in [computed_nan(), -computed_nan()] {
            for values in [[nan, 1.0, 1.0], [1.0, nan, 1.0], [1.0, 1.0, nan]] {
                assert_eq!(aggregate(&values, agg), 1.0, "{agg} of {values:?}");
            }
        }
    }
}

/// A cell that fails is compared by what it says. One that named another key each time it ran would
/// be a change on every pass, and two replicas would tell one viewer two things.
#[test]
fn a_join_refused_for_its_keys_names_the_same_one_every_time() {
    let keys = |of: &[&str]| -> Table {
        let keys = of.iter().map(|k| Some(k.to_string())).collect();
        Table::new(vec![Column::text("key", keys)]).unwrap()
    };
    let right = keys(&["z", "m", "a", "m", "q", "a", "z", "q"]);
    let spec = Join {
        left_on: vec!["key".into()],
        right_on: vec!["key".into()],
        how: How::Inner,
        suffix: String::new(),
        multiple: false,
    };
    for _ in 0..50 {
        let refused = join(&keys(&["a"]), &right, &spec).unwrap_err().to_string();
        assert!(refused.contains("2 rows for one key (`z`)"), "{refused}");
    }
}

/// A file may hold a NaN in a column of numbers, and a table sorted by that column has one order:
/// not the panic a sort answers a comparison that is no order with, and not one that turns on the
/// NaN's sign, which is the machine's.
#[test]
fn a_nan_sorts_after_every_number_whatever_its_sign() {
    let nan = computed_nan();
    let xs: Vec<Option<f64>> = (0..200u32)
        .map(|row| match row % 7 {
            2 => Some(nan),
            4 => Some(-nan),
            6 => None,
            _ => Some(f64::from(row * 37 % 50) - 20.0),
        })
        .collect();
    let table = Table::new(vec![
        Column::int("row", (0..200).map(Some).collect()),
        Column::float("x", xs.clone()),
    ])
    .unwrap();
    // The place each kind has, then the number, then the row it was: written out as three sorts of
    // whole numbers, so that nothing here depends on how a float compares.
    for descending in [false, true] {
        let mut wanted: Vec<(i64, i64, i64)> = (0i64..)
            .zip(&xs)
            .map(|(row, x)| match x {
                Some(x) if x.is_nan() => (if descending { 0 } else { 2 }, 0, row),
                Some(x) if descending => (1, -(*x as i64), row),
                Some(x) => (1, *x as i64, row),
                None => (3, 0, row),
            })
            .collect();
        wanted.sort_unstable();
        let sorted = sort(&table, "x", descending).unwrap();
        let rows: Vec<Value> = (0..sorted.rows()).map(|r| sorted.value_at(r, 0)).collect();
        let wanted: Vec<Value> = wanted.iter().map(|(_, _, row)| Value::int(*row)).collect();
        assert_eq!(rows, wanted, "descending: {descending}");
    }
}
