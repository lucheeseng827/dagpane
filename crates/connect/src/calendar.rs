//! Times as text: read from what a store sends, and written for a person. UTC throughout.

/// The calendar date `days` after 1970-01-01 (Howard Hinnant's `civil_from_days`).
pub(crate) fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The date `days` after 1970-01-01, as a chart's date axis reads one: `2026-11-12`.
#[cfg(any(feature = "parquet", feature = "sql"))]
pub(crate) fn iso_date(out: &mut String, days: i64) {
    use std::fmt::Write;
    let (y, m, d) = civil(days);
    // Four digits is what the date axis parses; a year outside them is still written, and stays
    // text.
    let _ = if (0..=9999).contains(&y) {
        write!(out, "{y:04}-{m:02}-{d:02}")
    } else {
        write!(out, "{y}-{m:02}-{d:02}")
    };
}

/// A time of so many parts of a second since 1970, `per_sec` of them in one and written with
/// `digits`: `2026-11-12T12:00:00.123`, with a `Z` when it is known to be UTC.
#[cfg(any(feature = "parquet", feature = "sql"))]
pub(crate) fn iso_timestamp(out: &mut String, v: i64, per_sec: i64, digits: usize, utc: bool) {
    let secs = v.div_euclid(per_sec);
    iso_date(out, secs.div_euclid(86_400));
    out.push('T');
    iso_time(out, secs.rem_euclid(86_400), v.rem_euclid(per_sec), digits);
    if utc {
        out.push('Z');
    }
}

/// So many seconds into a day, and the part of a second past them: `12:00:00.123`.
#[cfg(any(feature = "parquet", feature = "sql"))]
pub(crate) fn iso_time(out: &mut String, seconds: i64, fraction: i64, digits: usize) {
    use std::fmt::Write;
    let _ = write!(
        out,
        "{:02}:{:02}:{:02}",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    );
    if fraction != 0 {
        let _ = write!(out, ".{fraction:0digits$}");
    }
}

/// How many days after 1970-01-01 a calendar date is: [`civil`], the other way.
#[cfg(any(feature = "bucket", test))]
fn days(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `Sat, 14 Nov 2026 00:00:01 GMT` as `2026-11-14T00:00:01Z`, and `None` for anything not laid out
/// so. HTTP dates its headers this way, and Azure the blobs in a listing.
#[cfg(any(feature = "bucket", test))]
pub(crate) fn http_date(text: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let parts: Vec<&str> = text.split_whitespace().collect();
    let [_, day, month, year, time, "GMT"] = parts.as_slice() else {
        return None;
    };
    let month = MONTHS.iter().position(|m| m == month)? + 1;
    let (day, year): (u32, u32) = (day.parse().ok()?, year.parse().ok()?);
    let timed = matches!(time.as_bytes(), [_, _, b':', _, _, b':', _, _]);
    timed.then(|| format!("{year:04}-{month:02}-{day:02}T{time}Z"))
}

/// An ISO 8601 time — `2026-10-24T23:00:23Z`, a fraction of a second or a numeric offset
/// allowed — or an HTTP one, `Sat, 24 Oct 2026 23:00:23 GMT`, in milliseconds since the Unix epoch.
/// `None` for what is neither, a 31 February included.
///
/// A second of `60` is a leap second, and is a time: the epoch has no number for it but the next
/// second's, which is what it is here. A store's listing and a credential service's expiry are
/// both read by this, and to refuse one for its leap second would be a listing that cannot be read,
/// or credentials that cannot be used, for the sake of a second.
#[cfg(any(feature = "bucket", test))]
pub(crate) fn unix_ms(text: &str) -> Option<u64> {
    let text = text.trim();
    if let Some(iso) = http_date(text) {
        return unix_ms(&iso);
    }
    let b = text.as_bytes();
    let punctuated = b.len() >= 20
        && text.is_ascii()
        && [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')]
            .iter()
            .all(|&(i, c)| b[i] == c);
    if !punctuated {
        return None;
    }
    let number = |from: usize, to: usize| -> Option<i64> {
        let digits = &text[from..to];
        digits
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| digits.parse().ok())?
    };
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    let date = days(year, month, day);
    let is_a_date = (1..=12).contains(&month) && civil(date) == (year, month as u32, day as u32);
    if !is_a_date || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    let (millis, zone) = match text[19..].strip_prefix('.') {
        Some(fraction) => {
            let zone = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
            let digits = &fraction[..fraction.len() - zone.len()];
            let millis = format!("{:0<3}", &digits[..digits.len().min(3)]);
            (millis.parse::<i64>().ok()?, zone)
        }
        None => (0, &text[19..]),
    };
    let offset = match zone.as_bytes() {
        b"Z" => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2]
            if [h1, h2, m1, m2].iter().all(|d| d.is_ascii_digit()) =>
        {
            let two = |a: &u8, b: &u8| i64::from(a - b'0') * 10 + i64::from(b - b'0');
            let (hours, minutes) = (two(h1, h2), two(m1, m2));
            if hours > 23 || minutes > 59 {
                return None;
            }
            let minutes = hours * 60 + minutes;
            if *sign == b'+' {
                minutes
            } else {
                -minutes
            }
        }
        _ => return None,
    };
    let seconds = date * 86_400 + hour * 3600 + (minute - offset) * 60 + second;
    u64::try_from(seconds * 1000 + millis).ok()
}

/// A time since the Unix epoch as a message shows it: `2026-10-24 23:00:23 UTC`.
#[cfg(feature = "snapshots")]
pub fn utc(unix_ms: u64) -> String {
    let seconds = unix_ms / 1000;
    let (days, rem) = (seconds / 86_400, seconds % 86_400);
    let (y, m, d) = civil(i64::try_from(days).unwrap_or(0));
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_date_and_its_day_number_are_each_others_inverse() {
        for day in (0..60_000)
            .step_by(17)
            .chain([0, 11_016, 11_017, 47_540, 47_541])
        {
            let (y, m, d) = civil(day);
            assert_eq!(days(y, i64::from(m), i64::from(d)), day, "{y}-{m}-{d}");
        }
    }

    #[test]
    fn a_time_is_read_to_the_millisecond_in_whatever_zone_it_is_written() {
        for (text, ms) in [
            ("1970-01-01T00:00:00Z", Some(0)),
            ("2026-11-14T06:12:00.900Z", Some(1_794_636_720_900)),
            ("2026-11-14T06:12:00.9Z", Some(1_794_636_720_900)),
            ("2026-11-14T06:12:00.900999Z", Some(1_794_636_720_900)),
            ("2026-11-14T06:12:00Z", Some(1_794_636_720_000)),
            ("2026-11-14T08:12:00+02:00", Some(1_794_636_720_000)),
            ("Sat, 14 Nov 2026 06:12:00 GMT", Some(1_794_636_720_000)),
            ("Sat, 31 Feb 2026 06:12:00 GMT", None),
            ("Sat, 14 Nov 2026 06:12:00 CET", None),
            ("Sat, 14 Now 2026 06:12:00 GMT", None),
            // A leap second.
            ("2016-12-31T23:59:60Z", Some(1_483_228_800_000)),
            ("2028-02-29T00:00:00Z", Some(1_835_395_200_000)),
            ("2026-11-14T00:12:00-23:59", Some(1_794_701_460_000)),
            ("2026-13-14T06:12:00Z", None),
            ("2026-00-14T06:12:00Z", None),
            ("2026-02-31T06:12:00Z", None),
            ("2026-02-29T06:12:00Z", None),
            ("2026-11-00T06:12:00Z", None),
            ("2026-11-14T24:12:00Z", None),
            ("2026-11-14T06:12:61Z", None),
            ("2026-11-14T06:12:99Z", None),
            ("2026-11-14T06:12:00+99:99", None),
            ("2026-11-14T06:12:00+24:00", None),
            ("2026-11-14T06:12:00-02:60", None),
            ("", None),
        ] {
            assert_eq!(unix_ms(text), ms, "{text}");
        }
    }

    #[cfg(feature = "snapshots")]
    #[test]
    fn a_time_is_shown_to_the_second() {
        assert_eq!(utc(1_794_636_720_900), "2026-11-14 06:12:00 UTC");
        assert_eq!(utc(0), "1970-01-01 00:00:00 UTC");
        // Nonsense from somebody else's file is still a sentence and never a panic.
        assert!(utc(u64::MAX).ends_with(" UTC"));
    }
}
