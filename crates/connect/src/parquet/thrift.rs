//! Just enough of Thrift's compact protocol to look at a Parquet file's structure before the
//! parquet crate builds anything from it.
//!
//! The crate trusts what it parses. A list header in the footer says how many elements follow,
//! and the crate reserves room for that many before reading one: a 22-byte footer claiming
//! 2³¹ schema elements asks for 192 GiB, and a failed allocation aborts the process. A page
//! header says how large the page decompresses to, and the crate allocates that much before
//! decompressing. So this module reads both first:
//!
//! - [`footer_cost`] walks the whole footer and checks every list, set and map against the
//!   bytes actually left in it (every element takes at least one), then weighs each element at
//!   the size the parquet crate builds it to. What the parse will reserve is known, and bounded,
//!   before it starts.
//! - [`page_header`] reads one page header for its sizes, its rows and its encoding, from the
//!   same bytes the crate's page reader will read.
//!
//! Neither keeps anything it reads: the walk is a count, and a page header is a handful of
//! integers.

use std::io::{self, Read};

use super::ParquetError;

/// Structs nested deeper than this are refused: a Parquet footer needs about eight levels.
const MAX_DEPTH: u32 = 32;

// What the parquet crate builds from one element of a list, rounded up. A test in this module
// fails if the crate's types outgrow them.

/// A schema element: the element itself (96 bytes), the schema tree's node and, for a leaf,
/// its column descriptor and path.
pub(super) const SCHEMA_ELEMENT: u64 = 512;
/// A row group's metadata (96 bytes).
pub(super) const ROW_GROUP: u64 = 128;
/// A column chunk's metadata (416 bytes).
pub(super) const COLUMN_CHUNK: u64 = 512;
/// A page's encoding statistics (8 bytes), which the crate folds into a bit mask by default.
pub(super) const ENCODING_STATS: u64 = 16;
/// Any other struct in a list: a key-value pair (48 bytes), a sort column, a column order.
pub(super) const STRUCT: u64 = 128;
/// Anything else in a list: a number, or the header of a string or of a nested list.
pub(super) const SCALAR: u64 = 32;

// Compact-protocol type codes.
const BOOL_TRUE: u8 = 1;
const BOOL_FALSE: u8 = 2;
const BYTE: u8 = 3;
const I16: u8 = 4;
const I32: u8 = 5;
const I64: u8 = 6;
const DOUBLE: u8 = 7;
const BINARY: u8 = 8;
const LIST: u8 = 9;
const SET: u8 = 10;
const MAP: u8 = 11;
const STRUCT_TYPE: u8 = 12;

/// A reader of compact-protocol values that refuses to read past `limit` bytes, and checks
/// every collection's count against what is left before anything is sized by it.
struct Compact<R> {
    input: R,
    consumed: u64,
    limit: u64,
    what: &'static str,
}

impl<R: Read> Compact<R> {
    fn new(input: R, limit: u64, what: &'static str) -> Self {
        Compact {
            input,
            consumed: 0,
            limit,
            what,
        }
    }

    fn left(&self) -> u64 {
        self.limit.saturating_sub(self.consumed)
    }

    fn malformed(&self, why: impl std::fmt::Display) -> ParquetError {
        ParquetError::Malformed(format!("{} {why}", self.what))
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<(), ParquetError> {
        if (buf.len() as u64) > self.left() {
            return Err(self.malformed(format_args!(
                "runs past the {} bytes it can take",
                self.limit
            )));
        }
        match self.input.read_exact(buf) {
            Ok(()) => {
                self.consumed += buf.len() as u64;
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Err(self.malformed("ends early")),
            Err(e) => Err(ParquetError::Io(e)),
        }
    }

    fn byte(&mut self) -> Result<u8, ParquetError> {
        let mut b = [0u8; 1];
        self.read(&mut b)?;
        Ok(b[0])
    }

    fn skip(&mut self, n: u64) -> Result<(), ParquetError> {
        if n > self.left() {
            return Err(self.malformed(format_args!(
                "claims {n} bytes with {} left to read",
                self.left()
            )));
        }
        let copied = io::copy(&mut (&mut self.input).take(n), &mut io::sink())?;
        if copied != n {
            return Err(self.malformed("ends early"));
        }
        self.consumed += n;
        Ok(())
    }

    fn varint(&mut self) -> Result<u64, ParquetError> {
        let mut v: u64 = 0;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            v |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(self.malformed("has a varint longer than ten bytes"))
    }

    fn zigzag(&mut self) -> Result<i64, ParquetError> {
        let v = self.varint()?;
        Ok(((v >> 1) as i64) ^ -((v & 1) as i64))
    }

    fn i32(&mut self) -> Result<i32, ParquetError> {
        let v = self.zigzag()?;
        i32::try_from(v)
            .map_err(|_| self.malformed(format_args!("has {v} where a 32-bit value goes")))
    }

    /// The next field of a struct: `None` at its end, else its id and type.
    fn field(&mut self, last: &mut i16) -> Result<Option<(i16, u8)>, ParquetError> {
        let b = self.byte()?;
        if b == 0 {
            return Ok(None);
        }
        let ty = b & 0x0f;
        let delta = i16::from(b >> 4);
        let id = if delta == 0 {
            let v = self.zigzag()?;
            i16::try_from(v).map_err(|_| self.malformed(format_args!("has field id {v}")))?
        } else {
            last.checked_add(delta)
                .ok_or_else(|| self.malformed("has a field id past 32767"))?
        };
        *last = id;
        Ok(Some((id, ty)))
    }

    /// A list or set header: its element count and element type. Every element takes at least
    /// one byte, so a count larger than what is left cannot be true — and is refused here,
    /// before anything reserves room for it.
    fn list(&mut self) -> Result<(u64, u8), ParquetError> {
        let b = self.byte()?;
        if b == 0 {
            // An empty list some writers mark with element type 0, as the parquet crate allows.
            return Ok((0, BYTE));
        }
        let ty = b & 0x0f;
        let mut n = u64::from(b >> 4);
        if n == 15 {
            n = self.varint()?;
        }
        self.count(n, 1)?;
        Ok((n, ty))
    }

    fn count(&self, n: u64, bytes_each: u64) -> Result<(), ParquetError> {
        if n > i32::MAX as u64 || n.saturating_mul(bytes_each) > self.left() {
            return Err(self.malformed(format_args!(
                "claims {n} elements with {} bytes left to hold them",
                self.left()
            )));
        }
        Ok(())
    }

    /// Skip a value of type `ty` found in a field, adding to `cost` what the parquet crate will
    /// build for the lists inside it.
    fn value(&mut self, ty: u8, at: At, depth: u32, cost: &mut u64) -> Result<(), ParquetError> {
        match ty {
            BOOL_TRUE | BOOL_FALSE => Ok(()),
            _ => self.element(ty, at, depth, cost),
        }
    }

    /// Skip a value of type `ty` as it appears in a collection, where a bool takes a byte.
    fn element(&mut self, ty: u8, at: At, depth: u32, cost: &mut u64) -> Result<(), ParquetError> {
        // Checked here, on every collection and not only on structs: a list of lists nests a
        // level a byte, and recursing without a floor overflows the stack, which aborts.
        if depth > MAX_DEPTH {
            return Err(self.malformed(format_args!("nests deeper than {MAX_DEPTH} levels")));
        }
        match ty {
            BOOL_TRUE | BOOL_FALSE | BYTE => self.skip(1),
            I16 | I32 | I64 => self.varint().map(drop),
            DOUBLE => self.skip(8),
            BINARY => {
                let n = self.varint()?;
                self.skip(n)
            }
            LIST | SET => {
                let (n, et) = self.list()?;
                let weight = if et == STRUCT_TYPE {
                    at.weight()
                } else {
                    SCALAR
                };
                *cost = cost.saturating_add(n.saturating_mul(weight));
                for _ in 0..n {
                    self.element(et, at, depth + 1, cost)?;
                }
                Ok(())
            }
            MAP => {
                let n = self.varint()?;
                self.count(n, 2)?;
                if n > 0 {
                    let kv = self.byte()?;
                    *cost = cost.saturating_add(n.saturating_mul(2 * SCALAR));
                    for _ in 0..n {
                        self.element(kv >> 4, At::Other, depth + 1, cost)?;
                        self.element(kv & 0x0f, At::Other, depth + 1, cost)?;
                    }
                }
                Ok(())
            }
            STRUCT_TYPE => self.structure(at, depth + 1, cost),
            other => Err(self.malformed(format_args!("has a value of unknown type {other}"))),
        }
    }

    fn structure(&mut self, at: At, depth: u32, cost: &mut u64) -> Result<(), ParquetError> {
        if depth > MAX_DEPTH {
            return Err(self.malformed(format_args!("nests deeper than {MAX_DEPTH} levels")));
        }
        let mut last = 0i16;
        while let Some((id, ty)) = self.field(&mut last)? {
            self.value(ty, at.inner(id), depth, cost)?;
        }
        Ok(())
    }
}

/// Where in a footer a struct sits, as far as the parquet crate's allocations care: it decides
/// what an element of a list of structs found there costs.
#[derive(Clone, Copy, Debug, PartialEq)]
enum At {
    /// `FileMetaData` itself.
    File,
    /// Inside `FileMetaData.schema`: each element a schema element.
    Schema,
    /// Inside `FileMetaData.row_groups`: each element a row group.
    RowGroup,
    /// Inside `RowGroup.columns`: each element a column chunk.
    ColumnChunk,
    /// `ColumnChunk.meta_data`.
    ColumnMeta,
    /// Inside `ColumnMetaData.encoding_stats`.
    EncodingStats,
    /// Anything else.
    Other,
}

impl At {
    /// What a struct found in field `id` of a struct here is.
    fn inner(self, id: i16) -> At {
        match (self, id) {
            (At::File, 2) => At::Schema,
            (At::File, 4) => At::RowGroup,
            (At::RowGroup, 1) => At::ColumnChunk,
            (At::ColumnChunk, 3) => At::ColumnMeta,
            (At::ColumnMeta, 13) => At::EncodingStats,
            _ => At::Other,
        }
    }

    /// What one struct element of a list in this position costs once parsed.
    fn weight(self) -> u64 {
        match self {
            At::Schema => SCHEMA_ELEMENT,
            At::RowGroup => ROW_GROUP,
            At::ColumnChunk => COLUMN_CHUNK,
            At::EncodingStats => ENCODING_STATS,
            At::File | At::ColumnMeta | At::Other => STRUCT,
        }
    }
}

/// What parsing `footer` (the Thrift-encoded `FileMetaData`, without the length and magic that
/// follow it) will make the parquet crate reserve: the bytes themselves, plus every list
/// element at the size the crate builds it to.
///
/// # Errors
///
/// [`ParquetError::Malformed`] when the footer is not a well-formed struct, a collection claims
/// more elements than the bytes left could hold, or structs nest past [`MAX_DEPTH`].
pub(super) fn footer_cost(footer: &[u8]) -> Result<u64, ParquetError> {
    let mut c = Compact::new(footer, footer.len() as u64, "the footer");
    let mut cost = footer.len() as u64;
    c.structure(At::File, 0, &mut cost)?;
    Ok(cost)
}

/// Page types.
pub(super) const DATA_PAGE: i32 = 0;
pub(super) const INDEX_PAGE: i32 = 1;
pub(super) const DICTIONARY_PAGE: i32 = 2;
pub(super) const DATA_PAGE_V2: i32 = 3;

/// Encodings a data page can name that matter here.
pub(super) const PLAIN_DICTIONARY: i32 = 2;
pub(super) const DELTA_BYTE_ARRAY: i32 = 7;
pub(super) const RLE_DICTIONARY: i32 = 8;

/// What one page header says, as far as memory goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PageHeader {
    pub page_type: i32,
    /// Bytes after decompression, as the header states them.
    pub uncompressed: u64,
    /// Bytes in the file after the header.
    pub compressed: u64,
    /// Bytes of the header itself.
    pub header_len: u64,
    /// For a data page, its rows (version 1: its values, which for a flat column are its rows);
    /// for a dictionary page, its values.
    pub values: u64,
    /// A data page's encoding; `None` for other pages.
    pub encoding: Option<i32>,
    /// False only for a version-2 data page stored uncompressed whatever the column's codec.
    pub compressed_body: bool,
}

/// Read one page header from `input`, reading at most `limit` bytes.
///
/// # Errors
///
/// [`ParquetError::Malformed`] when the header is not well formed, is longer than `limit`,
/// states a negative size, names a field twice, or lacks the sub-header its type requires;
/// [`ParquetError::Io`] when the input cannot be read.
pub(super) fn page_header(input: impl Read, limit: u64) -> Result<PageHeader, ParquetError> {
    let mut c = Compact::new(input, limit, "a page header");
    let mut ignored = 0u64;
    let mut seen = 0u16;
    let mut first = |c: &Compact<_>, id: i16| -> Result<(), ParquetError> {
        let bit = 1u16 << id;
        if seen & bit != 0 {
            return Err(c.malformed(format_args!("names field {id} twice")));
        }
        seen |= bit;
        Ok(())
    };
    let (mut page_type, mut uncompressed, mut compressed) = (None, None, None);
    let (mut values, mut encoding, mut compressed_body) = (None, None, true);
    let mut last = 0i16;
    while let Some((id, ty)) = c.field(&mut last)? {
        match (id, ty) {
            (1, I32) => {
                first(&c, 1)?;
                page_type = Some(c.i32()?);
            }
            (2, I32) => {
                first(&c, 2)?;
                uncompressed = Some(c.i32()?);
            }
            (3, I32) => {
                first(&c, 3)?;
                compressed = Some(c.i32()?);
            }
            // DataPageHeader { 1: num_values, 2: encoding, ... }
            (5, STRUCT_TYPE) => {
                first(&c, 5)?;
                let (n, e, _) = sub_header(&mut c, &[1], &[2], None)?;
                values = n;
                encoding = e;
            }
            // DictionaryPageHeader { 1: num_values, 2: encoding, 3: is_sorted }
            (7, STRUCT_TYPE) => {
                first(&c, 7)?;
                let (n, _, _) = sub_header(&mut c, &[1], &[], None)?;
                values = n;
            }
            // DataPageHeaderV2 { 1: num_values, 2: num_nulls, 3: num_rows, 4: encoding, ...,
            // 7: is_compressed }
            (8, STRUCT_TYPE) => {
                first(&c, 8)?;
                let (n, e, body) = sub_header(&mut c, &[3], &[4], Some(7))?;
                values = n;
                encoding = e;
                compressed_body = body.unwrap_or(true);
            }
            (1..=3 | 5 | 7 | 8, _) => {
                return Err(c.malformed(format_args!("has field {id} of the wrong type")))
            }
            _ => c.value(ty, At::Other, 0, &mut ignored)?,
        }
    }
    let (Some(page_type), Some(uncompressed), Some(compressed)) =
        (page_type, uncompressed, compressed)
    else {
        return Err(c.malformed("lacks its type or one of its sizes"));
    };
    let size = |c: &Compact<_>, v: i32| {
        u64::try_from(v).map_err(|_| c.malformed(format_args!("states a size of {v}")))
    };
    let (uncompressed, compressed) = (size(&c, uncompressed)?, size(&c, compressed)?);
    let values = match (page_type, values) {
        (DATA_PAGE | DATA_PAGE_V2 | DICTIONARY_PAGE, Some(v)) => {
            u64::try_from(v).map_err(|_| c.malformed(format_args!("counts {v} values")))?
        }
        (DATA_PAGE | DATA_PAGE_V2 | DICTIONARY_PAGE, None) => {
            return Err(c.malformed(format_args!("of type {page_type} lacks its sub-header")))
        }
        (INDEX_PAGE, _) => 0,
        (other, _) => return Err(c.malformed(format_args!("has unknown page type {other}"))),
    };
    Ok(PageHeader {
        page_type,
        uncompressed,
        compressed,
        header_len: c.consumed,
        values,
        encoding: if page_type == DICTIONARY_PAGE {
            None
        } else {
            encoding
        },
        compressed_body,
    })
}

/// What a page's sub-header says: its count, its encoding and its flag, each if present.
type SubHeader = (Option<i32>, Option<i32>, Option<bool>);

/// Read a page's sub-header for the count in one of `count_ids`, the encoding in one of
/// `encoding_ids`, and the boolean in `flag_id`; skip everything else.
fn sub_header<R: Read>(
    c: &mut Compact<R>,
    count_ids: &[i16],
    encoding_ids: &[i16],
    flag_id: Option<i16>,
) -> Result<SubHeader, ParquetError> {
    let (mut count, mut encoding, mut flag) = (None, None, None);
    let mut ignored = 0u64;
    let mut last = 0i16;
    while let Some((id, ty)) = c.field(&mut last)? {
        if count_ids.contains(&id) && ty == I32 {
            if count.replace(c.i32()?).is_some() {
                return Err(c.malformed(format_args!("names its count twice")));
            }
        } else if encoding_ids.contains(&id) && ty == I32 {
            if encoding.replace(c.i32()?).is_some() {
                return Err(c.malformed(format_args!("names its encoding twice")));
            }
        } else if flag_id == Some(id) && matches!(ty, BOOL_TRUE | BOOL_FALSE) {
            if flag.replace(ty == BOOL_TRUE).is_some() {
                return Err(c.malformed(format_args!("names field {id} twice")));
            }
        } else {
            c.value(ty, At::Other, 1, &mut ignored)?;
        }
    }
    Ok((count, encoding, flag))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A compact-protocol writer, enough to build what the tests need.
    #[derive(Default)]
    struct W(Vec<u8>, Vec<i16>);

    impl W {
        fn varint(&mut self, mut v: u64) -> &mut Self {
            loop {
                let b = (v & 0x7f) as u8;
                v >>= 7;
                if v == 0 {
                    self.0.push(b);
                    return self;
                }
                self.0.push(b | 0x80);
            }
        }
        /// A field header in its short form, which every field here fits.
        fn field(&mut self, id: i16, ty: u8) -> &mut Self {
            let last = self.1.last().copied().unwrap_or(0);
            let delta = id - last;
            assert!((1..=15).contains(&delta));
            self.0.push(((delta as u8) << 4) | ty);
            if let Some(l) = self.1.last_mut() {
                *l = id;
            }
            self
        }
        fn i32(&mut self, id: i16, v: i32) -> &mut Self {
            self.field(id, I32);
            self.varint((((v as i64) << 1) ^ ((v as i64) >> 63)) as u64)
        }
        fn begin(&mut self, id: i16) -> &mut Self {
            self.field(id, STRUCT_TYPE);
            self.1.push(0);
            self
        }
        fn end(&mut self) -> &mut Self {
            self.0.push(0);
            self.1.pop();
            self
        }
    }

    fn data_page(uncompressed: i32, compressed: i32, rows: i32, encoding: i32) -> Vec<u8> {
        let mut w = W::default();
        w.1.push(0);
        w.i32(1, DATA_PAGE)
            .i32(2, uncompressed)
            .i32(3, compressed)
            .begin(5)
            .i32(1, rows)
            .i32(2, encoding)
            .i32(3, 3)
            .i32(4, 3)
            .end()
            .end();
        w.0
    }

    #[test]
    fn a_page_header_is_read_for_its_sizes_rows_and_encoding() {
        let bytes = data_page(1_048_576, 4_000, 9_000, 0);
        let h = page_header(&bytes[..], 1024).unwrap();
        assert_eq!(
            h,
            PageHeader {
                page_type: DATA_PAGE,
                uncompressed: 1_048_576,
                compressed: 4_000,
                header_len: bytes.len() as u64,
                values: 9_000,
                encoding: Some(0),
                compressed_body: true,
            }
        );
    }

    #[test]
    fn a_page_header_that_lies_or_breaks_is_malformed_not_believed() {
        let refused = |bytes: &[u8], limit: u64| match page_header(bytes, limit) {
            Err(ParquetError::Malformed(why)) => why,
            other => panic!("{other:?}"),
        };
        // A negative size.
        assert!(refused(&data_page(-1, 10, 1, 0), 1024).contains("size of -1"));
        // Longer than it may be.
        let bytes = data_page(10, 10, 1, 0);
        assert!(refused(&bytes, 4).contains("runs past"));
        // Cut short.
        assert!(refused(&bytes[..bytes.len() - 2], 1024).contains("ends early"));
        // A size named twice — fields 1, 2, 3, then field 2 again in the long form: which one
        // the parquet crate believes is its business, so neither is believed here.
        let twice = [0x15, 0x00, 0x15, 0x14, 0x15, 0x14, 0x05, 0x04, 0x02, 0x00];
        assert!(refused(&twice, 1024).contains("field 2 twice"));
        // A data page without its sub-header.
        let mut w = W::default();
        w.1.push(0);
        w.i32(1, DATA_PAGE).i32(2, 10).i32(3, 10).end();
        assert!(refused(&w.0, 1024).contains("sub-header"));
    }

    #[test]
    fn a_footer_list_larger_than_its_bytes_is_refused_before_anything_is_reserved() {
        // FileMetaData { 1: version = 1, 2: schema = list<struct> of 2³¹ − 1 elements }: the
        // 22-byte file that made the parquet crate ask for 192 GiB.
        let footer = [0x15, 0x02, 0x19, 0xFC, 0xFF, 0xFF, 0xFF, 0xFF, 0x07, 0x00];
        match footer_cost(&footer) {
            Err(ParquetError::Malformed(why)) => assert!(why.contains("2147483647"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_footer_is_costed_at_what_the_parse_builds() {
        // FileMetaData { 2: schema = [ {}, {} ], 4: row_groups = [ { 1: columns = [ {}, {}, {} ] } ] }
        let footer = [
            0x29, 0x2C, 0x00, 0x00, // field 2: list of 2 structs, each empty
            0x29, 0x1C, // field 4: list of 1 struct
            0x19, 0x3C, 0x00, 0x00, 0x00, // its field 1: list of 3 empty structs
            0x00, // end of the row group
            0x00, // end of FileMetaData
        ];
        let cost = footer_cost(&footer).unwrap();
        assert_eq!(
            cost,
            footer.len() as u64 + 2 * SCHEMA_ELEMENT + ROW_GROUP + 3 * COLUMN_CHUNK
        );
        // Nesting has a floor, so a deep footer cannot exhaust the stack.
        // Forty structs, each the first field of the one before, then their forty-one ends.
        let mut deep = vec![0x1Cu8; 40];
        deep.extend(std::iter::repeat_n(0u8, 41));
        assert!(matches!(
            footer_cost(&deep),
            Err(ParquetError::Malformed(why)) if why.contains("deeper")
        ));
    }

    /// Lists nest one byte a level — `0x19` is "one element, itself a list" — so depth is
    /// checked on every collection, not only on structs: unchecked, a footer of a few hundred
    /// thousand of them recursed until the stack overflowed, which aborts the process.
    #[test]
    fn nested_collections_are_refused_past_the_depth_not_recursed_into() {
        let mut footer = vec![0x19u8]; // FileMetaData field 1, a list
        footer.extend(std::iter::repeat_n(0x19u8, 200_000));
        match footer_cost(&footer) {
            Err(ParquetError::Malformed(why)) => assert!(why.contains("deeper"), "{why}"),
            other => panic!("{other:?}"),
        }
        // Maps too: one entry whose key is a map, and so on.
        let mut footer = vec![0x1Bu8]; // field 1, a map
        for _ in 0..200_000 {
            footer.extend([0x01, 0xBB]); // one entry, key and value both maps
        }
        assert!(matches!(
            footer_cost(&footer),
            Err(ParquetError::Malformed(why)) if why.contains("deeper")
        ));
        // And through a page header's unknown fields, which are skipped the same way.
        let mut skipped = vec![0x15, 0x00, 0x15, 0x00, 0x15, 0x00]; // type, sizes
        skipped.push(0x69); // field 9, unknown, a list
        skipped.extend(std::iter::repeat_n(0x19u8, 200_000));
        assert!(matches!(
            page_header(&skipped[..], 1 << 20),
            Err(ParquetError::Malformed(why)) if why.contains("deeper")
        ));
    }

    #[test]
    fn the_weights_cover_what_the_parquet_crate_builds() {
        use ::parquet::file::metadata::{
            ColumnChunkMetaData, KeyValue, PageEncodingStats, RowGroupMetaData, SortingColumn,
        };
        use std::mem::size_of;
        assert!(size_of::<ColumnChunkMetaData>() as u64 <= COLUMN_CHUNK);
        assert!(size_of::<RowGroupMetaData>() as u64 <= ROW_GROUP);
        assert!(size_of::<KeyValue>() as u64 <= STRUCT);
        assert!(size_of::<SortingColumn>() as u64 <= STRUCT);
        assert!(size_of::<PageEncodingStats>() as u64 <= ENCODING_STATS);
        // A schema element (96 bytes, private to the crate) plus the tree node it becomes.
        assert!(96 + size_of::<::parquet::schema::types::Type>() as u64 <= SCHEMA_ELEMENT);
    }
}
