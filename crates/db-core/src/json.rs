use crate::{Error, Result};
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::collections::BTreeSet;

struct Unique;
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct Check;
        impl<'de> Visitor<'de> for Check {
            type Value = Unique;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("JSON with unique object keys")
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> std::result::Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> std::result::Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> std::result::Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_none<E: de::Error>(self) -> std::result::Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_unit<E: de::Error>(self) -> std::result::Result<Unique, E> {
                Ok(Unique)
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut a: A,
            ) -> std::result::Result<Unique, A::Error> {
                while a.next_element::<Unique>()?.is_some() {}
                Ok(Unique)
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut a: A,
            ) -> std::result::Result<Unique, A::Error> {
                let mut keys = BTreeSet::new();
                while let Some(k) = a.next_key::<String>()? {
                    if !keys.insert(k) {
                        return Err(de::Error::custom("duplicate JSON object key"));
                    }
                    a.next_value::<Unique>()?;
                }
                Ok(Unique)
            }
        }
        d.deserialize_any(Check)
    }
}
pub(crate) fn check_unique_json(bytes: &[u8]) -> Result<()> {
    let mut d = serde_json::Deserializer::from_slice(bytes);
    Unique::deserialize(&mut d)
        .map_err(|_| Error::Validation("invalid JSON or duplicate object key".into()))?;
    d.end()
        .map_err(|_| Error::Validation("trailing JSON".into()))
}
pub fn parse_json(s: &str) -> Result<Value> {
    parse_json_bounded(s, 1024 * 1024)
}
pub(crate) fn parse_json_bounded(s: &str, limit: usize) -> Result<Value> {
    if s.len() > limit {
        return Err(Error::ResourceLimit("JSON bytes".into()));
    }
    check_unique_json(s.as_bytes())?;
    let v = parse_json_value(s, 0)?;
    check_depth(&v, 0)?;
    Ok(v)
}

fn parse_json_value(s: &str, depth: usize) -> Result<Value> {
    use serde_json::value::RawValue;
    if depth > 64 {
        return Err(Error::ResourceLimit("JSON nesting".into()));
    }
    let invalid = || Error::Validation("invalid JSON".into());
    // Decode containers by token so serde's private arbitrary-number object key stays a key.
    match s.trim_start().as_bytes().first() {
        Some(b'{') => {
            let object: std::collections::BTreeMap<String, &RawValue> =
                serde_json::from_str(s).map_err(|_| invalid())?;
            object
                .into_iter()
                .map(|(key, raw)| Ok((key, parse_json_value(raw.get(), depth + 1)?)))
                .collect::<Result<serde_json::Map<_, _>>>()
                .map(Value::Object)
        }
        Some(b'[') => {
            let array: Vec<&RawValue> = serde_json::from_str(s).map_err(|_| invalid())?;
            array
                .into_iter()
                .map(|raw| parse_json_value(raw.get(), depth + 1))
                .collect::<Result<Vec<_>>>()
                .map(Value::Array)
        }
        Some(b'"') => serde_json::from_str(s)
            .map(Value::String)
            .map_err(|_| invalid()),
        Some(b't' | b'f') => serde_json::from_str(s)
            .map(Value::Bool)
            .map_err(|_| invalid()),
        Some(b'n') if s.trim() == "null" => Ok(Value::Null),
        _ => serde_json::from_str(s)
            .map(Value::Number)
            .map_err(|_| invalid()),
    }
}

pub(crate) fn deserialize_json<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Value, D::Error> {
    let raw = Box::<serde_json::value::RawValue>::deserialize(deserializer)?;
    parse_json(raw.get()).map_err(de::Error::custom)
}

pub(crate) fn deserialize_optional_json<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Value>, D::Error> {
    Option::<Box<serde_json::value::RawValue>>::deserialize(deserializer)?
        .map(|raw| parse_json(raw.get()).map_err(de::Error::custom))
        .transpose()
}

type SchemaRegistry<T> = std::collections::BTreeMap<String, std::collections::BTreeMap<u64, T>>;

fn decode_schema_registry<E: de::Error>(
    raw: SchemaRegistry<Box<serde_json::value::RawValue>>,
) -> std::result::Result<SchemaRegistry<Value>, E> {
    raw.into_iter()
        .map(|(name, versions)| {
            let versions = versions
                .into_iter()
                .map(|(version, raw)| {
                    parse_json(raw.get())
                        .map(|value| (version, value))
                        .map_err(E::custom)
                })
                .collect::<std::result::Result<_, _>>()?;
            Ok((name, versions))
        })
        .collect()
}

pub(crate) fn deserialize_schema_registry<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<SchemaRegistry<Value>, D::Error> {
    decode_schema_registry(
        SchemaRegistry::<Box<serde_json::value::RawValue>>::deserialize(deserializer)?,
    )
}

pub(crate) fn deserialize_optional_schema_registry<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<SchemaRegistry<Value>>, D::Error> {
    Option::<SchemaRegistry<Box<serde_json::value::RawValue>>>::deserialize(deserializer)?
        .map(decode_schema_registry)
        .transpose()
}

pub(crate) fn check_depth(value: &Value, depth: usize) -> Result<()> {
    if depth > 64 {
        return Err(Error::ResourceLimit("JSON nesting".into()));
    }
    match value {
        Value::Array(a) => {
            for v in a {
                check_depth(v, depth + 1)?;
            }
        }
        Value::Object(o) => {
            for v in o.values() {
                check_depth(v, depth + 1)?;
            }
        }
        Value::Number(n) => {
            if canonical_number(&n.to_string()).is_none() {
                return Err(Error::Validation(
                    "JSON numeric exponent outside i64".into(),
                ));
            }
        }
        _ => {}
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PathPart {
    Key(String),
    Index(usize),
}
pub(crate) fn compile_path(path: &str) -> Result<Vec<PathPart>> {
    if !path.starts_with('$') || path.len() > 4096 {
        return Err(Error::Validation("JSON path root or size".into()));
    }
    let mut rest = &path[1..];
    let mut parts = Vec::new();
    while !rest.is_empty() {
        if parts.len() >= 64 {
            return Err(Error::ResourceLimit("JSON path depth".into()));
        }
        if let Some(r) = rest.strip_prefix('.') {
            let end = r.find(['.', '[']).unwrap_or(r.len());
            let key = &r[..end];
            if key.is_empty()
                || key
                    .chars()
                    .any(|c| c.is_whitespace() || matches!(c, ']' | '\"' | '\'' | '$'))
            {
                return Err(Error::Unsupported("JSON object path syntax".into()));
            }
            parts.push(PathPart::Key(key.to_owned()));
            rest = &r[end..];
        } else if let Some(r) = rest.strip_prefix('[') {
            let end = r
                .find(']')
                .ok_or_else(|| Error::Validation("unclosed JSON path".into()))?;
            let index = &r[..end];
            if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
                return Err(Error::Validation("JSON array index".into()));
            }
            parts.push(PathPart::Index(
                index
                    .parse()
                    .map_err(|_| Error::Validation("JSON array index".into()))?,
            ));
            rest = &r[end + 1..];
        } else {
            return Err(Error::Unsupported("JSON path syntax".into()));
        }
    }
    Ok(parts)
}
pub fn json_path<'a>(value: &'a Value, path: &str) -> Result<Option<&'a Value>> {
    let parts = compile_path(path)?;
    let mut current = value;
    for part in parts {
        let next = match part {
            PathPart::Key(k) => current.as_object().and_then(|v| v.get(&k)),
            PathPart::Index(i) => current.as_array().and_then(|v| v.get(i)),
        };
        let Some(next) = next else { return Ok(None) };
        current = next;
    }
    Ok(Some(current))
}

/// Object subsets and unordered array containment; scalar/array coercion is absent.
pub fn json_contains(container: &Value, candidate: &Value) -> bool {
    match (container, candidate) {
        (Value::Object(a), Value::Object(b)) => b
            .iter()
            .all(|(k, v)| a.get(k).is_some_and(|x| json_contains(x, v))),
        (Value::Array(a), Value::Array(b)) => {
            b.iter().all(|v| a.iter().any(|x| json_contains(x, v)))
        }
        (Value::Number(a), Value::Number(b)) => match (
            canonical_number(&a.to_string()),
            canonical_number(&b.to_string()),
        ) {
            (Some(a), Some(b)) => a == b,
            _ => a.to_string() == b.to_string(),
        },
        _ => container == candidate,
    }
}
pub fn json_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| json_equal(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, v)| b.get(k).is_some_and(|b| json_equal(v, b)))
        }
        (Value::Number(_), Value::Number(_)) => json_contains(a, b),
        _ => a == b,
    }
}
fn canonical_number(s: &str) -> Option<(bool, String, i64)> {
    let (negative, s) = s.strip_prefix('-').map_or((false, s), |s| (true, s));
    let (s, e) = s
        .split_once(['e', 'E'])
        .map_or(Some((s, 0i64)), |(s, e)| Some((s, e.parse::<i64>().ok()?)))?;
    let (a, b) = s.split_once('.').unwrap_or((s, ""));
    let mut digits = format!("{a}{b}").trim_start_matches('0').to_owned();
    if digits.is_empty() {
        return Some((false, "0".into(), 0));
    }
    let mut scale = i64::try_from(b.len()).ok()?.checked_sub(e)?;
    while digits.ends_with('0') {
        digits.pop();
        scale = scale.checked_sub(1)?;
    }
    Some((negative, digits, scale))
}
pub(crate) fn number_compare(
    a: &serde_json::Number,
    b: &serde_json::Number,
) -> Result<std::cmp::Ordering> {
    let (na, a, sa) = canonical_number(&a.to_string())
        .ok_or_else(|| Error::Validation("JSON numeric range".into()))?;
    let (nb, b, sb) = canonical_number(&b.to_string())
        .ok_or_else(|| Error::Validation("JSON numeric range".into()))?;
    if na != nb {
        return Ok(if na {
            std::cmp::Ordering::Less
        } else {
            std::cmp::Ordering::Greater
        });
    }
    if a == "0" && b == "0" {
        return Ok(std::cmp::Ordering::Equal);
    }
    if a == "0" {
        return Ok(std::cmp::Ordering::Less);
    }
    if b == "0" {
        return Ok(std::cmp::Ordering::Greater);
    }
    let ma = i128::try_from(a.len()).unwrap_or(i128::MAX) - i128::from(sa);
    let mb = i128::try_from(b.len()).unwrap_or(i128::MAX) - i128::from(sb);
    let c = ma.cmp(&mb).then_with(|| {
        let len = a.len().max(b.len());
        a.bytes()
            .chain(std::iter::repeat(b'0'))
            .take(len)
            .cmp(b.bytes().chain(std::iter::repeat(b'0')).take(len))
    });
    Ok(if na { c.reverse() } else { c })
}

const MAX_SCHEMA_STEPS: usize = 100_000;

fn schema_step(remaining: &mut usize) -> Result<()> {
    *remaining = remaining
        .checked_sub(1)
        .ok_or_else(|| Error::ResourceLimit("JSON schema work".into()))?;
    Ok(())
}

pub(crate) fn validate_schema_definition(schema: &Value) -> Result<()> {
    check_depth(schema, 0)?;
    struct BoundedBytes {
        remaining: usize,
        exceeded: bool,
    }
    impl std::io::Write for BoundedBytes {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let Some(remaining) = self.remaining.checked_sub(bytes.len()) else {
                self.exceeded = true;
                return Err(std::io::Error::other("JSON schema bytes"));
            };
            self.remaining = remaining;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    // Native schema admission must use the same byte bound as persisted decoding.
    let mut bytes = BoundedBytes {
        remaining: 1024 * 1024,
        exceeded: false,
    };
    if serde_json::to_writer(&mut bytes, schema).is_err() {
        return Err(if bytes.exceeded {
            Error::ResourceLimit("JSON schema bytes".into())
        } else {
            Error::Validation("JSON schema encoding".into())
        });
    }
    fn walk(
        s: &Value,
        root: &Value,
        references: &mut BTreeSet<String>,
        depth: usize,
        remaining: &mut usize,
    ) -> Result<()> {
        schema_step(remaining)?;
        if depth > 64 {
            return Err(Error::ResourceLimit("schema reference depth".into()));
        }
        if s.is_boolean() {
            return Ok(());
        }
        let o = s
            .as_object()
            .ok_or_else(|| Error::Validation("schema must be object or boolean".into()))?;
        for (k, v) in o {
            match k.as_str() {
                "$schema" | "$id" | "title" | "description" | "default" | "examples" | "format" => {
                }
                "type" => {
                    for t in if let Some(a) = v.as_array() {
                        a.iter().collect()
                    } else {
                        vec![v]
                    } {
                        if !matches!(
                            t.as_str(),
                            Some(
                                "null"
                                    | "boolean"
                                    | "object"
                                    | "array"
                                    | "number"
                                    | "integer"
                                    | "string"
                            )
                        ) {
                            return Err(Error::Validation("schema type".into()));
                        }
                    }
                }
                "required" => {
                    if !v.as_array().is_some_and(|a| a.iter().all(Value::is_string)) {
                        return Err(Error::Validation("required must be string array".into()));
                    }
                }
                "properties" | "$defs" => {
                    for v in v
                        .as_object()
                        .ok_or_else(|| Error::Validation("schema properties".into()))?
                        .values()
                    {
                        walk(v, root, references, depth + 1, remaining)?;
                    }
                }
                "additionalProperties" | "items" => {
                    walk(v, root, references, depth + 1, remaining)?;
                }
                "$ref" => {
                    let r = v.as_str().filter(|s| s.starts_with("#/")).ok_or_else(|| {
                        Error::Unsupported("remote or root JSON references".into())
                    })?;
                    let target = root.pointer(&r[1..]).ok_or_else(|| {
                        Error::Validation("unresolved local schema reference".into())
                    })?;
                    if references.insert(r.to_owned()) {
                        walk(target, root, references, depth + 1, remaining)?;
                    }
                }
                "enum" => {
                    if !v.is_array() {
                        return Err(Error::Validation("enum must be array".into()));
                    }
                }
                "minimum" | "maximum" | "exclusiveMinimum" | "exclusiveMaximum" => {
                    if !v.is_number() {
                        return Err(Error::Validation("numeric schema bound".into()));
                    }
                }
                "minItems" | "maxItems" => {
                    if v.as_u64().is_none() {
                        return Err(Error::Validation("array bound".into()));
                    }
                }
                _ => return Err(Error::Unsupported(format!("JSON Schema keyword {k}"))),
            }
        }
        Ok(())
    }
    let mut remaining = MAX_SCHEMA_STEPS;
    walk(schema, schema, &mut BTreeSet::new(), 0, &mut remaining)
}

pub fn validate_json_schema(schema: &Value, value: &Value) -> Result<()> {
    validate_schema_definition(schema)?;
    check_depth(value, 0)?;
    fn fail(path: &str, keyword: &str) -> Error {
        Error::Validation(format!("JSON instance {path}: {keyword}"))
    }
    fn visit(
        s: &Value,
        v: &Value,
        root: &Value,
        path: &str,
        depth: usize,
        remaining: &mut usize,
    ) -> Result<()> {
        schema_step(remaining)?;
        if depth > 64 {
            return Err(Error::ResourceLimit("schema reference depth".into()));
        }
        if s == &Value::Bool(true) {
            return Ok(());
        }
        if s == &Value::Bool(false) {
            return Err(fail(path, "false schema"));
        }
        if let Some(r) = s.get("$ref").and_then(Value::as_str) {
            visit(
                root.pointer(&r[1..]).ok_or_else(|| fail(path, "$ref"))?,
                v,
                root,
                path,
                depth + 1,
                remaining,
            )?;
        }
        if let Some(t) = s.get("type") {
            let matches = |t: &str| match t {
                "null" => v.is_null(),
                "boolean" => v.is_boolean(),
                "object" => v.is_object(),
                "array" => v.is_array(),
                "string" => v.is_string(),
                "number" => v.is_number(),
                "integer" => v.as_number().is_some_and(|n| {
                    canonical_number(&n.to_string()).is_some_and(|(_, _, scale)| scale <= 0)
                }),
                _ => false,
            };
            if !t.as_str().is_some_and(matches)
                && !t
                    .as_array()
                    .is_some_and(|a| a.iter().any(|t| t.as_str().is_some_and(matches)))
            {
                return Err(fail(path, "type"));
            }
        }
        if let Some(e) = s.get("enum").and_then(Value::as_array)
            && !e.iter().any(|x| json_equal(x, v))
        {
            return Err(fail(path, "enum"));
        }
        if let Some(o) = v.as_object() {
            if let Some(required) = s.get("required").and_then(Value::as_array) {
                for k in required {
                    if !o.contains_key(k.as_str().ok_or_else(|| fail(path, "required"))?) {
                        return Err(fail(path, "required"));
                    }
                }
            }
            for (k, val) in o {
                let child = format!("{path}/{}", k.replace('~', "~0").replace('/', "~1"));
                if let Some(p) = s.get("properties").and_then(|p| p.get(k)) {
                    visit(p, val, root, &child, depth + 1, remaining)?;
                } else if let Some(a) = s.get("additionalProperties") {
                    visit(a, val, root, &child, depth + 1, remaining)?;
                }
            }
        }
        if let Some(a) = v.as_array() {
            if s.get("minItems")
                .and_then(Value::as_u64)
                .is_some_and(|n| (a.len() as u64) < n)
            {
                return Err(fail(path, "minItems"));
            }
            if s.get("maxItems")
                .and_then(Value::as_u64)
                .is_some_and(|n| (a.len() as u64) > n)
            {
                return Err(fail(path, "maxItems"));
            }
            if let Some(items) = s.get("items") {
                for (i, val) in a.iter().enumerate() {
                    visit(
                        items,
                        val,
                        root,
                        &format!("{path}/{i}"),
                        depth + 1,
                        remaining,
                    )?;
                }
            }
        }
        if let Some(n) = v.as_number() {
            for (k, cmp) in [
                ("minimum", 0),
                ("maximum", 1),
                ("exclusiveMinimum", 2),
                ("exclusiveMaximum", 3),
            ] {
                if let Some(bound) = s.get(k).and_then(Value::as_number) {
                    let c = number_compare(n, bound)?;
                    if match cmp {
                        0 => c.is_lt(),
                        1 => c.is_gt(),
                        2 => !c.is_gt(),
                        _ => !c.is_lt(),
                    } {
                        return Err(fail(path, k));
                    }
                }
            }
        }
        Ok(())
    }
    let mut remaining = MAX_SCHEMA_STEPS;
    visit(schema, value, schema, "$", 0, &mut remaining)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_references_validate_the_referenced_schema() {
        for schema in [
            serde_json::json!({"minimum":3,"$ref":"#/minimum"}),
            serde_json::json!({"default":{"pattern":"x"},"$ref":"#/default"}),
        ] {
            assert!(validate_json_schema(&schema, &Value::Null).is_err());
        }
    }
    #[test]
    fn local_reference_expansion_has_a_shared_work_budget() {
        let mut definitions = serde_json::Map::new();
        definitions.insert("level0".into(), Value::Bool(true));
        let mut instance = Value::Null;
        for level in 1..=22 {
            let reference = format!("#/$defs/level{}", level - 1);
            definitions.insert(
                format!("level{level}"),
                serde_json::json!({"$ref":reference,"properties":{"a":{"$ref":reference}}}),
            );
            instance = serde_json::json!({"a":instance});
        }
        let schema = serde_json::json!({"$defs":definitions,"$ref":"#/$defs/level22"});
        assert_eq!(
            validate_json_schema(&schema, &instance),
            Err(Error::ResourceLimit("JSON schema work".into()))
        );
    }
    #[test]
    fn private_number_key_is_not_a_numeric_literal() {
        let value = parse_json(r#"{"$serde_json::private::Number":"1"}"#).unwrap();
        assert!(value.is_object());
        for input in [
            r#"[{"$serde_json::private::Number":"1","other":true}]"#,
            r#"{"nested":{"$serde_json::private::Number":"1e9999999"}}"#,
            r#"[1e100, {"$serde_json::private::Number":"not a number"}]"#,
            r#"{"$serde_json::private::RawValue":"null"}"#,
        ] {
            let value = parse_json(input).unwrap();
            assert_eq!(parse_json(&value.to_string()).unwrap(), value);
        }
    }
    #[test]
    fn oversized_native_schema_is_rejected_before_staging_a_durable_effect() {
        let schema = serde_json::json!({"default":"x".repeat(1024 * 1024)});
        let db = crate::Database::memory().unwrap();
        let mut tx = db.begin(&db.admin_session("tenant")).unwrap();
        assert_eq!(
            tx.register_json_schema("oversized", 1, schema),
            Err(Error::ResourceLimit("JSON schema bytes".into()))
        );
        assert!(!tx.has_writes());
        assert_eq!(tx.json_schema("oversized", 1), Err(Error::NotFound));
    }
    #[test]
    fn typed_json_decoders_preserve_reserved_keys() {
        #[derive(serde::Deserialize)]
        struct Envelope {
            #[serde(deserialize_with = "deserialize_json")]
            value: Value,
            #[serde(default, deserialize_with = "deserialize_optional_json")]
            schema: Option<Value>,
        }
        let decoded: Envelope = serde_json::from_str(
            r#"{"value":{"$serde_json::private::Number":"1"},"schema":{"$serde_json::private::Number":"2"}}"#,
        )
        .unwrap();
        assert!(decoded.value.is_object());
        assert!(decoded.schema.unwrap().is_object());
        let decoded: Envelope = serde_json::from_str(r#"{"value":1e100}"#).unwrap();
        assert_eq!(decoded.value, parse_json("1e100").unwrap());
        assert!(decoded.schema.is_none());
        let native =
            crate::Value::Json(parse_json(r#"{"$serde_json::private::Number":"1"}"#).unwrap());
        let decoded =
            serde_json::from_value::<crate::Value>(serde_json::to_value(&native).unwrap()).unwrap();
        assert_eq!(decoded, native);
    }
    #[test]
    fn wire_json_round_trip_preserves_reserved_keys_and_schema_metadata() {
        use crate::{Column, DataType, StoragePolicy, Table, Value as DbValue, wire};
        use std::io::Cursor;
        let object = parse_json(r#"{"$serde_json::private::Number":"1"}"#).unwrap();
        let schema =
            parse_json(r#"{"type":"object","default":{"$serde_json::private::Number":"1"}}"#)
                .unwrap();
        for operation in [
            wire::Operation::Sql {
                query: "SELECT $1".into(),
                params: vec![DbValue::Json(object.clone())],
            },
            wire::Operation::CreateTable(Table::new(
                "objects",
                vec![Column {
                    name: "object".into(),
                    data_type: DataType::Json {
                        schema: Some(schema.clone()),
                    },
                    nullable: false,
                }],
                vec!["object".into()],
                StoragePolicy::Durable,
            )),
        ] {
            let request = wire::Request {
                version: wire::VERSION,
                request_id: "reserved-key".into(),
                transaction: None,
                deadline_ms: None,
                operation,
            };
            let mut bytes = Vec::new();
            wire::write_frame(&mut bytes, &request).unwrap();
            let decoded: wire::Request = wire::read_frame(&mut Cursor::new(&bytes)).unwrap();
            let mut encoded_again = Vec::new();
            wire::write_frame(&mut encoded_again, &decoded).unwrap();
            assert_eq!(encoded_again, bytes);
            match decoded.operation {
                wire::Operation::Sql { params, .. } => {
                    assert_eq!(params, vec![DbValue::Json(object.clone())]);
                }
                wire::Operation::CreateTable(table) => {
                    assert_eq!(
                        table.columns[0].data_type,
                        DataType::Json {
                            schema: Some(schema.clone())
                        }
                    );
                }
                _ => unreachable!(),
            }
        }
    }
    #[test]
    fn recovery_and_isolated_backup_preserve_json_objects_and_registered_schemas() {
        use crate::{Column, DataType, Database, StoragePolicy, Table, Value as DbValue};
        fn copy_tree(source: &std::path::Path, destination: &std::path::Path) {
            std::fs::create_dir(destination).unwrap();
            for entry in std::fs::read_dir(source).unwrap() {
                let entry = entry.unwrap();
                let target = destination.join(entry.file_name());
                if entry.file_type().unwrap().is_dir() {
                    copy_tree(&entry.path(), &target);
                } else {
                    std::fs::copy(entry.path(), target).unwrap();
                }
            }
        }
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let object = parse_json(r#"{"$serde_json::private::Number":"1"}"#).unwrap();
        let schema = parse_json(
            r#"{"type":"object","default":{"$serde_json::private::Number":"1"},"properties":{"$serde_json::private::Number":{"type":"string"}},"additionalProperties":false}"#,
        )
        .unwrap();
        {
            let db = Database::open(&source, [51; 32]).unwrap();
            let admin = db.admin_session("tenant");
            let mut tx = db.begin(&admin).unwrap();
            tx.register_json_schema("objects", 1, schema.clone())
                .unwrap();
            tx.create_table(Table::new(
                "objects",
                vec![
                    Column {
                        name: "id".into(),
                        data_type: DataType::Int,
                        nullable: false,
                    },
                    Column {
                        name: "object".into(),
                        data_type: DataType::Json {
                            schema: Some(schema.clone()),
                        },
                        nullable: false,
                    },
                ],
                vec!["id".into()],
                StoragePolicy::Durable,
            ))
            .unwrap();
            tx.insert(
                "objects",
                std::collections::BTreeMap::from([
                    ("id".into(), DbValue::Int(1)),
                    ("object".into(), DbValue::Json(object.clone())),
                ]),
            )
            .unwrap();
            tx.commit("reserved-json").unwrap();
        }
        let db = Database::open(&source, [51; 32]).unwrap();
        let admin = db.admin_session("tenant");
        let mut tx = db.begin(&admin).unwrap();
        assert_eq!(tx.json_schema("objects", 1).unwrap(), schema);
        assert_eq!(
            tx.get("objects", &vec![DbValue::Int(1)])
                .unwrap()
                .unwrap()
                .fields["object"]
                .value(),
            &DbValue::Json(object.clone())
        );
        drop(tx);
        let archive = root.path().join("archive");
        db.backup(&admin, &archive).unwrap();
        let restored = root.path().join("isolated-restore");
        copy_tree(&archive, &restored);
        let restored = Database::open(&restored, [51; 32]).unwrap();
        let mut tx = restored.begin(&restored.admin_session("tenant")).unwrap();
        assert_eq!(tx.json_schema("objects", 1).unwrap(), schema);
        assert_eq!(
            tx.get("objects", &vec![DbValue::Int(1)])
                .unwrap()
                .unwrap()
                .fields["object"]
                .value(),
            &DbValue::Json(object)
        );
    }
    #[test]
    fn subset_and_missing() {
        let s = serde_json::json!({"type":"object","required":["gsm"],"properties":{"gsm":{"type":"integer","minimum":80}},"additionalProperties":false});
        assert!(validate_json_schema(&s, &serde_json::json!({"gsm":180})).is_ok());
        assert!(validate_json_schema(&s, &serde_json::json!({"gsm":"180"})).is_err());
        assert!(validate_json_schema(&serde_json::json!({"pattern":"x"}), &Value::Null).is_err());
        assert_eq!(
            json_path(&serde_json::json!({"a":null}), "$.a").unwrap(),
            Some(&Value::Null)
        );
    }
}
