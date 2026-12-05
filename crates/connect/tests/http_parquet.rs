//! An `http` source whose body is Parquet: `HttpSource::with_format(FileFormat::Parquet)`.
//!
//! The body is held to the source's byte cap before it is parsed, and the Parquet reader then
//! applies its own row and decoded-size limits — the same ones a Parquet *file* is held to, so
//! a mart read from disk and the same mart fetched from an export endpoint behave alike.

#![cfg(all(feature = "http", feature = "parquet"))]

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;

use arrow_array::{ArrayRef, Int64Array, RecordBatch, StringArray};
use dagpane_connect::file::FileFormat;
use dagpane_connect::{HttpSource, Source, SourceError};
use dagpane_core::frame::{FrameBuilder, TableBuilder};
use dagpane_core::ColumnType;
use parquet::arrow::ArrowWriter;

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

fn sales_parquet() -> Vec<u8> {
    let batch = RecordBatch::try_from_iter(vec![
        (
            "region",
            Arc::new(StringArray::from(vec!["north", "south"])) as ArrayRef,
        ),
        ("amount", Arc::new(Int64Array::from(vec![10, 20]))),
    ])
    .unwrap();
    let mut out = Vec::new();
    let mut w = ArrowWriter::try_new(&mut out, batch.schema(), None).unwrap();
    w.write(&batch).unwrap();
    w.close().unwrap();
    out
}

/// Answers every request with `body`, an ETag, and nothing on a HEAD.
fn serve(body: Vec<u8>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).is_err() {
                continue;
            }
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) if line == "\r\n" || line == "\n" => break,
                    Ok(_) => {}
                }
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\
                 content-type: application/vnd.apache.parquet\r\netag: \"p1\"\r\n\
                 connection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            if !request_line.starts_with("HEAD") {
                let _ = stream.write_all(&body);
            }
            let _ = stream.flush();
        }
    });
    addr
}

#[test]
fn a_parquet_body_loads_when_the_source_says_it_is_parquet() {
    let addr = serve(sales_parquet());
    let url = format!("http://{addr}/v1/export?path=marts/sales&fmt=parquet");
    let source = HttpSource::new(&url)
        .unwrap()
        .with_format(FileFormat::Parquet)
        .unwrap();
    assert_eq!(source.format(), FileFormat::Parquet);

    assert_eq!(
        source.schema().unwrap(),
        vec![
            ("region".to_string(), ColumnType::Text),
            ("amount".to_string(), ColumnType::Int),
        ]
    );
    let frame = source.load(builder()).unwrap();
    assert_eq!(frame.rows(), 2);
    assert_eq!(frame.value_at(1, 0).as_text(), Some("south"));
    assert_eq!(frame.value_at(1, 1).as_int(), Some(20));
    // Versioned by the server's ETag, as for CSV.
    assert_eq!(source.version().unwrap(), source.version().unwrap());

    // The columns named are the ones read, in the order named: the body is still fetched
    // whole, and the reader decodes only these.
    let narrow = HttpSource::new(&url)
        .unwrap()
        .with_format(FileFormat::Parquet)
        .unwrap()
        .with_columns(vec!["amount".to_string()]);
    assert_eq!(
        narrow.schema().unwrap(),
        vec![("amount".to_string(), ColumnType::Int)]
    );
    let frame = narrow.load(builder()).unwrap();
    assert_eq!(frame.width(), 1);
    assert_eq!(frame.value_at(1, 0).as_int(), Some(20));

    // The row limit is the Parquet reader's: refused from the footer, by name.
    let capped = HttpSource::new(&url)
        .unwrap()
        .with_format(FileFormat::Parquet)
        .unwrap()
        .with_max_rows(1);
    match capped.load(builder()) {
        Err(SourceError::Unreadable { reason, .. }) => {
            assert!(reason.contains("2 rows"), "{reason}")
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_parquet_body_read_as_csv_is_refused_rather_than_misread() {
    let addr = serve(sales_parquet());
    let source = HttpSource::new(format!("http://{addr}/data")).unwrap();
    match source.load(builder()) {
        Err(SourceError::Unreadable { reason, .. }) => {
            assert!(
                reason.contains("not UTF-8") && reason.contains("parquet"),
                "{reason}"
            )
        }
        other => panic!("{other:?}"),
    }
}
