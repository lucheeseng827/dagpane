//! `partitions = ["dt", "region"]` in a manifest: the `key=value` directories of a bucket prefix
//! as columns a cell can name. What each is made of is tested beside the reader, in the connect
//! crate; this is what the manifest adds — that declarations, `columns`, `order_by` and `changes`
//! know a partition from a column of a file, that a refresh brings the next day's, and what is
//! refused before anything is read.

#![cfg(feature = "bucket")]

#[path = "../../connect/tests/support/fake_s3.rs"]
mod fake_s3;

use dagpane_app::refresh::{refresh, RefreshOutcome};
use dagpane_app::{manifest, App};
use dagpane_core::{Session, Value};
use fake_s3::FakeS3;

/// A manifest of one source, `orders`, that reads `s3://lake/o/` with these keys in its
/// `[source.bucket]`, and these lines in its `[[source]]`.
fn orders(s3: Option<&FakeS3>, bucket: &str, lines: &str) -> String {
    let endpoint = s3.map_or("http://127.0.0.1:1".to_string(), FakeS3::endpoint);
    format!(
        "[app]\ntitle = \"Orders\"\n\n[[source]]\nname = \"orders\"\n{lines}\n\
         [source.bucket]\nuri = \"s3://lake/o/\"\nendpoint = \"{endpoint}\"\n{bucket}\n"
    )
}

fn declared(columns: &[(&str, &str)]) -> String {
    let column = |(name, ty): &(&str, &str)| {
        format!("\n[[source.column]]\nname = \"{name}\"\ntype = \"{ty}\"\n")
    };
    columns.iter().map(column).collect()
}

fn compiled(text: &str) -> Result<App, String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.toml");
    std::fs::write(&path, text).unwrap();
    dagpane_app::load(&path).map_err(|e| e.to_string())
}

/// The rows a table holds, a line each.
fn lines(value: &Value) -> Vec<String> {
    let frame = value.as_frame().expect("a table");
    let cell = |value: Value| match value {
        Value::Null => "-".to_string(),
        Value::Text { v } => v,
        Value::Int { v } => v.to_string(),
        Value::Float { v } => v.to_string(),
        other => format!("{other:?}"),
    };
    (0..frame.rows())
        .map(|r| {
            let row = frame.row(r).into_iter().map(cell);
            row.collect::<Vec<_>>().join("|")
        })
        .collect()
}

/// The rows the source has once the app is compiled.
fn rows(text: &str) -> Vec<String> {
    let app = compiled(text).unwrap_or_else(|e| panic!("{e}\n{text}"));
    let id = app.graph.id("orders").unwrap();
    lines(app.graph.initial(id).and_then(|v| v.value()).unwrap())
}

/// Read every source again, and what a refresh of `cell` said when it failed.
fn refreshed(app: &App, session: &mut Session) -> Vec<String> {
    let held = app
        .sources
        .iter()
        .map(|b| (b.cell.clone(), b.loaded_version))
        .collect();
    let result = refresh(
        app,
        session,
        &held,
        RefreshOutcome::IfChanged,
        manifest::source_builder,
    );
    result.failed().map(|s| format!("{s:?}")).collect()
}

const BY_DAY: &str = "
[[cell]]
name = \"by_day\"
from = \"orders\"
[[cell.step]]
filter = { column = \"region\", op = \"eq\", value = \"eu\" }
[[cell.step]]
group_by = { by = [\"dt\"], agg = [{ column = \"amount\", agg = \"sum\", as = \"total\" }] }

[[pane]]
cell = \"by_day\"
table = {}
";

#[test]
fn a_cell_groups_by_the_day_a_file_is_under_and_a_refresh_brings_the_next() {
    let s3 = FakeS3::start();
    s3.put("o/dt=2026-12-20/region=eu/p.csv", "amount\n1\n2\n");
    s3.put("o/dt=2026-12-21/region=eu/p.csv", "amount\n5\n");
    s3.put("o/dt=2026-12-21/region=us/p.csv", "amount\n100\n");
    let bucket = "select = \"all\"\npartitions = [\"dt\", \"region\"]\n";
    let app = compiled(&(orders(Some(&s3), bucket, "") + BY_DAY)).unwrap();
    let mut session = Session::new(app.graph.clone());
    session.refresh();
    let by_day = |session: &Session| lines(session.get("by_day").unwrap().value().unwrap());
    assert_eq!(by_day(&session), ["2026-12-20|3", "2026-12-21|5"]);

    s3.put(
        "o/_temporary/0/dt=2026-12-22/region=eu/p.csv",
        "amount\n9\n",
    );
    assert!(refreshed(&app, &mut session).is_empty());
    assert_eq!(by_day(&session).len(), 2, "not committed yet");
    s3.put("o/dt=2026-12-22/region=eu/p.csv", "amount\n9\n");
    assert!(refreshed(&app, &mut session).is_empty());
    assert_eq!(by_day(&session)[2], "2026-12-22|9");
}

/// Of the one object `newest` selects, `09` is text and `10` could be a number, and an hour's
/// column is one type at both: what every object under the prefix has, or what somebody declared.
#[test]
fn a_partition_is_one_type_whichever_object_is_the_newest() {
    for (ty, at_nine, at_ten) in [("text", "1|09", "2|10"), ("int", "1|9", "2|10")] {
        let s3 = FakeS3::start();
        s3.put("o/hour=09/p.csv", "id\n1\n");
        let columns = declared(&[("id", "int"), ("hour", ty)]);
        let text = orders(Some(&s3), "partitions = [\"hour\"]", "") + &columns;
        let app = compiled(&text).unwrap();
        let mut session = Session::new(app.graph.clone());
        session.refresh();
        let now = |session: &Session| lines(session.get("orders").unwrap().value().unwrap());
        assert_eq!(now(&session), [at_nine]);
        s3.put("o/hour=10/p.csv", "id\n2\n");
        assert_eq!(refreshed(&app, &mut session), Vec::<String>::new());
        assert_eq!(now(&session), [at_ten]);
    }

    let s3 = FakeS3::start();
    s3.put("o/hour=09/p.csv", "id\n1\n");
    let app = compiled(&orders(Some(&s3), "partitions = [\"hour\"]", "")).unwrap();
    let mut session = Session::new(app.graph.clone());
    session.refresh();
    s3.put("o/hour=10/p.csv", "id\n2\n");
    assert_eq!(refreshed(&app, &mut session), Vec::<String>::new());
    assert_eq!(
        lines(session.get("orders").unwrap().value().unwrap()),
        ["2|10"]
    );

    // The first value a number cannot be written back from does change it, and is refused by
    // name until the column is declared.
    let s3 = FakeS3::start();
    s3.put("o/hour=10/p.csv", "id\n1\n");
    let app = compiled(&orders(Some(&s3), "partitions = [\"hour\"]", "")).unwrap();
    let mut session = Session::new(app.graph.clone());
    session.refresh();
    s3.put("o/hour=09/p.csv", "id\n2\n");
    let said = refreshed(&app, &mut session).join("");
    assert!(said.contains("column `hour` is text — held int"), "{said}");

    // A value the declaration does not fit is refused as any column's is.
    let columns = declared(&[("id", "int"), ("hour", "float")]);
    s3.put("o/hour=noon/p.csv", "id\n3\n");
    let text = orders(Some(&s3), "partitions = [\"hour\"]", "") + &columns;
    let said = compiled(&text).unwrap_err();
    assert!(
        said.contains("column `hour` is text — declared float"),
        "{said}"
    );
}

#[test]
fn the_rows_of_a_partitioned_prefix_are_ordered_by_a_partition() {
    let s3 = FakeS3::start();
    s3.put("o/region=eu/dt=2/p.csv", "id\n1\n");
    s3.put("o/region=us/dt=1/p.csv", "id\n2\n");
    let bucket = "select = \"all\"\npartitions = [\"dt\"]";
    assert_eq!(rows(&orders(Some(&s3), bucket, "")), ["1|2", "2|1"]);
    let sorted = orders(Some(&s3), bucket, "order_by = [\"dt\"]");
    assert_eq!(rows(&sorted), ["2|1", "1|2"]);
}

/// A feed landed by day versions its changes by the day they were landed on: `order_by` names a
/// column no file has. The reader is told what a column only the fold reads is by a type no
/// reader minds, and so must a partition not.
#[test]
fn a_change_is_ordered_by_the_partition_it_landed_in() {
    let s3 = FakeS3::start();
    // The later day is listed first.
    s3.put("o/batch=b/dt=2026-12-21/p.csv", "op,id,city\nU,01,Bergen\n");
    s3.put(
        "o/batch=c/dt=2026-12-20/p.csv",
        "op,id,city\nI,01,Oslo\nI,02,Rome\n",
    );
    s3.put("o/batch=d/dt=2026-12-22/p.csv", "op,id,city\nD,02,\n");
    let bucket = "select = \"all\"\npartitions = [\"dt\"]";
    let feed = |keys: &str| {
        format!("changes = {{ key = [\"id\"], op = \"op\", delete = [\"D\"], {keys} }}")
    };
    let by_day = feed("order_by = [\"dt\"]");
    let undeclared = orders(Some(&s3), bucket, &by_day);
    assert_eq!(rows(&undeclared), ["1|Bergen|2026-12-21"]);
    let text = declared(&[("id", "text"), ("city", "text")]);
    assert_eq!(rows(&(undeclared + &text)), ["01|Bergen"]);
    // By the order they are read in, the older would have won.
    let as_read = orders(Some(&s3), bucket, &feed("skip = []"));
    assert_eq!(rows(&as_read), ["1|Oslo|2026-12-20"]);
}

#[test]
fn a_partition_that_cannot_be_one_is_refused_when_the_app_compiles() {
    let refused = |bucket: &str, lines: &str| {
        let said = compiled(&orders(None, bucket, lines)).unwrap_err();
        assert!(said.starts_with("source `orders`: "), "{said}");
        said
    };
    assert!(refused("partitions = []", "").contains("`partitions = []` names no directory"));
    assert!(refused("partitions = [\"dt\", \"dt\"]", "").contains("names `dt` twice"));
    assert!(refused("partitions = [\"\"]", "").contains("an empty name"));
    let said = refused("partitions = [\"dt=2026-12-21\"]", "");
    assert!(said.contains("named by what is before its `=`"), "{said}");

    let s3 = FakeS3::start();
    s3.put("o/region=eu/p.csv", "id\n1\n");
    let reads = |partitions: &str| {
        compiled(&orders(
            Some(&s3),
            &format!("partitions = [{partitions}]"),
            "",
        ))
        .unwrap_err()
    };
    let said = reads("\"dt\"");
    assert!(
        said.contains("`o/region=eu/p.csv` is under no `dt=` directory; it is under `region=`"),
        "{said}"
    );
    s3.put("o/region=eu/p.csv", "id,region\n1,eu\n");
    let said = reads("\"region\"");
    assert!(said.contains("a column `region` of their own"), "{said}");
}

/// Text a host was handed has no key, and says so rather than losing the columns.
#[test]
fn text_with_no_key_is_refused_for_a_source_of_partitions() {
    let read = |bucket: &str| {
        let parsed = manifest::parse(&orders(None, bucket, "")).unwrap();
        manifest::text_source(&parsed.source[0], "id\n1\n").map(drop)
    };
    read("").unwrap();
    let said = read("partitions = [\"dt\"]").unwrap_err().to_string();
    assert!(said.contains("has no key"), "{said}");
}

/// A manifest is written out to a page as it was read, so one without the key says nothing of it.
#[test]
fn a_manifest_without_partitions_is_written_as_it_was() {
    let written = |bucket: &str| {
        let parsed = manifest::parse(&orders(None, bucket, "")).unwrap();
        toml::to_string(&parsed).unwrap()
    };
    assert!(!written("select = \"all\"").contains("partitions"));
    let with = written("partitions = [\"dt\", \"region\"]");
    let again = manifest::parse(&with).unwrap();
    let bucket = again.source[0].bucket.as_ref().unwrap();
    assert_eq!(bucket.partitions.as_deref().unwrap(), ["dt", "region"]);
}

#[cfg(feature = "parquet")]
mod parquet_objects {
    use std::sync::Arc;

    use arrow_array::types::Int64Type;
    use arrow_array::{ArrayRef, Int64Array, ListArray, RecordBatch, StringArray};
    use parquet::arrow::ArrowWriter;

    use super::*;

    fn parquet(ops: &[&str], ids: &[i64]) -> Vec<u8> {
        let columns: Vec<(&str, ArrayRef)> = vec![
            ("op", Arc::new(StringArray::from(ops.to_vec()))),
            ("id", Arc::new(Int64Array::from(ids.to_vec()))),
        ];
        written(RecordBatch::try_from_iter(columns).unwrap())
    }

    fn written(batch: RecordBatch) -> Vec<u8> {
        let mut out = Vec::new();
        let mut writer = ArrowWriter::try_new(&mut out, batch.schema(), None).unwrap();
        writer.write(&batch).unwrap();
        writer.close().unwrap();
        out
    }

    /// The columns a Parquet file is read for are the declared ones and those `columns` names,
    /// and neither asks a file for a partition: nor is one that `columns` leaves out missing.
    #[test]
    fn a_file_is_not_asked_for_a_partition_that_is_declared_or_that_a_fold_reads() {
        let s3 = FakeS3::start();
        s3.put("o/dt=01/p.parquet", parquet(&["I", "I"], &[7, 8]));
        s3.put("o/dt=02/p.parquet", parquet(&["D"], &[8]));
        let bucket = "select = \"all\"\npartitions = [\"dt\"]\n";
        let both = declared(&[("dt", "text"), ("id", "int")]);
        let declares = orders(Some(&s3), bucket, "") + &both;
        assert_eq!(rows(&declares), ["01|7", "01|8", "02|8"]);
        for columns in ["columns = [\"id\"]", "columns = [\"id\", \"dt\"]"] {
            let names = orders(Some(&s3), &format!("{bucket}{columns}"), "") + &both;
            assert_eq!(rows(&names), ["01|7", "01|8", "02|8"], "{columns}");
        }
        // A declared column that is no partition is still one `columns` must name.
        let left_out = declared(&[("op", "text"), ("dt", "text")]);
        let text = orders(Some(&s3), &format!("{bucket}columns = [\"id\"]"), "") + &left_out;
        let said = compiled(&text).unwrap_err();
        assert!(
            said.contains("`op` is declared, and `columns` leaves it"),
            "{said}"
        );

        let feed =
            "changes = { key = [\"id\"], op = \"op\", delete = [\"D\"], order_by = [\"dt\"] }";
        let columns = format!("{bucket}columns = [\"op\", \"id\"]");
        assert_eq!(rows(&orders(Some(&s3), &columns, feed)), ["7|01"]);
        let id = declared(&[("id", "int")]);
        assert_eq!(rows(&(orders(Some(&s3), bucket, feed) + &id)), ["7"]);
    }

    /// Every column declared is a partition: what is read of a file is how many rows it has, and
    /// a column it has beside them is not read, and no reason to refuse it.
    #[test]
    fn a_source_that_declares_only_its_partitions_reads_no_column_of_a_file() {
        let nested = |rows: usize| {
            let items = (0..rows).map(|n| Some(vec![Some(n as i64)]));
            let items = ListArray::from_iter_primitive::<Int64Type, _, _>(items);
            let columns: Vec<(&str, ArrayRef)> = vec![("items", Arc::new(items))];
            written(RecordBatch::try_from_iter(columns).unwrap())
        };
        let s3 = FakeS3::start();
        s3.put("o/dt=01/p.parquet", nested(2));
        s3.put("o/dt=02/p.parquet", nested(1));
        let bucket = "select = \"all\"\npartitions = [\"dt\"]\n";
        let whole = compiled(&orders(Some(&s3), bucket, "")).unwrap_err();
        assert!(
            whole.contains("columns dagpane does not map: `items`"),
            "{whole}"
        );

        let text = orders(Some(&s3), bucket, "") + &declared(&[("dt", "text")]);
        assert_eq!(rows(&text), ["01", "01", "02"]);
    }
}
