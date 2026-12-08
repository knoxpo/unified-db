//! Typed layer over [`crate::Orm`] that generated clients build on.
//!
//! Generated code supplies one [`Model`] per schema model plus typed column and relation
//! handles; everything here is generic over them.
use crate::{
    Aggregate, Executor, Filter, Key, Nested, Node, Op, Orm, OrmError, Quantifier, Query, Record,
    Result, TextMode, Write,
};
use db_core::Value;
use std::marker::PhantomData;

pub use db_core::FileValue;

fn decode<T>(expected: &str, value: &Value) -> Result<T> {
    Err(OrmError::Decode(format!(
        "expected {expected}, found {value:?}"
    )))
}

pub trait IntoValue {
    fn into_value(self) -> Value;
}
pub trait FromValue: Sized {
    fn from_value(value: Value) -> Result<Self>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Uuid(pub [u8; 16]);
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Bytes(pub Vec<u8>);
/// Microseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp(pub i64);
/// Days since 1970-01-01.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date(pub i32);
/// Microseconds since midnight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Time(pub i64);
/// Exact decimal: `coefficient / 10^scale`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Decimal {
    pub coefficient: i128,
    pub scale: u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Interval {
    pub months: i32,
    pub micros: i64,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Json(pub serde_json::Value);

macro_rules! scalar {
    ($ty:ty, $name:literal, $value:ident => $into:expr, $pattern:pat => $from:expr) => {
        impl IntoValue for $ty {
            fn into_value(self) -> Value {
                let $value = self;
                $into
            }
        }
        impl FromValue for $ty {
            fn from_value(value: Value) -> Result<Self> {
                match value {
                    $pattern => Ok($from),
                    other => decode($name, &other),
                }
            }
        }
    };
}
scalar!(bool, "Bool", v => Value::Bool(v), Value::Bool(v) => v);
scalar!(i64, "Int", v => Value::Int(v), Value::Int(v) => v);
scalar!(f64, "Float", v => Value::Float(v), Value::Float(v) => v);
scalar!(String, "Text", v => Value::Text(v), Value::Text(v) => v);
scalar!(Bytes, "Bytes", v => Value::Bytes(v.0), Value::Bytes(v) => Bytes(v));
scalar!(Uuid, "Uuid", v => Value::Uuid(v.0), Value::Uuid(v) => Uuid(v));
scalar!(Timestamp, "Timestamp", v => Value::Timestamp(v.0), Value::Timestamp(v) => Timestamp(v));
scalar!(Date, "Date", v => Value::Date(v.0), Value::Date(v) => Date(v));
scalar!(Time, "Time", v => Value::Time(v.0), Value::Time(v) => Time(v));
scalar!(Json, "Json", v => Value::Json(v.0), Value::Json(v) => Json(v));
scalar!(FileValue, "File", v => Value::File(v), Value::File(v) => v);
scalar!(
    Decimal, "Decimal",
    v => Value::Decimal { coefficient: v.coefficient, scale: v.scale },
    Value::Decimal { coefficient, scale } => Decimal { coefficient, scale }
);
scalar!(
    Interval, "Interval",
    v => Value::Interval { months: v.months, micros: v.micros },
    Value::Interval { months, micros } => Interval { months, micros }
);
impl IntoValue for Value {
    fn into_value(self) -> Value {
        self
    }
}
impl FromValue for Value {
    fn from_value(value: Value) -> Result<Self> {
        Ok(value)
    }
}
impl IntoValue for &str {
    fn into_value(self) -> Value {
        Value::Text(self.into())
    }
}
impl<T: IntoValue> IntoValue for Option<T> {
    fn into_value(self) -> Value {
        self.map_or(Value::Null, IntoValue::into_value)
    }
}
impl<T: FromValue> FromValue for Option<T> {
    fn from_value(value: Value) -> Result<Self> {
        match value {
            Value::Null => Ok(None),
            other => T::from_value(other).map(Some),
        }
    }
}
impl<T: IntoValue> IntoValue for Vec<T> {
    fn into_value(self) -> Value {
        Value::Array(self.into_iter().map(IntoValue::into_value).collect())
    }
}
impl<T: FromValue> FromValue for Vec<T> {
    fn from_value(value: Value) -> Result<Self> {
        match value {
            Value::Array(items) => items.into_iter().map(T::from_value).collect(),
            other => decode("Array", &other),
        }
    }
}

/// A value held inside a JSON document: a member of a declared schema `type`.
pub trait JsonMember: Sized {
    fn to_json(self) -> serde_json::Value;
    fn from_json(value: serde_json::Value) -> Result<Self>;
}
fn decode_json<T>(expected: &str, value: &serde_json::Value) -> Result<T> {
    Err(OrmError::Decode(format!(
        "expected JSON {expected}, found {value}"
    )))
}
macro_rules! json_member {
    ($ty:ty, $name:literal, $value:ident => $into:expr, $json:ident => $from:expr) => {
        impl JsonMember for $ty {
            fn to_json(self) -> serde_json::Value {
                let $value = self;
                $into
            }
            fn from_json($json: serde_json::Value) -> Result<Self> {
                match $from {
                    Some(value) => Ok(value),
                    None => decode_json($name, &$json),
                }
            }
        }
    };
}
json_member!(bool, "boolean", v => v.into(), json => json.as_bool());
json_member!(i64, "integer", v => v.into(), json => json.as_i64());
// A non-finite float has no JSON form; it becomes null, which a required member refuses.
json_member!(f64, "number", v => v.into(), json => json.as_f64());
json_member!(String, "string", v => v.into(), json => json.as_str().map(str::to_string));
impl JsonMember for Json {
    fn to_json(self) -> serde_json::Value {
        self.0
    }
    fn from_json(value: serde_json::Value) -> Result<Self> {
        Ok(Json(value))
    }
}
impl<T: JsonMember> JsonMember for Option<T> {
    fn to_json(self) -> serde_json::Value {
        self.map_or(serde_json::Value::Null, JsonMember::to_json)
    }
    fn from_json(value: serde_json::Value) -> Result<Self> {
        match value {
            serde_json::Value::Null => Ok(None),
            other => T::from_json(other).map(Some),
        }
    }
}
impl<T: JsonMember> JsonMember for Vec<T> {
    fn to_json(self) -> serde_json::Value {
        serde_json::Value::Array(self.into_iter().map(JsonMember::to_json).collect())
    }
    fn from_json(value: serde_json::Value) -> Result<Self> {
        match value {
            serde_json::Value::Array(items) => items.into_iter().map(T::from_json).collect(),
            other => decode_json("array", &other),
        }
    }
}

/// A `Json` column whose content is a declared type, or lists of one.
#[derive(Debug, Clone, PartialEq)]
pub struct JsonOf<T>(pub T);
impl<T> std::ops::Deref for JsonOf<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}
impl<T> From<T> for JsonOf<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}
impl<T: JsonMember> IntoValue for JsonOf<T> {
    fn into_value(self) -> Value {
        Value::Json(self.0.to_json())
    }
}
impl<T: JsonMember> FromValue for JsonOf<T> {
    fn from_value(value: Value) -> Result<Self> {
        match value {
            Value::Json(json) => T::from_json(json).map(JsonOf),
            other => decode("Json", &other),
        }
    }
}

/// For generated code: the members of the JSON object a declared type is stored as.
pub fn json_object(
    value: serde_json::Value,
    name: &str,
) -> Result<serde_json::Map<String, serde_json::Value>> {
    match value {
        serde_json::Value::Object(object) => Ok(object),
        other => decode_json(name, &other),
    }
}
/// For generated code: one member, absent read as `null`.
pub fn take_member<T: JsonMember>(
    object: &mut serde_json::Map<String, serde_json::Value>,
    name: &str,
) -> Result<T> {
    T::from_json(object.remove(name).unwrap_or(serde_json::Value::Null))
        .map_err(|error| OrmError::Decode(format!("member `{name}`: {error}")))
}
/// For generated code: writes one member.
pub fn put_member<T: JsonMember>(
    object: &mut serde_json::Map<String, serde_json::Value>,
    name: &str,
    value: T,
) {
    object.insert(name.into(), value.to_json());
}
/// Every member not taken yet, each read as a `T`: the keys a `[key] T` line allows.
pub fn take_rest<T: JsonMember>(
    object: &mut serde_json::Map<String, serde_json::Value>,
) -> Result<std::collections::BTreeMap<String, T>> {
    std::mem::take(object)
        .into_iter()
        .map(|(key, value)| match T::from_json(value) {
            Ok(value) => Ok((key, value)),
            Err(error) => Err(OrmError::Decode(format!("member `{key}`: {error}"))),
        })
        .collect()
}

/// A unique key of a model: its primary key or a declared unique set.
pub trait UniqueKey {
    fn into_key(self) -> Key;
}
/// A create or update input.
pub trait Input {
    fn into_write(self) -> Write;
}
pub trait Model: Sized {
    /// The model's name in the schema.
    const NAME: &'static str;
    type Unique: UniqueKey;
    type Create: Input;
    type Update: Input;
    fn from_record(record: Record) -> Result<Self>;
}

/// Takes a scalar field out of a record.
pub fn take<T: FromValue>(record: &mut Record, field: &str) -> Result<T> {
    match record.remove(field) {
        Some(Node::Value(value)) => {
            T::from_value(value).map_err(|e| OrmError::Decode(format!("{field}: {e}")))
        }
        _ => Err(OrmError::Decode(format!("{field}: missing"))),
    }
}
/// Takes an included to-one relation; `None` when it was not included or is absent.
pub fn one<M: Model>(record: &mut Record, relation: &str) -> Result<Option<Box<M>>> {
    match record.remove(relation) {
        Some(Node::One(Some(related))) => Ok(Some(Box::new(M::from_record(*related)?))),
        _ => Ok(None),
    }
}
/// Takes an included to-many relation; `None` when it was not included.
pub fn many<M: Model>(record: &mut Record, relation: &str) -> Result<Option<Vec<M>>> {
    match record.remove(relation) {
        Some(Node::Many(related)) => related
            .into_iter()
            .map(M::from_record)
            .collect::<Result<_>>()
            .map(Some),
        _ => Ok(None),
    }
}

/// A condition on records of model `M`.
pub struct Where<M> {
    pub filter: Filter,
    model: PhantomData<fn() -> M>,
}
impl<M> Clone for Where<M> {
    fn clone(&self) -> Self {
        Self::new(self.filter.clone())
    }
}
impl<M> Where<M> {
    pub fn new(filter: Filter) -> Self {
        Self {
            filter,
            model: PhantomData,
        }
    }
    pub fn and(self, other: Self) -> Self {
        Self::new(Filter::And(vec![self.filter, other.filter]))
    }
    pub fn or(self, other: Self) -> Self {
        Self::new(Filter::Or(vec![self.filter, other.filter]))
    }
    #[allow(clippy::should_implement_trait)]
    pub fn not(self) -> Self {
        Self::new(Filter::Not(Box::new(self.filter)))
    }
    /// True when every condition holds; true for an empty list.
    pub fn all(conditions: Vec<Self>) -> Self {
        Self::new(Filter::And(
            conditions.into_iter().map(|c| c.filter).collect(),
        ))
    }
    /// True when some condition holds; false for an empty list.
    pub fn any(conditions: Vec<Self>) -> Self {
        Self::new(Filter::Or(
            conditions.into_iter().map(|c| c.filter).collect(),
        ))
    }
}
pub struct OrderBy<M> {
    field: &'static str,
    descending: bool,
    model: PhantomData<fn() -> M>,
}

/// A scalar field of model `M` holding `T`.
pub struct Col<M, T> {
    name: &'static str,
    types: PhantomData<fn() -> (M, T)>,
}
impl<M, T> Col<M, T> {
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            types: PhantomData,
        }
    }
    pub fn asc(self) -> OrderBy<M> {
        OrderBy {
            field: self.name,
            descending: false,
            model: PhantomData,
        }
    }
    pub fn desc(self) -> OrderBy<M> {
        OrderBy {
            field: self.name,
            descending: true,
            model: PhantomData,
        }
    }
    pub fn sum(self) -> Aggregate {
        Aggregate::Sum(self.name.into())
    }
    pub fn avg(self) -> Aggregate {
        Aggregate::Avg(self.name.into())
    }
    pub fn min(self) -> Aggregate {
        Aggregate::Min(self.name.into())
    }
    pub fn max(self) -> Aggregate {
        Aggregate::Max(self.name.into())
    }
    /// The field's schema name, for `group_by`.
    pub fn name(self) -> String {
        self.name.into()
    }
}
impl<M, T: IntoValue> Col<M, T> {
    fn compare(self, op: Op, value: T) -> Where<M> {
        Where::new(Filter::Compare {
            field: self.name.into(),
            op,
            value: value.into_value(),
        })
    }
    /// Equal; `None` on an optional field means IS NULL.
    pub fn eq(self, value: T) -> Where<M> {
        self.compare(Op::Eq, value)
    }
    pub fn ne(self, value: T) -> Where<M> {
        self.compare(Op::Ne, value)
    }
    pub fn lt(self, value: T) -> Where<M> {
        self.compare(Op::Lt, value)
    }
    pub fn lte(self, value: T) -> Where<M> {
        self.compare(Op::Le, value)
    }
    pub fn gt(self, value: T) -> Where<M> {
        self.compare(Op::Gt, value)
    }
    pub fn gte(self, value: T) -> Where<M> {
        self.compare(Op::Ge, value)
    }
    pub fn in_list(self, values: Vec<T>) -> Where<M> {
        Where::new(Filter::In {
            field: self.name.into(),
            values: values.into_iter().map(IntoValue::into_value).collect(),
            negated: false,
        })
    }
    pub fn not_in(self, values: Vec<T>) -> Where<M> {
        Where::new(Filter::In {
            field: self.name.into(),
            values: values.into_iter().map(IntoValue::into_value).collect(),
            negated: true,
        })
    }
}
impl<M, T> Col<M, Option<T>> {
    pub fn is_null(self) -> Where<M> {
        Where::new(Filter::eq(self.name, Value::Null))
    }
    pub fn is_not_null(self) -> Where<M> {
        Where::new(Filter::Compare {
            field: self.name.into(),
            op: Op::Ne,
            value: Value::Null,
        })
    }
}
/// Field types that hold text.
pub trait Textual {}
impl Textual for String {}
impl Textual for Option<String> {}
impl<M, T: Textual> Col<M, T> {
    fn text(self, mode: TextMode, text: &str, insensitive: bool) -> Where<M> {
        Where::new(Filter::Text {
            field: self.name.into(),
            mode,
            text: text.into(),
            insensitive,
        })
    }
    /// Substring match. `%` and `_` in `text` are literal.
    pub fn contains(self, text: &str) -> Where<M> {
        self.text(TextMode::Contains, text, false)
    }
    pub fn starts_with(self, text: &str) -> Where<M> {
        self.text(TextMode::StartsWith, text, false)
    }
    pub fn ends_with(self, text: &str) -> Where<M> {
        self.text(TextMode::EndsWith, text, false)
    }
    /// Like [`Col::contains`], comparing lower-cased text.
    pub fn icontains(self, text: &str) -> Where<M> {
        self.text(TextMode::Contains, text, true)
    }
    pub fn istarts_with(self, text: &str) -> Where<M> {
        self.text(TextMode::StartsWith, text, true)
    }
    pub fn iends_with(self, text: &str) -> Where<M> {
        self.text(TextMode::EndsWith, text, true)
    }
}

/// A relation field of model `M` leading to model `T`.
pub struct Rel<M, T> {
    name: &'static str,
    types: PhantomData<fn() -> (M, T)>,
}
pub struct Include<M> {
    relation: &'static str,
    query: Query,
    model: PhantomData<fn() -> M>,
}
impl<M, T: Model> Rel<M, T> {
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            types: PhantomData,
        }
    }
    fn quantified(self, quantifier: Quantifier, condition: Option<Where<T>>) -> Where<M> {
        Where::new(Filter::Relation {
            relation: self.name.into(),
            quantifier,
            filter: condition.map(|c| Box::new(c.filter)),
        })
    }
    /// At least one related record matches.
    pub fn some(self, condition: Where<T>) -> Where<M> {
        self.quantified(Quantifier::Some, Some(condition))
    }
    /// No related record fails the condition (true when there are none).
    pub fn every(self, condition: Where<T>) -> Where<M> {
        self.quantified(Quantifier::Every, Some(condition))
    }
    /// No related record matches.
    pub fn none(self, condition: Where<T>) -> Where<M> {
        self.quantified(Quantifier::None, Some(condition))
    }
    /// The related record exists and matches.
    pub fn is(self, condition: Where<T>) -> Where<M> {
        self.quantified(Quantifier::Is, Some(condition))
    }
    pub fn is_not(self, condition: Where<T>) -> Where<M> {
        self.quantified(Quantifier::IsNot, Some(condition))
    }
    /// There is at least one related record.
    pub fn exists(self) -> Where<M> {
        self.quantified(Quantifier::Some, None)
    }
    /// There is no related record.
    pub fn is_empty(self) -> Where<M> {
        self.quantified(Quantifier::None, None)
    }
    /// Load the related records with the parent.
    pub fn include(self) -> Include<M> {
        self.include_with(Find::new())
    }
    /// Load related records that match `find`, ordered and sliced per parent, with its own includes.
    pub fn include_with(self, find: Find<T>) -> Include<M> {
        Include {
            relation: self.name,
            query: find.query,
            model: PhantomData,
        }
    }
}

/// A read of model `M`: conditions, ordering, paging and includes.
pub struct Find<M> {
    query: Query,
    model: PhantomData<fn() -> M>,
}
/// Starts a read; the model is inferred from where it is used.
pub fn find<M>() -> Find<M> {
    Find::new()
}
impl<M> Default for Find<M> {
    fn default() -> Self {
        Self::new()
    }
}
impl<M> Find<M> {
    pub fn new() -> Self {
        Self {
            query: Query::default(),
            model: PhantomData,
        }
    }
    /// Adds a condition; several calls are combined with AND.
    pub fn filter(mut self, condition: Where<M>) -> Self {
        self.query.filter = Some(match self.query.filter.take() {
            Some(existing) => Filter::And(vec![existing, condition.filter]),
            None => condition.filter,
        });
        self
    }
    pub fn order_by(mut self, order: OrderBy<M>) -> Self {
        self.query
            .order
            .push((order.field.into(), order.descending));
        self
    }
    pub fn take(mut self, count: u64) -> Self {
        self.query.take = Some(count);
        self
    }
    pub fn skip(mut self, count: u64) -> Self {
        self.query.skip = Some(count);
        self
    }
    pub fn include(mut self, include: Include<M>) -> Self {
        self.query
            .include
            .push((include.relation.into(), include.query));
        self
    }
}
impl<M: Model> Find<M> {
    /// Start at the record with this primary key, inclusive. Order by the primary key.
    pub fn cursor(mut self, key: M::Unique) -> Self {
        self.query.cursor = Some(key.into_key());
        self
    }
}

/// The operations on one model.
pub struct Delegate<'a, M, E: Executor> {
    orm: &'a mut Orm<E>,
    model: PhantomData<fn() -> M>,
}
impl<'a, M: Model, E: Executor> Delegate<'a, M, E> {
    pub fn new(orm: &'a mut Orm<E>) -> Self {
        Self {
            orm,
            model: PhantomData,
        }
    }
    fn including(includes: Vec<Include<M>>) -> Query {
        Query {
            include: includes
                .into_iter()
                .map(|i| (i.relation.into(), i.query))
                .collect(),
            ..Query::default()
        }
    }
    pub fn find_many(&mut self, find: Find<M>) -> Result<Vec<M>> {
        self.orm
            .find_many(M::NAME, &find.query)?
            .into_iter()
            .map(M::from_record)
            .collect()
    }
    pub fn find_first(&mut self, find: Find<M>) -> Result<Option<M>> {
        self.orm
            .find_first(M::NAME, &find.query)?
            .map(M::from_record)
            .transpose()
    }
    pub fn find_unique(&mut self, key: M::Unique) -> Result<Option<M>> {
        self.find_unique_with(key, Vec::new())
    }
    pub fn find_unique_with(
        &mut self,
        key: M::Unique,
        includes: Vec<Include<M>>,
    ) -> Result<Option<M>> {
        self.orm
            .find_unique(M::NAME, &key.into_key(), &Self::including(includes))?
            .map(M::from_record)
            .transpose()
    }
    /// Creates the record and everything nested in its input, atomically.
    pub fn create(&mut self, input: M::Create) -> Result<M> {
        M::from_record(
            self.orm
                .create(M::NAME, input.into_write(), &Query::default())?,
        )
    }
    pub fn create_many(&mut self, inputs: Vec<M::Create>) -> Result<u64> {
        self.orm
            .create_many(M::NAME, inputs.into_iter().map(Input::into_write).collect())
    }
    pub fn update(&mut self, key: M::Unique, input: M::Update) -> Result<M> {
        M::from_record(self.orm.update(
            M::NAME,
            &key.into_key(),
            input.into_write(),
            &Query::default(),
        )?)
    }
    pub fn upsert(&mut self, key: M::Unique, create: M::Create, update: M::Update) -> Result<M> {
        M::from_record(self.orm.upsert(
            M::NAME,
            &key.into_key(),
            create.into_write(),
            update.into_write(),
            &Query::default(),
        )?)
    }
    /// Deletes the record and returns it as it was.
    pub fn delete(&mut self, key: M::Unique) -> Result<M> {
        M::from_record(
            self.orm
                .delete(M::NAME, &key.into_key(), &Query::default())?,
        )
    }
    /// Sets the input's scalar fields on every matching record. Nested writes are refused.
    pub fn update_many(&mut self, condition: Option<Where<M>>, input: M::Update) -> Result<u64> {
        let write = input.into_write();
        if !write.nested.is_empty() {
            return Err(OrmError::Invalid(
                "update_many takes scalar fields only".into(),
            ));
        }
        self.orm
            .update_many(M::NAME, condition.as_ref().map(|c| &c.filter), write.values)
    }
    pub fn delete_many(&mut self, condition: Option<Where<M>>) -> Result<u64> {
        self.orm
            .delete_many(M::NAME, condition.as_ref().map(|c| &c.filter))
    }
    pub fn count(&mut self, condition: Option<Where<M>>) -> Result<u64> {
        self.orm
            .count(M::NAME, condition.as_ref().map(|c| &c.filter))
    }
    /// One value per aggregate, in the order given.
    pub fn aggregate(
        &mut self,
        condition: Option<Where<M>>,
        aggregates: &[Aggregate],
    ) -> Result<Vec<Value>> {
        self.orm
            .aggregate(M::NAME, condition.as_ref().map(|c| &c.filter), aggregates)
    }
    /// Group keys and aggregate values per distinct combination of `by`.
    pub fn group_by(
        &mut self,
        by: &[String],
        condition: Option<Where<M>>,
        aggregates: &[Aggregate],
    ) -> Result<Vec<(Vec<Value>, Vec<Value>)>> {
        self.orm.group_by(
            M::NAME,
            by,
            condition.as_ref().map(|c| &c.filter),
            aggregates,
        )
    }
}

/// Builder steps generated inputs share.
pub fn set(write: &mut Write, field: &str, value: impl IntoValue) {
    write.values.retain(|(name, _)| name != field);
    write.values.push((field.into(), value.into_value()));
}
pub fn nest(write: &mut Write, relation: &str, nested: Nested) {
    write.nested.push((relation.into(), nested));
}
pub fn keys<K: UniqueKey>(keys: Vec<K>) -> Vec<Key> {
    keys.into_iter().map(UniqueKey::into_key).collect()
}
pub fn writes<I: Input>(inputs: Vec<I>) -> Vec<Write> {
    inputs.into_iter().map(Input::into_write).collect()
}

/// Native graph, text-search and JSON operations.
impl<M: Model, E: Executor> Delegate<'_, M, E> {
    /// Records of model `T` reachable from the record with primary key `start` over this
    /// `@@edge` model: the edge's `to` model, or its `from` model when `inbound`.
    pub fn traverse<S: UniqueKey, T: Model>(
        &mut self,
        start: S,
        hops: usize,
        inbound: bool,
    ) -> Result<Vec<T>> {
        let start: Vec<Value> = start
            .into_key()
            .into_iter()
            .map(|(_, value)| value)
            .collect();
        self.orm
            .traverse(M::NAME, &start, hops, inbound)?
            .into_iter()
            .map(T::from_record)
            .collect()
    }
    /// Full-text matches in one of the model's `@@search` indexes, best first, with scores.
    pub fn search(&mut self, index: &str, text: &str, limit: usize) -> Result<Vec<(M, f64)>> {
        self.orm
            .search(M::NAME, index, text, limit)?
            .into_iter()
            .map(|(record, score)| Ok((M::from_record(record)?, score)))
            .collect()
    }
    /// Replaces (or with `None` removes) the value at `path` inside a JSON field.
    pub fn patch_json<T>(
        &mut self,
        key: M::Unique,
        field: Col<M, T>,
        path: &str,
        replacement: Option<Value>,
    ) -> Result<()> {
        self.orm
            .patch_json(M::NAME, &key.into_key(), field.name, path, replacement)
    }
}

/// A member inside a `Json` field that holds a declared type. Generated code builds these:
/// `Contact::phone(profile::contact())`.
#[derive(Debug, Clone)]
pub struct JsonCol<M, T> {
    field: &'static str,
    path: Vec<&'static str>,
    types: PhantomData<fn() -> (M, T)>,
}
impl<M, T> From<Col<M, JsonOf<T>>> for JsonCol<M, T> {
    fn from(col: Col<M, JsonOf<T>>) -> Self {
        Self {
            field: col.name,
            path: Vec::new(),
            types: PhantomData,
        }
    }
}
impl<M, T> From<Col<M, Option<JsonOf<T>>>> for JsonCol<M, T> {
    fn from(col: Col<M, Option<JsonOf<T>>>) -> Self {
        Self {
            field: col.name,
            path: Vec::new(),
            types: PhantomData,
        }
    }
}
impl<M, T> JsonCol<M, T> {
    /// For generated code: one member further in.
    pub fn member<U>(mut self, name: &'static str) -> JsonCol<M, U> {
        self.path.push(name);
        JsonCol {
            field: self.field,
            path: self.path,
            types: PhantomData,
        }
    }
    fn test(self, kind: crate::JsonKind, op: Op, value: Value) -> Where<M> {
        Where::new(Filter::Json {
            field: self.field.into(),
            path: self.path.into_iter().map(str::to_string).collect(),
            kind,
            op,
            value,
        })
    }
}
/// A JSON member that can be compared: Bool, Int, Float, Text and enums.
pub trait JsonScalar: IntoValue {
    const KIND: crate::JsonKind;
}
impl JsonScalar for bool {
    const KIND: crate::JsonKind = crate::JsonKind::Bool;
}
impl JsonScalar for i64 {
    const KIND: crate::JsonKind = crate::JsonKind::Int;
}
impl JsonScalar for f64 {
    const KIND: crate::JsonKind = crate::JsonKind::Number;
}
impl JsonScalar for String {
    const KIND: crate::JsonKind = crate::JsonKind::Text;
}
impl<M, T: JsonScalar> JsonCol<M, T> {
    pub fn eq(self, value: T) -> Where<M> {
        self.test(T::KIND, Op::Eq, value.into_value())
    }
    pub fn ne(self, value: T) -> Where<M> {
        self.test(T::KIND, Op::Ne, value.into_value())
    }
    pub fn lt(self, value: T) -> Where<M> {
        self.test(T::KIND, Op::Lt, value.into_value())
    }
    pub fn lte(self, value: T) -> Where<M> {
        self.test(T::KIND, Op::Le, value.into_value())
    }
    pub fn gt(self, value: T) -> Where<M> {
        self.test(T::KIND, Op::Gt, value.into_value())
    }
    pub fn gte(self, value: T) -> Where<M> {
        self.test(T::KIND, Op::Ge, value.into_value())
    }
    /// The member is absent or JSON `null`.
    pub fn is_null(self) -> Where<M> {
        self.test(T::KIND, Op::Eq, Value::Null)
    }
    pub fn is_not_null(self) -> Where<M> {
        self.test(T::KIND, Op::Ne, Value::Null)
    }
}
