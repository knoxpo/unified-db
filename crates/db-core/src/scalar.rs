//! Pure scalar SQL functions over values: text, pattern matching and exact numerics.
//!
//! Unless a function says otherwise, a NULL argument gives NULL. Positions and lengths
//! count characters, starting at 1. Numeric functions are exact on INTEGER and DECIMAL
//! and fail on overflow; rounding is half away from zero.
use crate::{
    Error, Result, Value,
    cast::{MICROS_PER_DAY, MICROS_PER_SECOND, civil_from_days, days_from_civil, scale_down},
};
use std::cmp::Ordering;

// ponytail: one fixed cap on text a function may build, not the transaction byte budget;
// thread the limits through if callers need a different bound.
const MAX_TEXT: usize = 1 << 24;
const MAX_PATTERN: usize = 1024;

fn invalid(reason: &str) -> Error {
    Error::Validation(reason.into())
}

fn overflow() -> Error {
    invalid("numeric overflow or division by zero")
}

fn bounded(text: String) -> Result<Value> {
    if text.len() > MAX_TEXT {
        return Err(Error::ResourceLimit("text function result".into()));
    }
    Ok(Value::Text(text))
}

fn int(value: &Value) -> Result<i64> {
    match value {
        Value::Int(n) => Ok(*n),
        _ => Err(invalid("integer argument required")),
    }
}

/// `%` matches any run of characters and `_` exactly one; `escape` makes the next pattern
/// character literal. Work is at most text length times pattern length.
fn like(text: &str, pattern: &str, escape: Option<char>) -> Result<bool> {
    enum Token {
        Any,
        One,
        Literal(char),
    }
    let mut tokens = Vec::new();
    let mut characters = pattern.chars();
    while let Some(character) = characters.next() {
        tokens.push(if Some(character) == escape {
            Token::Literal(
                characters
                    .next()
                    .ok_or_else(|| invalid("LIKE pattern ends with its escape character"))?,
            )
        } else if character == '%' {
            Token::Any
        } else if character == '_' {
            Token::One
        } else {
            Token::Literal(character)
        });
    }
    if tokens.len() > MAX_PATTERN {
        return Err(Error::ResourceLimit("LIKE pattern length".into()));
    }
    let text: Vec<char> = text.chars().collect();
    // Greedy match that retries only from the most recent `%`.
    let (mut t, mut p) = (0, 0);
    let mut retry: Option<(usize, usize)> = None;
    while t < text.len() {
        match tokens.get(p) {
            Some(Token::Any) => {
                retry = Some((p, t));
                p += 1;
            }
            Some(Token::One) => (t, p) = (t + 1, p + 1),
            Some(Token::Literal(character)) if *character == text[t] => (t, p) = (t + 1, p + 1),
            _ => match retry {
                Some((any, from)) => {
                    retry = Some((any, from + 1));
                    (t, p) = (from + 1, any + 1);
                }
                None => return Ok(false),
            },
        }
    }
    Ok(tokens[p..].iter().all(|token| matches!(token, Token::Any)))
}

/// Compiles a pattern for one use. The regex crate matches in time linear in the text
/// and bounds the compiled program, so neither a pattern nor a text can blow up.
pub(crate) fn regex(pattern: &str, insensitive: bool) -> Result<regex::Regex> {
    if pattern.len() > MAX_PATTERN {
        return Err(Error::ResourceLimit("regular expression length".into()));
    }
    regex::RegexBuilder::new(pattern)
        .case_insensitive(insensitive)
        .size_limit(1 << 20)
        .dfa_size_limit(1 << 20)
        .nest_limit(32)
        .build()
        .map_err(|_| invalid("invalid or too large regular expression"))
}

/// A SQL `SIMILAR TO` pattern as an anchored regular expression: `%` is any run and `_`
/// any one character, `|`, `*`, `+`, `?`, `{}`, `()` and `[]` keep their meaning, and
/// everything else, or anything after the escape character, is literal.
fn similar(pattern: &str, escape: Option<char>) -> Result<String> {
    let mut out = String::from("^(?s:");
    let mut characters = pattern.chars();
    // Inside `[...]` characters are members, `-` a range and a leading `^` a negation;
    // the regex crate's own set operators (`&&`, `--`, `~~`) and nested classes are not
    // SQL, so their characters are escaped.
    let mut class = false;
    while let Some(character) = characters.next() {
        if class && Some(character) != escape {
            match character {
                ']' => {
                    class = false;
                    out.push(']');
                }
                '-' if out.ends_with('-') => out.push_str("\\-"),
                '-' | '^' => out.push(character),
                other => out.push_str(
                    &regex::escape(&other.to_string())
                        .replace('&', "\\&")
                        .replace('~', "\\~"),
                ),
            }
            continue;
        }
        if Some(character) == escape {
            let literal = characters
                .next()
                .ok_or_else(|| invalid("SIMILAR TO pattern ends with its escape character"))?;
            out.push_str(&regex::escape(&literal.to_string()));
        } else {
            match character {
                '%' => out.push_str(".*"),
                '_' => out.push('.'),
                '[' => {
                    class = true;
                    out.push('[');
                }
                '|' | '*' | '+' | '?' | '{' | '}' | '(' | ')' | ']' => {
                    out.push(character);
                }
                other => out.push_str(&regex::escape(&other.to_string())),
            }
        }
    }
    out.push_str(")$");
    Ok(out)
}

fn trim(name: &str, text: &str, set: Option<&str>) -> String {
    let strip = |character: char| set.map_or(character == ' ', |set| set.contains(character));
    match name {
        "LTRIM" => text.trim_start_matches(strip),
        "RTRIM" => text.trim_end_matches(strip),
        _ => text.trim_matches(strip),
    }
    .to_owned()
}

/// Characters `start..start + length` of `text`, 1-based, clipped to the text.
fn substring(text: &str, start: i64, length: Option<i64>) -> Result<String> {
    if length.is_some_and(|length| length < 0) {
        return Err(invalid("negative substring length"));
    }
    let first = i128::from(start).max(1);
    let end = length.map(|length| i128::from(start) + i128::from(length));
    Ok(text
        .chars()
        .enumerate()
        .filter(|(index, _)| {
            let position = *index as i128 + 1;
            position >= first && end.is_none_or(|end| position < end)
        })
        .map(|(_, character)| character)
        .collect())
}

/// Rounds to `digits` decimal places; negative digits round to tens, hundreds and so on.
fn round(value: &Value, digits: i64) -> Result<Value> {
    let (coefficient, scale) = match value {
        Value::Int(n) => (i128::from(*n), 0),
        Value::Decimal { coefficient, scale } => (*coefficient, *scale),
        _ => return Err(invalid("ROUND with digits requires INTEGER or DECIMAL")),
    };
    if !(-38..=38).contains(&digits) {
        return Err(invalid("ROUND digits out of range"));
    }
    let target = digits.max(0) as u32;
    let rounded = if digits >= i64::from(scale) {
        return Ok(value.clone());
    } else if digits >= 0 {
        scale_down(coefficient, scale - target)?
    } else {
        let places = digits.unsigned_abs() as u32;
        10i128
            .checked_pow(places)
            .and_then(|factor| {
                scale_down(coefficient, scale + places)
                    .ok()?
                    .checked_mul(factor)
            })
            .ok_or_else(overflow)?
    };
    Ok(match value {
        Value::Int(_) => Value::Int(i64::try_from(rounded).map_err(|_| overflow())?),
        _ => Value::Decimal {
            coefficient: rounded,
            scale: target,
        },
    })
}

/// FLOOR (`up == false`) or CEIL of an exact or floating value, as a whole number of the
/// same kind.
fn whole(value: &Value, up: bool) -> Result<Value> {
    Ok(match value {
        Value::Int(n) => Value::Int(*n),
        Value::Decimal { coefficient, scale } => {
            let unit = 10i128.checked_pow(*scale).ok_or_else(overflow)?;
            let floor = coefficient.div_euclid(unit);
            Value::Decimal {
                coefficient: if up && coefficient.rem_euclid(unit) != 0 {
                    floor + 1
                } else {
                    floor
                },
                scale: 0,
            }
        }
        Value::Float(f) => Value::Float(if up { f.ceil() } else { f.floor() }),
        _ => return Err(invalid("numeric operand required")),
    })
}

/// An INTEGER, DECIMAL or DOUBLE as a double, for the functions whose results are doubles.
fn float(value: &Value) -> Result<f64> {
    match value {
        Value::Int(n) => Ok(*n as f64),
        Value::Float(f) => Ok(*f),
        Value::Decimal { coefficient, scale } => {
            Ok(*coefficient as f64 / 10f64.powi(*scale as i32))
        }
        _ => Err(invalid("numeric operand required")),
    }
}

fn finite(value: f64) -> Result<Value> {
    if value.is_finite() {
        Ok(Value::Float(value))
    } else {
        Err(overflow())
    }
}

/// A count of characters that must fit a text this module may build.
fn length(value: &Value) -> Result<usize> {
    usize::try_from(int(value)?)
        .ok()
        .filter(|length| *length <= MAX_TEXT)
        .ok_or_else(|| Error::ResourceLimit("text function result".into()))
}

/// LPAD (`left`) or RPAD: `text` cut or filled to exactly `width` characters.
fn pad(text: &str, width: usize, fill: &str, left: bool) -> String {
    let count = text.chars().count();
    if count >= width || fill.is_empty() {
        return text.chars().take(width).collect();
    }
    let filling: String = fill.chars().cycle().take(width - count).collect();
    if left {
        filling + text
    } else {
        text.to_owned() + &filling
    }
}

/// A calendar field of a UTC timestamp in microseconds since 1970.
fn extract(field: &str, micros: i64) -> Result<i64> {
    let (days, of_day) = (
        micros.div_euclid(MICROS_PER_DAY),
        micros.rem_euclid(MICROS_PER_DAY),
    );
    let (year, month, day) = civil_from_days(days);
    Ok(match field {
        "YEAR" => year,
        "QUARTER" => (month - 1) / 3 + 1,
        "MONTH" => month,
        "DAY" => day,
        "HOUR" => of_day / (3_600 * MICROS_PER_SECOND),
        "MINUTE" => of_day / (60 * MICROS_PER_SECOND) % 60,
        "SECOND" => of_day / MICROS_PER_SECOND % 60,
        // Within the second.
        "MICROSECOND" | "MICROSECONDS" => of_day % MICROS_PER_SECOND,
        // Whole seconds since 1970, rounded toward the past.
        "EPOCH" => micros.div_euclid(MICROS_PER_SECOND),
        // 0 is Sunday; 1970-01-01 was a Thursday.
        "DOW" | "DAYOFWEEK" => (days + 4).rem_euclid(7),
        "DOY" | "DAYOFYEAR" => days - days_from_civil(year, 1, 1) + 1,
        _ => return Err(Error::Unsupported("EXTRACT field".into())),
    })
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// A date, time or timestamp written with a pattern: `YYYY`, `MM`, `DD`, `HH24`, `MI`,
/// `SS`, `MS` and `US` are replaced by the zero-padded part, text in double quotes is
/// copied, and any other character stands for itself. A part the value does not have
/// (a time's year, a date's hour) is an error.
fn to_char(value: &Value, pattern: &str) -> Result<String> {
    let (date, time) = match value {
        Value::Timestamp(micros) => (
            Some(micros.div_euclid(MICROS_PER_DAY)),
            Some(micros.rem_euclid(MICROS_PER_DAY)),
        ),
        Value::Date(days) => (Some(i64::from(*days)), None),
        Value::Time(micros) => (None, Some(*micros)),
        _ => return Err(invalid("TO_CHAR requires a timestamp, date or time")),
    };
    let civil = date.map(civil_from_days);
    let missing = || invalid("TO_CHAR pattern names a part the value does not have");
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(character) = rest.chars().next() {
        // Names follow the case of the token: MONTH, Month, month. Full names are padded
        // with blanks to nine characters; the three-letter forms are not.
        let named = [
            ("MONTH", 5, true),
            ("MON", 3, false),
            ("DAY", 3, true),
            ("DY", 2, false),
        ]
        .into_iter()
        .find(|(token, length, _)| {
            rest.get(..*length)
                .is_some_and(|head| head.eq_ignore_ascii_case(token))
        });
        if let Some((token, length, full)) = named {
            let head = &rest[..length];
            let (year, month, day) = civil.ok_or_else(missing)?;
            let name = if token.starts_with('M') {
                MONTHS[month as usize - 1]
            } else {
                // 1970-01-01 was a Thursday.
                DAYS[(days_from_civil(year, month, day) + 4).rem_euclid(7) as usize]
            };
            let name = if full { name } else { &name[..3] };
            let name = if head.chars().all(|c| c.is_ascii_uppercase()) {
                name.to_ascii_uppercase()
            } else if head.starts_with(|c: char| c.is_ascii_lowercase()) {
                name.to_ascii_lowercase()
            } else {
                name.to_owned()
            };
            out.push_str(&if full { format!("{name:<9}") } else { name });
            rest = &rest[length..];
            continue;
        }
        let (token, part): (&str, Option<String>) = if rest.starts_with("YYYY") {
            ("YYYY", civil.map(|(year, ..)| format!("{year:04}")))
        } else if rest.starts_with("MM") {
            ("MM", civil.map(|(_, month, _)| format!("{month:02}")))
        } else if rest.starts_with("DD") {
            ("DD", civil.map(|(.., day)| format!("{day:02}")))
        } else if rest.starts_with("HH24") {
            (
                "HH24",
                time.map(|t| format!("{:02}", t / (3_600 * MICROS_PER_SECOND))),
            )
        } else if rest.starts_with("MI") {
            (
                "MI",
                time.map(|t| format!("{:02}", t / (60 * MICROS_PER_SECOND) % 60)),
            )
        } else if rest.starts_with("SS") {
            (
                "SS",
                time.map(|t| format!("{:02}", t / MICROS_PER_SECOND % 60)),
            )
        } else if rest.starts_with("MS") {
            (
                "MS",
                time.map(|t| format!("{:03}", t % MICROS_PER_SECOND / 1_000)),
            )
        } else if rest.starts_with("US") {
            ("US", time.map(|t| format!("{:06}", t % MICROS_PER_SECOND)))
        } else if character == '"' {
            let end = rest[1..]
                .find('"')
                .ok_or_else(|| invalid("TO_CHAR pattern has an unclosed quote"))?;
            out.push_str(&rest[1..=end]);
            rest = &rest[end + 2..];
            continue;
        } else {
            out.push(character);
            rest = &rest[character.len_utf8()..];
            continue;
        };
        out.push_str(&part.ok_or_else(missing)?);
        rest = &rest[token.len()..];
    }
    Ok(out)
}

/// The start of the calendar unit that contains a UTC timestamp. Weeks start on Monday.
fn date_trunc(unit: &str, micros: i64) -> Result<i64> {
    let days = micros.div_euclid(MICROS_PER_DAY);
    let (year, month, _) = civil_from_days(days);
    // The start of a unit near the earliest representable instant can lie before it.
    let start = |day: i64| day.checked_mul(MICROS_PER_DAY).ok_or_else(overflow);
    let size = match unit {
        "YEAR" => return start(days_from_civil(year, 1, 1)),
        "QUARTER" => return start(days_from_civil(year, (month - 1) / 3 * 3 + 1, 1)),
        "MONTH" => return start(days_from_civil(year, month, 1)),
        "WEEK" => return start(days - (days + 3).rem_euclid(7)),
        "DAY" => MICROS_PER_DAY,
        "HOUR" => 3_600 * MICROS_PER_SECOND,
        "MINUTE" => 60 * MICROS_PER_SECOND,
        "SECOND" => MICROS_PER_SECOND,
        _ => return Err(Error::Unsupported("DATE_TRUNC unit".into())),
    };
    micros
        .checked_sub(micros.rem_euclid(size))
        .ok_or_else(overflow)
}

/// `text` with the first match of `pattern`, or every match when `global`, replaced. In the
/// replacement `\1` to `\9` are the groups, `\&` the whole match and `\\` a backslash.
pub(crate) fn regex_replace(
    pattern: &regex::Regex,
    text: &str,
    replacement: &str,
    global: bool,
) -> Result<Value> {
    let mut out = String::new();
    let mut copied = 0;
    for captures in pattern
        .captures_iter(text)
        .take(if global { usize::MAX } else { 1 })
    {
        let whole = captures.get(0).expect("group 0 is the match");
        out.push_str(&text[copied..whole.start()]);
        copied = whole.end();
        let mut characters = replacement.chars();
        while let Some(character) = characters.next() {
            if character != '\\' {
                out.push(character);
                continue;
            }
            match characters.next() {
                Some('&') => out.push_str(whole.as_str()),
                Some(digit @ '1'..='9') => {
                    let group = captures.get(digit as usize - '0' as usize);
                    out.push_str(group.map_or("", |group| group.as_str()));
                }
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
            // Every reference can add the whole match again; stop as soon as the
            // bound is passed, not once the replacement is complete.
            if out.len() > MAX_TEXT {
                return Err(Error::ResourceLimit("text function result".into()));
            }
        }
        if out.len() > MAX_TEXT {
            return Err(Error::ResourceLimit("text function result".into()));
        }
    }
    out.push_str(&text[copied..]);
    bounded(out)
}

/// For REGEXP_LIKE and SIMILAR with arguments that are not NULL: the regular expression to
/// compile and whether it ignores case. `None` for anything else.
pub(crate) fn regex_source(name: &str, args: &[&Value]) -> Option<Result<(String, bool)>> {
    let arity = if name == "REGEXP_REPLACE" {
        3..=4
    } else {
        2..=3
    };
    if !arity.contains(&args.len()) || args.iter().any(|value| **value == Value::Null) {
        return None;
    }
    Some(match name {
        // Flags: `i` ignores case, `g` replaces every match instead of the first.
        "REGEXP_REPLACE" => (|| {
            let flags = args.get(3).map_or(Ok(""), |flags| flags.text())?;
            if flags.chars().any(|flag| !matches!(flag, 'i' | 'g' | 'c')) {
                return Err(invalid("regular expression flags are `i`, `c` or `g`"));
            }
            Ok((args[1].text()?.to_owned(), flags.contains('i')))
        })(),
        // A match anywhere in the text; flags: `i` ignores case.
        "REGEXP_LIKE" => (|| {
            let insensitive = match args.get(2).map(|flags| flags.text()).transpose()? {
                None | Some("") | Some("c") => false,
                Some("i") => true,
                Some(_) => return Err(invalid("regular expression flags are `i` or `c`")),
            };
            Ok((args[1].text()?.to_owned(), insensitive))
        })(),
        "SIMILAR" => (|| {
            let escape = match args.get(2) {
                None => None,
                Some(escape) => {
                    let mut characters = escape.text()?.chars();
                    match (characters.next(), characters.next()) {
                        (Some(character), None) => Some(character),
                        _ => return Err(invalid("SIMILAR TO escape must be one character")),
                    }
                }
            };
            Ok((similar(args[1].text()?, escape)?, false))
        })(),
        _ => return None,
    })
}

/// The function's value, or `None` when `name` is not one of these functions with this
/// number of arguments.
pub(crate) fn call(name: &str, args: &[&Value]) -> Option<Result<Value>> {
    let null = args.iter().any(|value| **value == Value::Null);
    Some((|| -> Result<Value> {
        Ok(match (name, args) {
            // NULLIF and CONCAT define their own NULL handling.
            ("NULLIF", [a, b]) => {
                if !null && a.compare(b)? == Ordering::Equal {
                    Value::Null
                } else {
                    (*a).clone()
                }
            }
            // GREATEST and LEAST skip NULL arguments and are NULL only when all are.
            ("GREATEST" | "LEAST", [_, ..]) => {
                let mut best: Option<&Value> = None;
                for value in args.iter().filter(|value| ***value != Value::Null) {
                    let better = match best {
                        None => true,
                        Some(best) => {
                            let order = value.compare(best)?;
                            if name == "GREATEST" {
                                order == Ordering::Greater
                            } else {
                                order == Ordering::Less
                            }
                        }
                    };
                    if better {
                        best = Some(value);
                    }
                }
                best.cloned().unwrap_or(Value::Null)
            }
            ("CONCAT", _) => {
                let mut text = String::new();
                for value in args.iter().filter(|value| ***value != Value::Null) {
                    text.push_str(value.text()?);
                    if text.len() > MAX_TEXT {
                        return Err(Error::ResourceLimit("text function result".into()));
                    }
                }
                Value::Text(text)
            }
            // True when some pattern matches (negated: when some does not), else NULL
            // when a comparison was unknown, else false. Empty escape text means none.
            (
                "LIKE_ANY",
                [
                    text,
                    escape,
                    Value::Bool(negated),
                    Value::Bool(insensitive),
                    patterns @ ..,
                ],
            ) => {
                let mut unknown = false;
                for pattern in patterns {
                    let mut one = vec![*text, *pattern];
                    if **escape != Value::Text(String::new()) {
                        one.push(*escape);
                    }
                    let name = if *insensitive { "ILIKE" } else { "LIKE" };
                    match call(name, &one).ok_or(Error::Corruption)?? {
                        Value::Bool(matched) if matched != *negated => {
                            return Ok(Value::Bool(true));
                        }
                        Value::Null => unknown = true,
                        _ => {}
                    }
                }
                if unknown {
                    Value::Null
                } else {
                    Value::Bool(false)
                }
            }
            (
                "LENGTH" | "CHAR_LENGTH" | "TO_CHAR" | "AT_TIME_ZONE" | "REGEXP_REPLACE"
                | "REGEXP_LIKE" | "SIMILAR" | "LEFT" | "RIGHT" | "LPAD" | "RPAD" | "REVERSE"
                | "SPLIT_PART" | "POWER" | "POW" | "SQRT" | "LN" | "EXP" | "EXTRACT" | "DATE_TRUNC"
                | "TEXT_CONCAT" | "SUBSTRING" | "TRIM" | "LTRIM" | "RTRIM" | "REPLACE" | "POSITION"
                | "STRPOS" | "LIKE" | "ILIKE" | "ABS" | "ROUND" | "FLOOR" | "CEIL" | "CEILING"
                | "SIGN",
                _,
            ) if null => Value::Null,
            // A match anywhere in the text; flags: `i` ignores case.
            // The engine answers these from its compiled-pattern cache; this is the same
            // result, compiled for the one call.
            ("REGEXP_LIKE" | "SIMILAR", [text, ..]) if (2..=3).contains(&args.len()) => {
                let (source, insensitive) = regex_source(name, args)
                    .ok_or_else(|| invalid("regular expression arguments"))??;
                Value::Bool(regex(&source, insensitive)?.is_match(text.text()?))
            }
            ("REGEXP_REPLACE", [text, _, replacement, ..]) if (3..=4).contains(&args.len()) => {
                let (source, insensitive) = regex_source(name, args)
                    .ok_or_else(|| invalid("regular expression arguments"))??;
                let global = match args.get(3) {
                    Some(flags) => flags.text()?.contains('g'),
                    None => false,
                };
                regex_replace(
                    &regex(&source, insensitive)?,
                    text.text()?,
                    replacement.text()?,
                    global,
                )?
            }
            // A negative count keeps all but that many characters from the other end.
            ("LEFT" | "RIGHT", [text, count]) => {
                let (text, count) = (text.text()?, int(count)?);
                let total = text.chars().count();
                let keep = if count >= 0 {
                    usize::try_from(count).unwrap_or(usize::MAX).min(total)
                } else {
                    total
                        .saturating_sub(usize::try_from(count.unsigned_abs()).unwrap_or(usize::MAX))
                };
                let skip = if name == "LEFT" { 0 } else { total - keep };
                Value::Text(text.chars().skip(skip).take(keep).collect())
            }
            // The width counts characters; the result is bounded in bytes like any other.
            ("LPAD" | "RPAD", [text, width]) => {
                bounded(pad(text.text()?, length(width)?, " ", name == "LPAD"))?
            }
            ("LPAD" | "RPAD", [text, width, fill]) => {
                let (width, fill) = (length(width)?, fill.text()?);
                let widest = fill.chars().map(char::len_utf8).max().unwrap_or(1);
                if width.saturating_mul(widest) > MAX_TEXT {
                    return Err(Error::ResourceLimit("text function result".into()));
                }
                bounded(pad(text.text()?, width, fill, name == "LPAD"))?
            }
            ("REVERSE", [text]) => Value::Text(text.text()?.chars().rev().collect()),
            // The piece at a 1-based position; empty when there are fewer pieces.
            ("SPLIT_PART", [text, delimiter, position]) => {
                let (delimiter, position) = (delimiter.text()?, int(position)?);
                if delimiter.is_empty() || position < 1 {
                    return Err(invalid(
                        "SPLIT_PART needs a delimiter and a position from 1",
                    ));
                }
                let index = usize::try_from(position - 1).unwrap_or(usize::MAX);
                Value::Text(
                    text.text()?
                        .split(delimiter)
                        .nth(index)
                        .unwrap_or_default()
                        .to_owned(),
                )
            }
            // Results are doubles; a result that is not a finite number is an error.
            ("POWER" | "POW", [base, exponent]) => finite(float(base)?.powf(float(exponent)?))?,
            ("SQRT", [value]) => finite(float(value)?.sqrt())?,
            ("LN", [value]) => {
                let value = float(value)?;
                if value <= 0.0 {
                    return Err(invalid("LN of a number that is not positive"));
                }
                finite(value.ln())?
            }
            ("EXP", [value]) => finite(float(value)?.exp())?,
            ("LENGTH" | "CHAR_LENGTH", [text]) => Value::Int(
                i64::try_from(text.text()?.chars().count())
                    .map_err(|_| Error::ResourceLimit("text length".into()))?,
            ),
            ("TO_CHAR", [value, pattern]) => bounded(to_char(value, pattern.text()?)?)?,
            // `UTC`, `Z`, or a fixed offset east of UTC written `+05:30`, `-08` or
            // `+0530`. Named zones need a time-zone database and are refused.
            ("AT_TIME_ZONE", [Value::Timestamp(micros), zone]) => {
                let zone = zone.text()?;
                let offset = if zone.eq_ignore_ascii_case("UTC") || zone == "Z" {
                    Some(0)
                } else {
                    let digits: String = zone.chars().skip(1).filter(|c| *c != ':').collect();
                    let shape = matches!(zone.len() - digits.len(), 1 | 2)
                        && matches!(digits.len(), 2 | 4)
                        && digits.bytes().all(|byte| byte.is_ascii_digit())
                        && (digits.len() == 4 || !zone.contains(':'));
                    let part = |at: usize| digits.get(at..at + 2).map_or(Ok(0), str::parse::<i64>);
                    match (zone.chars().next(), shape, part(0), part(2)) {
                        (Some(sign @ ('+' | '-')), true, Ok(hours), Ok(minutes))
                            if hours <= 14 && minutes < 60 =>
                        {
                            let seconds = hours * 3_600 + minutes * 60;
                            Some(if sign == '-' { -seconds } else { seconds })
                        }
                        _ => None,
                    }
                };
                let offset = offset.ok_or_else(|| {
                    Error::Unsupported("time zone; use UTC or a fixed offset like +05:30".into())
                })?;
                Value::Timestamp(
                    micros
                        .checked_add(offset * MICROS_PER_SECOND)
                        .ok_or_else(overflow)?,
                )
            }
            ("AT_TIME_ZONE", [_, _]) => return Err(invalid("timestamp operand required")),
            // A date has the calendar fields and a time the clock fields.
            ("EXTRACT", [field, Value::Date(days)]) => {
                let field = field.text()?.to_ascii_uppercase();
                if matches!(
                    field.as_str(),
                    "HOUR" | "MINUTE" | "SECOND" | "MICROSECOND" | "MICROSECONDS"
                ) {
                    return Err(invalid("a date has no time fields"));
                }
                // A date outside its type's range can still arrive as a parameter.
                let micros = i64::from(*days)
                    .checked_mul(MICROS_PER_DAY)
                    .ok_or_else(overflow)?;
                Value::Int(extract(&field, micros)?)
            }
            ("EXTRACT", [field, Value::Time(micros)]) => {
                let field = field.text()?.to_ascii_uppercase();
                if !matches!(
                    field.as_str(),
                    "HOUR" | "MINUTE" | "SECOND" | "MICROSECOND" | "MICROSECONDS"
                ) {
                    return Err(invalid("a time has only time fields"));
                }
                Value::Int(extract(&field, *micros)?)
            }
            ("EXTRACT", [field, Value::Timestamp(micros)]) => {
                Value::Int(extract(&field.text()?.to_ascii_uppercase(), *micros)?)
            }
            ("DATE_TRUNC", [unit, Value::Timestamp(micros)]) => {
                Value::Timestamp(date_trunc(&unit.text()?.to_ascii_uppercase(), *micros)?)
            }
            // The parts as written: 14 months are 1 year and 2 months, 25 hours are
            // 1 day and 1 hour. Months and microseconds are never converted into each other.
            ("EXTRACT", [field, Value::Interval { months, micros }]) => {
                let (months, micros) = (i64::from(*months), *micros);
                Value::Int(match field.text()?.to_ascii_uppercase().as_str() {
                    "YEAR" => months / 12,
                    "MONTH" => months % 12,
                    "DAY" => micros / MICROS_PER_DAY,
                    "HOUR" => micros / (3_600 * MICROS_PER_SECOND) % 24,
                    "MINUTE" => micros / (60 * MICROS_PER_SECOND) % 60,
                    "SECOND" => micros / MICROS_PER_SECOND % 60,
                    "MICROSECOND" | "MICROSECONDS" => micros % MICROS_PER_SECOND,
                    // Whole seconds, a year counted as 365.25 days and a further month as
                    // 30, as PostgreSQL does; rounded toward the past like a timestamp's.
                    "EPOCH" => {
                        (months / 12) * 31_557_600
                            + (months % 12) * 2_592_000
                            + micros.div_euclid(MICROS_PER_SECOND)
                    }
                    _ => return Err(Error::Unsupported("EXTRACT field".into())),
                })
            }
            ("EXTRACT" | "DATE_TRUNC", [_, _]) => {
                return Err(invalid("timestamp operand required"));
            }
            ("TEXT_CONCAT", [a, b]) => bounded(format!("{}{}", a.text()?, b.text()?))?,
            ("SUBSTRING", [text, start]) => {
                Value::Text(substring(text.text()?, int(start)?, None)?)
            }
            ("SUBSTRING", [text, start, length]) => {
                Value::Text(substring(text.text()?, int(start)?, Some(int(length)?))?)
            }
            ("TRIM" | "LTRIM" | "RTRIM", [text]) => Value::Text(trim(name, text.text()?, None)),
            ("TRIM" | "LTRIM" | "RTRIM", [text, set]) => {
                Value::Text(trim(name, text.text()?, Some(set.text()?)))
            }
            ("REPLACE", [text, from, to]) => {
                let (text, from, to) = (text.text()?, from.text()?, to.text()?);
                if from.is_empty() {
                    Value::Text(text.to_owned())
                } else if text.matches(from).count().saturating_mul(to.len()) > MAX_TEXT {
                    return Err(Error::ResourceLimit("text function result".into()));
                } else {
                    bounded(text.replace(from, to))?
                }
            }
            // POSITION(needle IN text) and STRPOS(text, needle): 0 when absent.
            ("POSITION", [needle, text]) | ("STRPOS", [text, needle]) => {
                let text = text.text()?;
                Value::Int(
                    text.find(needle.text()?)
                        .map_or(0, |byte| text[..byte].chars().count() as i64 + 1),
                )
            }
            ("LIKE" | "ILIKE", [text, pattern, ..]) if args.len() <= 3 => {
                let escape = match args.get(2) {
                    None => None,
                    Some(escape) => {
                        let mut characters = escape.text()?.chars();
                        match (characters.next(), characters.next()) {
                            (Some(character), None) => Some(character),
                            _ => return Err(invalid("LIKE escape must be one character")),
                        }
                    }
                };
                let (text, pattern) = (text.text()?, pattern.text()?);
                Value::Bool(if name == "ILIKE" {
                    like(&text.to_lowercase(), &pattern.to_lowercase(), escape)?
                } else {
                    like(text, pattern, escape)?
                })
            }
            ("ABS", [Value::Int(n)]) => Value::Int(n.checked_abs().ok_or_else(overflow)?),
            ("ABS", [Value::Decimal { coefficient, scale }]) => Value::Decimal {
                coefficient: coefficient.checked_abs().ok_or_else(overflow)?,
                scale: *scale,
            },
            ("ABS", [Value::Float(f)]) => Value::Float(f.abs()),
            ("ROUND", [Value::Float(f)]) => Value::Float(f.round()),
            ("ROUND", [value]) => round(value, 0)?,
            // ponytail: binary rounding through a power of ten, as MySQL and SQLite do;
            // cast to DECIMAL first when the decimal digits must be exact.
            ("ROUND", [Value::Float(f), digits]) => {
                let digits = int(digits)?;
                if !(-308..=308).contains(&digits) {
                    return Err(invalid("ROUND digits out of range"));
                }
                let factor = 10f64.powi(digits as i32);
                let rounded = (f * factor).round() / factor;
                // Too many digits to scale: the value already has no finer part.
                Value::Float(if rounded.is_finite() { rounded } else { *f })
            }
            ("ROUND", [value, digits]) => round(value, int(digits)?)?,
            ("FLOOR", [value]) => whole(value, false)?,
            ("CEIL" | "CEILING", [value]) => whole(value, true)?,
            ("SIGN", [Value::Int(n)]) => Value::Int(n.signum()),
            ("SIGN", [Value::Decimal { coefficient, .. }]) => {
                Value::Int(coefficient.signum() as i64)
            }
            ("SIGN", [Value::Float(f)]) => Value::Float(if *f == 0.0 { 0.0 } else { f.signum() }),
            ("ABS" | "SIGN", [_]) => return Err(invalid("numeric operand required")),
            _ => return Err(Error::Unsupported(String::new())),
        })
    })())
    .filter(|result| !matches!(result, Err(Error::Unsupported(reason)) if reason.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> Value {
        Value::Text(value.into())
    }
    fn dec(coefficient: i128, scale: u32) -> Value {
        Value::Decimal { coefficient, scale }
    }
    fn run(name: &str, args: &[Value]) -> Result<Value> {
        call(name, &args.iter().collect::<Vec<_>>()).expect("known function")
    }

    /// Reference matcher: plain recursion over both strings.
    fn reference(text: &[char], pattern: &[char]) -> bool {
        match pattern.split_first() {
            None => text.is_empty(),
            Some(('%', rest)) => (0..=text.len()).any(|skip| reference(&text[skip..], rest)),
            Some((expected, rest)) => text.split_first().is_some_and(|(character, tail)| {
                (*expected == '_' || expected == character) && reference(tail, rest)
            }),
        }
    }

    #[test]
    fn like_agrees_with_a_recursive_matcher_on_every_small_input() {
        let alphabet = ['a', 'b', '%', '_'];
        let mut strings = vec![String::new()];
        for _ in 0..4 {
            for prefix in strings.clone() {
                for character in alphabet {
                    strings.push(format!("{prefix}{character}"));
                }
            }
            strings.sort();
            strings.dedup();
        }
        let texts: Vec<&String> = strings.iter().filter(|s| !s.contains(['%', '_'])).collect();
        for pattern in &strings {
            for text in &texts {
                let expected = reference(
                    &text.chars().collect::<Vec<_>>(),
                    &pattern.chars().collect::<Vec<_>>(),
                );
                assert_eq!(
                    like(text, pattern, None).unwrap(),
                    expected,
                    "{text:?} LIKE {pattern:?}"
                );
            }
        }
        // An escaped wildcard is a literal; a dangling escape is an error.
        assert!(like("50%", "50!%", Some('!')).unwrap());
        assert!(!like("500", "50!%", Some('!')).unwrap());
        assert!(like("a_b", "a!_b", Some('!')).unwrap());
        assert!(!like("axb", "a!_b", Some('!')).unwrap());
        assert!(like("a!b", "a!!b", Some('!')).unwrap());
        assert!(like("ça va", "ç_ %", None).unwrap());
        assert!(like("a", "a!", Some('!')).is_err());
        assert!(like("a", &"%".repeat(MAX_PATTERN + 1), None).is_err());
        assert_eq!(
            run("ILIKE", &[text("HeLLo"), text("h_l%")]).unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            run("LIKE", &[text("HeLLo"), text("h_l%")]).unwrap(),
            Value::Bool(false)
        );
        assert_eq!(run("LIKE", &[Value::Null, text("%")]).unwrap(), Value::Null);
        assert!(run("LIKE", &[text("a"), text("a"), text("ab")]).is_err());
        assert!(run("LIKE", &[Value::Int(1), text("1")]).is_err());
    }

    #[test]
    fn regular_expressions_match_and_stay_bounded() {
        let like = |text_value: &str, pattern: &str| {
            run("REGEXP_LIKE", &[text(text_value), text(pattern)]).unwrap()
        };
        assert_eq!(like("order-123", r"^order-\d+$"), Value::Bool(true));
        assert_eq!(like("an order-123 here", r"order-\d+"), Value::Bool(true));
        assert_eq!(like("order-x", r"^order-\d+$"), Value::Bool(false));
        assert_eq!(like("Order", "order"), Value::Bool(false));
        assert_eq!(
            run("REGEXP_LIKE", &[text("Order"), text("order"), text("i")]).unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            run("REGEXP_LIKE", &[Value::Null, text("a")]).unwrap(),
            Value::Null
        );
        // SIMILAR TO matches the whole text; `.` and `^` are literal there.
        let similar_to = |text_value: &str, pattern: &str| {
            run("SIMILAR", &[text(text_value), text(pattern)]).unwrap()
        };
        assert_eq!(similar_to("abc", "a%"), Value::Bool(true));
        assert_eq!(similar_to("abc", "a_"), Value::Bool(false));
        assert_eq!(similar_to("abc", "(ab|xy)c"), Value::Bool(true));
        assert_eq!(similar_to("xyc", "(ab|xy)c"), Value::Bool(true));
        assert_eq!(similar_to("aXc", "a.c"), Value::Bool(false));
        assert_eq!(similar_to("a.c", "a.c"), Value::Bool(true));
        assert_eq!(similar_to("aaa", "a+"), Value::Bool(true));
        assert_eq!(similar_to("b1", "[a-c][0-9]"), Value::Bool(true));
        assert_eq!(similar_to("a\nb", "a_b"), Value::Bool(true));
        assert_eq!(similar_to("d1", "[a-c][0-9]"), Value::Bool(false));
        assert_eq!(similar_to("x", "[^a-c]"), Value::Bool(true));
        assert_eq!(similar_to("b", "[^a-c]"), Value::Bool(false));
        // Inside a class `.`, `%`, `&` and `~` are plain members.
        assert_eq!(similar_to("%", "[.%]"), Value::Bool(true));
        assert_eq!(similar_to("&", "[a&&b]"), Value::Bool(true));
        assert_eq!(similar_to("b", "[a&&b]"), Value::Bool(true));
        assert_eq!(similar_to("~", "[a~~b]"), Value::Bool(true));
        assert_eq!(
            run("SIMILAR", &[text("50%"), text("50!%"), text("!")]).unwrap(),
            Value::Bool(true)
        );
        assert_eq!(
            run("SIMILAR", &[text("500"), text("50!%"), text("!")]).unwrap(),
            Value::Bool(false)
        );
        // Malformed, oversized and pathological patterns fail or answer; none hangs.
        for pattern in [
            "(",
            "[a-",
            r"\p{Nope}",
            "a{2,1}",
            &"a".repeat(MAX_PATTERN + 1),
        ] {
            assert!(
                run("REGEXP_LIKE", &[text("a"), text(pattern)]).is_err(),
                "{pattern}"
            );
        }
        assert!(run("REGEXP_LIKE", &[text("a"), text("(a{1000}){1000}")]).is_err());
        assert!(run("REGEXP_LIKE", &[text("a"), text("a"), text("x")]).is_err());
        assert!(run("SIMILAR", &[text("a"), text("a!"), text("!")]).is_err());
        assert_eq!(like(&"a".repeat(100_000), "^(a+)+$"), Value::Bool(true));
        assert_eq!(
            like(&format!("{}b", "a".repeat(100_000)), "^(a|aa)+$"),
            Value::Bool(false)
        );
    }

    #[test]
    fn more_text_and_math_functions_match_hand_computed_values() {
        let ok = |name: &str, args: &[Value], expected: Value| {
            assert_eq!(run(name, args).unwrap(), expected, "{name} {args:?}");
        };
        let int = Value::Int;
        ok("LEFT", &[text("héllo"), int(2)], text("hé"));
        ok("LEFT", &[text("héllo"), int(-2)], text("hél"));
        ok("LEFT", &[text("héllo"), int(99)], text("héllo"));
        ok("RIGHT", &[text("héllo"), int(2)], text("lo"));
        ok("RIGHT", &[text("héllo"), int(-1)], text("éllo"));
        ok("RIGHT", &[text("héllo"), int(i64::MIN)], text(""));
        ok("LPAD", &[text("7"), int(3), text("0")], text("007"));
        ok("RPAD", &[text("ab"), int(5), text("xy")], text("abxyx"));
        ok("LPAD", &[text("abc"), int(2)], text("ab"));
        ok("LPAD", &[text("a"), int(3)], text("  a"));
        ok("RPAD", &[text("a"), int(3), text("")], text("a"));
        ok("REVERSE", &[text("héllo")], text("olléh"));
        ok(
            "SPLIT_PART",
            &[text("a,b,,c"), text(","), int(2)],
            text("b"),
        );
        ok("SPLIT_PART", &[text("a,b,,c"), text(","), int(3)], text(""));
        ok("SPLIT_PART", &[text("a,b,,c"), text(","), int(9)], text(""));
        ok("SPLIT_PART", &[text("a--b"), text("--"), int(2)], text("b"));
        assert!(run("SPLIT_PART", &[text("a"), text(""), int(1)]).is_err());
        assert!(run("SPLIT_PART", &[text("a"), text(","), int(0)]).is_err());
        assert!(run("LPAD", &[text("a"), int(-1)]).is_err());
        assert!(run("LPAD", &[text("a"), int(i64::MAX)]).is_err());
        // The cap is in bytes: a width that fits in characters but not with this fill
        // is refused before anything is built.
        let wide = int((MAX_TEXT / 2 + 1) as i64);
        assert!(matches!(
            run("LPAD", &[text("a"), wide.clone(), text("é")]),
            Err(Error::ResourceLimit(_))
        ));
        assert!(matches!(
            run("RPAD", &[text("a"), int(MAX_TEXT as i64), text("xé")]),
            Err(Error::ResourceLimit(_))
        ));
        assert!(matches!(
            run("LPAD", &[text("a"), int(8), text("é")]),
            Ok(Value::Text(_))
        ));
        ok("POWER", &[int(2), int(10)], Value::Float(1024.0));
        ok("POW", &[dec(15, 1), int(2)], Value::Float(2.25));
        ok("SQRT", &[int(81)], Value::Float(9.0));
        ok("EXP", &[int(0)], Value::Float(1.0));
        ok("LN", &[Value::Float(1.0)], Value::Float(0.0));
        ok("SQRT", &[Value::Null], Value::Null);
        for (name, args) in [
            ("SQRT", vec![int(-1)]),
            ("LN", vec![int(0)]),
            ("LN", vec![int(-3)]),
            ("EXP", vec![int(100_000)]),
            ("POWER", vec![int(10), int(100_000)]),
            ("POWER", vec![int(-8), dec(5, 1)]),
            ("POWER", vec![int(0), int(-1)]),
            ("SQRT", vec![text("4")]),
        ] {
            assert!(run(name, &args).is_err(), "{name} {args:?}");
        }
        // GREATEST and LEAST skip NULL and compare across exact numeric types.
        ok(
            "GREATEST",
            &[int(1), Value::Null, dec(25, 1), int(2)],
            dec(25, 1),
        );
        ok("LEAST", &[int(3), Value::Null, dec(25, 1)], dec(25, 1));
        ok("LEAST", &[text("b"), text("a")], text("a"));
        ok("GREATEST", &[Value::Null, Value::Null], Value::Null);
        ok("GREATEST", &[int(7)], int(7));
        assert!(run("GREATEST", &[int(1), text("a")]).is_err());
        assert!(call("GREATEST", &[]).is_none());
    }

    #[test]
    fn extract_and_date_trunc_follow_the_utc_calendar() {
        // 2026-11-23T10:15:30.250000Z, a Monday, day 327 of the year.
        let at = Value::Timestamp(1_795_428_930_250_000);
        for (field, expected) in [
            ("year", 2026),
            ("QUARTER", 4),
            ("month", 11),
            ("day", 23),
            ("hour", 10),
            ("minute", 15),
            ("second", 30),
            ("microseconds", 250_000),
            ("epoch", 1_795_428_930),
            ("dow", 1),
            ("doy", 327),
        ] {
            assert_eq!(
                run("EXTRACT", &[text(field), at.clone()]).unwrap(),
                Value::Int(expected),
                "{field}"
            );
        }
        for (unit, expected) in [
            ("second", 1_795_428_930_000_000),
            ("minute", 1_795_428_900_000_000),
            ("hour", 1_795_428_000_000_000),
            ("day", 1_795_392_000_000_000),
            ("week", 1_795_392_000_000_000),
            ("month", 1_793_491_200_000_000),
            ("quarter", 1_790_812_800_000_000),
            ("year", 1_767_225_600_000_000),
        ] {
            assert_eq!(
                run("DATE_TRUNC", &[text(unit), at.clone()]).unwrap(),
                Value::Timestamp(expected),
                "{unit}"
            );
        }
        // Before 1970 units still start at or before the instant.
        let before = Value::Timestamp(-1);
        assert_eq!(
            run("EXTRACT", &[text("year"), before.clone()]).unwrap(),
            Value::Int(1969)
        );
        assert_eq!(
            run("EXTRACT", &[text("second"), before.clone()]).unwrap(),
            Value::Int(59)
        );
        assert_eq!(
            run("EXTRACT", &[text("epoch"), before.clone()]).unwrap(),
            Value::Int(-1)
        );
        assert_eq!(
            run("EXTRACT", &[text("dow"), before.clone()]).unwrap(),
            Value::Int(3)
        );
        assert_eq!(
            run("DATE_TRUNC", &[text("day"), before.clone()]).unwrap(),
            Value::Timestamp(-MICROS_PER_DAY)
        );
        // 1969-12-31 was a Wednesday; its week began Monday 1969-12-29.
        assert_eq!(
            run("DATE_TRUNC", &[text("week"), before]).unwrap(),
            Value::Timestamp(-3 * MICROS_PER_DAY)
        );
        assert_eq!(
            run("EXTRACT", &[text("year"), Value::Null]).unwrap(),
            Value::Null
        );
        // At the ends of the integer range every field and unit answers or fails; the
        // start of a unit before the earliest instant is an error, never a wrapped value.
        for extreme in [i64::MIN, i64::MIN + 1, i64::MAX] {
            let at = Value::Timestamp(extreme);
            for field in [
                "year",
                "quarter",
                "month",
                "day",
                "hour",
                "minute",
                "second",
                "microseconds",
                "epoch",
                "dow",
                "doy",
            ] {
                assert!(matches!(
                    run("EXTRACT", &[text(field), at.clone()]),
                    Ok(Value::Int(_))
                ));
            }
            for unit in [
                "second", "minute", "hour", "day", "week", "month", "quarter", "year",
            ] {
                match run("DATE_TRUNC", &[text(unit), at.clone()]) {
                    Ok(Value::Timestamp(start)) => {
                        assert!(start <= extreme, "{unit} of {extreme}");
                        assert!(extreme < i64::MAX || start > i64::MAX - 400 * MICROS_PER_DAY);
                    }
                    Err(Error::Validation(_)) => assert!(extreme < 0, "{unit} of {extreme}"),
                    other => panic!("{unit} of {extreme}: {other:?}"),
                }
            }
        }
        assert!(run("DATE_TRUNC", &[text("day"), Value::Timestamp(i64::MIN)]).is_err());
        assert!(run("EXTRACT", &[text("century"), at.clone()]).is_err());
        assert!(run("DATE_TRUNC", &[text("decade"), at.clone()]).is_err());
        assert!(run("EXTRACT", &[text("year"), Value::Int(0)]).is_err());
        assert!(run("DATE_TRUNC", &[text("day"), text("2026-11-23")]).is_err());
    }

    #[test]
    fn text_functions_count_characters_and_propagate_null() {
        let ok = |name: &str, args: &[Value], expected: Value| {
            assert_eq!(run(name, args).unwrap(), expected, "{name} {args:?}");
        };
        ok("TEXT_CONCAT", &[text("a"), text("b")], text("ab"));
        ok("TEXT_CONCAT", &[text("a"), Value::Null], Value::Null);
        ok("CONCAT", &[text("a"), Value::Null, text("b")], text("ab"));
        ok("CONCAT", &[], text(""));
        // 1-based characters; a start before the text shortens the piece.
        ok("SUBSTRING", &[text("héllo"), Value::Int(2)], text("éllo"));
        ok(
            "SUBSTRING",
            &[text("héllo"), Value::Int(2), Value::Int(3)],
            text("éll"),
        );
        ok(
            "SUBSTRING",
            &[text("hello"), Value::Int(0), Value::Int(3)],
            text("he"),
        );
        ok(
            "SUBSTRING",
            &[text("hello"), Value::Int(-5), Value::Int(3)],
            text(""),
        );
        ok(
            "SUBSTRING",
            &[text("hello"), Value::Int(4), Value::Int(100)],
            text("lo"),
        );
        ok("SUBSTRING", &[text("hello"), Value::Int(9)], text(""));
        ok(
            "SUBSTRING",
            &[text("hello"), Value::Int(i64::MAX), Value::Int(i64::MAX)],
            text(""),
        );
        ok("TRIM", &[text("  a b  ")], text("a b"));
        ok("LTRIM", &[text("  a b  ")], text("a b  "));
        ok("RTRIM", &[text("  a b  ")], text("  a b"));
        ok("TRIM", &[text("\ta ")], text("\ta"));
        ok("TRIM", &[text("xyaxy"), text("xy")], text("a"));
        ok(
            "REPLACE",
            &[text("banana"), text("an"), text("AN")],
            text("bANANa"),
        );
        ok(
            "REPLACE",
            &[text("banana"), text(""), text("x")],
            text("banana"),
        );
        ok("POSITION", &[text("lé"), text("hélé")], Value::Int(3));
        ok("STRPOS", &[text("hélé"), text("z")], Value::Int(0));
        ok("POSITION", &[text(""), text("abc")], Value::Int(1));
        for name in [
            "SUBSTRING",
            "TRIM",
            "REPLACE",
            "POSITION",
            "ABS",
            "ROUND",
            "FLOOR",
            "SIGN",
        ] {
            let args = [Value::Null, Value::Null, Value::Null];
            let arity = if matches!(name, "ABS" | "FLOOR" | "SIGN" | "TRIM") {
                1
            } else {
                2
            };
            let arity = if name == "REPLACE" { 3 } else { arity };
            assert_eq!(run(name, &args[..arity]).unwrap(), Value::Null, "{name}");
        }
        assert!(run("SUBSTRING", &[text("a"), Value::Int(1), Value::Int(-1)]).is_err());
        assert!(run("SUBSTRING", &[text("a"), text("1")]).is_err());
        assert!(run("TEXT_CONCAT", &[text("a"), Value::Int(1)]).is_err());
        assert!(
            run(
                "REPLACE",
                &[
                    text(&"a".repeat(1 << 13)),
                    text("a"),
                    text(&"b".repeat(1 << 12))
                ]
            )
            .is_err()
        );
        // An unknown name or arity is not handled here.
        assert!(call("SOUNDEX", &[&text("a")]).is_none());
        assert!(call("REPLACE", &[&text("a")]).is_none());
    }

    #[test]
    fn numeric_functions_are_exact_and_round_half_away_from_zero() {
        let ok = |name: &str, args: &[Value], expected: Value| {
            assert_eq!(run(name, args).unwrap(), expected, "{name} {args:?}");
        };
        ok("ABS", &[Value::Int(-5)], Value::Int(5));
        ok("ABS", &[dec(-125, 2)], dec(125, 2));
        ok("ABS", &[Value::Float(-0.5)], Value::Float(0.5));
        assert!(run("ABS", &[Value::Int(i64::MIN)]).is_err());
        assert!(run("ABS", &[text("1")]).is_err());
        ok("ROUND", &[dec(125, 1)], dec(13, 0));
        ok("ROUND", &[dec(-125, 1)], dec(-13, 0));
        ok("ROUND", &[dec(124, 1)], dec(12, 0));
        ok("ROUND", &[dec(12345, 3), Value::Int(2)], dec(1235, 2));
        ok("ROUND", &[dec(-12345, 3), Value::Int(2)], dec(-1235, 2));
        // No more digits than the value has: unchanged.
        ok("ROUND", &[dec(125, 1), Value::Int(3)], dec(125, 1));
        ok(
            "ROUND",
            &[Value::Int(1250), Value::Int(-2)],
            Value::Int(1300),
        );
        ok(
            "ROUND",
            &[Value::Int(-1250), Value::Int(-2)],
            Value::Int(-1300),
        );
        ok(
            "ROUND",
            &[Value::Int(1249), Value::Int(-2)],
            Value::Int(1200),
        );
        ok("ROUND", &[dec(12345, 1), Value::Int(-1)], dec(1230, 0));
        ok("ROUND", &[Value::Int(7)], Value::Int(7));
        ok("ROUND", &[Value::Float(2.5)], Value::Float(3.0));
        ok("ROUND", &[Value::Float(-2.5)], Value::Float(-3.0));
        assert!(run("ROUND", &[Value::Int(i64::MAX), Value::Int(-1)]).is_err());
        ok(
            "ROUND",
            &[Value::Float(2.25), Value::Int(1)],
            Value::Float(2.3),
        );
        ok(
            "ROUND",
            &[Value::Float(-1250.0), Value::Int(-2)],
            Value::Float(-1300.0),
        );
        assert!(run("ROUND", &[text("2.5"), Value::Int(1)]).is_err());
        assert!(run("ROUND", &[dec(1, 1), Value::Int(99)]).is_err());
        ok("FLOOR", &[dec(-125, 2)], dec(-2, 0));
        ok("CEIL", &[dec(-125, 2)], dec(-1, 0));
        ok("FLOOR", &[dec(125, 2)], dec(1, 0));
        ok("CEILING", &[dec(125, 2)], dec(2, 0));
        ok("CEIL", &[dec(200, 2)], dec(2, 0));
        ok("FLOOR", &[Value::Int(-3)], Value::Int(-3));
        ok("FLOOR", &[Value::Float(-0.5)], Value::Float(-1.0));
        ok("CEIL", &[Value::Float(0.5)], Value::Float(1.0));
        ok("SIGN", &[Value::Int(-9)], Value::Int(-1));
        ok("SIGN", &[dec(0, 3)], Value::Int(0));
        ok("SIGN", &[dec(1, 3)], Value::Int(1));
        ok("SIGN", &[Value::Float(-0.0)], Value::Float(0.0));
        // NULLIF returns its first argument unless the two are equal.
        ok("NULLIF", &[Value::Int(1), Value::Int(1)], Value::Null);
        ok("NULLIF", &[Value::Int(1), dec(10, 1)], Value::Null);
        ok("NULLIF", &[Value::Int(1), Value::Int(2)], Value::Int(1));
        ok("NULLIF", &[Value::Int(1), Value::Null], Value::Int(1));
        ok("NULLIF", &[Value::Null, Value::Int(1)], Value::Null);
        assert!(run("NULLIF", &[Value::Int(1), text("1")]).is_err());
    }
}

#[cfg(test)]
mod bound_tests {
    use super::*;

    #[test]
    fn out_of_range_dates_and_oversized_bytes_are_errors_not_panics() {
        // A parameter can carry a date its type would refuse.
        for days in [i32::MAX, i32::MIN] {
            let field = Value::Text("year".into());
            assert!(
                call("EXTRACT", &[&field, &Value::Date(days)])
                    .unwrap()
                    .is_err()
            );
        }
        // A replacement that repeats a large match stops at the text bound.
        let big = "a".repeat(MAX_TEXT / 2);
        let pattern = regex("a+", false).unwrap();
        assert!(matches!(
            regex_replace(&pattern, &big, &"\\&".repeat(1 << 16), false),
            Err(Error::ResourceLimit(_))
        ));
        assert_eq!(
            regex_replace(&pattern, "aa-a", "\\&\\&", true).unwrap(),
            Value::Text("aaaa-aa".into())
        );
        // Hex text is two characters a byte and must still fit a text.
        let bytes = Value::Bytes(vec![0; 1 << 23]);
        assert!(matches!(
            crate::cast::cast(&bytes, &crate::model::DataType::Text),
            Err(Error::ResourceLimit(_))
        ));
        let bytes = Value::Bytes(vec![0xab; 4]);
        assert_eq!(
            crate::cast::cast(&bytes, &crate::model::DataType::Text).unwrap(),
            Value::Text("\\xabababab".into())
        );
    }
}
