//! JSON as rows, through `FileSource`: every way of writing rows as JSON, what becomes a column,
//! what a column's type is, and what is refused.

use std::sync::Arc;

use dagpane_connect::file::FileFormat;
use dagpane_connect::{FileSource, Source, SourceError};
use dagpane_core::frame::{Frame, TableBuilder};
use dagpane_core::ColumnType::{self, Bool, Float, Int, Text};
use dagpane_core::Value;

/// A JSON file, and what reads it.
struct File {
    dir: tempfile::TempDir,
}

impl File {
    fn of(text: impl AsRef<[u8]>) -> File {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("rows.json"), text).unwrap();
        File { dir }
    }

    fn source(&self) -> FileSource {
        FileSource::of_path(self.dir.path().join("rows.json")).unwrap()
    }
}

/// The columns and the rows of a frame, each cell as text: `null`, or what it holds.
type Rows = (Vec<(String, ColumnType)>, Vec<Vec<String>>);

fn shown(frame: &Arc<dyn Frame>) -> Rows {
    let columns: Vec<(String, ColumnType)> = frame
        .schema()
        .into_iter()
        .map(|(name, ty)| (name.to_string(), ty))
        .collect();
    let rows = (0..frame.rows())
        .map(|r| {
            (0..frame.width())
                .map(|c| match frame.value_at(r, c) {
                    Value::Null => "null".to_string(),
                    v => match (v.as_text(), v.as_int(), v.as_bool(), v.as_float()) {
                        (Some(s), ..) => format!("{s:?}"),
                        (_, Some(i), ..) => i.to_string(),
                        (_, _, Some(b), _) => b.to_string(),
                        (.., Some(f)) => format!("{f:?}"),
                        _ => panic!("{v:?}"),
                    },
                })
                .collect()
        })
        .collect();
    (columns, rows)
}

fn load(source: &FileSource) -> Result<Rows, SourceError> {
    let frame = source.load(Box::new(TableBuilder::new()))?;
    let rows = shown(&frame);
    // The schema alone is the load's, always.
    assert_eq!(source.schema().unwrap(), rows.0);
    Ok(rows)
}

fn read(text: impl AsRef<[u8]>) -> Rows {
    load(&File::of(text).source()).unwrap()
}

/// Why `text` is refused — by a load, and in the same words by a schema.
fn refused(text: impl AsRef<[u8]>) -> String {
    refusal(&File::of(text).source())
}

fn refusal(source: &FileSource) -> String {
    let err = source
        .load(Box::new(TableBuilder::new()))
        .map(|f| shown(&f))
        .unwrap_err();
    assert!(!err.is_retryable(), "{err}");
    assert!(err.to_string().contains("rows.json"), "{err}");
    let schema = source.schema();
    // A limit on what the rows hold is a load's alone: a schema holds none.
    if !err.to_string().contains("in memory") {
        assert_eq!(schema.unwrap_err(), err);
    }
    err.to_string()
}

fn columns(of: &[(&str, ColumnType)]) -> Vec<(String, ColumnType)> {
    of.iter().map(|(n, t)| (n.to_string(), *t)).collect()
}

fn cells(rows: &[&[&str]]) -> Vec<Vec<String>> {
    rows.iter()
        .map(|r| r.iter().map(|c| c.to_string()).collect())
        .collect()
}

#[test]
fn every_way_of_writing_rows_reads_as_the_same_rows() {
    let expected = (
        columns(&[("id", Int), ("region", Text)]),
        cells(&[&["1", "\"north\""], &["2", "null"]]),
    );
    for (name, text) in [
        ("an array", r#"[{"id":1,"region":"north"},{"id":2}]"#),
        (
            "a pretty-printed array",
            "[\n  {\n    \"id\": 1,\n    \"region\": \"north\"\n  },\n  { \"id\": 2 }\n]\n",
        ),
        (
            "one a line",
            "{\"id\":1,\"region\":\"north\"}\n{\"id\":2}\n",
        ),
        (
            "no last newline",
            "{\"id\":1,\"region\":\"north\"}\n{\"id\":2}",
        ),
        (
            "CRLF, and blank lines",
            "\r\n{\"id\":1,\"region\":\"north\"}\r\n\r\n{\"id\":2}\r\n",
        ),
        ("back to back", r#"{"id":1,"region":"north"}{"id":2}"#),
        (
            "tombstones between",
            "null\n{\"id\":1,\"region\":\"north\"}\nnull{\"id\":2}null",
        ),
        (
            "arrays of a few",
            r#"[{"id":1,"region":"north"}][][{"id":2}]"#,
        ),
        (
            "a byte-order mark",
            "\u{feff}{\"id\":1,\"region\":\"north\"}\n{\"id\":2}\n",
        ),
    ] {
        assert_eq!(read(text), expected, "{name}");
    }
    // One object alone is one row.
    assert_eq!(
        read(r#"{"id":1,"region":"north"}"#),
        (expected.0.clone(), cells(&[&["1", "\"north\""]]))
    );
}

#[test]
fn an_object_becomes_dotted_columns_and_an_array_keeps_its_text() {
    let text = r#"
        {"id": 1, "user": {"country": "SE", "plan": {"name": "pro"}}, "tags": ["a", {"b": 1}]}
        {"id": 2, "user": null, "tags": []}
        {"id": 3, "user": {"plan": null, "age": 7}, "tags": null}
        {"user": {}, "id": 4}
    "#;
    assert_eq!(
        read(text),
        (
            columns(&[
                ("id", Int),
                ("user.country", Text),
                ("user.plan.name", Text),
                ("tags", Text),
                ("user.age", Int),
            ]),
            cells(&[
                &["1", "\"SE\"", "\"pro\"", r#""[\"a\", {\"b\": 1}]""#, "null"],
                &["2", "null", "null", "\"[]\"", "null"],
                &["3", "null", "null", "null", "7"],
                &["4", "null", "null", "null", "null"],
            ]),
        )
    );
    // Null before it was an object: no column of its own is left behind.
    assert_eq!(
        read(r#"{"user":null,"id":1}{"user":{"country":"SE"},"id":2}"#),
        (
            columns(&[("id", Int), ("user.country", Text)]),
            cells(&[&["1", "null"], &["2", "\"SE\""]]),
        )
    );
}

#[test]
fn a_column_is_typed_by_every_row_and_from_the_text_of_its_numbers() {
    let one = |values: &str| {
        let rows: String = values
            .split_whitespace()
            .map(|v| format!("{{\"v\":{v}}}\n"))
            .collect();
        let (columns, rows) = read(rows);
        let cells: Vec<String> = rows.into_iter().map(|mut r| r.remove(0)).collect();
        (columns[0].1, cells.join(" "))
    };
    for (values, ty, cells) in [
        ("1 -2 null 0", Int, "1 -2 null 0"),
        ("-0 7", Int, "0 7"),
        (
            "9223372036854775807 -9223372036854775808",
            Int,
            "9223372036854775807 -9223372036854775808",
        ),
        ("1 2.5", Float, "1.0 2.5"),
        ("1.0 2.0", Float, "1.0 2.0"),
        ("1E2 -3e-1", Float, "100.0 -0.3"),
        ("0.1 0.30000000000000004", Float, "0.1 0.30000000000000004"),
        // Too small for a float is zero; too large is no float at all.
        ("1e-400 1.5", Float, "0.0 1.5"),
        ("1e400 1.5", Text, "\"1e400\" \"1.5\""),
        ("true null false", Bool, "true null false"),
        // An integer past 64 bits is never a rounded float, whatever is beside it.
        (
            "12345678901234567890 1",
            Text,
            "\"12345678901234567890\" \"1\"",
        ),
        (
            "9223372036854775808 0.50",
            Text,
            "\"9223372036854775808\" \"0.50\"",
        ),
        ("true 1", Text, "\"true\" \"1\""),
        ("1 \"1\"", Text, "\"1\" \"1\""),
        ("\"1\" \"2\"", Text, "\"1\" \"2\""),
        ("\"true\"", Text, "\"true\""),
        ("\"\" null", Text, "\"\" null"),
        ("\"2026-12-22\"", Text, "\"2026-12-22\""),
        ("[1,2] 3", Text, "\"[1,2]\" \"3\""),
        ("null null", Text, "null null"),
    ] {
        assert_eq!(one(values), (ty, cells.to_string()), "{values}");
    }
}

#[test]
fn escapes_are_read_in_keys_and_in_values() {
    let (columns, rows) = read(r#"{"r\u00e9gion":"\ud83d\ude00 \"a\\b\"\n\u0000","\t":1}"#);
    assert_eq!(columns[0].0, "région");
    assert_eq!(columns[1].0, "\t");
    assert_eq!(rows[0][0], format!("{:?}", "\u{1F600} \"a\\b\"\n\0"));
    // The same key, spelled with an escape and without.
    assert_eq!(read(r#"{"a":1}{"\u0061":2}"#).1, cells(&[&["1"], &["2"]]));
    // Half of a surrogate pair is not text: an error that says where, and never a panic.
    let why = refused(r#"{"a":"ok","b":1}{"a":"x\ud83d","b":2}"#);
    assert!(why.contains("in row 2, `a` is not Unicode text"), "{why}");
    let why = refused(r#"{"x\ud83d":1}"#);
    assert!(why.contains("a key of it is not Unicode text"), "{why}");
}

#[test]
fn what_is_not_json_is_refused_with_where() {
    for (text, says) in [
        ("{\"a\":1}\n{\"a\":2,}\n", "line 2 column 8"),
        ("{\"a\":1}\n{\"a\":", "line 2"),
        ("[{\"a\":1}", "line 1"),
        ("{\"a\":1},{\"a\":2}", "line 1 column 8"),
        ("id,region\n1,north\n", "line 1"),
        ("{\"a\":01}", "line 1"),
        ("{'a':1}", "line 1"),
    ] {
        let why = refused(text);
        assert!(
            why.contains("not JSON") && why.contains(says),
            "{text}: {why}"
        );
        assert!(!why.contains("NaN"), "{why}");
    }
    // What Python's `json` writes for a missing float.
    for text in [
        "{\"a\":NaN}",
        "[{\"a\": 1, \"b\": 2.5},\n {\"a\": 2, \"b\": NaN}]",
        "{\"a\":Infinity}",
        "{\"a\":-Infinity}",
    ] {
        let why = refused(text);
        assert!(
            why.contains("not JSON") && why.contains("written `null`"),
            "{text}: {why}"
        );
    }
    let why = refused(b"{\"a\":\"\xff\"}");
    assert!(why.contains("not UTF-8"), "{why}");
}

#[test]
fn a_row_that_is_not_an_object_is_refused_by_name() {
    for (text, says) in [
        ("1 2 3", "document 1 is a number"),
        ("{\"a\":1}\n\"x\"", "document 2 is a string"),
        ("null true", "document 1 is a boolean"),
        ("[{\"a\":1},2]", "element 2 of its array is a number"),
        ("[{\"a\":1},null]", "element 2 of its array is null"),
        ("[[1,2],[3,4]]", "element 1 of its array is an array"),
    ] {
        let why = refused(text);
        assert!(
            why.contains(says) && why.contains("object"),
            "{text}: {why}"
        );
    }
}

#[test]
fn an_object_and_a_value_under_one_name_are_refused_and_a_declared_text_column_keeps_both() {
    for (text, says) in [
        (
            r#"{"user":{"id":1}}{"user":7}"#,
            "`user` is a number in row 2 and an object in row 1",
        ),
        (
            r#"{"user":"ann"}{"user":null}{"user":{"id":1}}"#,
            "`user` is an object in row 3 and a string in row 1",
        ),
        (
            r#"{"a":{"b":[1]}}{"a":{"b":{}}}"#,
            "`a.b` is an object in row 2 and an array in row 1",
        ),
    ] {
        let why = refused(text);
        assert!(why.contains(says) && why.contains("as `text`"), "{why}");
    }
    let file = File::of(r#"{"user": {"id": 1, "x": null}, "n": 1}{"user":"ann"}{"user":7.50}"#);
    let source = file.source().with_text_columns(["user".to_string()]);
    assert_eq!(
        load(&source).unwrap(),
        (
            columns(&[("user", Text), ("n", Int)]),
            cells(&[
                &[r#""{\"id\": 1, \"x\": null}""#, "1"],
                &["\"ann\"", "null"],
                &["\"7.50\"", "null"],
            ]),
        )
    );
    // A nested name is declared as the column it is.
    let file = File::of(r#"{"user":{"id":{"n":1},"x":2}}"#);
    let source = file.source().with_text_columns(["user.id".to_string()]);
    assert_eq!(
        load(&source).unwrap(),
        (
            columns(&[("user.id", Text), ("user.x", Int)]),
            cells(&[&[r#""{\"n\":1}""#, "2"]]),
        )
    );
}

#[test]
fn a_text_column_reads_a_number_and_a_boolean_as_written() {
    let file = File::of(r#"{"zip":1234,"ok":true,"n":1.50}{"zip":"01234","ok":null,"n":1e2}"#);
    let source = file
        .source()
        .with_text_columns(["zip", "ok", "n", "absent"].map(str::to_string));
    assert_eq!(
        load(&source).unwrap().1,
        cells(&[
            &["\"1234\"", "\"true\"", "\"1.50\""],
            &["\"01234\"", "null", "\"1e2\""]
        ])
    );
}

#[test]
fn one_name_spelled_two_ways_or_given_twice_is_refused() {
    for (text, says) in [
        (
            r#"{"a.b":1,"a":{"b":2}}"#,
            "two columns would be named `a.b`",
        ),
        (
            r#"{"a":{"b":2}}{"a.b":1}"#,
            "two columns would be named `a.b`",
        ),
        (
            r#"{"a":{"b.c":2}}{"a.b":{"c":1}}"#,
            "two columns would be named `a.b.c`",
        ),
        (r#"{"a":1,"b":2,"a":3}"#, "row 1 has `a` twice"),
        (
            r#"{"a":{"x":1},"b":2}{"a":{"x":1},"a":{"y":3}}"#,
            "row 2 has `a` twice",
        ),
        (r#"{"a":null,"a":1}"#, "row 1 has `a` twice"),
    ] {
        let why = refused(text);
        assert!(why.contains(says), "{text}: {why}");
    }
    // A dot in a key is a name like any other while nothing else is called that.
    assert_eq!(
        read(r#"{"a.b":1,"a":{"c":2}}"#).0,
        columns(&[("a.b", Int), ("a.c", Int)])
    );
}

#[test]
fn an_object_whose_keys_are_data_is_refused_naming_it() {
    let row = |keys: usize| {
        let days: Vec<String> = (0..keys).map(|i| format!("\"d{i}\":{i}")).collect();
        format!(
            "{{\"id\":1,\"user\":{{\"visits\":{{{}}}}}}}",
            days.join(",")
        )
    };
    // With `id`, exactly the thousand.
    assert_eq!(read(row(999)).0.len(), 1_000);
    let why = refused(row(1_000));
    assert!(
        why.contains("more than 1000 columns")
            && why.contains("1000 of them keys of `user.visits`"),
        "{why}"
    );
    assert!(why.contains("declare `user.visits` as `text`"), "{why}");
    let file = File::of(row(5_000));
    let source = file.source().with_text_columns(["user.visits".to_string()]);
    assert_eq!(
        load(&source).unwrap().0,
        columns(&[("id", Int), ("user.visits", Text)])
    );
    // Spread over the rows, and in the rows themselves.
    let spread: String = (0..1_001).map(|i| format!("{{\"k{i}\":1}}")).collect();
    let why = refused(spread);
    assert!(why.contains("keys of the rows themselves"), "{why}");
    // Objects with nothing in them are no columns, and are still names to keep.
    let hollow: Vec<String> = (0..1_001).map(|i| format!("\"k{i}\":{{}}")).collect();
    let why = refused(format!("{{{}}}", hollow.join(",")));
    assert!(why.contains("more than 1000 columns"), "{why}");
    // A name a line long is data too.
    let why = refused(format!("{{\"a\":{{\"{}\":1}}}}", "k".repeat(1_023)));
    assert!(why.contains("1025 bytes") && why.len() < 600, "{why}");
}

#[test]
fn nesting_deeper_than_can_be_a_column_is_an_error_and_not_a_crash() {
    let nested = |depth: usize| format!("{}1{}", "{\"a\":".repeat(depth), "}".repeat(depth));
    assert_eq!(read(nested(128)).1, cells(&[&["1"]]));
    let why = refused(nested(129));
    assert!(why.contains("more than 128 deep"), "{why}");
    for depth in [10_000, 1_000_000] {
        assert!(refused(nested(depth)).contains("128 deep"));
        // Arrays are text however deep they are.
        let array = format!("{{\"a\":{}{}}}", "[".repeat(depth), "]".repeat(depth));
        assert_eq!(read(array).1[0][0].len(), 2 * depth + 2);
        // And one that never closes is not JSON.
        assert!(refused("[".repeat(depth)).contains("not JSON"));
        assert!(refused("{\"a\":".repeat(depth)).contains("not JSON"));
    }
}

#[test]
fn records_name_where_the_rows_are() {
    let rows = |text: &str, path: &str| {
        let file = File::of(text);
        load(&file.source().with_records(path).unwrap())
    };
    let two = (columns(&[("id", Int)]), cells(&[&["1"], &["2"]]));
    for (text, path) in [
        (r#"{"items":[{"id":1},{"id":2}],"next":null}"#, "items"),
        (
            r#"{"data":{"items":[{"id":1},{"id":2}],"n":2}}"#,
            "data.items",
        ),
        // Every document has its own, in a stream or in an array of them.
        (
            r#"{"d":{"i":[{"id":1}]}}{"d":{"i":[]}}{"d":{"i":[{"id":2}]}}"#,
            "d.i",
        ),
        (r#"[{"i":[{"id":1}]},{"i":[{"id":2}]}]"#, "i"),
        // One object rather than an array of them: change events, one row in each.
        (
            r#"{"after":{"id":1},"op":"c"}{"after":null,"op":"d"}null{"after":{"id":2}}"#,
            "after",
        ),
        // A null on the way is no rows.
        (r#"{"d":null}{"d":{"i":[{"id":1},{"id":2}]}}"#, "d.i"),
        // A name with a dot in it.
        (
            r#"{"odata.value":{"x":[{"id":1},{"id":2}]}}"#,
            "odata.value.x",
        ),
    ] {
        assert_eq!(rows(text, path).unwrap(), two, "{text} at {path}");
    }
    let why = |text: &str, path: &str| {
        let file = File::of(text);
        refusal(&file.source().with_records(path).unwrap())
    };
    for (text, path, says) in [
        (
            r#"{"result":{"rows":[]},"ok":true}"#,
            "result.items",
            "names no field of `result`, which has `rows`",
        ),
        (
            r#"{"rows":[],"ok":true}"#,
            "items",
            "of a document, which has `rows`, `ok`",
        ),
        (r#"{}"#, "items", "which has none"),
        (r#"{"items":3}"#, "items", "leads to a number"),
        (
            r#"{"items":[1]}"#,
            "items",
            "element 1 of the array at `records = \"items\"` is a number",
        ),
        (
            r#"{"d":[{"i":[]}]}"#,
            "d.i",
            "goes through `d`, which is an array",
        ),
        (r#"{"a":{"b":[]},"a.b":[]}"#, "a.b", "leads two ways"),
        (r#"[3]"#, "a", "element 1 of its array is a number"),
    ] {
        let said = why(text, path);
        assert!(said.contains(says), "{text} at {path}: {said}");
    }
    // What a document has is the data's: eight of its names, and no more of it than that.
    let wide: Vec<String> = (0..50).map(|i| format!("\"f{i}\":1")).collect();
    let said = why(&format!("{{{}}}", wide.join(",")), "items");
    assert!(
        said.contains("`f7`, others") && !said.contains("f8"),
        "{said}"
    );
    // The path is checked before anything is read, and only JSON has one.
    let file = File::of("{}");
    for path in ["", ".", "a.", ".a", "a..b", " "] {
        let err = file.source().with_records(path).unwrap_err();
        assert!(matches!(err, SourceError::Misconfigured { .. }), "{err:?}");
        assert!(err.to_string().contains("is not a path"), "{err}");
    }
    let err = FileSource::new("x.csv", FileFormat::Csv)
        .with_records("items")
        .unwrap_err();
    assert!(err.to_string().contains("and this is csv"), "{err}");
}

#[test]
fn one_object_holding_an_array_of_objects_is_refused_saying_how_to_read_it() {
    let text = r#"{"page":1,"data":{"count":2,"items":[{"id":1},{"id":2}]}}"#;
    let why = refused(text);
    assert!(
        why.contains("`records = \"data.items\"`") && why.contains("`data.items` as `text`"),
        "{why}"
    );
    // Either thing it says to do does it.
    let file = File::of(text);
    let source = file.source().with_records("data.items").unwrap();
    assert_eq!(load(&source).unwrap().1, cells(&[&["1"], &["2"]]));
    let source = file.source().with_text_columns(["data.items".to_string()]);
    assert_eq!(
        load(&source).unwrap().1,
        cells(&[&["1", "2", r#""[{\"id\":1},{\"id\":2}]""#]])
    );
    // An empty array, or one of values, is a column. So is one in a row among others, or in an
    // array that says it is the rows.
    for text in [
        r#"{"page":1,"items":[]}"#,
        r#"{"page":1,"items":[1,2]}"#,
        r#"{"page":1,"items":[{"id":1}]}{"page":2,"items":[]}"#,
        r#"[{"page":1,"items":[{"id":1}]}]"#,
    ] {
        assert_eq!(
            read(text).0,
            columns(&[("page", Int), ("items", Text)]),
            "{text}"
        );
    }
}

#[test]
fn an_empty_file_is_refused_and_no_rows_need_their_columns_declared() {
    for text in ["", "\n \r\n", "\u{feff}"] {
        assert!(refused(text).contains("it is empty"), "{text:?}");
    }
    let declared = columns(&[("id", Int), ("name", Text), ("at.x", Float)]);
    for text in ["[]", "null", "null\nnull\n", "[][]"] {
        let why = refused(text);
        assert!(
            why.contains("no rows") && why.contains("[[source.column]]"),
            "{why}"
        );
        let file = File::of(text);
        let source = file.source().with_declared_columns(declared.clone());
        assert_eq!(load(&source).unwrap(), (declared.clone(), vec![]), "{text}");
    }
    let file = File::of(r#"{"items":[]}"#);
    let source = file.source().with_records("items").unwrap();
    assert!(refusal(&source).contains("no rows"));
    let source = source.with_declared_columns(declared.clone());
    assert_eq!(load(&source).unwrap(), (declared.clone(), vec![]));
    // An empty file is still a file that was cut short, whatever was declared.
    let file = File::of("");
    let source = file.source().with_declared_columns(declared);
    assert!(refusal(&source).contains("it is empty"));
    // Rows with nothing in them have no columns to be rows of.
    assert!(refused("{}{}").contains("no fields"));
    assert!(refused(r#"{"a":{}}"#).contains("no fields"));
}

#[test]
fn rows_and_bytes_are_bounded_and_the_defaults_are_not_optional() {
    let text: String = (0..100).map(|i| format!("{{\"n\":{i}}}\n")).collect();
    let file = File::of(&text);
    let limited = |rows, bytes| file.source().with_limits(rows, bytes);
    assert_eq!(load(&limited(100, 1_600)).unwrap().1.len(), 100);
    let why = refusal(&limited(99, 10_000));
    assert!(why.contains("more than 99 rows"), "{why}");
    let len = text.len() as u64;
    let why = refusal(&limited(100, len - 1));
    assert!(
        why.contains(&format!(
            "{len} bytes, over this source's limit of {} bytes",
            len - 1
        )),
        "{why}"
    );
    // A row a key: a few kilobytes of text that would be a table of a hundred columns by a
    // hundred rows, refused before it is built.
    let sparse: String = (0..100).map(|i| format!("{{\"k{i}\":{i}}}")).collect();
    let file = File::of(&sparse);
    let source = file.source().with_max_bytes(20_000);
    let why = refusal(&source);
    assert!(
        why.contains("100 rows of 100 columns would hold 160000 bytes in memory"),
        "{why}"
    );
    // With no limit named the default ones hold.
    let many = "{\"n\":1}".repeat(dagpane_connect::DEFAULT_MAX_ROWS as usize + 1);
    let why = refused(many);
    assert!(why.contains("more than 1000000 rows"), "{why}");
}
