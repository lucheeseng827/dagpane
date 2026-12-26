//! A folder of files as one source, over a folder on disk.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use dagpane_connect::csv::CsvDialect;
use dagpane_connect::file::FileFormat;
use dagpane_connect::folder::Pick;
use dagpane_connect::{FileSource, FolderSource, Source, SourceError};
use dagpane_core::frame::{Frame, FrameBuilder, FrameRef, TableBuilder};
use dagpane_core::value::ColumnData;
use dagpane_core::ColumnType;

const ALL: Pick = Pick::All { last: None };

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Dir {
        Dir(tempfile::tempdir().unwrap())
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    /// Write `name`, last written this many minutes after the first one was.
    fn put(&self, name: &str, text: impl AsRef<[u8]>, minutes: u64) -> PathBuf {
        let path = self.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_790_000_000 + minutes * 60);
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(at).unwrap();
        path
    }

    fn read(&self, pick: Pick) -> FolderSource {
        let one = FileSource::new(self.path(), FileFormat::Csv);
        FolderSource::new(self.path(), pick, None, one)
    }
}

fn load(source: &dyn Source) -> Arc<dyn Frame> {
    let frame = source.load(builder()).unwrap();
    assert_eq!(source.schema().unwrap(), frame.schema(), "schema and load");
    frame
}

fn texts(source: &dyn Source, name: &str) -> Vec<String> {
    let table = FrameRef::new(load(source)).to_table();
    let column = table.columns().iter().find(|c| c.name == name).unwrap();
    let ints = |v: &[Option<i64>]| {
        let text = |v: &Option<i64>| v.map_or("null".to_string(), |v| v.to_string());
        v.iter().map(text).collect()
    };
    match &column.data {
        ColumnData::Text(v) => {
            let text = |v: &Option<String>| v.as_deref().unwrap_or("null").to_string();
            v.iter().map(text).collect()
        }
        ColumnData::Int(v) => ints(v),
        other => panic!("{other:?}"),
    }
}

fn why(source: &dyn Source) -> SourceError {
    let refused = source.load(builder()).expect_err("refused");
    let schema = source.schema().expect_err("schema refuses it too");
    assert_eq!(schema.to_string(), refused.to_string());
    refused
}

#[test]
fn every_file_is_read_in_the_order_of_its_path_and_a_hidden_one_never() {
    let dir = Dir::new();
    dir.put("b.csv", "id\n3\n", 0);
    dir.put("a/2.csv", "id\n2\n", 5);
    dir.put("a/1.csv", "id\n1\n", 9);
    dir.put("_SUCCESS", "", 9);
    dir.put(".hidden.csv", "id\n90\n", 9);
    dir.put("_temporary/0/c.csv", "id\n91\n", 9);
    dir.put("_day=1/d.csv", "id\n0\n", 9);
    assert_eq!(texts(&dir.read(ALL), "id"), ["0", "1", "2", "3"]);
}

#[test]
fn a_column_is_typed_over_every_file_and_is_null_where_one_lacks_it() {
    let dir = Dir::new();
    dir.put("1.csv", "code,n\n7,1\n", 0);
    dir.put("2.csv", "n,code,note\n2,A7,x\n", 0);
    let source = dir.read(ALL);
    assert_eq!(
        source.schema().unwrap(),
        [
            ("code".to_string(), ColumnType::Text),
            ("n".to_string(), ColumnType::Int),
            ("note".to_string(), ColumnType::Text),
        ]
    );
    assert_eq!(texts(&source, "code"), ["7", "A7"]);
    assert_eq!(texts(&source, "note"), ["null", "x"]);
}

#[test]
fn newest_is_the_file_written_last_and_last_is_so_many_of_them() {
    let dir = Dir::new();
    dir.put("c.csv", "id\n1\n", 1);
    dir.put("a.csv", "id\n3\n", 3);
    dir.put("b.csv", "id\n2\n", 2);
    assert_eq!(texts(&dir.read(Pick::Newest), "id"), ["3"]);
    // Still in the order of their paths.
    let last = Pick::All { last: Some(2) };
    assert_eq!(texts(&dir.read(last), "id"), ["3", "2"]);
    // Two written at once: the path that sorts last.
    dir.put("z.csv", "id\n4\n", 3);
    assert_eq!(texts(&dir.read(Pick::Newest), "id"), ["4"]);
}

#[test]
fn a_pattern_chooses_by_the_last_part_of_the_name() {
    let dir = Dir::new();
    dir.put("orders-1.csv", "id\n1\n", 0);
    dir.put("x/orders-2.csv", "id\n2\n", 0);
    dir.put("README.txt", "how to", 0);
    let e = why(&dir.read(ALL));
    assert!(matches!(e, SourceError::Misconfigured { .. }), "{e}");
    assert!(e.to_string().contains("`README.txt`"), "{e}");
    let source = dir.read(ALL).with_match("orders-*.csv");
    assert_eq!(texts(&source, "id"), ["1", "2"]);
    let e = why(&dir.read(ALL).with_match("*.json"));
    assert!(matches!(e, SourceError::Unreachable { .. }), "{e}");
}

#[test]
fn the_version_moves_with_every_file_and_with_nothing_else() {
    let dir = Dir::new();
    let one = dir.put("1.csv", "id\n1\n", 0);
    dir.put("2.csv", "id\n2\n", 0);
    let source = dir.read(ALL);
    let was = source.version().unwrap();
    assert_eq!(source.version().unwrap(), was);
    dir.put("_SUCCESS", "", 9);
    assert_eq!(source.version().unwrap(), was, "a file that is not read");
    dir.put("1.csv", "id\n9\n", 1);
    let written = source.version().unwrap();
    assert_ne!(written, was, "one written over");
    dir.put("3.csv", "id\n3\n", 0);
    let added = source.version().unwrap();
    assert_ne!(added, written, "one more");
    std::fs::rename(&one, dir.path().join("0.csv")).unwrap();
    assert_ne!(source.version().unwrap(), added, "one renamed");
}

#[test]
fn several_files_are_held_to_one_limit_between_them() {
    let dir = Dir::new();
    for name in ["1.csv", "2.csv", "3.csv"] {
        dir.put(name, "id\n1\n2\n", 0);
    }
    let held = |rows, bytes| {
        let one = FileSource::new(dir.path(), FileFormat::Csv).with_limits(rows, bytes);
        FolderSource::new(dir.path(), ALL, None, one)
    };
    assert_eq!(texts(&held(6, 1000), "id").len(), 6);
    let e = why(&held(5, 1000)).to_string();
    assert!(e.contains("more than 5 rows"), "{e}");
    let e = why(&held(6, 20)).to_string();
    assert!(e.contains("the 3 files selected are 21 bytes"), "{e}");
}

#[test]
fn files_of_two_formats_are_refused_and_so_is_a_lake_table() {
    let dir = Dir::new();
    dir.put("1.csv", "id\n1\n", 0);
    dir.put("2.json", "{\"id\":2}", 0);
    let e = why(&dir.read(ALL)).to_string();
    assert!(e.contains("`2.json` is json where `1.csv` is csv"), "{e}");

    let dir = Dir::new();
    dir.put("t/1.csv", "id\n1\n", 0);
    dir.put("t/_delta_log/000.json", "{}", 0);
    let e = why(&dir.read(ALL)).to_string();
    assert!(e.contains("`t/` is a Delta Lake table"), "{e}");
    assert_eq!(texts(&dir.read(Pick::Newest), "id"), ["1"]);
}

#[test]
fn a_folder_that_is_not_there_yet_is_looked_for_again() {
    let dir = Dir::new();
    let gone = dir.path().join("later");
    let one = FileSource::new(&gone, FileFormat::Csv);
    let source = FolderSource::new(&gone, ALL, None, one);
    assert!(matches!(why(&source), SourceError::Unreachable { .. }));
    std::fs::create_dir(&gone).unwrap();
    assert!(matches!(why(&source), SourceError::Unreachable { .. }));
    std::fs::write(gone.join("a.csv"), "id\n1\n").unwrap();
    assert_eq!(texts(&source, "id"), ["1"]);

    let file = dir.put("one.csv", "id\n1\n", 0);
    let one = FileSource::new(&file, FileFormat::Csv);
    let e = why(&FolderSource::new(&file, ALL, None, one));
    assert!(matches!(e, SourceError::Misconfigured { .. }), "{e}");
}

/// How Kubernetes lays out a `ConfigMap`: each file a link through `..data`, itself a link.
#[cfg(unix)]
#[test]
fn links_are_followed_and_a_folder_met_twice_is_refused() {
    use std::os::unix::fs::symlink;
    let dir = Dir::new();
    dir.put("..2026_12_24/a.csv", "id\n1\n", 0);
    symlink("..2026_12_24", dir.path().join("..data")).unwrap();
    symlink("..data/a.csv", dir.path().join("a.csv")).unwrap();
    assert_eq!(texts(&dir.read(ALL), "id"), ["1"]);

    symlink(dir.path(), dir.path().join("again")).unwrap();
    let e = why(&dir.read(ALL)).to_string();
    assert!(e.contains("counted twice"), "{e}");
}

#[test]
fn each_file_says_by_its_name_what_separates_it_unless_the_source_does() {
    let dir = Dir::new();
    dir.put("1.tsv", "id\tname\n1\ta,b\n", 0);
    dir.put("2.csv", "id,name\n2,c\n", 0);
    assert_eq!(texts(&dir.read(ALL), "name"), ["a,b", "c"]);

    let dir = Dir::new();
    dir.put("1.csv", "id;name\n1;a,b\n", 0);
    let dialect = CsvDialect::named(Some(";"), None).unwrap();
    let one = FileSource::new(dir.path(), FileFormat::Csv);
    let one = one.with_dialect(dialect).unwrap();
    let source = FolderSource::new(dir.path(), ALL, None, one);
    assert_eq!(texts(&source, "name"), ["a,b"]);
    // Said of a CSV, and so refused of what is not one.
    std::fs::remove_file(dir.path().join("1.csv")).unwrap();
    dir.put("1.json", "{\"id\":1}", 0);
    let e = why(&source).to_string();
    assert!(e.contains("this is json"), "{e}");
}

#[cfg(feature = "parquet")]
mod parquet {
    use super::*;
    use ::parquet::arrow::ArrowWriter;
    use arrow_array::{ArrayRef, Int64Array, RecordBatch, StringArray};

    fn file(columns: Vec<(&str, ArrayRef)>) -> Vec<u8> {
        let batch = RecordBatch::try_from_iter(columns).unwrap();
        let mut bytes = Vec::new();
        let mut writer = ArrowWriter::try_new(&mut bytes, batch.schema(), None).unwrap();
        writer.write(&batch).unwrap();
        writer.close().unwrap();
        bytes
    }

    fn ids(ids: &[i64]) -> (&'static str, ArrayRef) {
        ("id", Arc::new(Int64Array::from(ids.to_vec())))
    }

    #[test]
    fn several_parquet_files_are_one_table_of_one_shape() {
        let dir = Dir::new();
        dir.put("a.parquet", file(vec![ids(&[1, 2])]), 0);
        dir.put("b.parquet", file(vec![ids(&[3])]), 0);
        assert_eq!(texts(&dir.read(ALL), "id"), ["1", "2", "3"]);

        let one = FileSource::new(dir.path(), FileFormat::Parquet).with_max_rows(2);
        let e = why_loading(&FolderSource::new(dir.path(), ALL, None, one));
        assert!(e.contains("rows"), "{e}");

        let name: ArrayRef = Arc::new(StringArray::from(vec!["x"]));
        dir.put("c.parquet", file(vec![("name", name)]), 0);
        let e = why_loading(&dir.read(ALL));
        assert!(e.contains("reads files of one shape"), "{e}");
        assert!(e.contains("`c.parquet`"), "{e}");
        let e = dir.read(ALL).schema().unwrap_err().to_string();
        assert!(e.contains("`c.parquet` differs from `a.parquet`"), "{e}");
    }

    fn why_loading(source: &dyn Source) -> String {
        source.load(builder()).expect_err("refused").to_string()
    }
}
