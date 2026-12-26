//! Text that arrives compressed: told by its first bytes, whatever its name says, read to its
//! end, and bounded by what it becomes rather than by what it is.

use dagpane_connect::{FileSource, Source, SourceError};
use dagpane_core::frame::{FrameBuilder, TableBuilder};

fn builder() -> Box<dyn FrameBuilder> {
    Box::new(TableBuilder::new())
}

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Dir {
        Dir(tempfile::tempdir().unwrap())
    }

    fn file(&self, name: &str, bytes: &[u8]) -> FileSource {
        let path = self.0.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        FileSource::of_path(path).unwrap()
    }
}

/// `n\n1\n2\n`, by `gzip -n`.
const GZIP: [u8; 26] = [
    0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xcb, 0xe3, 0x32, 0xe4, 0x32, 0xe2,
    0x02, 0x00, 0x55, 0x70, 0x29, 0x81, 0x06, 0x00, 0x00, 0x00,
];

#[cfg(feature = "compressed")]
mod read {
    use super::*;
    use std::io::Write;

    const CSV: &str = "region,n\nnorth,1\nsouth,2\n";
    const NDJSON: &str = "{\"region\":\"north\",\"n\":1}\n{\"region\":\"south\",\"n\":2}\n";

    fn gzip(text: &str) -> Vec<u8> {
        let mut out = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        out.write_all(text.as_bytes()).unwrap();
        out.finish().unwrap()
    }

    fn zstd(text: &str) -> Vec<u8> {
        zstd::stream::encode_all(text.as_bytes(), 3).unwrap()
    }

    fn regions(source: &FileSource) -> Vec<String> {
        let frame = source.load(builder()).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(source.schema().unwrap(), frame.schema());
        assert_eq!(frame.value_at(0, 1).as_int(), Some(1));
        (0..frame.rows())
            .map(|r| frame.value_at(r, 0).as_text().unwrap().to_string())
            .collect()
    }

    fn refused(source: &FileSource) -> String {
        let err = source.load(builder()).map(drop).unwrap_err();
        assert!(matches!(err, SourceError::Unreadable { .. }), "{err:?}");
        assert_eq!(source.schema().unwrap_err(), err);
        assert_eq!(source.text().unwrap_err(), err);
        err.to_string()
    }

    #[test]
    fn what_the_name_says_is_not_what_decides() {
        let dir = Dir::new();
        for (name, bytes) in [
            ("a.csv.gz", gzip(CSV)),
            ("a.csv.zst", zstd(CSV)),
            // Compressed, and not said; said, and not compressed; said to be the other.
            ("a.csv", gzip(CSV)),
            ("b.csv", zstd(CSV)),
            ("b.csv.gz", CSV.into()),
            ("c.csv.gz", zstd(CSV)),
            ("a.json", gzip(NDJSON)),
            ("a.ndjson.zst", zstd(NDJSON)),
            ("b.ndjson.gz", NDJSON.into()),
        ] {
            let source = dir.file(name, &bytes);
            assert_eq!(regions(&source), ["north", "south"], "{name}");
            let text = source.text().unwrap();
            assert_eq!(
                text,
                if name.contains("csv") { CSV } else { NDJSON },
                "{name}"
            );
        }
        let frame = dir.file("d.csv", &GZIP).load(builder()).unwrap();
        assert_eq!(frame.value_at(1, 0).as_int(), Some(2));
    }

    /// What `pzstd` writes: ahead of each frame, one to skip that says how long it is.
    #[test]
    fn a_zstd_file_that_begins_with_a_frame_to_skip_is_read() {
        let mut bytes = Vec::new();
        for text in ["region,n\nnorth,1\n", "south,2\n"] {
            let frame = zstd(text);
            bytes.extend([0x50, 0x2a, 0x4d, 0x18, 4, 0, 0, 0]);
            bytes.extend(u32::try_from(frame.len()).unwrap().to_le_bytes());
            bytes.extend(frame);
        }
        let dir = Dir::new();
        let source = dir.file("a.csv.zst", &bytes);
        assert_eq!(regions(&source), ["north", "south"]);
    }

    #[test]
    fn every_member_and_every_frame_is_read() {
        let dir = Dir::new();
        let (first, second) = NDJSON.split_once('\n').unwrap();
        for pack in [gzip as fn(&str) -> Vec<u8>, zstd] {
            // Two texts with nothing between them, and one text cut in the middle of a row.
            let whole = [pack(first), pack(second)].concat();
            assert_eq!(regions(&dir.file("a.json", &whole)), ["north", "south"]);
            let cut = [pack(&CSV[..12]), pack(&CSV[12..]), pack("")].concat();
            assert_eq!(regions(&dir.file("a.csv", &cut)), ["north", "south"]);
        }
    }

    #[test]
    fn a_mark_and_an_encoding_are_told_from_what_was_decompressed() {
        let dir = Dir::new();
        let source = dir.file("a.csv.gz", &gzip(&format!("\u{feff}{CSV}")));
        assert_eq!(regions(&source), ["north", "south"]);
        assert_eq!(source.text().unwrap(), CSV);
        // A gzip in a gzip is not text.
        let twice = zstd::stream::encode_all(&gzip(CSV)[..], 3).unwrap();
        assert!(refused(&dir.file("b.csv", &twice)).contains("not UTF-8 text"));
    }

    #[test]
    fn a_damaged_or_unfinished_file_is_refused_and_never_read_as_its_first_rows() {
        let dir = Dir::new();
        // Text that does not shrink to nothing, so that a cut falls in the middle of it.
        let text: String = (0..5_000)
            .map(|i| format!("{{\"n\":{}}}\n", i * i))
            .collect();
        for (codec, bytes) in [("gzip", gzip(&text)), ("zstd", zstd(&text))] {
            for keep in [5, bytes.len() / 2, bytes.len() - 5, bytes.len() - 1] {
                let why = refused(&dir.file("a.json", &bytes[..keep]));
                assert!(
                    why.contains(&format!("its {codec} is damaged or cut short")),
                    "{keep} of {}: {why}",
                    bytes.len()
                );
            }
            let trailing = [&bytes[..], b"not a member"].concat();
            assert!(refused(&dir.file("b.json", &trailing)).contains("damaged"));
        }
        // Whole, with a byte of it changed: the checksum says so.
        let mut bytes = gzip(&text);
        let last = bytes.len() - 6;
        bytes[last] ^= 1;
        assert!(refused(&dir.file("c.json", &bytes)).contains("its gzip is damaged"));
    }

    /// Sixty-four megabytes of text in a few kilobytes: refused at the limit, by what it had
    /// become there, and not after all of it was in memory.
    #[test]
    fn a_file_is_bounded_by_what_it_becomes() {
        let dir = Dir::new();
        let text = format!("n\n{}\n", "0".repeat(64 << 20));
        for (codec, bytes) in [("gzip", gzip(&text)), ("zstd", zstd(&text))] {
            assert!(bytes.len() < 100_000);
            let source = dir.file("a.csv", &bytes).with_max_bytes(100_000);
            let why = refused(&source);
            assert!(
                why.contains(&format!(
                    "its {codec} decompresses to more than this source's limit of 100000 bytes"
                )),
                "{why}"
            );
        }
        // The limit is on every member together.
        let many = gzip(&"1\n".repeat(400)).repeat(3);
        assert!(refused(&dir.file("b.csv", &many).with_max_bytes(2_399)).contains("2399 bytes"));
        // And exactly at it, a file is read: 2,400 bytes of text, the first row its header.
        let source = dir.file("b.csv", &many).with_limits(1_199, 20_000);
        assert_eq!(source.load(builder()).unwrap().rows(), 1_199);
        assert_eq!(source.with_max_bytes(2_400).text().unwrap().len(), 2_400);
        // More compressed bytes than the limit are refused before any are decompressed.
        let source = dir.file("a.csv", &gzip(CSV)).with_max_bytes(20);
        assert!(refused(&source).contains("the file is"));
    }

    /// A compressed CSV was never readable before, so nothing depends on its being unbounded: it
    /// is held to the defaults as Parquet is.
    #[test]
    fn a_compressed_csv_is_bounded_whether_or_not_anybody_says_so() {
        let dir = Dir::new();
        let rows = dagpane_connect::DEFAULT_MAX_ROWS as usize + 1;
        let text = format!("n\n{}", "1\n".repeat(rows));
        let plain = dir.file("a.csv", text.as_bytes());
        assert_eq!(plain.load(builder()).unwrap().rows(), rows);
        let why = refused_rows(&dir.file("b.csv", &zstd(&text)));
        assert!(why.contains("more than 1000000 rows"), "{why}");
    }

    fn refused_rows(source: &FileSource) -> String {
        source.load(builder()).map(drop).unwrap_err().to_string()
    }
}

/// A build without the feature knows what the bytes are, and says what would read them.
#[cfg(not(feature = "compressed"))]
#[test]
fn a_build_without_the_codecs_refuses_a_compressed_file_by_name() {
    let dir = Dir::new();
    for (name, bytes, codec) in [
        ("a.csv.gz", &GZIP[..], "gzip"),
        ("a.json", &GZIP[..], "gzip"),
        ("a.csv", &[0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x00][..], "zstd"),
    ] {
        let source = dir.file(name, bytes);
        let err = source.load(builder()).map(drop).unwrap_err();
        assert!(matches!(err, SourceError::Misconfigured { .. }), "{err:?}");
        let why = err.to_string();
        assert!(
            why.contains(&format!("compressed with {codec}"))
                && why.contains("`compressed` feature"),
            "{why}"
        );
    }
    // Text under a compressed name is text.
    let source = dir.file("b.csv.gz", b"n\n1\n");
    assert_eq!(source.load(builder()).unwrap().rows(), 1);
}
