//! Explicit scalar conversions for SQL `CAST`.
//!
//! Every conversion is exact or fails, with one documented exception: a value with more
//! fractional digits than the target keeps is rounded half away from zero (to an integer,
//! or to the target decimal scale). Text is parsed strictly: no surrounding whitespace, no
//! exponents, no digit separators.
//!
//! A UUID converts to and from its canonical text, 8-4-4-4-12 hexadecimal digits, written
//! in lower case and read in either. A timestamp converts to and from the integer it
//! stores; the core defines no unit and no text form for it, so text is refused.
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
            _ => return Err(refused(value, "TIMESTAMP")),
        }),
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
            (
                Value::Text("2026-11-23T00:00:00Z".into()),
                DataType::Timestamp,
            ),
            (Value::Text("0".into()), DataType::Timestamp),
            (Value::Float(1.0), DataType::Timestamp),
            (Value::Bool(true), DataType::Timestamp),
            (Value::Uuid(bytes), DataType::Timestamp),
            (Value::Timestamp(0), DataType::Text),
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

        // Bytes convert to nothing; a UUID only to text and a timestamp only to integer.
        for (value, targets) in [
            (
                Value::Bytes(vec![1]),
                vec![
                    DataType::Int,
                    DataType::Text,
                    DataType::Bool,
                    DataType::Float,
                ],
            ),
            (
                Value::Uuid([0; 16]),
                vec![DataType::Int, DataType::Bool, DataType::Float],
            ),
            (
                Value::Timestamp(1),
                vec![DataType::Text, DataType::Bool, DataType::Float],
            ),
        ] {
            for target in targets {
                fails(value.clone(), &target);
            }
        }
        assert!(matches!(
            cast(&Value::Int(1), &DataType::Bytes),
            Err(Error::Unsupported(_))
        ));
    }
}
