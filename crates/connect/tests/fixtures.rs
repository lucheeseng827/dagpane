//! JSON files whose table another program worked out: `fixtures/make.py`, which reads them with
//! Python's `json` and writes each table beside them. Every cell and every type is compared, for
//! rows written three ways and into both frame backends.

#![cfg(feature = "compressed")]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dagpane_connect::{FileSource, Source};
use dagpane_core::frame::{Frame, FrameBuilder, TableBuilder};
use dagpane_core::ColumnType;
use dagpane_frame_arrow::ArrowFrameBuilder;
use serde_json::Value as Json;

/// Where the tables are: beside this file, or wherever `make.py DIR COUNT` was told to write more.
fn tables() -> Vec<PathBuf> {
    let dir = std::env::var_os("DAGPANE_FIXTURES").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"),
        PathBuf::from,
    );
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "table"))
        .collect();
    found.sort();
    assert!(!found.is_empty());
    found
}

fn compare(frame: &Arc<dyn Frame>, table: &Json, what: &str) {
    let columns = table["columns"].as_array().unwrap();
    let rows = table["rows"].as_array().unwrap();
    let schema: Vec<(String, ColumnType)> = frame.schema().into_iter().collect();
    let expected: Vec<(String, ColumnType)> = columns
        .iter()
        .map(|pair| {
            let ty = match pair[1].as_str().unwrap() {
                "int" => ColumnType::Int,
                "float" => ColumnType::Float,
                "bool" => ColumnType::Bool,
                "text" => ColumnType::Text,
                other => panic!("{other}"),
            };
            (pair[0].as_str().unwrap().to_string(), ty)
        })
        .collect();
    assert_eq!(schema, expected, "{what}");
    assert_eq!(frame.rows(), rows.len(), "{what}");
    for (r, row) in rows.iter().enumerate() {
        for (c, (name, ty)) in expected.iter().enumerate() {
            let cell = frame.value_at(r, c);
            let what = || format!("{what}: row {}, `{name}`: {cell:?} for {}", r + 1, row[c]);
            let Some(written) = row[c].as_str() else {
                assert!(frame.is_null(r, c), "{}", what());
                continue;
            };
            assert!(!frame.is_null(r, c), "{}", what());
            let same = match ty {
                ColumnType::Int => cell.as_int() == Some(written.parse().unwrap()),
                ColumnType::Float => {
                    let written: f64 = written.parse().unwrap();
                    cell.as_float().map(f64::to_bits) == Some(written.to_bits())
                }
                ColumnType::Bool => cell.as_bool() == Some(written == "true"),
                ColumnType::Text => cell.as_text() == Some(written),
            };
            assert!(same, "{}", what());
        }
    }
}

#[test]
fn json_reads_as_the_table_another_program_reads_it_as() {
    for path in tables() {
        let table: Json = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for written in ["ndjson", "array.json", "packed.json"] {
            let file = path.with_extension(written);
            let source = FileSource::of_path(&file).unwrap();
            let backends: [Box<dyn FrameBuilder>; 2] = [
                Box::new(TableBuilder::new()),
                Box::new(ArrowFrameBuilder::new()),
            ];
            for builder in backends {
                let frame = source.load(builder).unwrap_or_else(|e| panic!("{e}"));
                compare(&frame, &table, &file.display().to_string());
            }
        }
    }
}
