//! What a Postgres column is here, and one cell of it read from the wire.
//!
//! There are four column types, and a database has some fifty. What one of the four holds is read
//! as it is: a date is the text its axis reads, an amount the float nearest it. What none of them
//! does — a document, an array, an interval — is refused by the column's name, with what to write
//! in the query, because a table that was quietly not what the database holds is worse than one
//! that does not load.

use std::fmt::Write;

use dagpane_core::frame::FrameBuilder;
use dagpane_core::ColumnType;
use tokio_postgres::types::{FromSql, Kind, Type};
use tokio_postgres::{Column, Row};

use super::float_of;
use crate::calendar::{iso_date, iso_time, iso_timestamp};

/// Days from 1970-01-01, which is where [`crate::calendar`] counts from, to 2000-01-01, which is
/// where Postgres does.
const TO_2000: i64 = 10_957;
const MICROS: i64 = 1_000_000;

/// How a column is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reads {
    Int2,
    Int4,
    Int8,
    Float4,
    Float8,
    Bool,
    /// What is text on the wire: an enum's value is, and a `citext`.
    Text,
    /// A `numeric` declared with no digits after the point.
    Whole,
    /// Any other `numeric`.
    Decimal,
    Date,
    Time,
    /// `utc` when it is a `timestamptz`, which the wire carries in UTC whatever the session's zone.
    Timestamp {
        utc: bool,
    },
    Uuid,
}

impl Reads {
    pub(super) fn of(column: &Column) -> Option<Reads> {
        // The scale is the low 16 bits of a modifier that is offset by the length of a header, and
        // there is none on what was worked out: a `sum` is a `numeric` of any scale.
        let whole = column.type_modifier() >= 4 && (column.type_modifier() - 4) & 0xffff == 0;
        Reads::of_type(column.type_(), whole)
    }

    fn of_type(ty: &Type, whole: bool) -> Option<Reads> {
        Some(match *ty {
            Type::INT2 => Reads::Int2,
            Type::INT4 => Reads::Int4,
            Type::INT8 => Reads::Int8,
            Type::FLOAT4 => Reads::Float4,
            Type::FLOAT8 => Reads::Float8,
            Type::BOOL => Reads::Bool,
            Type::TEXT | Type::VARCHAR | Type::BPCHAR | Type::NAME => Reads::Text,
            Type::NUMERIC if whole => Reads::Whole,
            Type::NUMERIC => Reads::Decimal,
            Type::DATE => Reads::Date,
            Type::TIME => Reads::Time,
            Type::TIMESTAMP => Reads::Timestamp { utc: false },
            Type::TIMESTAMPTZ => Reads::Timestamp { utc: true },
            Type::UUID => Reads::Uuid,
            _ => match ty.kind() {
                Kind::Enum(_) => Reads::Text,
                Kind::Domain(of) => return Reads::of_type(of, whole),
                Kind::Simple if ty.name() == "citext" => Reads::Text,
                _ => return None,
            },
        })
    }

    pub(super) fn column_type(self) -> ColumnType {
        match self {
            Reads::Int2 | Reads::Int4 | Reads::Int8 | Reads::Whole => ColumnType::Int,
            Reads::Float4 | Reads::Float8 | Reads::Decimal => ColumnType::Float,
            Reads::Bool => ColumnType::Bool,
            Reads::Text | Reads::Date | Reads::Time | Reads::Timestamp { .. } | Reads::Uuid => {
                ColumnType::Text
            }
        }
    }

    /// One cell, or what is wrong with it: what follows the column's name. `scratch` is where text
    /// is written, one for a whole read.
    pub(super) fn push(
        self,
        into: &mut dyn FrameBuilder,
        col: usize,
        row: &Row,
        i: usize,
        scratch: &mut String,
    ) -> Result<(), String> {
        let name = row.columns()[i].name();
        let bytes = row
            .try_get::<_, Option<Wire<'_>>>(i)
            .map_err(|e| format!("could not be read: {e}"))?
            .map(|wire| wire.0);
        let Some(bytes) = bytes else {
            match self.column_type() {
                ColumnType::Int => into.push_int(col, None),
                ColumnType::Float => into.push_float(col, None),
                ColumnType::Bool => into.push_bool(col, None),
                ColumnType::Text => into.push_text(col, None),
            }
            return Ok(());
        };
        let short = || "holds something that is not what its type says".to_string();
        scratch.clear();
        match self {
            Reads::Int2 => into.push_int(col, Some(i16::from_be_bytes(whole(bytes)?).into())),
            Reads::Int4 => into.push_int(col, Some(i32::from_be_bytes(whole(bytes)?).into())),
            Reads::Int8 => into.push_int(col, Some(i64::from_be_bytes(whole(bytes)?))),
            Reads::Float4 => into.push_float(col, Some(f32::from_be_bytes(whole(bytes)?).into())),
            Reads::Float8 => into.push_float(col, Some(f64::from_be_bytes(whole(bytes)?))),
            Reads::Bool => into.push_bool(col, Some(whole::<1>(bytes)?[0] != 0)),
            Reads::Text => {
                let text = std::str::from_utf8(bytes)
                    .map_err(|_| "holds text that is not UTF-8".to_string())?;
                into.push_text(col, Some(text));
            }
            Reads::Whole => {
                numeric(bytes, scratch).ok_or_else(short)?;
                let int = scratch.parse().map_err(|_| {
                    format!(
                        "holds {}, which is not an int of 64 bits; select it as `{name}::text`",
                        crate::text::capped(scratch, 40)
                    )
                })?;
                into.push_int(col, Some(int));
            }
            Reads::Decimal => {
                numeric(bytes, scratch).ok_or_else(short)?;
                let float = float_of(
                    scratch,
                    &format!("{name}::float8"),
                    &format!("{name}::text"),
                );
                into.push_float(col, Some(float?));
            }
            Reads::Date => {
                let days = i32::from_be_bytes(whole(bytes)?);
                match days {
                    i32::MAX => scratch.push_str("infinity"),
                    i32::MIN => scratch.push_str("-infinity"),
                    _ => iso_date(scratch, i64::from(days) + TO_2000),
                }
                into.push_text(col, Some(scratch));
            }
            Reads::Time => {
                let micros = i64::from_be_bytes(whole(bytes)?);
                iso_time(scratch, micros / MICROS, micros % MICROS, 6);
                into.push_text(col, Some(scratch));
            }
            Reads::Timestamp { utc } => {
                match i64::from_be_bytes(whole(bytes)?) {
                    i64::MAX => scratch.push_str("infinity"),
                    i64::MIN => scratch.push_str("-infinity"),
                    micros => {
                        // The last times Postgres has are past what counting from 1970 leaves
                        // room for.
                        let since_1970 = micros
                            .checked_add(TO_2000 * 86_400 * MICROS)
                            .ok_or_else(short)?;
                        iso_timestamp(scratch, since_1970, MICROS, 6, utc);
                    }
                }
                into.push_text(col, Some(scratch));
            }
            Reads::Uuid => {
                for (i, byte) in whole::<16>(bytes)?.iter().enumerate() {
                    if matches!(i, 4 | 6 | 8 | 10) {
                        scratch.push('-');
                    }
                    let _ = write!(scratch, "{byte:02x}");
                }
                into.push_text(col, Some(scratch));
            }
        }
        Ok(())
    }
}

/// The bytes of a cell, whatever its type: [`Reads`] has already said how they are read.
struct Wire<'a>(&'a [u8]);

impl<'a> FromSql<'a> for Wire<'a> {
    fn from_sql(
        _: &Type,
        raw: &'a [u8],
    ) -> Result<Wire<'a>, Box<dyn std::error::Error + Sync + Send>> {
        Ok(Wire(raw))
    }

    fn accepts(_: &Type) -> bool {
        true
    }
}

fn whole<const N: usize>(bytes: &[u8]) -> Result<[u8; N], String> {
    bytes
        .try_into()
        .map_err(|_| "holds something that is not what its type says".to_string())
}

/// A `numeric` as it would be written: four digits at a time, the point somewhere among them.
/// `None` for what is not one.
fn numeric(bytes: &[u8], out: &mut String) -> Option<()> {
    let mut parts = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]));
    let groups = usize::from(parts.next()?);
    let weight = i32::from(parts.next()? as i16);
    let sign = parts.next()?;
    let scale = usize::from(parts.next()?);
    if bytes.len() != 8 + 2 * groups {
        return None;
    }
    match sign {
        0x0000 => {}
        0x4000 => out.push('-'),
        0xc000 => out.push_str("NaN"),
        0xd000 => out.push_str("inf"),
        0xf000 => out.push_str("-inf"),
        _ => return None,
    }
    if sign & 0x8000 != 0 {
        return Some(());
    }
    let digits: Vec<u16> = parts.collect();
    if digits.iter().any(|d| *d > 9999) {
        return None;
    }
    // The group whose last digit is so many groups before the point.
    let group = |place: i32| {
        usize::try_from(weight - place)
            .ok()
            .and_then(|i| digits.get(i))
            .copied()
            .unwrap_or(0)
    };
    let _ = write!(out, "{}", group(weight.max(0)));
    for place in (0..weight).rev() {
        let _ = write!(out, "{:04}", group(place));
    }
    if scale > 0 {
        out.push('.');
        let end = out.len() + scale;
        for place in 1..=scale.div_ceil(4) as i32 {
            let _ = write!(out, "{:04}", group(-place));
        }
        out.truncate(end);
    }
    Some(())
}

/// What to tell somebody whose column this source will not read.
///
/// The advice is the message. "Unsupported type" sends a person to the source of this crate;
/// the exact expression to paste sends them back to their own query.
pub(super) fn unmapped(name: &str, ty: &Type) -> String {
    format!(
        "column {name:?} is `{}`, which is not one of this runtime's four column types \
         (int, float, bool, text); select what is wanted of it, or all of it as `{name}::text`",
        ty.name()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the server sends one.
    fn wire(weight: i16, sign: u16, scale: u16, digits: &[u16]) -> Vec<u8> {
        [digits.len() as u16, weight as u16, sign, scale]
            .iter()
            .chain(digits)
            .flat_map(|part| part.to_be_bytes())
            .collect()
    }

    #[test]
    fn a_numeric_is_written_as_the_database_writes_it() {
        for (weight, sign, scale, digits, says) in [
            (0, 0, 0, &[][..], "0"),
            (0, 0, 2, &[], "0.00"),
            (0, 0, 2, &[12, 3400], "12.34"),
            (0, 0x4000, 1, &[7, 5000], "-7.5"),
            (1, 0, 0, &[1, 2345], "12345"),
            // Groups of nothing are not sent, before the point or after it.
            (2, 0, 0, &[1], "100000000"),
            (-1, 0, 4, &[1], "0.0001"),
            (-2, 0, 8, &[1], "0.00000001"),
            (0, 0, 6, &[3, 1415, 9200], "3.141592"),
            (0, 0xc000, 0, &[], "NaN"),
            (0, 0xf000, 0, &[], "-inf"),
        ] {
            let mut out = String::new();
            numeric(&wire(weight, sign, scale, digits), &mut out).unwrap();
            assert_eq!(out, says);
        }
        for broken in [
            &[][..],
            &[0, 1, 0, 0, 0, 0, 0, 0],
            &wire(0, 0x1234, 0, &[1]),
            &wire(0, 0, 0, &[10_000]),
        ] {
            assert_eq!(numeric(broken, &mut String::new()), None, "{broken:?}");
        }
    }
}
