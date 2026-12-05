//! What a Parquet load actually allocates, measured — not the frame it ends with, but the peak
//! along the way, by a global allocator that counts every byte asked for.
//!
//! The bound the reader keeps (`src/parquet.rs`, "How a load stays bounded"): the frame at most
//! the limit, the footer's parse within a quarter of it, the pages decoding holds at once within
//! another quarter, and a batch within a sixteenth. A file that would need more is refused
//! before the allocation, by name. So for every file here, admitted or refused, the peak above
//! what was allocated before the load stays under twice the limit — and a file refused from its
//! footer or its page headers costs next to nothing.
//!
//! One test, so that nothing else in this binary allocates while it measures.

#![cfg(feature = "parquet")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use ::parquet::arrow::ArrowWriter;
use ::parquet::basic::{Compression, ZstdLevel};
use ::parquet::file::metadata::ParquetMetaDataReader;
use ::parquet::file::properties::WriterProperties;
use arrow_array::types::Int32Type;
use arrow_array::{ArrayRef, DictionaryArray, Int32Array, Int64Array, RecordBatch, StringArray};
use bytes::Bytes;
use dagpane_connect::parquet::{self, Limits, ParquetError};
use dagpane_core::frame::{Frame, FrameBuilder, TableBuilder};
use dagpane_frame_arrow::ArrowFrameBuilder;

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(by: usize) {
    let now = CURRENT.fetch_add(by, Ordering::Relaxed) + by;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

// SAFETY: every call is passed straight to the system allocator; the counters only observe.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            grew(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            grew(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            // A realloc that moves holds both for a moment: counted as such.
            let now = CURRENT.load(Ordering::Relaxed);
            PEAK.fetch_max(now + new_size, Ordering::Relaxed);
            if new_size >= layout.size() {
                CURRENT.fetch_add(new_size - layout.size(), Ordering::Relaxed);
            } else {
                CURRENT.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
            }
        }
        p
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const MIB: u64 = 1024 * 1024;

/// Run `f` and return its result and the most it had allocated at once above where it started.
fn peak_of<T>(f: impl FnOnce() -> T) -> (T, u64) {
    let base = CURRENT.load(Ordering::Relaxed);
    PEAK.store(base, Ordering::Relaxed);
    let out = f();
    let peak = PEAK.load(Ordering::Relaxed);
    (out, peak.saturating_sub(base) as u64)
}

fn write(batch: &RecordBatch, props: WriterProperties) -> Bytes {
    let mut out = Vec::new();
    let mut w = ArrowWriter::try_new(&mut out, batch.schema(), Some(props)).unwrap();
    w.write(batch).unwrap();
    w.close().unwrap();
    Bytes::from(out)
}

fn text(name: &str, values: Vec<String>) -> RecordBatch {
    RecordBatch::try_from_iter(vec![(
        name,
        Arc::new(StringArray::from(values)) as ArrayRef,
    )])
    .unwrap()
}

/// One value on every row, built as a dictionary so that the fixture never holds it expanded:
/// the writer stores it dictionary-encoded either way.
fn repeated(name: &str, value: &str, rows: usize) -> RecordBatch {
    let keys = Int32Array::from(vec![0; rows]);
    let values = Arc::new(StringArray::from(vec![value])) as ArrayRef;
    let column = DictionaryArray::<Int32Type>::try_new(keys, values).unwrap();
    RecordBatch::try_from_iter(vec![(name, Arc::new(column) as ArrayRef)]).unwrap()
}

fn load(
    bytes: Bytes,
    max_bytes: u64,
    columns: Option<&[String]>,
    table: bool,
) -> Result<Arc<dyn Frame>, ParquetError> {
    let limits = Limits {
        max_bytes,
        ..Limits::default()
    };
    let into: Box<dyn FrameBuilder> = if table {
        Box::new(TableBuilder::new())
    } else {
        Box::new(ArrowFrameBuilder::new())
    };
    parquet::load_bytes(bytes, limits, columns, into)
}

/// One Int64 column of 200,000 values in a single ~1.6 MB zstd page, and where its header is.
fn one_big_page() -> (Bytes, usize) {
    let b = RecordBatch::try_from_iter(vec![(
        "n",
        Arc::new(Int64Array::from((0..200_000).collect::<Vec<i64>>())) as ArrayRef,
    )])
    .unwrap();
    let props = WriterProperties::builder()
        .set_compression(Compression::ZSTD(ZstdLevel::default()))
        .set_dictionary_enabled(false)
        .set_data_page_size_limit(4 * 1024 * 1024)
        .set_data_page_row_count_limit(1_000_000)
        .build();
    let bytes = write(&b, props);
    let meta = ParquetMetaDataReader::new()
        .parse_and_finish(&bytes)
        .unwrap();
    let offset = meta.row_group(0).column(0).data_page_offset() as usize;
    (bytes, offset)
}

/// The page header at `at` restated as `size` bytes decompressed (a same-length varint).
fn restate(bytes: &Bytes, at: usize, size: u64) -> Bytes {
    let zigzag = size << 1;
    let mut v = zigzag;
    let mut new = Vec::new();
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            new.push(b);
            break;
        }
        new.push(b | 0x80);
    }
    let old_len = bytes[at + 3..].iter().position(|b| b & 0x80 == 0).unwrap() + 1;
    assert_eq!(new.len(), old_len);
    let mut out = bytes.to_vec();
    out[at + 3..at + 3 + old_len].copy_from_slice(&new);
    Bytes::from(out)
}

struct Case {
    name: &'static str,
    bytes: Bytes,
    limit: u64,
    /// Whether it must load, or be refused or found malformed.
    loads: bool,
    /// The most the load may allocate at once.
    ceiling: u64,
    /// Into the reference `TableBuilder`, a string a cell, rather than the Arrow backend.
    table: bool,
    /// The columns read; every one when `None`.
    columns: Option<Vec<String>>,
    /// Read from a file on disk, rather than from bytes in hand.
    file: bool,
}

#[test]
fn a_parquet_load_allocates_within_its_bound_at_its_peak() {
    let mut cases = Vec::new();

    // A footer whose schema list claims 2³¹ − 1 elements: the parquet crate asked for 192 GiB.
    {
        let footer = [0x15, 0x02, 0x19, 0xFC, 0xFF, 0xFF, 0xFF, 0xFF, 0x07, 0x00];
        let mut file = b"PAR1".to_vec();
        file.extend_from_slice(&footer);
        file.extend_from_slice(&(footer.len() as u32).to_le_bytes());
        file.extend_from_slice(b"PAR1");
        cases.push(Case {
            name: "footer claiming 2^31 schema elements",
            bytes: Bytes::from(file),
            limit: 256 * MIB,
            loads: false,
            ceiling: 64 * 1024,
            table: false,
            columns: None,
            file: false,
        });
    }

    // A page header claiming 120 MiB: the crate reserved it, twice, before decompressing.
    let (big, at) = one_big_page();
    cases.push(Case {
        name: "page header claiming 120 MiB",
        bytes: restate(&big, at, 120 * MIB),
        limit: 16 * MIB,
        loads: false,
        ceiling: MIB,
        table: false,
        columns: None,
        file: false,
    });
    // The same page understated: the crate decompresses into the stated size and stops.
    cases.push(Case {
        name: "page header understating its page",
        bytes: restate(&big, at, 1_100_000),
        limit: 16 * MIB,
        loads: false,
        ceiling: 2 * 16 * MIB,
        table: false,
        columns: None,
        file: false,
    });
    cases.push(Case {
        name: "one 1.6 MB page, as written",
        bytes: big,
        limit: 16 * MIB,
        loads: true,
        ceiling: 2 * 16 * MIB,
        table: false,
        columns: None,
        file: false,
    });

    // One 16 KiB string on 20,000 rows: 320 MiB expanded, held as a dictionary under 8 MiB.
    cases.push(Case {
        name: "one long string repeated, dictionary",
        bytes: write(
            &repeated("note", &"x".repeat(16 * 1024), 20_000),
            WriterProperties::builder()
                .set_compression(Compression::SNAPPY)
                .build(),
        ),
        limit: 8 * MIB,
        loads: true,
        ceiling: 2 * 8 * MIB,
        table: false,
        columns: None,
        file: false,
    });

    // 12,000 distinct 1 KiB strings: past the dictionary threshold, ~12 MiB of plain text read
    // under a 16 MiB limit. A batch used to be sized as if each string were 16 bytes — 8,192
    // rows, the whole column — on top of the frame.
    cases.push(Case {
        name: "12 MiB of distinct text, plain",
        bytes: write(
            &text("code", (0..12_000).map(|i| format!("{i:01024}")).collect()),
            WriterProperties::builder()
                .set_compression(Compression::SNAPPY)
                .build(),
        ),
        limit: 16 * MIB,
        loads: true,
        ceiling: 2 * 16 * MIB,
        table: false,
        columns: None,
        file: false,
    });

    // Text that repeats unevenly: one 4 KiB value on half the rows among 5,000 short ones.
    // ~20 MiB of strings, measured from the keys and refused before the frame is built.
    {
        let long = "x".repeat(4096);
        let values = (0..10_000)
            .map(|i| {
                if i % 2 == 0 {
                    long.clone()
                } else {
                    format!("{:04}", i / 2)
                }
            })
            .collect();
        cases.push(Case {
            name: "text repeating unevenly",
            bytes: write(
                &text("note", values),
                WriterProperties::builder()
                    .set_compression(Compression::SNAPPY)
                    .build(),
            ),
            limit: 4 * MIB,
            loads: false,
            ceiling: 2 * 4 * MIB,
            table: false,
            columns: None,
            file: false,
        });
    }

    // Into a builder that holds a string a cell, the same one long string repeated is 320 MiB:
    // refused from its keys before the frame exists. Counted as the Arrow backend holds it,
    // as it once was whatever the builder, it loaded every byte of that.
    cases.push(Case {
        name: "one long string repeated, table",
        bytes: write(
            &repeated("note", &"x".repeat(16 * 1024), 20_000),
            WriterProperties::builder()
                .set_compression(Compression::SNAPPY)
                .build(),
        ),
        limit: 8 * MIB,
        loads: false,
        ceiling: MIB,
        table: true,
        columns: None,
        file: false,
    });
    // And what fits, loads: 6,000 distinct 1 KiB strings, ~6 MiB a string a cell, under 16 MiB
    // (so that arrow-rs's 1 MiB pages fit the quarter the pages may take).
    cases.push(Case {
        name: "6 MiB of distinct text, table",
        bytes: write(
            &text("code", (0..6_000).map(|i| format!("{i:01024}")).collect()),
            WriterProperties::builder()
                .set_compression(Compression::SNAPPY)
                .build(),
        ),
        limit: 16 * MIB,
        loads: true,
        ceiling: 2 * 16 * MIB,
        table: true,
        columns: None,
        file: false,
    });

    // 300 columns of 20,000 integers, each a few KB of dictionary keys on disk: ~2 MB of file
    // that decodes to 48 MB, refused whole under 16 MiB. Three of them read are 480 KB, and
    // what the other 297 would cost — their pages, their batches, their share of the frame —
    // is never allocated.
    {
        let column = Arc::new(Int64Array::from(
            (0..20_000).map(|i| i % 8).collect::<Vec<i64>>(),
        )) as ArrayRef;
        let wide =
            RecordBatch::try_from_iter((0..300).map(|c| (format!("c{c}"), Arc::clone(&column))))
                .unwrap();
        let bytes = write(
            &wide,
            WriterProperties::builder()
                .set_compression(Compression::SNAPPY)
                .build(),
        );
        assert!(bytes.len() < 4 * MIB as usize, "{}", bytes.len());
        cases.push(Case {
            name: "300 wide columns, all",
            bytes: bytes.clone(),
            limit: 16 * MIB,
            loads: false,
            ceiling: 2 * MIB,
            table: false,
            columns: None,
            file: false,
        });
        cases.push(Case {
            name: "300 wide columns, three read",
            bytes,
            limit: 16 * MIB,
            loads: true,
            ceiling: 2 * MIB,
            table: false,
            columns: Some(vec!["c299".into(), "c0".into(), "c150".into()]),
            file: false,
        });
    }

    // An 8 MB file of text nobody reads, and a small column: whole, it is refused before it is
    // read; read by the column named, the load holds that column's chunks and never the file.
    {
        let rows = 1_000;
        let notes: Vec<String> = (0..rows)
            .map(|i| {
                let mut x = (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
                (0..4 * 1024)
                    .map(|_| {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        format!("{:02x}", x as u8)
                    })
                    .collect()
            })
            .collect();
        let wide = RecordBatch::try_from_iter(vec![
            ("notes", Arc::new(StringArray::from(notes)) as ArrayRef),
            (
                "n",
                Arc::new(Int64Array::from((0..rows as i64).collect::<Vec<_>>())),
            ),
        ])
        .unwrap();
        let bytes = write(
            &wide,
            WriterProperties::builder()
                .set_compression(Compression::SNAPPY)
                .build(),
        );
        assert!(bytes.len() as u64 > 7 * MIB, "{}", bytes.len());
        cases.push(Case {
            name: "8 MB file, whole",
            bytes: bytes.clone(),
            limit: MIB,
            loads: false,
            ceiling: 64 * 1024,
            table: false,
            columns: None,
            file: true,
        });
        cases.push(Case {
            name: "8 MB file, one small column read",
            bytes,
            limit: MIB,
            loads: true,
            ceiling: 256 * 1024,
            table: false,
            columns: Some(vec!["n".into()]),
            file: true,
        });
    }

    let dir = tempfile::tempdir().unwrap();
    let mut report = String::new();
    let mut failures = Vec::new();
    for case in cases {
        let (result, peak) = if case.file {
            let path = dir.path().join("case.parquet");
            std::fs::write(&path, &case.bytes).unwrap();
            let limits = Limits {
                max_bytes: case.limit,
                ..Limits::default()
            };
            peak_of(|| {
                parquet::load_file(
                    &path,
                    limits,
                    case.columns.as_deref(),
                    Box::new(ArrowFrameBuilder::new()),
                )
                .map(|f| f.rows())
            })
        } else {
            peak_of(|| {
                load(
                    case.bytes.clone(),
                    case.limit,
                    case.columns.as_deref(),
                    case.table,
                )
                .map(|f| f.rows())
            })
        };
        let outcome = match &result {
            Ok(rows) => format!("loaded {rows} rows"),
            Err(e) => format!("{e}"),
        };
        report.push_str(&format!(
            "{:<40} limit {:>4} MiB  peak {:>10} bytes ({:>5.2}× limit)  {}\n",
            case.name,
            case.limit / MIB,
            peak,
            peak as f64 / case.limit as f64,
            outcome.chars().take(70).collect::<String>()
        ));
        if result.is_ok() != case.loads {
            failures.push(format!(
                "{}: expected loads = {}, got {outcome}",
                case.name, case.loads
            ));
        }
        if peak > case.ceiling {
            failures.push(format!(
                "{}: peak {peak} bytes over its ceiling of {} bytes",
                case.name, case.ceiling
            ));
        }
    }
    eprintln!("{report}");
    assert!(failures.is_empty(), "{}\n{report}", failures.join("\n"));
}
