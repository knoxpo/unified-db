use crate::{Error, Expr, Result};
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Decimal {
        coefficient: i128,
        scale: u32,
    },
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
    File(crate::FileValue),
    Uuid([u8; 16]),
    Timestamp(i64),
    Array(Vec<Value>),
    Json(#[serde(deserialize_with = "crate::json::deserialize_json")] serde_json::Value),
    /// A span of time: whole calendar months, which vary in length, and microseconds,
    /// which do not (a day is always 86,400 seconds; timestamps are UTC).
    Interval {
        months: i32,
        micros: i64,
    },
    /// A calendar day: days since 1970-01-01, within years 0001 to 9999.
    Date(i32),
    /// A time of day: microseconds since midnight, below 24 hours.
    Time(i64),
}
impl Serialize for Value {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::{Error as _, SerializeStructVariant};
        match self {
            Self::Null => s.serialize_unit_variant("Value", 0, "Null"),
            Self::Bool(v) => s.serialize_newtype_variant("Value", 1, "Bool", v),
            Self::Int(v) => s.serialize_newtype_variant("Value", 2, "Int", v),
            Self::Decimal { coefficient, scale } => {
                let mut v = s.serialize_struct_variant("Value", 3, "Decimal", 2)?;
                v.serialize_field("coefficient", coefficient)?;
                v.serialize_field("scale", scale)?;
                v.end()
            }
            Self::Float(v) => {
                if !v.is_finite() {
                    return Err(S::Error::custom("nonfinite float"));
                }
                s.serialize_newtype_variant("Value", 4, "Float", v)
            }
            Self::Text(v) => s.serialize_newtype_variant("Value", 5, "Text", v),
            Self::Bytes(v) => s.serialize_newtype_variant("Value", 6, "Bytes", v),
            Self::File(v) => s.serialize_newtype_variant("Value", 11, "File", v),
            Self::Uuid(v) => s.serialize_newtype_variant("Value", 7, "Uuid", v),
            Self::Timestamp(v) => s.serialize_newtype_variant("Value", 8, "Timestamp", v),
            Self::Array(v) => s.serialize_newtype_variant("Value", 9, "Array", v),
            Self::Json(v) => s.serialize_newtype_variant("Value", 10, "Json", v),
            Self::Interval { months, micros } => {
                let mut v = s.serialize_struct_variant("Value", 12, "Interval", 2)?;
                v.serialize_field("months", months)?;
                v.serialize_field("micros", micros)?;
                v.end()
            }
            Self::Date(v) => s.serialize_newtype_variant("Value", 13, "Date", v),
            Self::Time(v) => s.serialize_newtype_variant("Value", 14, "Time", v),
        }
    }
}
pub type Row = BTreeMap<String, Value>;
pub type Key = Vec<Value>;

impl Value {
    pub fn as_bool(&self) -> Result<bool> {
        match self {
            Self::Bool(v) => Ok(*v),
            Self::Null => Ok(false),
            _ => Err(Error::Validation("expected boolean".into())),
        }
    }
    pub fn text(&self) -> Result<&str> {
        if let Self::Text(v) = self {
            Ok(v)
        } else {
            Err(Error::Validation("expected text".into()))
        }
    }
    pub fn compare(&self, other: &Self) -> Result<Ordering> {
        match (self, other) {
            (Self::Null, Self::Null) => Ok(Ordering::Equal),
            (Self::Null, _) => Ok(Ordering::Less),
            (_, Self::Null) => Ok(Ordering::Greater),
            (Self::Bool(a), Self::Bool(b)) => Ok(a.cmp(b)),
            (Self::Int(a), Self::Int(b)) => Ok(a.cmp(b)),
            (
                Self::Decimal {
                    coefficient: a,
                    scale: sa,
                },
                Self::Decimal {
                    coefficient: b,
                    scale: sb,
                },
            ) => compare_decimal(*a, *sa, *b, *sb),
            (
                Self::Int(a),
                Self::Decimal {
                    coefficient: b,
                    scale,
                },
            ) => compare_decimal(i128::from(*a), 0, *b, *scale),
            (
                Self::Decimal {
                    coefficient: a,
                    scale,
                },
                Self::Int(b),
            ) => compare_decimal(*a, *scale, i128::from(*b), 0),
            (Self::Float(a), Self::Float(b)) if a.is_finite() && b.is_finite() => a
                .partial_cmp(b)
                .ok_or_else(|| Error::Validation("invalid float".into())),
            (Self::Text(a), Self::Text(b)) => Ok(a.as_bytes().cmp(b.as_bytes())),
            (Self::Bytes(a), Self::Bytes(b)) => Ok(a.cmp(b)),
            (Self::Uuid(a), Self::Uuid(b)) => Ok(a.cmp(b)),
            (Self::Timestamp(a), Self::Timestamp(b)) => Ok(a.cmp(b)),
            (Self::Date(a), Self::Date(b)) => Ok(a.cmp(b)),
            (Self::Time(a), Self::Time(b)) => Ok(a.cmp(b)),
            // A month has no fixed length, so two intervals order only when one part
            // decides: equal months, or equal time parts.
            (
                Self::Interval {
                    months: a,
                    micros: x,
                },
                Self::Interval {
                    months: b,
                    micros: y,
                },
            ) if a == b || x == y => Ok(a.cmp(b).then(x.cmp(y))),
            (Self::Json(a), Self::Json(b)) if a == b => Ok(Ordering::Equal),
            (Self::Array(a), Self::Array(b)) if a == b => Ok(Ordering::Equal),
            _ => Err(Error::Validation("incompatible comparison".into())),
        }
    }
}
fn compare_decimal(a: i128, sa: u32, b: i128, sb: u32) -> Result<Ordering> {
    // Compare exact digits/exponents without multiplying into an overflowing coefficient.
    let number = |coefficient, scale| {
        format!("{coefficient}e-{scale}")
            .parse::<serde_json::Number>()
            .map_err(|_| Error::Validation("decimal comparison".into()))
    };
    crate::json::number_compare(&number(a, sa)?, &number(b, sb)?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Provenance {
    #[default]
    Durable,
    Volatile,
}
impl Provenance {
    pub fn union(self, other: Self) -> Self {
        if self == Self::Volatile || other == Self::Volatile {
            Self::Volatile
        } else {
            Self::Durable
        }
    }
}

/// Labels are intentionally absent from the wire and persistence formats.
#[derive(Debug, Clone, PartialEq)]
pub struct Datum {
    value: Value,
    provenance: Provenance,
}
impl Datum {
    /// Fresh data supplied by the trusted host or an external request.
    pub fn input(value: Value) -> Self {
        Self {
            value,
            provenance: Provenance::Durable,
        }
    }
    pub fn value(&self) -> &Value {
        &self.value
    }
    pub fn provenance(&self) -> Provenance {
        self.provenance
    }
    pub fn derived(value: Value, dependencies: impl IntoIterator<Item = Provenance>) -> Self {
        Self {
            value,
            provenance: dependencies
                .into_iter()
                .fold(Provenance::Durable, Provenance::union),
        }
    }
    pub fn with_provenance(mut self, p: Provenance) -> Self {
        self.provenance = self.provenance.union(p);
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LabeledRow {
    pub fields: BTreeMap<String, Datum>,
    pub provenance: Provenance,
}
impl LabeledRow {
    pub fn input(row: Row) -> Self {
        Self {
            fields: row.into_iter().map(|(k, v)| (k, Datum::input(v))).collect(),
            provenance: Provenance::Durable,
        }
    }
    pub fn values(&self) -> Row {
        self.fields
            .iter()
            .map(|(k, v)| (k.clone(), v.value.clone()))
            .collect()
    }
    pub fn provenance(&self) -> Provenance {
        self.fields
            .values()
            .fold(self.provenance, |p, v| p.union(v.provenance))
    }
}
#[derive(Debug, Clone, Default)]
pub struct Relation {
    pub rows: Vec<LabeledRow>,
    pub provenance: Provenance,
}

impl DataType {
    /// Whether `value` has exactly this type, so that its encoded key identity agrees with
    /// equality (and, with `ordering`, its encoded order with comparison) against every
    /// stored value of a column of this type, and such a comparison cannot fail.
    pub fn holds_exactly(&self, value: &Value, ordering: bool) -> bool {
        match (self, value) {
            (DataType::Int, Value::Int(_))
            | (DataType::Text, Value::Text(_))
            | (DataType::Timestamp, Value::Timestamp(_))
            | (DataType::Date, Value::Date(_))
            | (DataType::Time, Value::Time(_)) => true,
            (DataType::Bool, Value::Bool(_))
            | (DataType::Bytes, Value::Bytes(_))
            | (DataType::Uuid, Value::Uuid(_)) => !ordering,
            (DataType::Float, Value::Float(value)) => value.is_finite(),
            (
                DataType::Decimal { scale, .. },
                Value::Decimal {
                    scale: value_scale, ..
                },
            ) => u32::from(*scale) == *value_scale,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DataType {
    Bool,
    Int,
    Decimal {
        precision: u8,
        scale: u8,
    },
    Float,
    Text,
    Bytes,
    ObjectStorage {
        connection: Option<String>,
    },
    Uuid,
    Timestamp,
    Array(Box<DataType>),
    Enum(Vec<String>),
    Json {
        #[serde(default, deserialize_with = "crate::json::deserialize_optional_json")]
        schema: Option<serde_json::Value>,
    },
    Domain {
        name: String,
        base: Box<DataType>,
        check: Option<Box<Expr>>,
        /// Fractional-second digits (0 to 5) a TIME or TIMESTAMP base keeps: a value is
        /// rounded to them when assigned or cast, and no other value is ever stored.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        round: Option<u8>,
    },
    Interval,
    Date,
    Time,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    pub data_type: DataType,
    pub nullable: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StoragePolicy {
    Durable,
    MemoryOnly,
}
impl StoragePolicy {
    pub fn provenance(self) -> Provenance {
        match self {
            Self::Durable => Provenance::Durable,
            Self::MemoryOnly => Provenance::Volatile,
        }
    }
}
/// What happens to referencing rows when the referenced row is deleted. Updates of a
/// referenced key are always restricted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReferentialAction {
    #[default]
    Restrict,
    Cascade,
    SetNull,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ForeignKey {
    pub columns: Vec<String>,
    pub parent_table: String,
    pub parent_columns: Vec<String>,
    #[serde(default)]
    pub on_delete: ReferentialAction,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EdgeType {
    pub from_table: String,
    pub to_table: String,
    pub from_columns: Vec<String>,
    pub to_columns: Vec<String>,
    /// `Restrict` or `Cascade`; endpoints are never null.
    #[serde(default)]
    pub on_delete: ReferentialAction,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchIndex {
    pub name: String,
    pub fields: BTreeMap<String, f64>,
    pub stop_words: BTreeSet<String>,
    pub k1: f64,
    pub b: f64,
    /// Named, versioned text analysis. Fixed for the life of the index: postings are
    /// stored, never re-derived on replay, so changing it means replacing the index.
    #[serde(default = "default_search_analyzer")]
    pub analyzer: String,
    /// Words that also match their listed alternatives at query time.
    #[serde(default)]
    pub synonyms: BTreeMap<String, BTreeSet<String>>,
    /// How structured search requests use this index. Query-time only: changing these
    /// never touches postings.
    #[serde(default)]
    pub settings: SearchSettings,
    /// Rows one declared foreign key away whose text this index also searches, by alias.
    /// A related field is named `alias.column` in `fields`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub related: BTreeMap<String, SearchRelation>,
}
/// One hop along a foreign key from the indexed table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchRelation {
    /// The related table.
    pub table: String,
    /// The foreign-key columns: on the indexed table, or on `table` when `many`.
    pub columns: Vec<String>,
    /// False: the one row the indexed row references. True: every row of `table`
    /// that references the indexed row.
    #[serde(default)]
    pub many: bool,
}
fn default_search_analyzer() -> String {
    "unicode_v1".into()
}
/// Stored defaults and ranking for structured search requests on one index. The default
/// value changes nothing: exact terms, BM25 order, no stored facets.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchSettings {
    /// Facets a request can ask for as configured.
    pub facets: Vec<FacetSetting>,
    pub typo: TypoTolerance,
    pub prefix: PrefixMode,
    /// Applied in order before custom ranking and the primary key. Empty means score only.
    pub ranking: Vec<RankingRule>,
    /// Index fields from most to least important, for the attribute rule. Unlisted fields
    /// follow in name order.
    pub attribute_order: Vec<String>,
    pub custom_ranking: Vec<CustomRank>,
    /// Keep only the best-ranked hit per value of this column.
    pub distinct: Option<String>,
    /// Index field to excerpt length in words.
    pub snippets: BTreeMap<String, u16>,
    pub default_limit: Option<usize>,
    pub default_highlight: Vec<String>,
    /// Order of the hits when a request names none; without it, the score.
    pub default_sort: Option<CustomRank>,
}
impl SearchSettings {
    /// Whether any setting names `column`; with a replacement, renames it everywhere.
    pub(crate) fn rename_column(&mut self, column: &str, replacement: Option<&str>) -> bool {
        let mut named = false;
        let mut name = |field: &mut String| {
            if field == column {
                named = true;
                if let Some(replacement) = replacement {
                    *field = replacement.into();
                }
            }
        };
        self.facets.iter_mut().for_each(|f| name(&mut f.field));
        self.attribute_order.iter_mut().for_each(&mut name);
        self.custom_ranking
            .iter_mut()
            .for_each(|rank| name(&mut rank.field));
        self.distinct.iter_mut().for_each(&mut name);
        self.default_sort
            .iter_mut()
            .for_each(|rank| name(&mut rank.field));
        self.default_highlight.iter_mut().for_each(&mut name);
        if self.typo.disabled_fields.remove(column) {
            named = true;
            self.typo
                .disabled_fields
                .insert(replacement.unwrap_or(column).into());
        }
        if let Some(words) = self.snippets.remove(column) {
            named = true;
            self.snippets
                .insert(replacement.unwrap_or(column).into(), words);
        }
        named
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FacetSetting {
    pub field: String,
    #[serde(default)]
    pub kind: FacetKind,
    #[serde(default = "default_facet_size")]
    pub size: usize,
    #[serde(default)]
    pub order: FacetOrder,
}
fn default_facet_size() -> usize {
    10
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FacetKind {
    #[default]
    Terms,
    Histogram {
        interval: i64,
    },
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FacetOrder {
    /// Most frequent first.
    #[default]
    Count,
    /// By value ascending.
    Alpha,
}
/// Lets a plain query word match indexed words within one or two single-character edits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TypoTolerance {
    pub enabled: bool,
    /// Shortest word, in characters, that may match with one edit.
    pub min_len_one: u8,
    /// Shortest word that may match with two edits.
    pub min_len_two: u8,
    /// Index fields that only match exactly.
    pub disabled_fields: BTreeSet<String>,
    /// Words that only match exactly, stored in analyzed form.
    pub exempt_words: BTreeSet<String>,
}
impl Default for TypoTolerance {
    fn default() -> Self {
        Self {
            enabled: false,
            min_len_one: 4,
            min_len_two: 8,
            disabled_fields: BTreeSet::new(),
            exempt_words: BTreeSet::new(),
        }
    }
}
/// Which plain query words also match as the start of a longer indexed word.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrefixMode {
    #[default]
    None,
    /// The final word, while the query does not end in whitespace.
    Last,
    All,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RankingRule {
    /// Fewer edits first.
    Typo,
    /// A match in a more important field first.
    Attribute,
    /// Query words closer together first.
    Proximity,
    /// More whole-word, unedited matches first.
    Exactness,
    /// Higher BM25 score first.
    Score,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomRank {
    pub field: String,
    #[serde(default)]
    pub descending: bool,
}
impl SearchIndex {
    pub fn new(name: impl Into<String>, fields: impl IntoIterator<Item = (String, f64)>) -> Self {
        Self {
            name: name.into(),
            fields: fields.into_iter().collect(),
            stop_words: BTreeSet::new(),
            k1: 1.2,
            b: 0.75,
            analyzer: default_search_analyzer(),
            synonyms: BTreeMap::new(),
            related: BTreeMap::new(),
            settings: SearchSettings::default(),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexState {
    Building,
    Validating,
    Ready,
    Failed,
    Dropping,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderedIndex {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
    pub state: IndexState,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonPathIndex {
    pub name: String,
    pub field: String,
    pub path: String,
    pub data_type: DataType,
    pub state: IndexState,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Table {
    #[serde(default = "crate::public_namespace")]
    pub namespace: String,
    pub id: u64,
    pub version: u64,
    pub name: String,
    pub columns: Vec<Column>,
    pub primary_key: Vec<String>,
    pub storage: StoragePolicy,
    pub unique: Vec<Vec<String>>,
    pub foreign_keys: Vec<ForeignKey>,
    pub checks: Vec<Expr>,
    pub search: Vec<SearchIndex>,
    pub edge: Option<EdgeType>,
    pub hidden_fields: BTreeSet<String>,
    pub indexes: Vec<OrderedIndex>,
    #[serde(default)]
    pub json_indexes: Vec<JsonPathIndex>,
}
impl Table {
    pub fn new(
        name: impl Into<String>,
        columns: Vec<Column>,
        primary_key: Vec<String>,
        storage: StoragePolicy,
    ) -> Self {
        Self {
            namespace: crate::public_namespace(),
            id: 0,
            version: 1,
            name: name.into(),
            columns,
            primary_key,
            storage,
            unique: vec![],
            foreign_keys: vec![],
            checks: vec![],
            search: vec![],
            edge: None,
            hidden_fields: BTreeSet::new(),
            indexes: vec![],
            json_indexes: vec![],
        }
    }
    pub fn key(&self, row: &Row) -> Result<Key> {
        self.primary_key
            .iter()
            .map(|k| {
                row.get(k)
                    .cloned()
                    .filter(|v| *v != Value::Null)
                    .ok_or(Error::Constraint)
            })
            .collect()
    }
    pub fn validate(&self, row: &Row) -> Result<()> {
        if row.len() != self.columns.len()
            || row
                .keys()
                .any(|k| !self.columns.iter().any(|c| &c.name == k))
        {
            return Err(Error::Validation("row fields differ from schema".into()));
        }
        for c in &self.columns {
            let v = row
                .get(&c.name)
                .ok_or_else(|| Error::Validation("missing field".into()))?;
            if v == &Value::Null {
                if !c.nullable || self.primary_key.contains(&c.name) {
                    return Err(Error::Constraint);
                }
            } else {
                validate_value(&c.data_type, v)?;
            }
        }
        self.key(row)?;
        Ok(())
    }
}
/// `value` rounded to `digits` fractional-second digits, halves away from zero. A time
/// of day that would round up to 24:00:00 is refused rather than wrapped.
pub(crate) fn round_time(value: &Value, digits: u8) -> Result<Value> {
    if digits > 5 {
        return Err(Error::Validation("fractional-second precision".into()));
    }
    let unit = 10i64.pow(6 - u32::from(digits));
    let round = |micros: i64| {
        let half = if micros < 0 { -(unit / 2) } else { unit / 2 };
        micros
            .checked_add(half)
            .map(|shifted| shifted / unit * unit)
            .ok_or_else(|| Error::Validation("timestamp out of range".into()))
    };
    Ok(match value {
        Value::Timestamp(micros) => Value::Timestamp(round(*micros)?),
        Value::Time(micros) => {
            let rounded = round(*micros)?;
            if rounded >= 86_400_000_000 {
                return Err(Error::Validation("time of day out of range".into()));
            }
            Value::Time(rounded)
        }
        other => other.clone(),
    })
}

impl Table {
    /// Applies what assignment to a column does to a value before it is checked:
    /// rounding to the column's fractional-second precision. Labels are kept.
    pub(crate) fn assign(&self, row: &mut LabeledRow) -> Result<()> {
        for column in &self.columns {
            if let DataType::Domain {
                round: Some(digits),
                ..
            } = &column.data_type
                && let Some(datum) = row.fields.get_mut(&column.name)
            {
                let rounded = round_time(datum.value(), *digits)?;
                *datum = Datum::derived(rounded, [datum.provenance()]);
            }
        }
        Ok(())
    }
}

pub fn validate_value(t: &DataType, v: &Value) -> Result<()> {
    match (t, v) {
        (DataType::ObjectStorage { .. }, Value::File(crate::FileValue::Inline(bytes)))
            if bytes.len() <= crate::MAX_FILE_BYTES =>
        {
            Ok(())
        }
        (DataType::ObjectStorage { .. }, Value::File(crate::FileValue::Remote(object)))
            if object.byte_length <= crate::MAX_FILE_BYTES as u64
                && object.key.len() <= 1024
                && object.content_type == "application/octet-stream" =>
        {
            Ok(())
        }
        (DataType::Bool, Value::Bool(_))
        | (DataType::Int, Value::Int(_))
        | (DataType::Text, Value::Text(_))
        | (DataType::Bytes, Value::Bytes(_))
        | (DataType::Uuid, Value::Uuid(_))
        | (DataType::Timestamp, Value::Timestamp(_))
        | (DataType::Interval, Value::Interval { .. }) => Ok(()),
        // Years 0001 to 9999, and less than a day.
        (DataType::Date, Value::Date(days)) if (-719_162..=2_932_896).contains(days) => Ok(()),
        (DataType::Time, Value::Time(micros)) if (0..86_400_000_000).contains(micros) => Ok(()),
        (DataType::Float, Value::Float(v)) if v.is_finite() => Ok(()),
        (
            DataType::Decimal { precision, scale },
            Value::Decimal {
                coefficient,
                scale: s,
            },
        ) if *precision > 0
            && *precision <= 38
            && *scale <= *precision
            && u32::from(*scale) == *s
            && coefficient.unsigned_abs().to_string().len() <= usize::from(*precision) =>
        {
            Ok(())
        }
        (DataType::Enum(labels), Value::Text(label)) if labels.contains(label) => Ok(()),
        (DataType::Array(t), Value::Array(vs)) => {
            for v in vs {
                if *v != Value::Null {
                    validate_value(t, v)?;
                }
            }
            Ok(())
        }
        (
            DataType::Domain {
                base, check, round, ..
            },
            v,
        ) => {
            validate_value(base, v)?;
            if let Some(digits) = round
                && round_time(v, *digits)? != *v
            {
                return Err(Error::Constraint);
            }
            if let Some(check) = check {
                let result = domain_expression(check, v, 0)?;
                if result != Value::Null && !result.as_bool()? {
                    return Err(Error::Constraint);
                }
            }
            Ok(())
        }
        (DataType::Json { schema }, Value::Json(v)) => {
            let size = serde_json::to_vec(v)
                .map_err(|_| Error::Validation("JSON".into()))?
                .len();
            if size > 1024 * 1024 {
                return Err(Error::ResourceLimit("JSON bytes".into()));
            }
            crate::json::check_depth(v, 0)?;
            if let Some(s) = schema {
                crate::json::validate_json_schema(s, v)?;
            }
            Ok(())
        }
        _ => Err(Error::Validation(
            "value does not match declared type".into(),
        )),
    }
}

pub(crate) fn domain_expression(e: &Expr, value: &Value, depth: usize) -> Result<Value> {
    if depth > 32 {
        return Err(Error::ResourceLimit("domain expression nesting".into()));
    }
    match e {
        Expr::Literal(v) => Ok(v.clone()),
        Expr::Column(n) if n.eq_ignore_ascii_case("value") => Ok(value.clone()),
        Expr::Binary { left, op, right } => crate::binary(
            *op,
            &domain_expression(left, value, depth + 1)?,
            &domain_expression(right, value, depth + 1)?,
        ),
        Expr::Not(e) => {
            let v = domain_expression(e, value, depth + 1)?;
            if v == Value::Null {
                Ok(Value::Null)
            } else {
                Ok(Value::Bool(!v.as_bool()?))
            }
        }
        Expr::IsNull(e) => Ok(Value::Bool(
            domain_expression(e, value, depth + 1)? == Value::Null,
        )),
        // A check runs on every write without a work budget, so it may call only
        // functions whose cost is at most linear in the value being checked.
        Expr::Call { name, args }
            if matches!(
                name.to_ascii_uppercase().as_str(),
                "LENGTH" | "CHAR_LENGTH" | "ABS" | "SIGN"
            ) =>
        {
            let values = args
                .iter()
                .map(|argument| domain_expression(argument, value, depth + 1))
                .collect::<Result<Vec<_>>>()?;
            crate::scalar::call(
                &name.to_ascii_uppercase(),
                &values.iter().collect::<Vec<_>>(),
            )
            .unwrap_or_else(|| {
                Err(Error::Unsupported(
                    "domain CHECK must be a pure expression over VALUE".into(),
                ))
            })
        }
        _ => Err(Error::Unsupported(
            "domain CHECK must be a pure expression over VALUE".into(),
        )),
    }
}

/// Portable memcomparable tuple encoder. No host struct layout reaches storage.
pub fn encode_key(key: &Key) -> Result<Vec<u8>> {
    encode_values(key.iter())
}
/// `encode_key` over borrowed values: each value's encoding follows the previous one.
pub(crate) fn encode_values<'a>(values: impl Iterator<Item = &'a Value>) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for v in values {
        match v {
            Value::Null => return Err(Error::Constraint),
            Value::Bool(v) => {
                out.push(1);
                out.push(u8::from(*v));
            }
            Value::Int(v) => {
                out.push(2);
                out.extend_from_slice(&((*v as u64) ^ (1 << 63)).to_be_bytes());
            }
            Value::Decimal { coefficient, scale } => {
                out.push(3);
                out.extend_from_slice(&scale.to_be_bytes());
                out.extend_from_slice(&((*coefficient as u128) ^ (1 << 127)).to_be_bytes());
            }
            Value::Float(v) if v.is_finite() => {
                out.push(4);
                let bits = if *v == 0.0 {
                    0.0f64.to_bits()
                } else {
                    v.to_bits()
                };
                out.extend_from_slice(
                    &(if bits >> 63 != 0 {
                        !bits
                    } else {
                        bits ^ (1 << 63)
                    })
                    .to_be_bytes(),
                );
            }
            Value::Text(v) => {
                out.push(5);
                escape(v.as_bytes(), &mut out);
            }
            Value::Bytes(v) => {
                out.push(6);
                escape(v, &mut out);
            }
            Value::Uuid(v) => {
                out.push(7);
                out.extend_from_slice(v);
            }
            Value::Timestamp(v) => {
                out.push(8);
                out.extend_from_slice(&((*v as u64) ^ (1 << 63)).to_be_bytes());
            }
            Value::Date(v) => {
                out.push(9);
                out.extend_from_slice(&((*v as u32) ^ (1 << 31)).to_be_bytes());
            }
            Value::Time(v) => {
                out.push(10);
                out.extend_from_slice(&((*v as u64) ^ (1 << 63)).to_be_bytes());
            }
            _ => {
                return Err(Error::Validation(
                    "unsupported primary/index key type".into(),
                ));
            }
        }
    }
    if out.len() > 1024 * 1024 {
        return Err(Error::ResourceLimit("key bytes".into()));
    }
    Ok(out)
}
fn escape(bytes: &[u8], out: &mut Vec<u8>) {
    for b in bytes {
        out.push(*b);
        if *b == 0 {
            out.push(255);
        }
    }
    out.extend_from_slice(&[0, 0]);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    pub request_bytes: usize,
    pub transaction_bytes: usize,
    pub statement_ms: u64,
    pub transaction_ms: u64,
    pub rows: usize,
    pub graph_expansions: usize,
    pub routine_steps: u64,
    pub routine_frames: usize,
    /// Memory the database plans for, split by `Limits::budget`. `None` sizes it from the
    /// device: 40 % of physical memory or of the cgroup memory limit, whichever is less, and
    /// 40 % of 1 GiB where neither can be read.
    pub memory_bytes: Option<usize>,
    /// Admission budget for what the database holds in memory: changes not yet in a run,
    /// memory-only rows, and the index entries and search postings kept for every record.
    /// Records in runs on disk do not count. An estimate, not a process-RSS ceiling. `None`
    /// takes what `memory_bytes` leaves after the caches.
    pub instance_bytes: Option<usize>,
    /// Bytes of audit trail kept on disk (or in memory for a memory database); the oldest
    /// events are dropped past it. Never a reason to refuse a commit.
    pub audit_bytes: u64,
    pub audit_retention_seconds: u64,
    pub receipt_retention_seconds: u64,
    /// How long after a durable receipt expires its request id still reads as expired
    /// (uncertain) rather than new. Past it the id is forgotten at the next merge of its run.
    pub receipt_expired_horizon_seconds: u64,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            request_bytes: 16 * 1024 * 1024,
            transaction_bytes: 64 * 1024 * 1024,
            statement_ms: 30_000,
            transaction_ms: 60_000,
            rows: 100_000,
            graph_expansions: 100_000,
            routine_steps: 1_000_000,
            routine_frames: 32,
            memory_bytes: None,
            instance_bytes: None,
            audit_bytes: 32 * 1024 * 1024,
            audit_retention_seconds: 86400,
            receipt_retention_seconds: 86400,
            receipt_expired_horizon_seconds: 7 * 86400,
        }
    }
}

/// How `Limits::memory_bytes` is spent. The shares follow the 1 GB device plan: about
/// 400 MiB in all, half of it decoded blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// Decoded run blocks kept for point lookups (half).
    pub block_cache: usize,
    /// Decoded run partitions: block indexes and filters (1/25).
    pub partition_cache: usize,
    /// Log bytes, or growth of the in-memory changes, that start a checkpoint (1/12). Two
    /// such layers exist while one is written out.
    pub layer: usize,
    /// What admission lets the database hold in memory (`Limits::instance_bytes`, else
    /// the rest).
    pub admission: usize,
}

impl Limits {
    pub fn memory(&self) -> usize {
        self.memory_bytes.unwrap_or_else(device_memory_budget)
    }
    pub fn budget(&self) -> Budget {
        let mut budget = split(self.memory(), self.memory_bytes.is_none());
        if let Some(admission) = self.instance_bytes {
            budget.admission = admission;
        }
        budget
    }
}

/// Per-database ceilings on a budget sized from the device. Every database a server hosts
/// gets its own copy of the limits, so a share of the whole device per database would
/// multiply with their number; these keep the defaults that held before the budget. The
/// caches are shared by the process, so they are not capped.
/// ponytail: per-database caps; one process budget divided across hosted databases is the
/// upgrade.
const DERIVED_ADMISSION_MAX: usize = 256 << 20;
const DERIVED_LAYER_MAX: usize = 32 << 20;

/// Splits `total`; `derived` when it was sized from the device rather than set.
fn split(total: usize, derived: bool) -> Budget {
    let block_cache = total / 2;
    let partition_cache = total / 25;
    let mut layer = (total / 12).max(1 << 20);
    let mut admission = total - block_cache - partition_cache;
    if derived {
        layer = layer.min(DERIVED_LAYER_MAX);
        admission = admission.min(DERIVED_ADMISSION_MAX);
    }
    Budget {
        block_cache,
        partition_cache,
        layer,
        admission,
    }
}

/// 40 % of the device's memory, read once.
fn device_memory_budget() -> usize {
    static BUDGET: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *BUDGET.get_or_init(|| {
        let read = |path: &str| std::fs::read_to_string(path).ok();
        device_memory(
            read("/proc/meminfo").as_deref(),
            read("/sys/fs/cgroup/memory.max")
                .or_else(|| read("/sys/fs/cgroup/memory/memory.limit_in_bytes"))
                .as_deref(),
        ) / 5
            * 2
    })
}

/// The memory a process may use: physical memory (`MemTotal` of `/proc/meminfo`) or the
/// cgroup limit, whichever is less; 1 GiB where neither is known.
/// ponytail: Linux only; elsewhere the 1 GiB guess holds until `memory_bytes` is set.
fn device_memory(meminfo: Option<&str>, cgroup: Option<&str>) -> usize {
    let physical = meminfo.and_then(|text| {
        let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
        let kib: usize = line.split_whitespace().nth(1)?.parse().ok()?;
        kib.checked_mul(1024)
    });
    // "max" (cgroup v2) or a huge number (v1) means no limit.
    let limit = cgroup.and_then(|text| text.trim().parse::<usize>().ok());
    match (physical, limit) {
        (Some(p), Some(l)) => p.min(l),
        (Some(n), None) | (None, Some(n)) => n,
        (None, None) => 1 << 30,
    }
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    #[test]
    fn device_memory_takes_the_lesser_of_ram_and_the_cgroup_limit() {
        let meminfo = "MemTotal:        3884512 kB\nMemFree:  100 kB\n";
        assert_eq!(device_memory(Some(meminfo), None), 3884512 * 1024);
        assert_eq!(device_memory(Some(meminfo), Some("max\n")), 3884512 * 1024);
        assert_eq!(device_memory(Some(meminfo), Some("1073741824\n")), 1 << 30);
        assert_eq!(
            device_memory(Some(meminfo), Some("9223372036854771712\n")),
            3884512 * 1024
        );
        assert_eq!(device_memory(None, None), 1 << 30);
        assert_eq!(device_memory(Some("garbage"), Some("garbage")), 1 << 30);
    }

    #[test]
    fn the_budget_splits_memory_and_never_spends_more_than_it() {
        for total in [1 << 20, 400 << 20, 410 << 20, 6 << 30] {
            let limits = Limits {
                memory_bytes: Some(total),
                ..Limits::default()
            };
            let b = limits.budget();
            assert_eq!(b.block_cache, total / 2);
            assert!(b.block_cache + b.partition_cache + b.admission <= total);
            // Two layers live at once, and admission counts them.
            assert!(total < 24 << 20 || 2 * b.layer <= b.admission, "{total}");
        }
        // About the 1 GB device plan.
        let pi = Limits {
            memory_bytes: Some(400 << 20),
            ..Limits::default()
        }
        .budget();
        assert_eq!(pi.block_cache, 200 << 20);
        assert_eq!(pi.partition_cache, 16 << 20);
        assert_eq!(pi.layer, (400 << 20) / 12);
        assert_eq!(pi.admission, 184 << 20);
        // An explicit admission budget wins.
        let set = Limits {
            memory_bytes: Some(400 << 20),
            instance_bytes: Some(5),
            ..Limits::default()
        };
        assert_eq!(set.budget().admission, 5);
        // Sized from a large device, each database keeps the earlier per-database defaults;
        // the shared caches take their shares.
        let derived = split(6 << 30, true);
        assert_eq!(derived.block_cache, 3 << 30);
        assert_eq!(derived.admission, 256 << 20);
        assert_eq!(derived.layer, 32 << 20);
        assert_eq!(split(400 << 20, true).admission, 184 << 20);
        let unset = Limits::default().budget();
        assert!(unset.admission <= 256 << 20 && unset.layer <= 32 << 20);
    }
}

pub(crate) fn estimate_row(row: &Row) -> usize {
    row.iter().fold(0usize, |n, (k, v)| {
        n.saturating_add(k.len()).saturating_add(estimate_value(v))
    })
}
pub(crate) fn estimate_value(v: &Value) -> usize {
    match v {
        Value::Text(v) => v.len(),
        Value::Bytes(v) => v.len(),
        Value::File(crate::FileValue::Inline(v)) => v.len(),
        Value::File(crate::FileValue::Remote(v)) => v.key.len().saturating_add(512),
        Value::Array(a) => a
            .iter()
            .fold(0usize, |n, v| n.saturating_add(estimate_value(v))),
        Value::Json(v) => v.to_string().len(),
        _ => 32,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AccessPolicy {
    pub read: bool,
    pub write: bool,
    pub export_volatile: bool,
    #[serde(default)]
    pub constraint_probe: bool,
    pub denied_fields: BTreeSet<String>,
    pub denied_paths: BTreeMap<String, Vec<String>>,
    pub using: Option<Expr>,
    pub check: Option<Expr>,
}

#[cfg(test)]
mod decimal_comparison_tests {
    use super::*;

    #[test]
    fn exact_decimal_order_handles_full_coefficients_and_scales() {
        let cases = [
            ((0, 38), (0, 0), Ordering::Equal),
            ((1, 38), (i128::from(i64::MAX), 0), Ordering::Less),
            ((-1, 38), (-i128::from(i64::MAX), 0), Ordering::Greater),
            ((i128::MIN, 0), (i128::MAX, 0), Ordering::Less),
            ((i128::MIN, 38), (i128::MIN, 37), Ordering::Greater),
            ((100, 2), (1, 0), Ordering::Equal),
            ((-100, 2), (-1, 0), Ordering::Equal),
            ((1, u32::MAX), (0, 0), Ordering::Greater),
            ((-1, u32::MAX), (0, 0), Ordering::Less),
        ];
        for ((a, sa), (b, sb), expected) in cases {
            assert_eq!(compare_decimal(a, sa, b, sb).unwrap(), expected);
            assert_eq!(compare_decimal(b, sb, a, sa).unwrap(), expected.reverse());
        }
        for a in -10..=10 {
            for b in -10..=10 {
                for sa in 0..=3 {
                    for sb in 0..=3 {
                        let scale = sa.max(sb);
                        let expected =
                            (a * 10i128.pow(scale - sa)).cmp(&(b * 10i128.pow(scale - sb)));
                        assert_eq!(compare_decimal(a, sa, b, sb).unwrap(), expected);
                    }
                }
            }
        }
    }
}
