//! The bytes of a text source, as text: decompressed when they are gzip or zstd, checked to be
//! UTF-8, a byte-order mark dropped.
//!
//! Compression is told by the first bytes, never by the name: a log shipper writes gzip under
//! `.json`, and a proxy may already have undone the `.gz` a URL ends with. Nothing is mistaken
//! for it, because neither magic number can begin UTF-8 text: `1f 8b` puts a continuation byte
//! after an ASCII one, and `28 b5` does the same. The frame a zstd stream may open with to be
//! skipped, as `pzstd` writes one, is ASCII, but with a control character no CSV or JSON begins
//! with.
//!
//! The limit is on what the bytes decompress to, held while they decompress: a file of a few
//! kilobytes that would become gigabytes costs the limit and is refused there.

use std::borrow::Cow;

use crate::file::FileFormat;

/// Why a text source could not be read as rows, before anybody has said which source it is.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TextError {
    /// What was read is not what this source reads, or is more of it than it may hold.
    Unreadable(String),
    /// Reading it again cannot help: the build or the manifest has to change.
    Misconfigured(String),
}

impl TextError {
    /// The error `source` reports.
    pub(crate) fn of(self, source: String) -> crate::SourceError {
        match self {
            TextError::Unreadable(reason) => crate::SourceError::Unreadable { source, reason },
            TextError::Misconfigured(reason) => {
                crate::SourceError::Misconfigured { source, reason }
            }
        }
    }

    /// The same error, naming the one of several texts it is about.
    pub(crate) fn within(self, name: &str) -> TextError {
        match self {
            TextError::Unreadable(why) => TextError::Unreadable(format!("`{name}`: {why}")),
            TextError::Misconfigured(why) => TextError::Misconfigured(format!("`{name}`: {why}")),
        }
    }
}

/// A compression this reads, by the bytes it begins with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Codec {
    Gzip,
    Zstd,
}

impl Codec {
    /// How many bytes [`Codec::of`] needs to see.
    pub(crate) const MAGIC: usize = 4;

    /// The compression `bytes` begin with, or `None` for bytes that are not compressed.
    pub(crate) fn of(bytes: &[u8]) -> Option<Codec> {
        if bytes.starts_with(&[0x1f, 0x8b]) {
            Some(Codec::Gzip)
        } else if bytes.starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
            || matches!(bytes, [0x50..=0x5f, 0x2a, 0x4d, 0x18, ..])
        {
            Some(Codec::Zstd)
        } else {
            None
        }
    }

    fn name(self) -> &'static str {
        match self {
            Codec::Gzip => "gzip",
            Codec::Zstd => "zstd",
        }
    }
}

/// `bytes` as text, borrowed when they were not compressed. `format` is what the text will be
/// read as, for the error; `limit` is the most bytes of text to accept, and `None` accepts any
/// amount, which is only ever asked of bytes that are not compressed.
pub(crate) fn decode(
    bytes: &[u8],
    format: FileFormat,
    limit: Option<u64>,
) -> Result<Cow<'_, str>, TextError> {
    let limit = limit.unwrap_or(u64::MAX);
    match Codec::of(bytes) {
        None => {
            if bytes.len() as u64 > limit {
                return Err(TextError::Unreadable(format!(
                    "it is {} bytes, over this source's limit of {limit} bytes",
                    bytes.len()
                )));
            }
            let text = std::str::from_utf8(bytes).map_err(|_| not_text(bytes, format))?;
            Ok(Cow::Borrowed(without_mark(text)))
        }
        Some(codec) => {
            let bytes = decompress(bytes, codec, limit)?;
            match String::from_utf8(bytes) {
                Ok(text) if without_mark(&text).len() == text.len() => Ok(Cow::Owned(text)),
                Ok(text) => Ok(Cow::Owned(without_mark(&text).to_string())),
                Err(e) => Err(not_text(e.as_bytes(), format)),
            }
        }
    }
}

/// Without the byte-order mark a Windows program puts first, which is no part of a column's
/// name or of a JSON document.
pub(crate) fn without_mark(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

fn not_text(bytes: &[u8], format: FileFormat) -> TextError {
    TextError::Unreadable(
        if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
            format!("it is UTF-16, not UTF-8 text; save it as UTF-8 to read it as {format}")
        } else {
            format!(
                "it is not UTF-8 text; a {format} source reads text (`format = \"parquet\"` reads \
                 Parquet)"
            )
        },
    )
}

/// Every member of a gzip file, or every frame of a zstd one: what `cat a.gz b.gz` and a log
/// shipper's appends produce, read to the end rather than to the end of the first.
#[cfg(feature = "compressed")]
fn decompress(bytes: &[u8], codec: Codec, limit: u64) -> Result<Vec<u8>, TextError> {
    use std::io::Read;

    let mut out = Vec::new();
    // One byte past the limit is enough to know it was passed.
    let most = limit.saturating_add(1);
    let read = match codec {
        Codec::Gzip => flate2::bufread::MultiGzDecoder::new(bytes)
            .take(most)
            .read_to_end(&mut out),
        Codec::Zstd => zstd::stream::read::Decoder::with_buffer(bytes)
            .and_then(|decoder| decoder.take(most).read_to_end(&mut out)),
    };
    if out.len() as u64 > limit {
        return Err(TextError::Unreadable(format!(
            "its {} decompresses to more than this source's limit of {limit} bytes",
            codec.name()
        )));
    }
    read.map_err(|e| {
        TextError::Unreadable(format!("its {} is damaged or cut short: {e}", codec.name()))
    })?;
    Ok(out)
}

#[cfg(not(feature = "compressed"))]
fn decompress(_bytes: &[u8], codec: Codec, _limit: u64) -> Result<Vec<u8>, TextError> {
    Err(TextError::Misconfigured(format!(
        "it is compressed with {}, and this build cannot read that: it was compiled without the \
         `compressed` feature (`cargo build --features compressed`)",
        codec.name()
    )))
}
