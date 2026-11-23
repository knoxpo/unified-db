//! Explicit scalar conversions for SQL `CAST`.
//!
//! Every conversion is exact or fails, with one documented exception: a value with more
//! fractional digits than the target keeps is rounded half away from zero (to an integer,
//! or to the target decimal scale). Text is parsed strictly: no surrounding whitespace, no
//! exponents, no digit separators.
//!
//! A UUID converts to and from its canonical text, 8-4-4-4-12 hexadecimal digits, written
//! in lower case and read in either. A timestamp is microseconds since
//! 1970-01-01T00:00:00Z. It converts to and from that integer, and to and from RFC 3339
//! text for years 0001 to 9999: written as `YYYY-MM-DDTHH:MM:SS[.ffffff]Z`, read with a
//! `T` or a space, an optional time, up to six fractional digits and an optional `Z` or
//! `+HH:MM` offset; text without an offset is UTC.
use crate::{DataType, Error, Result, Value, model::validate_value};

fn refused(from: &Value, to: &str) -> Error {
    let kind = match from {
        Value::Null => "NULL",
        Value::Bool(_) => "BOOLEAN",
        Value::Int(_) => "INTEGER",
        Value::Decimal { .. } => "DECIMAL",
        Value::Float(_) => "DOUBLE",
        Value::Text(_) => "TEXT",
        Value::Uuid(_) => "UUID",
        Value::Timestamp(_) => "TIMESTAMP",
        Value::Interval { .. } => "INTERVAL",
        Value::Date(_) => "DATE",
        Value::Time(_) => "TIME",
        Value::Bytes(_) => "BYTES",
        _ => "this value",
    };
    Error::Validation(format!("cannot cast {kind} to {to}"))
}

fn overflow() -> Error {
    Error::Validation("cast result out of range".into())
}

/// `coefficient / 10^digits`, rounded half away from zero.
pub(crate) fn scale_down(coefficient: i128, digits: u32) -> Result<i128> {
    if digits == 0 {
        return Ok(coefficient);
    }
    // More digits than any coefficient holds: the value rounds to zero.
    let Some(divisor) = 10i128.checked_pow(digits) else {
        return Ok(0);
    };
    let (quotient, remainder) = (coefficient / divisor, coefficient % divisor);
    Ok(if remainder.unsigned_abs() * 2 >= divisor.unsigned_abs() {
        quotient + coefficient.signum()
    } else {
        quotient
    })
}

/// `coefficient * 10^digits`, or an error when it does not fit.
fn scale_up(coefficient: i128, digits: u32) -> Result<i128> {
    10i128
        .checked_pow(digits)
        .and_then(|factor| coefficient.checked_mul(factor))
        .ok_or_else(overflow)
}

/// A plain decimal numeral: optional sign, digits, optional fraction.
fn parse_decimal(text: &str) -> Option<(i128, u32)> {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if (whole.is_empty() && fraction.is_empty())
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let mut coefficient: i128 = 0;
    for digit in whole.bytes().chain(fraction.bytes()) {
        coefficient = coefficient
            .checked_mul(10)?
            .checked_add(i128::from(digit - b'0'))?;
    }
    Some((
        if negative { -coefficient } else { coefficient },
        u32::try_from(fraction.len()).ok()?,
    ))
}

fn decimal_text(coefficient: i128, scale: u32) -> String {
    let digits = coefficient.unsigned_abs().to_string();
    let scale = scale as usize;
    let padded = format!("{digits:0>width$}", width = scale + 1);
    let (whole, fraction) = padded.split_at(padded.len() - scale);
    let sign = if coefficient < 0 { "-" } else { "" };
    if scale == 0 {
        format!("{sign}{whole}")
    } else {
        format!("{sign}{whole}.{fraction}")
    }
}

/// Converts `value` to a decimal that keeps every digit the value has.
pub(crate) fn numeric(value: &Value) -> Result<Value> {
    let (coefficient, scale) = match value {
        Value::Null => return Ok(Value::Null),
        Value::Decimal { coefficient, scale } => (*coefficient, *scale),
        Value::Int(n) => (i128::from(*n), 0),
        Value::Float(f) if f.is_finite() => parse_decimal(&f.to_string()).ok_or_else(overflow)?,
        Value::Text(text) => parse_decimal(text)
            .ok_or_else(|| Error::Validation("text is not a decimal number".into()))?,
        _ => return Err(refused(value, "DECIMAL")),
    };
    let result = Value::Decimal { coefficient, scale };
    let widest = DataType::Decimal {
        precision: 38,
        scale: u8::try_from(scale).map_err(|_| overflow())?,
    };
    validate_value(&widest, &result).map_err(|_| overflow())?;
    Ok(result)
}

pub(crate) const MICROS_PER_SECOND: i64 = 1_000_000;
pub(crate) const MICROS_PER_DAY: i64 = 86_400 * MICROS_PER_SECOND;

/// Days since 1970-01-01 of a proleptic Gregorian date.
pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Year, month and day of a day count since 1970-01-01.
pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

/// Exactly `width` ASCII digits as a number.
fn digits(text: &str, width: usize) -> Option<i64> {
    (text.len() == width && text.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

fn parse_timestamp(text: &str) -> Option<i64> {
    if !text.is_ascii() || text.len() < 10 {
        return None;
    }
    let (date, rest) = text.split_at(10);
    let (year, month, day) = (
        digits(&date[..4], 4)?,
        digits(&date[5..7], 2)?,
        digits(&date[8..], 2)?,
    );
    if &date[4..5] != "-"
        || &date[7..8] != "-"
        || !(1..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
    {
        return None;
    }
    let mut micros = days_from_civil(year, month, day) * MICROS_PER_DAY;
    if rest.is_empty() {
        return Some(micros);
    }
    let rest = rest.strip_prefix('T').or_else(|| rest.strip_prefix(' '))?;
    if rest.len() < 8 {
        return None;
    }
    let (time, mut rest) = rest.split_at(8);
    let (hour, minute, second) = (
        digits(&time[..2], 2)?,
        digits(&time[3..5], 2)?,
        digits(&time[6..], 2)?,
    );
    if &time[2..3] != ":" || &time[5..6] != ":" || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    micros += (hour * 3_600 + minute * 60 + second) * MICROS_PER_SECOND;
    if let Some(fraction) = rest.strip_prefix('.') {
        let length = fraction
            .bytes()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if !(1..=6).contains(&length) {
            return None;
        }
        micros += digits(&fraction[..length], length)? * 10i64.pow(6 - length as u32);
        rest = &fraction[length..];
    }
    match rest {
        "" | "Z" => Some(micros),
        _ => {
            // `+HH:MM` is that far ahead of UTC.
            let sign = match &rest[..1] {
                "+" => 1,
                "-" => -1,
                _ => return None,
            };
            let offset = &rest[1..];
            if offset.len() != 5 || &offset[2..3] != ":" {
                return None;
            }
            let (hours, minutes) = (digits(&offset[..2], 2)?, digits(&offset[3..], 2)?);
            if hours > 23 || minutes > 59 {
                return None;
            }
            Some(micros - sign * (hours * 3_600 + minutes * 60) * MICROS_PER_SECOND)
        }
    }
}

fn timestamp_text(micros: i64) -> Result<String> {
    let (days, of_day) = (
        micros.div_euclid(MICROS_PER_DAY),
        micros.rem_euclid(MICROS_PER_DAY),
    );
    let (year, month, day) = civil_from_days(days);
    if !(1..=9999).contains(&year) {
        return Err(overflow());
    }
    let (seconds, fraction) = (of_day / MICROS_PER_SECOND, of_day % MICROS_PER_SECOND);
    let mut text = format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    );
    if fraction != 0 {
        text.push_str(&format!(".{fraction:06}"));
    }
    text.push('Z');
    Ok(text)
}

/// `YYYY-MM-DD` as days since 1970-01-01.
fn parse_date(text: &str) -> Option<i32> {
    (text.len() == 10)
        .then(|| parse_timestamp(text))
        .flatten()
        .and_then(|micros| i32::try_from(micros.div_euclid(MICROS_PER_DAY)).ok())
}

fn date_text(days: i32) -> Result<String> {
    let (year, month, day) = civil_from_days(i64::from(days));
    if !(1..=9999).contains(&year) {
        return Err(overflow());
    }
    Ok(format!("{year:04}-{month:02}-{day:02}"))
}

/// `HH:MM:SS` with up to six fractional digits and no zone, as microseconds of the day.
fn parse_time(text: &str) -> Option<i64> {
    let fraction = text.get(8..)?;
    if !(fraction.is_empty()
        || fraction.starts_with('.') && fraction[1..].bytes().all(|byte| byte.is_ascii_digit()))
    {
        return None;
    }
    parse_timestamp(&format!("1970-01-01T{text}"))
}

fn time_text(micros: i64) -> String {
    let (seconds, fraction) = (micros / MICROS_PER_SECOND, micros % MICROS_PER_SECOND);
    let mut text = format!(
        "{:02}:{:02}:{:02}",
        seconds / 3_600,
        seconds / 60 % 60,
        seconds % 60
    );
    if fraction != 0 {
        text.push_str(&format!(".{fraction:06}"));
    }
    text
}

/// Bytes as text: `\x` followed by two hexadecimal digits per byte.
fn parse_hex(text: &str) -> Option<Vec<u8>> {
    let digits = text.strip_prefix("\\x")?.as_bytes();
    if digits.len() % 2 != 0 {
        return None;
    }
    digits
        .chunks(2)
        .map(|pair| {
            Some((char::from(pair[0]).to_digit(16)? << 4 | char::from(pair[1]).to_digit(16)?) as u8)
        })
        .collect()
}

/// Units of interval text: the name, then how many months or microseconds one is.
const INTERVAL_UNITS: [(&str, i64, i64); 9] = [
    ("year", 12, 0),
    ("month", 1, 0),
    ("week", 0, 7 * MICROS_PER_DAY),
    ("day", 0, MICROS_PER_DAY),
    ("hour", 0, 3_600 * MICROS_PER_SECOND),
    ("minute", 0, 60 * MICROS_PER_SECOND),
    ("second", 0, MICROS_PER_SECOND),
    ("millisecond", 0, 1_000),
    ("microsecond", 0, 1),
];

/// Interval text: one or more `<integer> <unit>` pairs separated by single spaces, units
/// in the singular or with a final `s`, in any case. `1 year -2 days` is valid; fractions,
/// `HH:MM:SS` and ISO 8601 `P...` forms are not.
fn parse_interval(text: &str) -> Option<(i32, i64)> {
    let (mut months, mut micros) = (0i64, 0i64);
    let mut words = text.split(' ');
    let mut any = false;
    while let Some(count) = words.next() {
        let unit = words.next()?.to_ascii_lowercase();
        let unit = unit.strip_suffix('s').unwrap_or(&unit);
        let (_, per_month, per_micro) = INTERVAL_UNITS.iter().find(|(name, ..)| *name == unit)?;
        // The sign and digits only, as an integer.
        let count = match parse_decimal(count)? {
            (count, 0) => i64::try_from(count).ok()?,
            _ => return None,
        };
        months = months.checked_add(count.checked_mul(*per_month)?)?;
        micros = micros.checked_add(count.checked_mul(*per_micro)?)?;
        any = true;
    }
    any.then_some((i32::try_from(months).ok()?, micros))
}

/// Interval text that reads back to the same value: the largest whole units first.
fn interval_text(months: i32, micros: i64) -> String {
    let mut parts = Vec::new();
    let mut push = |count: i64, unit: &str| {
        if count != 0 {
            parts.push(format!(
                "{count} {unit}{}",
                if count.unsigned_abs() == 1 { "" } else { "s" }
            ));
        }
    };
    push(i64::from(months / 12), "year");
    push(i64::from(months % 12), "month");
    let mut rest = micros;
    for (unit, _, size) in &INTERVAL_UNITS[3..] {
        // Milliseconds are folded into microseconds so every part is exact and whole.
        if *unit == "millisecond" {
            continue;
        }
        push(rest / size, unit);
        rest %= size;
    }
    if parts.is_empty() {
        "0 seconds".into()
    } else {
        parts.join(" ")
    }
}

/// `timestamp + months` on the UTC calendar, keeping the time of day; a day past the end
/// of the target month becomes its last day.
pub(crate) fn add_months(micros: i64, months: i32) -> Option<i64> {
    let (days, of_day) = (
        micros.div_euclid(MICROS_PER_DAY),
        micros.rem_euclid(MICROS_PER_DAY),
    );
    let (year, month, day) = civil_from_days(days);
    let index = year
        .checked_mul(12)?
        .checked_add(month - 1)?
        .checked_add(i64::from(months))?;
    let (year, month) = (index.div_euclid(12), index.rem_euclid(12) + 1);
    let day = day.min(days_in_month(year, month));
    days_from_civil(year, month, day)
        .checked_mul(MICROS_PER_DAY)?
        .checked_add(of_day)
}

const UUID_HYPHENS: [usize; 4] = [8, 13, 18, 23];

/// Canonical UUID text only: no braces, no `urn:` prefix, no missing hyphens.
fn parse_uuid(text: &str) -> Option<[u8; 16]> {
    let text = text.as_bytes();
    if text.len() != 36 {
        return None;
    }
    let mut nibbles = Vec::with_capacity(32);
    for (index, byte) in text.iter().enumerate() {
        if UUID_HYPHENS.contains(&index) {
            if *byte != b'-' {
                return None;
            }
        } else {
            nibbles.push(char::from(*byte).to_digit(16)? as u8);
        }
    }
    let mut uuid = [0; 16];
    for (byte, pair) in uuid.iter_mut().zip(nibbles.chunks(2)) {
        *byte = pair[0] << 4 | pair[1];
    }
    Some(uuid)
}

fn uuid_text(uuid: &[u8; 16]) -> String {
    let mut text = String::with_capacity(36);
    for (index, byte) in uuid.iter().enumerate() {
        if [4, 6, 8, 10].contains(&index) {
            text.push('-');
        }
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

/// Converts `value` to `target`. NULL converts to NULL of any type.
/// The text `CAST(value AS TEXT)` gives, for interfaces that show a value as SQL does.
pub fn cast_text(value: &Value) -> Result<String> {
    match cast(value, &DataType::Text)? {
        Value::Text(text) => Ok(text),
        _ => Err(Error::Validation("value has no text form".into())),
    }
}

pub(crate) fn cast(value: &Value, target: &DataType) -> Result<Value> {
    if value == &Value::Null {
        return Ok(Value::Null);
    }
    let result = match target {
        DataType::Text => Value::Text(match value {
            Value::Text(text) => text.clone(),
            Value::Int(n) => n.to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Decimal { coefficient, scale } => decimal_text(*coefficient, *scale),
            Value::Float(f) if f.is_finite() => f.to_string(),
            Value::Uuid(uuid) => uuid_text(uuid),
            Value::Timestamp(micros) => timestamp_text(*micros)?,
            Value::Interval { months, micros } => interval_text(*months, *micros),
            Value::Date(days) => date_text(*days)?,
            Value::Time(micros) => time_text(*micros),
            Value::Bytes(bytes) => {
                // Two characters a byte: refuse before building more than a text may hold.
                if bytes.len() > (1 << 23) - 1 {
                    return Err(Error::ResourceLimit("text function result".into()));
                }
                let mut text = String::with_capacity(2 + bytes.len() * 2);
                text.push_str("\\x");
                for byte in bytes {
                    text.push_str(&format!("{byte:02x}"));
                }
                text
            }
            _ => return Err(refused(value, "TEXT")),
        }),
        DataType::Int => Value::Int(match value {
            Value::Int(n) => *n,
            Value::Bool(b) => i64::from(*b),
            Value::Decimal { coefficient, scale } => {
                i64::try_from(scale_down(*coefficient, *scale)?).map_err(|_| overflow())?
            }
            Value::Float(f) if f.is_finite() => {
                let rounded = f.round();
                // Both bounds are exact in f64; the upper one is 2^63, which does not fit.
                if !(-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&rounded) {
                    return Err(overflow());
                }
                rounded as i64
            }
            Value::Text(text) => match parse_decimal(text) {
                Some((n, 0)) => i64::try_from(n).map_err(|_| overflow())?,
                _ => return Err(Error::Validation("text is not an integer".into())),
            },
            Value::Timestamp(raw) => *raw,
            _ => return Err(refused(value, "INTEGER")),
        }),
        DataType::Timestamp => Value::Timestamp(match value {
            Value::Timestamp(raw) | Value::Int(raw) => *raw,
            // Midnight UTC of the day.
            Value::Date(days) => i64::from(*days)
                .checked_mul(MICROS_PER_DAY)
                .ok_or_else(overflow)?,
            Value::Text(text) => parse_timestamp(text)
                .ok_or_else(|| Error::Validation("text is not an RFC 3339 timestamp".into()))?,
            _ => return Err(refused(value, "TIMESTAMP")),
        }),
        // The calendar day and the time of day of a timestamp are its UTC ones.
        DataType::Date => Value::Date(match value {
            Value::Date(days) => *days,
            Value::Timestamp(micros) => {
                i32::try_from(micros.div_euclid(MICROS_PER_DAY)).map_err(|_| overflow())?
            }
            Value::Text(text) => parse_date(text)
                .ok_or_else(|| Error::Validation("text is not a YYYY-MM-DD date".into()))?,
            _ => return Err(refused(value, "DATE")),
        }),
        DataType::Time => Value::Time(match value {
            Value::Time(micros) => *micros,
            Value::Timestamp(micros) => micros.rem_euclid(MICROS_PER_DAY),
            Value::Text(text) => parse_time(text)
                .ok_or_else(|| Error::Validation("text is not an HH:MM:SS time".into()))?,
            _ => return Err(refused(value, "TIME")),
        }),
        DataType::Bytes => Value::Bytes(match value {
            Value::Bytes(bytes) => bytes.clone(),
            Value::Text(text) => parse_hex(text).ok_or_else(|| {
                Error::Validation("text is not \\x followed by hex digits".into())
            })?,
            _ => return Err(refused(value, "BYTES")),
        }),
        // A domain is its base type plus a check, applied below like any stored value.
        DataType::Domain { base, round, .. } => {
            let value = cast(value, base)?;
            match round {
                Some(digits) => crate::model::round_time(&value, *digits)?,
                None => value,
            }
        }
        DataType::Interval => match value {
            Value::Interval { .. } => value.clone(),
            Value::Text(text) => {
                let (months, micros) = parse_interval(text)
                    .ok_or_else(|| Error::Validation("text is not an interval".into()))?;
                Value::Interval { months, micros }
            }
            _ => return Err(refused(value, "INTERVAL")),
        },
        DataType::Uuid => Value::Uuid(match value {
            Value::Uuid(uuid) => *uuid,
            Value::Text(text) => parse_uuid(text)
                .ok_or_else(|| Error::Validation("text is not a canonical UUID".into()))?,
            _ => return Err(refused(value, "UUID")),
        }),
        DataType::Bool => Value::Bool(match value {
            Value::Bool(b) => *b,
            Value::Int(n) => *n != 0,
            Value::Text(text) if text.eq_ignore_ascii_case("true") => true,
            Value::Text(text) if text.eq_ignore_ascii_case("false") => false,
            Value::Text(_) => return Err(Error::Validation("text is not a boolean".into())),
            _ => return Err(refused(value, "BOOLEAN")),
        }),
        DataType::Float => {
            let float = match value {
                Value::Float(f) => *f,
                Value::Int(n) => *n as f64,
                Value::Decimal { coefficient, scale } => decimal_text(*coefficient, *scale)
                    .parse::<f64>()
                    .map_err(|_| overflow())?,
                Value::Text(text) => match parse_decimal(text) {
                    Some(_) => text.parse::<f64>().map_err(|_| overflow())?,
                    None => return Err(Error::Validation("text is not a number".into())),
                },
                _ => return Err(refused(value, "DOUBLE")),
            };
            if !float.is_finite() {
                return Err(overflow());
            }
            Value::Float(float)
        }
        DataType::Decimal { scale: target, .. } => {
            let target = u32::from(*target);
            let (coefficient, scale) = match value {
                Value::Decimal { coefficient, scale } => (*coefficient, *scale),
                Value::Int(n) => (i128::from(*n), 0),
                Value::Float(f) if f.is_finite() => {
                    parse_decimal(&f.to_string()).ok_or_else(overflow)?
                }
                Value::Text(text) => parse_decimal(text)
                    .ok_or_else(|| Error::Validation("text is not a decimal number".into()))?,
                _ => return Err(refused(value, "DECIMAL")),
            };
            Value::Decimal {
                coefficient: if scale > target {
                    scale_down(coefficient, scale - target)?
                } else {
                    scale_up(coefficient, target - scale)?
                },
                scale: target,
            }
        }
        _ => return Err(Error::Unsupported("CAST to this type".into())),
    };
    // Precision of a decimal target, like any stored value of the type.
    validate_value(target, &result).map_err(|_| overflow())?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_microseconds_since_1970_and_round_trip_through_rfc3339() {
        // Calendar arithmetic agrees with itself over every day of years 1 to 9999 and
        // with fixed points.
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        let (first, last) = (days_from_civil(1, 1, 1), days_from_civil(9999, 12, 31));
        let mut expected = (1, 1, 1);
        for days in first..=last {
            assert_eq!(civil_from_days(days), expected);
            assert_eq!(days_from_civil(expected.0, expected.1, expected.2), days);
            expected.2 += 1;
            if expected.2 > days_in_month(expected.0, expected.1) {
                expected = if expected.1 == 12 {
                    (expected.0 + 1, 1, 1)
                } else {
                    (expected.0, expected.1 + 1, 1)
                };
            }
        }
        for (text, micros) in [
            ("1970-01-01T00:00:00Z", 0),
            ("1970-01-01T00:00:00.000001Z", 1),
            ("1969-12-31T23:59:59.999999Z", -1),
            ("2026-11-23T10:15:30Z", 1_795_428_930_000_000),
            ("2000-02-29T12:00:00.500000Z", 951_825_600_500_000),
            ("0001-01-01T00:00:00Z", -62_135_596_800_000_000),
            ("9999-12-31T23:59:59.999999Z", 253_402_300_799_999_999),
        ] {
            assert_eq!(parse_timestamp(text), Some(micros), "{text}");
            assert_eq!(timestamp_text(micros).unwrap(), text);
        }
        // Other accepted spellings of one instant.
        for text in [
            "2026-11-23 10:15:30",
            "2026-11-23T10:15:30",
            "2026-11-23T10:15:30.0Z",
            "2026-11-23T12:15:30+02:00",
            "2026-11-23T04:45:30-05:30",
        ] {
            assert_eq!(parse_timestamp(text), Some(1_795_428_930_000_000), "{text}");
        }
        assert_eq!(
            parse_timestamp("2026-11-23"),
            parse_timestamp("2026-11-23T00:00:00Z")
        );
        for bad in [
            "",
            "2026-11-23T",
            "2026-11-23T10:15",
            "2026-13-01",
            "2026-02-29",
            "2026-04-31",
            "0000-01-01",
            "2026-11-23T24:00:00",
            "2026-11-23T10:60:00",
            "2026-11-23T10:15:60",
            "2026-11-23T10:15:30.",
            "2026-11-23T10:15:30.1234567",
            "2026-11-23T10:15:30z",
            "2026-11-23T10:15:30+02",
            "2026-11-23T10:15:30+0200",
            "2026-11-23T10:15:30+24:00",
            "2026-11-23T10:15:30 UTC",
            " 2026-11-23",
            "2026-11-23 ",
            "2026/11/23",
            "26-11-23",
            "２０２６-11-23",
        ] {
            assert_eq!(parse_timestamp(bad), None, "{bad:?}");
            assert!(matches!(
                cast(&Value::Text(bad.into()), &DataType::Timestamp),
                Err(Error::Validation(_))
            ));
        }
        // Outside years 1 to 9999 there is no text form.
        for micros in [
            i64::MIN,
            -62_135_596_800_000_001,
            253_402_300_800_000_000,
            i64::MAX,
        ] {
            assert!(cast(&Value::Timestamp(micros), &DataType::Text).is_err());
        }
        assert_eq!(
            cast(&Value::Timestamp(1), &DataType::Text).unwrap(),
            Value::Text("1970-01-01T00:00:00.000001Z".into())
        );
    }

    #[test]
    fn intervals_round_trip_through_text_and_months_follow_the_calendar() {
        for (text, months, micros) in [
            ("0 seconds", 0, 0),
            ("1 year", 12, 0),
            ("1 year 2 months", 14, 0),
            ("-1 year -2 months", -14, 0),
            ("3 days", 0, 3 * MICROS_PER_DAY),
            (
                "1 day 2 hours 3 minutes 4 seconds 5 microseconds",
                0,
                93_784_000_005,
            ),
            ("-1 day", 0, -MICROS_PER_DAY),
            ("2 months -1 day", 2, -MICROS_PER_DAY),
            ("178956970 years 7 months", i32::MAX, 0),
        ] {
            assert_eq!(parse_interval(text), Some((months, micros)), "{text}");
            assert_eq!(interval_text(months, micros), text);
        }
        // Other accepted spellings.
        assert_eq!(parse_interval("2 WEEKS"), Some((0, 14 * MICROS_PER_DAY)));
        assert_eq!(parse_interval("1500 milliseconds"), Some((0, 1_500_000)));
        assert_eq!(parse_interval("+1 Day -24 hour"), Some((0, 0)));
        assert_eq!(parse_interval("13 month"), Some((13, 0)));
        for bad in [
            "",
            "1",
            "day",
            "1 fortnight",
            "1.5 days",
            "1  day",
            " 1 day",
            "1 day ",
            "1 day 2",
            "1day",
            "P1D",
            "01:00:00",
            "178956971 years",
            "9223372036854775807 days",
        ] {
            assert_eq!(parse_interval(bad), None, "{bad:?}");
            assert!(matches!(
                cast(&Value::Text(bad.into()), &DataType::Interval),
                Err(Error::Validation(_))
            ));
        }
        // Month arithmetic keeps the day where the month has it and clamps where not.
        let at = |text: &str| parse_timestamp(text).unwrap();
        for (from, months, to) in [
            ("2026-01-31T10:00:00Z", 1, "2026-02-28T10:00:00Z"),
            ("2024-01-31T10:00:00Z", 1, "2024-02-29T10:00:00Z"),
            ("2026-03-31T00:00:00Z", -1, "2026-02-28T00:00:00Z"),
            ("2026-11-23T10:15:30.5Z", 2, "2027-01-23T10:15:30.5Z"),
            ("2026-01-15T00:00:00Z", -13, "2024-12-15T00:00:00Z"),
            ("1970-01-01T00:00:00Z", 0, "1970-01-01T00:00:00Z"),
        ] {
            assert_eq!(
                add_months(at(from), months),
                Some(at(to)),
                "{from} + {months}"
            );
        }
        assert_eq!(add_months(i64::MAX, i32::MAX), None);
        assert_eq!(add_months(i64::MIN, i32::MIN), None);
        assert_eq!(
            cast(
                &Value::Interval {
                    months: 14,
                    micros: 1
                },
                &DataType::Text
            )
            .unwrap(),
            Value::Text("1 year 2 months 1 microsecond".into())
        );
        assert!(cast(&Value::Int(1), &DataType::Interval).is_err());
    }

    #[test]
    fn numeric_keeps_every_digit_of_the_value() {
        let text = |s: &str| Value::Text(s.into());
        for (value, coefficient, scale) in [
            (Value::Int(-7), -7, 0),
            (decimal(1250, 3), 1250, 3),
            (text("12.3400"), 123400, 4),
            (text("-0.05"), -5, 2),
            (Value::Float(2.5), 25, 1),
        ] {
            assert_eq!(
                numeric(&value).unwrap(),
                decimal(coefficient, scale),
                "{value:?}"
            );
        }
        assert_eq!(numeric(&Value::Null).unwrap(), Value::Null);
        for value in [
            text("1e3"),
            text(""),
            Value::Bool(true),
            Value::Uuid([0; 16]),
            // More fractional digits than a decimal holds.
            text(&format!("0.{}", "1".repeat(39))),
        ] {
            assert!(
                matches!(numeric(&value), Err(Error::Validation(_))),
                "{value:?}"
            );
        }
    }

    #[test]
    fn uuids_and_timestamps_convert_only_through_their_exact_forms() {
        let bytes: [u8; 16] = std::array::from_fn(|index| (index as u8) * 17);
        let text = "00112233-4455-6677-8899-aabbccddeeff";
        assert_eq!(uuid_text(&bytes), text);
        // Every UUID round trips; upper case reads back to the same bytes.
        for uuid in [[0; 16], [255; 16], bytes] {
            let text = uuid_text(&uuid);
            assert_eq!(parse_uuid(&text), Some(uuid));
            assert_eq!(parse_uuid(&text.to_uppercase()), Some(uuid));
            assert_eq!(
                cast(&Value::Text(text.clone()), &DataType::Uuid).unwrap(),
                Value::Uuid(uuid)
            );
            assert_eq!(
                cast(&Value::Uuid(uuid), &DataType::Text).unwrap(),
                Value::Text(text)
            );
        }
        for bad in [
            "",
            "00112233445566778899aabbccddeeff",
            "{00112233-4455-6677-8899-aabbccddeeff}",
            "00112233-4455-6677-8899-aabbccddeef",
            "00112233-4455-6677-8899-aabbccddeefff",
            "00112233-4455-6677-8899_aabbccddeeff",
            "0011223-34455-6677-8899-aabbccddeeff",
            "00112233-4455-6677-8899-aabbccddeefg",
            "+0112233-4455-6677-8899-aabbccddeeff",
            " 0112233-4455-6677-8899-aabbccddeeff",
            "００112233-4455-6677-8899-aabbccdd",
        ] {
            assert_eq!(parse_uuid(bad), None, "{bad:?}");
            assert!(matches!(
                cast(&Value::Text(bad.into()), &DataType::Uuid),
                Err(Error::Validation(_))
            ));
        }
        // A timestamp is exactly the integer it stores, at both extremes.
        for raw in [i64::MIN, -1, 0, 1_700_000_000_000_000, i64::MAX] {
            assert_eq!(
                cast(&Value::Int(raw), &DataType::Timestamp).unwrap(),
                Value::Timestamp(raw)
            );
            assert_eq!(
                cast(&Value::Timestamp(raw), &DataType::Int).unwrap(),
                Value::Int(raw)
            );
        }
        assert_eq!(cast(&Value::Null, &DataType::Uuid).unwrap(), Value::Null);
        assert_eq!(
            cast(&Value::Null, &DataType::Timestamp).unwrap(),
            Value::Null
        );
        for (value, target) in [
            (Value::Text("0".into()), DataType::Timestamp),
            (Value::Float(1.0), DataType::Timestamp),
            (Value::Bool(true), DataType::Timestamp),
            (Value::Uuid(bytes), DataType::Timestamp),
            (Value::Timestamp(0), DataType::Uuid),
            (Value::Timestamp(0), DataType::Float),
            (Value::Int(1), DataType::Uuid),
            (Value::Uuid(bytes), DataType::Int),
            (Value::Uuid(bytes), DataType::Bool),
        ] {
            assert!(
                matches!(cast(&value, &target), Err(Error::Validation(_))),
                "{value:?} to {target:?}"
            );
        }
    }

    fn decimal(coefficient: i128, scale: u32) -> Value {
        Value::Decimal { coefficient, scale }
    }

    #[test]
    fn decimal_text_round_trips_through_the_parser() {
        for (coefficient, scale, text) in [
            (0, 0, "0"),
            (0, 2, "0.00"),
            (5, 2, "0.05"),
            (-5, 2, "-0.05"),
            (12345, 2, "123.45"),
            (-12345, 0, "-12345"),
            (1, 5, "0.00001"),
            (i128::MAX, 38, "1.70141183460469231731687303715884105727"),
            (i128::MIN + 1, 0, "-170141183460469231731687303715884105727"),
        ] {
            assert_eq!(decimal_text(coefficient, scale), text);
            assert_eq!(parse_decimal(text), Some((coefficient, scale)));
        }
        assert_eq!(parse_decimal("+7.50"), Some((750, 2)));
        assert_eq!(parse_decimal(".5"), Some((5, 1)));
        assert_eq!(parse_decimal("5."), Some((5, 0)));
        for bad in [
            "", "-", "+", ".", "1e3", " 1", "1 ", "1,000", "0x10", "--1", "1.2.3", "NaN", "inf",
            "٣",
        ] {
            assert_eq!(parse_decimal(bad), None, "{bad:?}");
        }
        // One digit more than an i128 holds.
        assert_eq!(
            parse_decimal("1701411834604692317316873037158841057280"),
            None
        );
    }

    #[test]
    fn rounding_is_half_away_from_zero_and_never_wraps() {
        for (coefficient, digits, expected) in [
            (149, 2, 1),
            (150, 2, 2),
            (-150, 2, -2),
            (-149, 2, -1),
            (250, 2, 3),
            (49, 2, 0),
            (-50, 2, -1),
            (7, 0, 7),
            (i128::MAX, 39, 0),
            (i128::MAX, 38, 2),
        ] {
            assert_eq!(scale_down(coefficient, digits).unwrap(), expected);
        }
        assert!(scale_up(i128::MAX, 1).is_err());
        assert_eq!(scale_up(-12, 3).unwrap(), -12_000);
    }

    #[test]
    fn every_supported_pair_converts_exactly_or_fails() {
        let text = |s: &str| Value::Text(s.into());
        let dec = |precision, scale| DataType::Decimal { precision, scale };
        let ok = |value: Value, target: &DataType, expected: Value| {
            assert_eq!(
                cast(&value, target).unwrap(),
                expected,
                "{value:?} -> {target:?}"
            );
        };
        let fails = |value: Value, target: &DataType| {
            assert!(cast(&value, target).is_err(), "{value:?} -> {target:?}");
        };
        for target in [
            DataType::Int,
            DataType::Text,
            DataType::Bool,
            DataType::Float,
            dec(10, 2),
        ] {
            ok(Value::Null, &target, Value::Null);
        }
        ok(Value::Int(-42), &DataType::Text, text("-42"));
        ok(Value::Bool(true), &DataType::Text, text("true"));
        ok(decimal(-5, 2), &DataType::Text, text("-0.05"));
        ok(Value::Float(1.5), &DataType::Text, text("1.5"));
        ok(
            Value::Float(1e21),
            &DataType::Text,
            text("1000000000000000000000"),
        );

        ok(text("-17"), &DataType::Int, Value::Int(-17));
        ok(text("+17"), &DataType::Int, Value::Int(17));
        ok(
            text("9223372036854775807"),
            &DataType::Int,
            Value::Int(i64::MAX),
        );
        ok(Value::Bool(true), &DataType::Int, Value::Int(1));
        ok(decimal(250, 2), &DataType::Int, Value::Int(3));
        ok(decimal(-250, 2), &DataType::Int, Value::Int(-3));
        ok(decimal(249, 2), &DataType::Int, Value::Int(2));
        ok(Value::Float(2.5), &DataType::Int, Value::Int(3));
        ok(Value::Float(-2.5), &DataType::Int, Value::Int(-3));
        ok(
            Value::Float(-9_223_372_036_854_775_808.0),
            &DataType::Int,
            Value::Int(i64::MIN),
        );
        for bad in ["", " 1", "1.0", "1e2", "abc", "9223372036854775808"] {
            fails(text(bad), &DataType::Int);
        }
        fails(Value::Float(9_223_372_036_854_775_808.0), &DataType::Int);
        fails(Value::Float(f64::NAN), &DataType::Int);
        fails(decimal(i128::MAX, 0), &DataType::Int);

        ok(text("TRUE"), &DataType::Bool, Value::Bool(true));
        ok(text("false"), &DataType::Bool, Value::Bool(false));
        ok(Value::Int(0), &DataType::Bool, Value::Bool(false));
        ok(Value::Int(-3), &DataType::Bool, Value::Bool(true));
        for bad in ["t", "yes", "1", ""] {
            fails(text(bad), &DataType::Bool);
        }
        fails(Value::Float(1.0), &DataType::Bool);

        ok(Value::Int(3), &DataType::Float, Value::Float(3.0));
        ok(decimal(-125, 2), &DataType::Float, Value::Float(-1.25));
        ok(text("0.5"), &DataType::Float, Value::Float(0.5));
        for bad in ["NaN", "inf", "1e3", "abc", ""] {
            fails(text(bad), &DataType::Float);
        }

        ok(Value::Int(7), &dec(10, 2), decimal(700, 2));
        ok(text("12.345"), &dec(10, 2), decimal(1235, 2));
        ok(text("-12.345"), &dec(10, 2), decimal(-1235, 2));
        ok(decimal(5, 1), &dec(10, 3), decimal(500, 3));
        ok(decimal(12344, 3), &dec(10, 2), decimal(1234, 2));
        ok(Value::Float(0.1), &dec(10, 2), decimal(10, 2));
        // Precision is enforced after scaling: 123.45 needs five digits.
        ok(text("123.45"), &dec(5, 2), decimal(12345, 2));
        fails(text("1234.5"), &dec(5, 2));
        fails(Value::Int(i64::MAX), &dec(38, 30));
        fails(text("1e2"), &dec(10, 2));
        fails(Value::Bool(true), &dec(10, 2));

        // Bytes and a UUID convert only to text, a timestamp not to boolean or double.
        for (value, targets) in [
            (
                Value::Bytes(vec![1]),
                vec![DataType::Int, DataType::Bool, DataType::Float],
            ),
            (
                Value::Uuid([0; 16]),
                vec![DataType::Int, DataType::Bool, DataType::Float],
            ),
            (Value::Timestamp(1), vec![DataType::Bool, DataType::Float]),
        ] {
            for target in targets {
                fails(value.clone(), &target);
            }
        }
        assert!(matches!(
            cast(&Value::Int(1), &DataType::Bytes),
            Err(Error::Validation(_))
        ));
        assert!(matches!(
            cast(&Value::Int(1), &DataType::Array(Box::new(DataType::Int))),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn dates_times_and_hex_bytes_convert_through_their_exact_text() {
        let text = |s: &str| Value::Text(s.into());
        for (written, days) in [
            ("1970-01-01", 0),
            ("1969-12-31", -1),
            ("2026-11-23", 20_780),
            ("2024-02-29", 19_782),
            ("0001-01-01", -719_162),
            ("9999-12-31", 2_932_896),
        ] {
            assert_eq!(
                cast(&text(written), &DataType::Date).unwrap(),
                Value::Date(days)
            );
            assert_eq!(
                cast(&Value::Date(days), &DataType::Text).unwrap(),
                text(written)
            );
        }
        for (written, micros) in [
            ("00:00:00", 0),
            ("10:15:30", 36_930_000_000),
            ("23:59:59.999999", 86_399_999_999),
            ("00:00:00.500000", 500_000),
        ] {
            assert_eq!(
                cast(&text(written), &DataType::Time).unwrap(),
                Value::Time(micros)
            );
            assert_eq!(
                cast(&Value::Time(micros), &DataType::Text).unwrap(),
                text(written)
            );
        }
        assert_eq!(
            cast(&text("10:15:30.5"), &DataType::Time).unwrap(),
            Value::Time(36_930_500_000)
        );
        for (bad, target) in [
            ("2026-02-30", DataType::Date),
            ("2026-11-23T00:00:00Z", DataType::Date),
            ("2026-11-23 ", DataType::Date),
            ("26-11-23", DataType::Date),
            ("0000-01-01", DataType::Date),
            ("24:00:00", DataType::Time),
            ("10:15", DataType::Time),
            ("10:15:30Z", DataType::Time),
            ("10:15:30+01:00", DataType::Time),
            ("10:15:30.", DataType::Time),
            ("10:15:30.1234567", DataType::Time),
            ("", DataType::Time),
        ] {
            assert!(
                matches!(cast(&text(bad), &target), Err(Error::Validation(_))),
                "{bad:?} to {target:?}"
            );
        }
        // A timestamp splits into its UTC day and time of day, also before 1970.
        let at = Value::Timestamp(1_795_428_930_250_000);
        assert_eq!(cast(&at, &DataType::Date).unwrap(), Value::Date(20_780));
        assert_eq!(
            cast(&at, &DataType::Time).unwrap(),
            Value::Time(36_930_250_000)
        );
        assert_eq!(
            cast(&Value::Timestamp(-1), &DataType::Date).unwrap(),
            Value::Date(-1)
        );
        assert_eq!(
            cast(&Value::Timestamp(-1), &DataType::Time).unwrap(),
            Value::Time(86_399_999_999)
        );
        assert_eq!(
            cast(&Value::Date(20_780), &DataType::Timestamp).unwrap(),
            Value::Timestamp(1_795_392_000_000_000)
        );
        // A day or time outside the type's range is not a value of it.
        assert!(cast(&Value::Timestamp(i64::MAX), &DataType::Date).is_err());
        assert!(cast(&Value::Date(i32::MAX), &DataType::Text).is_err());
        for (value, target) in [
            (Value::Int(1), DataType::Date),
            (Value::Int(1), DataType::Time),
            (Value::Date(0), DataType::Time),
            (Value::Time(0), DataType::Date),
            (Value::Time(0), DataType::Timestamp),
            (Value::Date(0), DataType::Int),
        ] {
            assert!(
                matches!(cast(&value, &target), Err(Error::Validation(_))),
                "{value:?} to {target:?}"
            );
        }
        // Bytes are `\x` and two hexadecimal digits per byte.
        let bytes = Value::Bytes(vec![0, 1, 0xab, 0xff]);
        assert_eq!(cast(&bytes, &DataType::Text).unwrap(), text("\\x0001abff"));
        assert_eq!(cast(&text("\\x0001ABff"), &DataType::Bytes).unwrap(), bytes);
        assert_eq!(
            cast(&text("\\x"), &DataType::Bytes).unwrap(),
            Value::Bytes(vec![])
        );
        for bad in ["", "0001", "\\x0", "\\x0g", "\\X00", " \\x00", "\\x00 "] {
            assert!(
                matches!(
                    cast(&text(bad), &DataType::Bytes),
                    Err(Error::Validation(_))
                ),
                "{bad:?}"
            );
        }
        // A domain casts as its base type and then applies its check.
        let limited = DataType::Domain {
            name: "varchar_3".into(),
            base: Box::new(DataType::Text),
            check: Some(Box::new(crate::Expr::Binary {
                left: Box::new(crate::Expr::Call {
                    name: "LENGTH".into(),
                    args: vec![crate::Expr::Column("value".into())],
                }),
                op: crate::BinaryOp::Le,
                right: Box::new(crate::Expr::Literal(Value::Int(3))),
            })),
            round: None,
        };
        // Fewer fractional-second digits: a cast rounds, halves away from zero, and a
        // value that is not rounded is never valid for the type.
        let precise = |base: DataType, digits| DataType::Domain {
            name: "precise".into(),
            base: Box::new(base),
            check: None,
            round: Some(digits),
        };
        for (micros, digits, expected) in [
            (1_234_567, 3, 1_235_000),
            (1_234_500, 3, 1_235_000),
            (1_234_499, 3, 1_234_000),
            (-1_234_500, 3, -1_235_000),
            (1_500_000, 0, 2_000_000),
            (1_234_567, 5, 1_234_570),
        ] {
            let target = precise(DataType::Timestamp, digits);
            let rounded = cast(&Value::Timestamp(micros), &target).unwrap();
            assert_eq!(rounded, Value::Timestamp(expected), "{micros} to {digits}");
            crate::model::validate_value(&target, &rounded).unwrap();
        }
        assert_eq!(
            crate::model::validate_value(
                &precise(DataType::Timestamp, 3),
                &Value::Timestamp(1_234_567)
            ),
            Err(Error::Constraint)
        );
        assert_eq!(
            cast(&text("10:15:30.6"), &precise(DataType::Time, 0)).unwrap(),
            Value::Time(36_931_000_000)
        );
        // No 24:00:00, and no wrap to midnight.
        assert!(cast(&Value::Time(86_399_600_000), &precise(DataType::Time, 0)).is_err());
        assert!(
            cast(
                &Value::Timestamp(i64::MAX),
                &precise(DataType::Timestamp, 0)
            )
            .is_err()
        );
        assert!(crate::model::round_time(&Value::Timestamp(1), 6).is_err());
        assert_eq!(cast(&text("héé"), &limited).unwrap(), text("héé"));
        assert_eq!(cast(&Value::Int(123), &limited).unwrap(), text("123"));
        assert!(cast(&text("héél"), &limited).is_err());
        assert!(cast(&Value::Int(1234), &limited).is_err());
        // A check may not call a function whose cost depends on a pattern.
        let matching = DataType::Domain {
            name: "matching".into(),
            base: Box::new(DataType::Text),
            round: None,
            check: Some(Box::new(crate::Expr::Call {
                name: "regexp_like".into(),
                args: vec![
                    crate::Expr::Column("value".into()),
                    crate::Expr::Literal(text("a")),
                ],
            })),
        };
        assert!(matches!(
            crate::model::validate_value(&matching, &text("a")),
            Err(Error::Unsupported(_))
        ));
    }
}
