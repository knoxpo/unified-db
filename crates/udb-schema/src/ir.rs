//! Language-neutral schema model. The DSL parses into it, the catalog introspects into it,
//! and every client generator reads it.
use crate::model::{FacetKind, ReferentialAction, SearchSettings, StoragePolicy, Value};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fmt};

/// Scalar type names the schema language reserves.
pub const SCALARS: [&str; 15] = [
    "Bool",
    "Int",
    "Decimal",
    "Float",
    "Text",
    "Varchar",
    "Bytes",
    "File",
    "Uuid",
    "Timestamp",
    "Date",
    "Time",
    "Interval",
    "Json",
    "Vector",
];
const MAX_ARRAY_DEPTH: usize = 8;
const MAX_TYPE_DEPTH: usize = 8;

impl Type {
    /// Whether this is a declared `type` or an array of one: a `Json` column with a schema.
    pub fn is_composite(&self) -> bool {
        match self {
            Type::Composite(_) => true,
            Type::Array(inner) => inner.is_composite(),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaError {
    /// One-based; zero when the error is not tied to a source position.
    pub line: usize,
    pub column: usize,
    pub message: String,
}
impl SchemaError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            line: 0,
            column: 0,
            message: message.into(),
        }
    }
}
impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            write!(f, "{}", self.message)
        } else {
            write!(f, "{}:{}: {}", self.line, self.column, self.message)
        }
    }
}
impl std::error::Error for SchemaError {}
pub type Result<T> = std::result::Result<T, SchemaError>;

fn err<T>(message: impl Into<String>) -> Result<T> {
    Err(SchemaError::new(message))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Schema {
    pub enums: Vec<EnumDef>,
    /// Shapes of JSON values. A field of such a type is a `Json` column bound to its schema.
    #[serde(default)]
    pub types: Vec<TypeDef>,
    pub models: Vec<Model>,
    /// Which clients to generate and where. Tooling only: never part of the model that
    /// generated clients embed.
    #[serde(default, skip_serializing)]
    pub generators: Vec<Generator>,
    /// `datasource name { provider "postgresql" … }` blocks: the databases a schema is for.
    /// Embedded as `datasource` when there is exactly one, which is what a generated client
    /// gets (see `narrow`); clients read only where access rules are checked.
    #[serde(
        default,
        rename = "datasource",
        with = "one_datasource",
        skip_serializing_if = "not_one"
    )]
    pub datasources: Vec<Datasource>,
    /// With `rules "client"` or `"both"`: each model's rules for each role, compiled for the
    /// generated clients to apply before a statement reaches the database. Filled by the
    /// generator, never parsed.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub client_rules:
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, ClientRules>>,
    /// Functions, procedures and triggers. A backend compiles them; clients do not read them.
    #[serde(default, skip_serializing)]
    pub routines: Vec<crate::logic::Routine>,
    /// In one datasource's part (see `narrow`): the redis models its actions write, which
    /// live in another datasource. Never parsed or embedded.
    #[serde(skip)]
    pub action_models: Vec<Model>,
    /// `role name inherits …`: who rules grant access to. Clients read the names to refuse
    /// an undeclared role before sending anything.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<Role>,
    /// `auth { userId Int }`: values a client sets for one transaction, read as `auth.userId`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auth: Vec<AuthValue>,
    /// `auth from Customer { userId = id  role = role }`: the auth values, and the role, are
    /// read from one row of a model, found by the key a client passes. Without it a client
    /// passes the role and every value itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
}
/// Where a request's role and auth values come from: the row of `model` whose primary key
/// equals the auth value `key`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Identity {
    pub model: String,
    /// The auth value a client passes; it is read from the primary key field.
    pub key: String,
    /// The field holding the role, an enum of role names or `Text`; without it a client
    /// passes the role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Each auth value and the field it is read from, the key included.
    pub values: Vec<(String, String)>,
}
/// A role. Rules granted to a parent apply to it too.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Role {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parents: Vec<String>,
}
/// One value of the `auth` block. Unset, it is null.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuthValue {
    pub name: String,
    pub ty: Type,
    pub nullable: bool,
}
/// What a rule allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Op {
    Read,
    Create,
    Update,
    Delete,
}
impl Op {
    pub const ALL: [Op; 4] = [Op::Read, Op::Create, Op::Update, Op::Delete];
    pub fn name(self) -> &'static str {
        match self {
            Op::Read => "read",
            Op::Create => "create",
            Op::Update => "update",
            Op::Delete => "delete",
        }
    }
}
/// `@@allow(ops, roles, where: …, check: …)`, or with a name, `policy name on Model { … }`.
/// `using` limits the existing rows a role sees, updates or deletes; `check` limits the rows
/// it may create or leave behind after an update.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub name: Option<String>,
    /// Sorted, without repeats; all four is written `all`.
    pub ops: Vec<Op>,
    pub roles: Vec<String>,
    pub using: Option<crate::logic::Expr>,
    pub check: Option<crate::logic::Expr>,
}
/// `@deny(ops, roles)` on a field: those roles may not read or update that column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Deny {
    pub ops: Vec<Op>,
    pub roles: Vec<String>,
}
/// `datasource name { provider "postgresql"  version "17, 19"  url env("VAR")  rules "both" }`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Datasource {
    pub name: String,
    /// `postgresql` or `redis`.
    pub provider: String,
    /// Major server versions the schema may be applied to; empty is any supported one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<u32>,
    /// The environment variable holding the connection URL. Tooling only.
    #[serde(default, skip_serializing)]
    pub url_env: Option<String>,
    /// Where access rules are enforced.
    #[serde(default)]
    pub rules: RulesAt,
}
fn not_one(sources: &[Datasource]) -> bool {
    sources.len() != 1
}
/// A schema's one datasource as the object `datasource`; a list of several is not embedded.
mod one_datasource {
    use super::Datasource;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    pub fn serialize<S: Serializer>(sources: &[Datasource], s: S) -> Result<S::Ok, S::Error> {
        sources.first().serialize(s)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Datasource>, D::Error> {
        Ok(Option::<Datasource>::deserialize(d)?.into_iter().collect())
    }
}
/// What one role may do to one model, as SQL conditions over the model's table (columns
/// qualified by its table name) that a client adds to its statements. `None` is not
/// allowed at all; `"TRUE"` is every row.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ClientRules {
    pub read: Option<String>,
    /// A new row must pass it.
    pub create: Option<String>,
    /// The rows an update may change, and what each must pass after.
    pub update: Option<String>,
    pub update_check: Option<String>,
    pub delete: Option<String>,
    /// Columns this role may not read or set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_read: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_update: Vec<String>,
}
/// Where access rules are enforced: by the database's row security, by the generated
/// clients before they send a statement, or both.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RulesAt {
    #[default]
    Database,
    Client,
    Both,
}
impl RulesAt {
    pub fn name(self) -> &'static str {
        match self {
            RulesAt::Database => "database",
            RulesAt::Client => "client",
            RulesAt::Both => "both",
        }
    }
    /// Whether `udb push` makes roles, privileges and policies.
    pub fn database(self) -> bool {
        self != RulesAt::Client
    }
    /// Whether generated clients check rules themselves.
    pub fn client(self) -> bool {
        self != RulesAt::Database
    }
}
/// The providers a generator of each kind takes.
pub const CLIENT_PROVIDERS: [&str; 2] = ["typescript", "go"];
pub const DIAGRAM_PROVIDERS: [&str; 2] = ["mermaid", "drawio"];
/// `generator name { provider "…" output "…" key "value" }`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Generator {
    pub name: String,
    /// `typescript` or `go`; the generator's name unless given.
    pub provider: String,
    /// A directory, relative to the schema file.
    pub output: String,
    pub options: std::collections::BTreeMap<String, String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnumDef {
    pub name: String,
    pub values: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TypeDef {
    pub name: String,
    pub fields: Vec<TypeField>,
    /// `[key] T`: keys beyond the declared fields are allowed, each holding a `T`. Its name
    /// is the label written between the brackets. Without it no other key is allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<TypeField>,
}
/// A JSON object member. A nullable member may be absent or `null`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TypeField {
    pub name: String,
    pub ty: Type,
    pub nullable: bool,
    /// Inclusive bounds on an `Int` or `Float` member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    /// Bounds on the length of a list member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_items: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_items: Option<u64>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Model {
    pub name: String,
    /// `model Name in source`: the datasource it is stored in, as written. Unwritten, it is the
    /// schema's only datasource (see `Schema::datasource_of`). Tooling only.
    #[serde(default, skip_serializing)]
    pub datasource: Option<String>,
    /// `@@ttl(seconds)`: a row is removed that long after it was last written. Redis only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<u64>,
    /// Collection name inside `namespace`.
    pub table: String,
    pub namespace: String,
    pub storage: StoragePolicy,
    /// Earlier collection name inside the same namespace; turns a create into a rename.
    pub was: Option<String>,
    pub fields: Vec<Field>,
    /// Field names.
    pub primary_key: Vec<String>,
    pub unique: Vec<Vec<String>>,
    pub indexes: Vec<Index>,
    pub json_indexes: Vec<JsonIndex>,
    /// Nearest-neighbor indexes over `Vector` fields. PostgreSQL only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vector_indexes: Vec<VectorIndex>,
    pub search: Vec<Search>,
    pub edge: Option<Edge>,
    /// Fields such as `following Customer[] @edge(Follows.followee)`: the records one
    /// edge away, reached by walking edges of `edge` towards its end `end`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub traversals: Vec<Traversal>,
    /// How the collection is split into pieces. PostgreSQL only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition: Option<Partition>,
    /// `@@tenant`: one copy of the table per tenant, in schema `t_<tenant>`. PostgreSQL only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tenant: bool,
    /// `@@shard`: how Citus spreads the table over its nodes. PostgreSQL with Citus only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shard: Option<Shard>,
    /// Conditions every row satisfies, as SQL over the collection's column names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
    /// Who may do what to which rows. A backend enforces them; clients do not read them.
    #[serde(default, skip_serializing)]
    pub rules: Vec<Rule>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    pub kind: FieldKind,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum FieldKind {
    Scalar(Scalar),
    Relation(Relation),
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Scalar {
    pub column: String,
    pub ty: Type,
    pub nullable: bool,
    /// Applied by generated clients on create. The database stores no column defaults.
    pub default: Option<DefaultValue>,
    /// Earlier column name; turns an add into a rename.
    pub was: Option<String>,
    #[serde(default, skip_serializing)]
    pub deny: Vec<Deny>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Type {
    Bool,
    Int,
    Decimal {
        precision: u8,
        scale: u8,
    },
    Float,
    Text,
    Varchar(i64),
    Bytes,
    File,
    Uuid,
    Timestamp,
    /// `Timestamp(p)`: p fractional-second digits (0 to 5), rounded by the database.
    TimestampP(u8),
    Date,
    Time,
    /// `Time(p)`, as `TimestampP`.
    TimeP(u8),
    Interval,
    Json,
    Enum(String),
    /// A declared `type`: a JSON object with that shape.
    Composite(String),
    Array(Box<Type>),
    /// `Vector(n)`: n floating point numbers, for nearest-neighbor queries. PostgreSQL only.
    Vector(u32),
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DefaultValue {
    Uuid,
    Now,
    Literal(Value),
    /// `@default(name())`: a function of the schema without parameters, run by the database
    /// for each new row. PostgreSQL only.
    Call(String),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Arity {
    One,
    Optional,
    Many,
}
/// The side that lists `fields` owns the foreign key; the other side is a back-reference.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Relation {
    pub model: String,
    pub arity: Arity,
    pub name: Option<String>,
    pub fields: Vec<String>,
    pub references: Vec<String>,
    pub on_delete: ReferentialAction,
}
impl Relation {
    pub fn owns_key(&self) -> bool {
        !self.fields.is_empty()
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Index {
    pub name: String,
    pub fields: Vec<String>,
    pub unique: bool,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsonIndex {
    pub name: String,
    pub field: String,
    pub path: String,
    /// `Int`, `Text` or `Bool`.
    pub ty: Type,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VectorIndex {
    pub name: String,
    pub field: String,
    /// `cosine`, `l2` or `ip` (inner product).
    pub metric: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Search {
    pub name: String,
    /// Field name and weight.
    pub fields: Vec<(String, f64)>,
    pub k1: f64,
    pub b: f64,
    pub analyzer: String,
    pub stop_words: BTreeSet<String>,
    /// How structured search requests use the index, naming fields. The language sets
    /// facets, typo tolerance on or off, prefix mode, ranking, distinct, snippets, the
    /// default limit, highlight and sort; anything else stays as the database has it.
    #[serde(default)]
    pub settings: SearchSettings,
}
/// `@@shard`: a distributed table, split over the nodes by a hash of `Key`, or a reference
/// table, copied whole to every node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Shard {
    Key(String),
    Reference,
}
/// `@@partition`: the table is stored in pieces by one field. PostgreSQL only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Partition {
    pub field: String,
    pub by: PartitionBy,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PartitionBy {
    /// One piece per period of a time field, made `ahead` periods in advance; pieces older
    /// than `keep` periods are dropped by the upkeep command.
    Range {
        every: Period,
        ahead: u32,
        keep: Option<u32>,
    },
    /// One piece per named group of values; other values go to a default piece.
    List { values: Vec<(String, Vec<String>)> },
    /// `count` pieces by a hash of the field.
    Hash { count: u32 },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Period {
    Day,
    Month,
    Year,
}
impl Period {
    pub fn name(self) -> &'static str {
        match self {
            Period::Day => "day",
            Period::Month => "month",
            Period::Year => "year",
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Traversal {
    pub name: String,
    /// The model reached: the model at `end`.
    pub model: String,
    /// The edge model walked.
    pub edge: String,
    /// The edge end walked towards: its `from_name` or `to_name`.
    pub end: String,
}
impl Traversal {
    /// Walking towards the `from` end, against the edge direction.
    pub fn inbound(&self, edge: &Edge) -> bool {
        self.end == edge.from_name
    }
}
/// A model whose rows are graph edges. Its two ends are named like relation fields
/// (`follower Customer @edge(from, …)`), and other models may declare traversals over it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Edge {
    /// The field naming the `from` end.
    #[serde(default)]
    pub from_name: String,
    /// The field naming the `to` end.
    #[serde(default)]
    pub to_name: String,
    pub from_model: String,
    pub from_fields: Vec<String>,
    pub to_model: String,
    pub to_fields: Vec<String>,
    pub on_delete: ReferentialAction,
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Names PostgreSQL keeps for itself or that `SET ROLE` reads specially.
pub fn reserved_role(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.starts_with("pg_")
        || matches!(
            lower.as_str(),
            "public" | "postgres" | "none" | "current_user" | "session_user" | "current_role"
        )
}

impl Model {
    pub fn scalar(&self, field: &str) -> Option<&Scalar> {
        self.scalars().find(|(n, _)| *n == field).map(|(_, s)| s)
    }
    pub fn scalars(&self) -> impl Iterator<Item = (&str, &Scalar)> {
        self.fields.iter().filter_map(|f| match &f.kind {
            FieldKind::Scalar(s) => Some((f.name.as_str(), s)),
            FieldKind::Relation(_) => None,
        })
    }
    pub fn relations(&self) -> impl Iterator<Item = (&str, &Relation)> {
        self.fields.iter().filter_map(|f| match &f.kind {
            FieldKind::Relation(r) => Some((f.name.as_str(), r)),
            FieldKind::Scalar(_) => None,
        })
    }
    /// Column names for field names; `None` when one is not a scalar field.
    pub fn columns(&self, fields: &[String]) -> Option<Vec<String>> {
        fields
            .iter()
            .map(|f| self.scalar(f).map(|s| s.column.clone()))
            .collect()
    }
    /// The name the database knows the collection by.
    pub fn canonical(&self) -> String {
        canonical(&self.namespace, &self.table)
    }
    /// Whether these fields are the primary key or a declared unique set.
    pub fn is_unique(&self, fields: &[String]) -> bool {
        self.primary_key == fields
            || self.unique.iter().any(|u| u == fields)
            || self.indexes.iter().any(|i| i.unique && i.fields == fields)
    }
}
pub fn canonical(namespace: &str, table: &str) -> String {
    if namespace == "public" {
        table.into()
    } else {
        format!("{namespace}.{table}")
    }
}

impl Schema {
    pub fn model(&self, name: &str) -> Option<&Model> {
        self.models.iter().find(|m| m.name == name)
    }
    pub fn enum_def(&self, name: &str) -> Option<&EnumDef> {
        self.enums.iter().find(|e| e.name == name)
    }
    pub fn type_def(&self, name: &str) -> Option<&TypeDef> {
        self.types.iter().find(|t| t.name == name)
    }
    /// The foreign-key side matching a back-reference declared on `model`.
    pub fn owner<'a>(&'a self, model: &Model, back: &Relation) -> Option<(&'a str, &'a Relation)> {
        self.model(&back.model)?
            .relations()
            .find(|(_, r)| r.owns_key() && r.model == model.name && r.name == back.name)
    }

    /// The schema's datasource when it has exactly one.
    pub fn datasource(&self) -> Option<&Datasource> {
        match self.datasources.as_slice() {
            [one] => Some(one),
            _ => None,
        }
    }
    /// The datasource a model is stored in: the one it names, else the schema's only one.
    pub fn datasource_of(&self, model: &Model) -> Option<&Datasource> {
        match &model.datasource {
            Some(name) => self.datasources.iter().find(|d| d.name == *name),
            None => self.datasource(),
        }
    }
    /// The part of the schema one datasource holds: its models, the routines over them, and
    /// of the enums, types, roles and auth values all datasources share, those its models
    /// use. What a backend pushes and a client embeds when the schema has several
    /// datasources; a schema with one is its own part, unchanged.
    pub fn narrow(&self, name: &str) -> Schema {
        let mut part = self.clone();
        part.models
            .retain(|m| self.datasource_of(m).is_some_and(|d| d.name == name));
        part.datasources.retain(|d| d.name == name);
        let held = |model: &String| part.models.iter().any(|m| m.name == *model);
        let routines = part
            .datasource()
            .is_some_and(|d| crate::caps::of(d).routines);
        part.routines = self
            .routines
            .iter()
            .filter(|r| match &r.kind {
                // An action runs in its postgresql datasource and may name redis models.
                crate::logic::RoutineKind::Action { .. } => {
                    self.datasources.is_empty() || crate::logic::action_host(self, r) == Some(name)
                }
                _ => routines && crate::logic::models(r).iter().all(held),
            })
            .cloned()
            .collect();
        let written: BTreeSet<String> = (part.routines.iter())
            .flat_map(crate::logic::models)
            .filter(|model| !held(model))
            .collect();
        part.action_models = (written.iter())
            .filter_map(|model| self.model(model))
            .cloned()
            .collect();
        if part.identity.as_ref().is_some_and(|id| !held(&id.model)) {
            part.identity = None;
        }
        part.client_rules = self
            .client_rules
            .iter()
            .filter(|(model, _)| held(model))
            .map(|(model, rules)| (model.clone(), rules.clone()))
            .collect();
        if self.datasources.len() > 1 {
            // A routine over no model, such as a function a default calls, goes where it is
            // called; one nothing calls is every database's.
            let (here, anywhere) = (part.called(), self.called());
            part.routines.retain(|r| {
                !crate::logic::models(r).is_empty()
                    || here.contains(&r.name)
                    || !anywhere.contains(&r.name)
            });
            part.prune();
        }
        part
    }

    /// The routines the models' defaults call, and those the routines over models call, and
    /// so on down.
    fn called(&self) -> BTreeSet<String> {
        let mut queue: Vec<String> = self
            .models
            .iter()
            .flat_map(|m| crate::deps::model(m).routines)
            .collect();
        for routine in &self.routines {
            if !crate::logic::models(routine).is_empty() {
                queue.extend(crate::logic::calls(routine));
            }
        }
        let mut called = BTreeSet::new();
        while let Some(name) = queue.pop() {
            if let Some(routine) = self.routines.iter().find(|r| r.name == name)
                && called.insert(name)
            {
                queue.extend(crate::logic::calls(routine));
            }
        }
        called
    }

    /// Drops the shared declarations no model here uses, so a database is not given another
    /// one's enums and roles.
    fn prune(&mut self) {
        let mut used: BTreeSet<String> = self
            .models
            .iter()
            .flat_map(|m| crate::deps::model(m).names)
            .collect();
        // Roles and auth values serve rules; without a rule here there is nobody to be.
        let ruled = self.roles.iter().any(|r| used.contains(&r.name));
        if !ruled {
            (self.roles, self.auth, self.identity) = (Vec::new(), Vec::new(), None);
        }
        // A routine names an enum or type in a parameter, its result or a `let`.
        for routine in &self.routines {
            used.extend(crate::logic::types(routine));
        }
        for value in &self.auth {
            let mut ty = &value.ty;
            while let Type::Array(inner) = ty {
                ty = inner;
            }
            if let Type::Enum(name) | Type::Composite(name) = ty {
                used.insert(name.clone());
            }
        }
        // A type brings the types and enums of its fields.
        loop {
            let more: Vec<String> = self
                .types
                .iter()
                .filter(|t| used.contains(&t.name))
                .flat_map(|t| crate::deps::type_def(t).names)
                .filter(|name| !used.contains(name))
                .collect();
            if more.is_empty() {
                break;
            }
            used.extend(more);
        }
        self.enums.retain(|e| used.contains(&e.name));
        self.types.retain(|t| used.contains(&t.name));
    }

    /// Every rule the language enforces beyond syntax. Lowering and generation assume it passed.
    pub fn validate(&self) -> Result<()> {
        let mut names = BTreeSet::new();
        for name in self
            .enums
            .iter()
            .map(|e| &e.name)
            .chain(self.types.iter().map(|t| &t.name))
            .chain(self.models.iter().map(|m| &m.name))
        {
            if !valid_name(name) || SCALARS.contains(&name.as_str()) {
                return err(format!("`{name}` is not a usable type name"));
            }
            if !names.insert(name) {
                return err(format!("`{name}` is declared twice"));
            }
        }
        for e in &self.enums {
            let mut seen = BTreeSet::new();
            if e.values.is_empty() || e.values.iter().any(|v| !valid_name(v) || !seen.insert(v)) {
                return err(format!(
                    "enum `{}` needs distinct identifier values",
                    e.name
                ));
            }
        }
        for t in &self.types {
            let at = |what: String| SchemaError::new(format!("type `{}`: {what}", t.name));
            let mut seen = BTreeSet::new();
            if t.fields.is_empty() && t.extra.is_none() {
                return Err(at("needs a field or a `[key] Type` line".into()));
            }
            // The `[key]` line is checked like a field, except that its label is not a key.
            let members = t.fields.iter().map(|f| (f, false));
            for (f, extra) in members.chain(t.extra.iter().map(|f| (f, true))) {
                if !valid_name(&f.name) || (!extra && !seen.insert(&f.name)) {
                    return Err(at(format!("field `{}` is invalid or repeated", f.name)));
                }
                self.validate_type(&f.ty, 0)
                    .and_then(|()| self.validate_json_member(&f.ty, 0))
                    .map_err(|e| at(format!("`{}`: {}", f.name, e.message)))?;
                let whole = |v: f64| f.ty != Type::Int || (v.fract() == 0.0 && v.abs() < 9.0e15);
                let number = [f.min, f.max].into_iter().flatten().collect::<Vec<_>>();
                if (!number.is_empty() && !matches!(f.ty, Type::Int | Type::Float))
                    || number.iter().any(|v| !v.is_finite() || !whole(*v))
                    || matches!((f.min, f.max), (Some(min), Some(max)) if min > max)
                {
                    return Err(at(format!(
                        "`{}`: @min and @max bound an Int or Float member, whole for Int, with min <= max",
                        f.name
                    )));
                }
                if ((f.min_items.is_some() || f.max_items.is_some())
                    && !matches!(f.ty, Type::Array(_)))
                    || matches!((f.min_items, f.max_items), (Some(min), Some(max)) if min > max)
                {
                    return Err(at(format!(
                        "`{}`: @minItems and @maxItems bound a list member, with min <= max",
                        f.name
                    )));
                }
            }
        }
        let mut tables = BTreeSet::new();
        for m in &self.models {
            self.validate_model(m)?;
            let source = self.datasource_of(m).map(|d| d.name.as_str());
            if !tables.insert((source, m.canonical())) {
                return err(format!("collection `{}` is mapped twice", m.canonical()));
            }
        }
        crate::caps::check(self)?;
        self.validate_access()
    }

    /// `auth from Model`: the model has a one-field primary key, read into exactly one value
    /// (the key a client passes); every value is read from a scalar field; the role field
    /// holds only role names.
    fn validate_identity(&self, id: &Identity) -> Result<()> {
        let at = |what: String| SchemaError::new(format!("auth from `{}`: {what}", id.model));
        let Some(model) = self.model(&id.model) else {
            return Err(at("no such model".into()));
        };
        let scalar = |field: &str| {
            model
                .scalars()
                .find(|(name, _)| *name == field)
                .map(|(_, s)| s)
                .ok_or_else(|| at(format!("`{field}` is not a column of `{}`", model.name)))
        };
        for (_, field) in &id.values {
            scalar(field)?;
        }
        let [pk] = model.primary_key.as_slice() else {
            return Err(at(
                "a user is found by a one-field primary key; this model's has several fields"
                    .into(),
            ));
        };
        let keys: Vec<&String> = id
            .values
            .iter()
            .filter(|(_, f)| f == pk)
            .map(|(n, _)| n)
            .collect();
        if keys != [&id.key] {
            return Err(at(format!(
                "read the primary key into one value, such as `userId = {pk}`"
            )));
        }
        if let Some(field) = &id.role {
            let s = scalar(field)?;
            // A role that may update the role column could give itself another role: each one
            // a rule lets update the model must be denied that column.
            let denied = |role: &String| {
                s.deny
                    .iter()
                    .any(|d| d.ops.contains(&Op::Update) && d.roles.contains(role))
            };
            let writers = model
                .rules
                .iter()
                .filter(|r| r.ops.contains(&Op::Update))
                .flat_map(|r| &r.roles);
            if let Some(role) = writers.into_iter().find(|r| !denied(r)) {
                return Err(at(format!(
                    "role `{role}` may update `{}`.`{field}` and so change its own role: add `@deny(update, {role})` to `{field}`",
                    model.name
                )));
            }
            match &s.ty {
                Type::Text | Type::Varchar(_) => {}
                Type::Enum(e) => {
                    let values = self
                        .enum_def(e)
                        .map(|e| e.values.clone())
                        .unwrap_or_default();
                    if let Some(v) = values
                        .iter()
                        .find(|v| !self.roles.iter().any(|r| &r.name == *v))
                    {
                        return Err(at(format!(
                            "`{field}` may hold `{v}`, which is not a declared role"
                        )));
                    }
                }
                _ => {
                    return Err(at(format!(
                        "`{field}` holds the role: an enum of role names or Text"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Roles form no cycle and name no reserved role; auth values are plain scalars whose
    /// names differ ignoring case (PostgreSQL lowercases setting names); rules name roles.
    fn validate_access(&self) -> Result<()> {
        let role = |name: &str| self.roles.iter().find(|r| r.name == name);
        for r in &self.roles {
            let at = |what: String| SchemaError::new(format!("role `{}`: {what}", r.name));
            if !valid_name(&r.name) || reserved_role(&r.name) {
                return Err(at("is reserved by PostgreSQL; choose another name".into()));
            }
            if self.roles.iter().filter(|o| o.name == r.name).count() > 1 {
                return Err(at("is declared twice".into()));
            }
            if let Some(p) = r.parents.iter().find(|p| role(p).is_none()) {
                return Err(at(format!("inherits unknown role `{p}`")));
            }
            // Walk the parents: reaching `r` again is a cycle.
            let (mut seen, mut todo) = (BTreeSet::new(), r.parents.clone());
            while let Some(p) = todo.pop() {
                if p == r.name {
                    return Err(at("inherits itself through its parents".into()));
                }
                if seen.insert(p.clone()) {
                    todo.extend(role(&p).map(|r| r.parents.clone()).unwrap_or_default());
                }
            }
        }
        let mut lower = BTreeSet::new();
        for a in &self.auth {
            let at = |what: &str| SchemaError::new(format!("auth value `{}`: {what}", a.name));
            if !valid_name(&a.name) || !lower.insert(a.name.to_lowercase()) {
                return Err(at(
                    "is invalid or repeated (names are compared ignoring case)",
                ));
            }
            if matches!(
                a.ty,
                Type::Json | Type::File | Type::Composite(_) | Type::Array(_) | Type::Vector(_)
            ) {
                return Err(at("is a plain scalar: Int, Text, Uuid, an enum, …"));
            }
            if a.name == "role" {
                return Err(at(
                    "`role` names the role a request runs as; choose another name",
                ));
            }
        }
        if let Some(id) = &self.identity {
            self.validate_identity(id)?;
        }
        for m in &self.models {
            let at = |what: String| SchemaError::new(format!("model `{}`: {what}", m.name));
            let named = m.rules.iter().map(|r| &r.roles);
            let denied = m
                .scalars()
                .flat_map(|(_, s)| s.deny.iter().map(|d| &d.roles));
            for roles in named.chain(denied) {
                if let Some(r) = roles.iter().find(|r| role(r).is_none()) {
                    return Err(at(format!("unknown role `{r}`")));
                }
            }
            let mut names = BTreeSet::new();
            if let Some(n) = m
                .rules
                .iter()
                .flat_map(|r| &r.name)
                .find(|n| !names.insert(*n))
            {
                return Err(at(format!("two policies are named `{n}`")));
            }
        }
        Ok(())
    }

    fn validate_model(&self, m: &Model) -> Result<()> {
        let at = |what: &str| SchemaError::new(format!("model `{}`: {what}", m.name));
        if !valid_name(&m.table) || !valid_name(&m.namespace) {
            return Err(at("collection and namespace names are ASCII identifiers"));
        }
        if m.was
            .as_ref()
            .is_some_and(|w| !valid_name(w) || *w == m.table)
        {
            return Err(at("@@was names a different earlier collection"));
        }
        let mut fields = BTreeSet::new();
        let mut columns = BTreeSet::new();
        for f in &m.fields {
            if !valid_name(&f.name) || !fields.insert(&f.name) {
                return Err(at(&format!("field `{}` is invalid or repeated", f.name)));
            }
            if let FieldKind::Scalar(s) = &f.kind {
                if !valid_name(&s.column) || s.column == "__edge_id" || !columns.insert(&s.column) {
                    return Err(at(&format!("column `{}` is invalid or repeated", s.column)));
                }
                if s.was
                    .as_ref()
                    .is_some_and(|w| !valid_name(w) || *w == s.column)
                {
                    return Err(at(&format!(
                        "`{}`: @was names a different earlier column",
                        f.name
                    )));
                }
                self.validate_type(&s.ty, 0)
                    .and_then(|()| match s.ty.is_composite() {
                        true => self.validate_json_member(&s.ty, 0),
                        false => Ok(()),
                    })
                    .map_err(|e| at(&format!("`{}`: {}", f.name, e.message)))?;
                if let Some(d) = &s.default {
                    self.validate_default(&s.ty, d)
                        .map_err(|e| at(&format!("`{}`: {}", f.name, e.message)))?;
                }
            }
        }
        let scalars =
            |names: &[String]| !names.is_empty() && names.iter().all(|n| m.scalar(n).is_some());
        let distinct =
            |names: &[String]| names.iter().collect::<BTreeSet<_>>().len() == names.len();
        if !scalars(&m.primary_key)
            || !distinct(&m.primary_key)
            || m.primary_key
                .iter()
                .any(|n| m.scalar(n).is_some_and(|s| s.nullable))
        {
            return Err(at(
                "needs a primary key of non-null scalar fields (@id or @@id)",
            ));
        }
        if m.unique.iter().any(|u| !scalars(u) || !distinct(u)) {
            return Err(at("@@unique lists distinct scalar fields"));
        }
        let mut index_names = BTreeSet::new();
        for i in &m.indexes {
            if !valid_name(&i.name)
                || !index_names.insert(&i.name)
                || !scalars(&i.fields)
                || !distinct(&i.fields)
            {
                return Err(at(&format!("index `{}` is invalid or repeated", i.name)));
            }
        }
        for i in &m.json_indexes {
            let json = m
                .scalar(&i.field)
                .is_some_and(|s| s.ty.is_composite() || s.ty == Type::Json);
            if !valid_name(&i.name)
                || !index_names.insert(&i.name)
                || !json
                || !matches!(i.ty, Type::Int | Type::Text | Type::Bool)
            {
                return Err(at(&format!(
                    "JSON index `{}` needs a unique name, a Json field and type Int, Text or Bool",
                    i.name
                )));
            }
        }
        for i in &m.vector_indexes {
            let vector = m
                .scalar(&i.field)
                .is_some_and(|s| matches!(s.ty, Type::Vector(_)));
            if !valid_name(&i.name)
                || !index_names.insert(&i.name)
                || !vector
                || !["cosine", "l2", "ip"].contains(&i.metric.as_str())
            {
                return Err(at(&format!(
                    "vector index `{}` needs a unique name, a Vector field and metric cosine, l2 or ip",
                    i.name
                )));
            }
        }
        for s in &m.search {
            let text = |f: &str| m.scalar(f).is_some_and(|s| s.ty == Type::Text);
            let mut seen = BTreeSet::new();
            if !valid_name(&s.name)
                || !index_names.insert(&s.name)
                || s.fields.is_empty()
                || s.fields
                    .iter()
                    .any(|(f, w)| !text(f) || !w.is_finite() || *w <= 0.0 || !seen.insert(f))
                || !s.k1.is_finite()
                || s.k1 <= 0.0
                || !(0.0..=1.0).contains(&s.b)
            {
                return Err(at(&format!(
                    "search index `{}` needs a unique name, Text fields and positive weights",
                    s.name
                )));
            }
            let set = &s.settings;
            let indexed = |f: &String| seen.contains(f);
            let histogram = |f: &str| {
                m.scalar(f).is_some_and(|s| {
                    matches!(s.ty, Type::Int | Type::Timestamp | Type::TimestampP(_))
                })
            };
            let mut facets = BTreeSet::new();
            if !set.facets.iter().all(|f| {
                facets.insert(&f.field)
                    && match f.kind {
                        FacetKind::Terms => m.scalar(&f.field).is_some(),
                        FacetKind::Histogram { interval } => interval > 0 && histogram(&f.field),
                    }
            }) {
                return Err(at(&format!(
                    "search index `{}`: facets are distinct scalar fields; `field: interval` needs a positive interval on an Int or Timestamp field",
                    s.name
                )));
            }
            if !set
                .custom_ranking
                .iter()
                .chain(&set.default_sort)
                .map(|rank| &rank.field)
                .chain(&set.distinct)
                .all(|f| m.scalar(f).is_some())
            {
                return Err(at(&format!(
                    "search index `{}`: sort, rank and distinct name scalar fields",
                    s.name
                )));
            }
            if !set
                .attribute_order
                .iter()
                .chain(&set.default_highlight)
                .chain(set.snippets.keys())
                .all(indexed)
                || set.snippets.values().any(|words| *words == 0)
                || set.default_limit == Some(0)
            {
                return Err(at(&format!(
                    "search index `{}`: attributeOrder, highlight and snippets name its `fields`; snippet lengths and limit are positive",
                    s.name
                )));
            }
        }
        let mut owned = BTreeSet::new();
        let mut backs = BTreeSet::new();
        for (name, r) in m.relations() {
            let rel = |what: &str| at(&format!("relation `{name}`: {what}"));
            let unknown = format!("unknown model `{}`; declare or import it", r.model);
            let target = self.model(&r.model).ok_or_else(|| rel(&unknown))?;
            if r.name.as_ref().is_some_and(|n| n.is_empty()) {
                return Err(rel("name is empty"));
            }
            if r.owns_key() {
                if r.arity == Arity::Many {
                    return Err(rel("the side with `fields` is not a list"));
                }
                if !scalars(&r.fields)
                    || !distinct(&r.fields)
                    || r.fields.len() != r.references.len()
                {
                    return Err(rel("`fields` and `references` list matching scalar fields"));
                }
                if !target.is_unique(&r.references) {
                    return Err(rel(
                        "`references` is the target's primary key or a unique set",
                    ));
                }
                for (local, remote) in r.fields.iter().zip(&r.references) {
                    if m.scalar(local).map(|s| &s.ty) != target.scalar(remote).map(|s| &s.ty) {
                        return Err(rel(&format!("`{local}` and `{remote}` differ in type")));
                    }
                }
                let nullable = r
                    .fields
                    .iter()
                    .any(|f| m.scalar(f).is_some_and(|s| s.nullable));
                if nullable != (r.arity == Arity::Optional) {
                    return Err(rel("is optional exactly when a key field is nullable"));
                }
                let all_nullable = r
                    .fields
                    .iter()
                    .all(|f| m.scalar(f).is_some_and(|s| s.nullable));
                if r.on_delete == ReferentialAction::SetNull
                    && (!all_nullable || r.fields.iter().any(|f| m.primary_key.contains(f)))
                {
                    return Err(rel("onDelete: SetNull needs nullable non-key fields"));
                }
                if target.storage != m.storage {
                    return Err(rel("both models need the same storage"));
                }
                if !owned.insert((&r.model, &r.name)) {
                    return Err(rel("give each relation to the same model a distinct name"));
                }
            } else {
                if r.arity == Arity::One || !r.references.is_empty() {
                    return Err(rel(
                        "needs `fields` and `references`, or is a list/optional back-reference",
                    ));
                }
                if r.on_delete != ReferentialAction::Restrict {
                    return Err(rel("onDelete belongs on the side with `fields`"));
                }
                if !backs.insert((&r.model, &r.name)) {
                    return Err(rel("give each relation to the same model a distinct name"));
                }
                let owners = target
                    .relations()
                    .filter(|(_, o)| o.owns_key() && o.model == m.name && o.name == r.name)
                    .count();
                if owners != 1 {
                    return Err(rel(&format!(
                        "expects exactly one matching @relation(fields: …) on `{}`",
                        target.name
                    )));
                }
            }
        }
        let columns: Vec<String> = m.scalars().map(|(_, s)| s.column.clone()).collect();
        for check in &m.checks {
            check_expression(check, &columns)
                .map_err(|e| at(&format!("@@check `{check}`: {e}")))?;
        }
        if let Some(e) = &m.edge {
            if !matches!(
                e.on_delete,
                ReferentialAction::Restrict | ReferentialAction::Cascade
            ) {
                return Err(at("@edge onDelete is Restrict or Cascade"));
            }
            for name in [&e.from_name, &e.to_name] {
                if !valid_name(name) || !fields.insert(name) {
                    return Err(at(&format!("edge end `{name}` is invalid or repeated")));
                }
            }
            for (model, local) in [(&e.from_model, &e.from_fields), (&e.to_model, &e.to_fields)] {
                let target = self.model(model).ok_or_else(|| {
                    at(&format!(
                        "@edge names an unknown model `{model}`; declare or import it"
                    ))
                })?;
                if !scalars(local)
                    || local.len() != target.primary_key.len()
                    || target.storage != m.storage
                {
                    return Err(at(
                        "@edge fields match the endpoint's primary key and storage",
                    ));
                }
                for (l, r) in local.iter().zip(&target.primary_key) {
                    let (l, r) = (m.scalar(l), target.scalar(r));
                    if l.map(|s| &s.ty) != r.map(|s| &s.ty) || l.is_some_and(|s| s.nullable) {
                        return Err(at(
                            "@edge fields are non-null and typed like the endpoint key",
                        ));
                    }
                }
            }
        }
        for t in &m.traversals {
            if !valid_name(&t.name) || !fields.insert(&t.name) {
                return Err(at(&format!("field `{}` is invalid or repeated", t.name)));
            }
            let edge = self
                .model(&t.edge)
                .and_then(|e| e.edge.as_ref())
                .ok_or_else(|| {
                    at(&format!(
                        "`{}`: `{}` is not an edge model; give it two @edge(from|to, …) fields",
                        t.name, t.edge
                    ))
                })?;
            // Walking towards one end starts from the other.
            let (start, reached) = if t.end == edge.to_name {
                (&edge.from_model, &edge.to_model)
            } else if t.end == edge.from_name {
                (&edge.to_model, &edge.from_model)
            } else {
                return Err(at(&format!(
                    "`{}`: `{}` has ends `{}` and `{}`, not `{}`",
                    t.name, t.edge, edge.from_name, edge.to_name, t.end
                )));
            };
            if *start != m.name || *reached != t.model {
                return Err(at(&format!(
                    "`{}`: `{}.{}` leads from `{start}` to `{reached}`; declare it on `{start}` as `{reached}[]`",
                    t.name, t.edge, t.end
                )));
            }
        }
        if let Some(p) = &m.partition {
            self.validate_partition(m, p).map_err(|e| at(&e.message))?;
        }
        self.validate_tenancy(m).map_err(|e| at(&e.message))?;
        self.validate_shard(m).map_err(|e| at(&e.message))?;
        Ok(())
    }

    /// What Citus needs to keep keys and joins correct on one node at a time: a distributed
    /// table's unique keys include its shard key, and a key between two distributed tables
    /// joins shard key to shard key, so both rows live on the same node. A reference table is
    /// on every node, so any sharded table may point at it, but it may only point at
    /// another reference table. A table that is not sharded cannot be joined by key to one
    /// that is, in either direction.
    fn validate_shard(&self, m: &Model) -> Result<()> {
        if m.shard.is_some() && m.tenant {
            return err("@@shard and @@tenant split data in different ways; use one");
        }
        if m.shard.is_some() && m.storage == StoragePolicy::MemoryOnly {
            return err("@@shard does not apply to a MemoryOnly model");
        }
        if let Some(Shard::Key(key)) = &m.shard {
            let Some(scalar) = m.scalar(key) else {
                return err(format!(
                    "@@shard names `{key}`, which is not a scalar field"
                ));
            };
            if scalar.nullable {
                return err(format!("@@shard: `{key}` must not be optional"));
            }
            if !matches!(
                scalar.ty,
                Type::Int | Type::Text | Type::Varchar(_) | Type::Uuid | Type::Enum(_)
            ) {
                return err(format!(
                    "@@shard needs an Int, Text, Varchar, Uuid or enum field; `{key}` is not one"
                ));
            }
            let keys = std::iter::once(&m.primary_key)
                .chain(&m.unique)
                .chain(m.indexes.iter().filter(|i| i.unique).map(|i| &i.fields));
            if let Some(k) = keys.into_iter().find(|k| !k.contains(key)) {
                return err(format!(
                    "@@shard: unique [{}] must include `{key}`; Citus keeps keys unique per node",
                    k.join(", ")
                ));
            }
        }
        let owned = m
            .relations()
            .filter(|(_, r)| r.owns_key())
            .map(|(f, r)| (f, r.model.as_str(), &r.fields, r.references.clone()));
        let edge = m.edge.iter().flat_map(|e| {
            [
                (&e.from_name, &e.from_model, &e.from_fields),
                (&e.to_name, &e.to_model, &e.to_fields),
            ]
            .map(|(f, model, fields)| {
                let pk = self.model(model).map(|t| t.primary_key.clone());
                (f.as_str(), model.as_str(), fields, pk.unwrap_or_default())
            })
        });
        for (field, target, fields, references) in owned.chain(edge) {
            let Some(t) = self.model(target) else {
                continue;
            };
            match (&m.shard, &t.shard) {
                (None, None) | (Some(_), Some(Shard::Reference)) => {}
                (None, Some(_)) => {
                    return err(format!(
                        "`{field}`: `{target}` is sharded, so this model must be too; add @@shard"
                    ));
                }
                (Some(_), None) => {
                    return err(format!(
                        "`{field}`: `{target}` is not sharded; add @@shard to it, or @@shard(reference) if it is small"
                    ));
                }
                (Some(Shard::Reference), Some(Shard::Key(_))) => {
                    return err(format!(
                        "`{field}`: a reference table cannot hold a key into distributed `{target}`"
                    ));
                }
                (Some(Shard::Key(mine)), Some(Shard::Key(theirs))) => {
                    let joined = fields
                        .iter()
                        .zip(&references)
                        .any(|(f, r)| f == mine && r == theirs);
                    if !joined {
                        return err(format!(
                            "`{field}`: a key between distributed tables must join `{mine}` to `{target}.{theirs}` so both rows are on one node"
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// The rules PostgreSQL enforces on a partitioned table, checked here so the editor
    /// shows them instead of the server refusing the push.
    fn validate_partition(&self, m: &Model, p: &Partition) -> Result<()> {
        let field = &p.field;
        let Some(scalar) = m.scalar(field) else {
            return err(format!(
                "@@partition names `{field}`, which is not a scalar field"
            ));
        };
        if scalar.nullable {
            return err(format!("@@partition: `{field}` must not be optional"));
        }
        if m.storage == StoragePolicy::MemoryOnly {
            return err("@@partition does not apply to a MemoryOnly model");
        }
        if !m.primary_key.contains(field) {
            return err(format!(
                "@@partition: the primary key must include `{field}`; PostgreSQL keeps keys unique per piece"
            ));
        }
        let uniques = m
            .unique
            .iter()
            .chain(m.indexes.iter().filter(|i| i.unique).map(|i| &i.fields));
        if let Some(unique) = uniques.into_iter().find(|u| !u.contains(field)) {
            return err(format!(
                "@@partition: unique [{}] must include `{field}`; PostgreSQL keeps keys unique per piece",
                unique.join(", ")
            ));
        }
        let ty = &scalar.ty;
        match &p.by {
            PartitionBy::Range { ahead, keep, .. } => {
                if !matches!(ty, Type::Timestamp | Type::TimestampP(_) | Type::Date) {
                    return err(format!(
                        "@@partition(range: …) needs a Timestamp or Date field; `{field}` is not one"
                    ));
                }
                if *ahead > 120 || keep.is_some_and(|k| k == 0 || k > 10_000) {
                    return err("@@partition: ahead is 0 to 120 periods and keep is 1 to 10000");
                }
            }
            PartitionBy::List { values } => {
                if !matches!(ty, Type::Text | Type::Varchar(_) | Type::Enum(_)) {
                    return err(format!(
                        "@@partition(list: …) needs a Text, Varchar or enum field; `{field}` is not one"
                    ));
                }
                let mut names = BTreeSet::new();
                let mut seen = BTreeSet::new();
                for (name, group) in values {
                    if !valid_name(name) || name == "default" || !names.insert(name) {
                        return err(format!(
                            "@@partition: group `{name}` is invalid or repeated"
                        ));
                    }
                    if group.is_empty() || group.iter().any(|v| !seen.insert(v)) {
                        return err(format!(
                            "@@partition: group `{name}` needs values that no other group has"
                        ));
                    }
                    if let Type::Enum(e) = ty {
                        let members = self.enum_def(e).map(|d| &d.values);
                        if let Some(v) = group
                            .iter()
                            .find(|v| !members.is_some_and(|m| m.contains(v)))
                        {
                            return err(format!("@@partition: `{v}` is not a value of `{e}`"));
                        }
                    }
                }
                if values.is_empty() {
                    return err("@@partition(list: …) needs values: [group: [\"value\", …]]");
                }
            }
            PartitionBy::Hash { count } => {
                if !(2..=256).contains(count) {
                    return err("@@partition(hash: …) needs count: 2 to 256");
                }
                if matches!(
                    ty,
                    Type::Json | Type::Composite(_) | Type::Array(_) | Type::Vector(_)
                ) {
                    return err(format!("@@partition(hash: …) cannot hash `{field}`"));
                }
            }
        }
        Ok(())
    }

    /// A tenant model has one table per tenant schema, so a shared table cannot hold a key
    /// into it, and its name must not also be a shared table's: clients name tenant tables
    /// without a schema and let the connection's search path pick the tenant.
    fn validate_tenancy(&self, m: &Model) -> Result<()> {
        if m.tenant && m.namespace != "public" {
            return err("@@tenant tables live in each tenant's schema; remove @@namespace");
        }
        if !m.tenant && m.namespace.starts_with("t_") {
            return err("namespaces starting with t_ are reserved for tenant schemas");
        }
        if m.tenant {
            if let Some(shared) = self
                .models
                .iter()
                .find(|o| !o.tenant && o.namespace == "public" && o.table == m.table)
            {
                return err(format!(
                    "@@tenant table `{}` has the name of shared model `{}`'s table",
                    m.table, shared.name
                ));
            }
            return Ok(());
        }
        let tenant = |name: &str| self.model(name).is_some_and(|t| t.tenant);
        if let Some((field, r)) = m
            .relations()
            .find(|(_, r)| r.owns_key() && tenant(&r.model))
        {
            return err(format!(
                "`{field}`: a shared model cannot hold a key into tenant model `{}`; mark this model @@tenant too",
                r.model
            ));
        }
        if let Some(e) = &m.edge
            && let Some(end) = [&e.from_model, &e.to_model].into_iter().find(|n| tenant(n))
        {
            return err(format!(
                "a shared edge cannot end at tenant model `{end}`; mark this model @@tenant too"
            ));
        }
        Ok(())
    }

    fn validate_type(&self, ty: &Type, depth: usize) -> Result<()> {
        match ty {
            Type::Decimal { precision, scale }
                if *precision == 0 || *precision > 38 || scale > precision =>
            {
                err("Decimal(precision, scale) needs 1 <= precision <= 38 and scale <= precision")
            }
            Type::Varchar(n) if *n < 1 => err("Varchar(n) needs n >= 1"),
            Type::Vector(n) if *n < 1 || *n > 16_000 => err("Vector(n) needs 1 <= n <= 16000"),
            Type::TimestampP(p) | Type::TimeP(p) if *p > 5 => err(
                "fractional-second precision is 0 to 5; plain Timestamp and Time keep all six digits",
            ),
            Type::Enum(name) if self.enum_def(name).is_none() => {
                err(format!("unknown type `{name}`"))
            }
            Type::Composite(name) if self.type_def(name).is_none() => {
                err(format!("unknown type `{name}`"))
            }
            Type::Array(_) if depth >= MAX_ARRAY_DEPTH => err("array nesting is too deep"),
            Type::Array(inner) => self.validate_type(inner, depth + 1),
            _ => Ok(()),
        }
    }

    /// What a JSON schema can check: the JSON-native scalars, enums, and types and arrays
    /// of those. Recursion is refused because a type's schema is written out in full.
    fn validate_json_member(&self, ty: &Type, depth: usize) -> Result<()> {
        match ty {
            Type::Bool | Type::Int | Type::Float | Type::Text | Type::Json | Type::Enum(_) => {
                Ok(())
            }
            Type::Array(inner) => self.validate_json_member(inner, depth),
            Type::Composite(_) if depth >= MAX_TYPE_DEPTH => {
                err("types nest too deeply or refer to themselves")
            }
            Type::Composite(name) => self
                .type_def(name)
                .into_iter()
                .flat_map(|t| t.fields.iter().chain(&t.extra))
                .try_for_each(|f| self.validate_json_member(&f.ty, depth + 1)),
            other => err(format!(
                "`{}` cannot be checked inside JSON; a type holds Bool, Int, Float, Text, Json, enums and other types",
                crate::print::type_name(other)
            )),
        }
    }

    fn validate_default(&self, ty: &Type, default: &DefaultValue) -> Result<()> {
        if let DefaultValue::Call(name) = default {
            use crate::logic::RoutineKind;
            let found = self.routines.iter().find(|r| r.name == *name);
            let returns = match found.map(|r| (&r.kind, r.params.is_empty())) {
                Some((RoutineKind::Function { returns }, true)) => returns,
                Some(_) => {
                    return err(format!(
                        "@default({name}()) needs a function without parameters"
                    ));
                }
                None => {
                    return err(format!(
                        "@default({name}()): no function `{name}` is declared or imported"
                    ));
                }
            };
            let text = |t: &Type| matches!(t, Type::Text | Type::Varchar(_));
            if returns != ty && !(text(returns) && text(ty)) {
                return err(format!(
                    "@default({name}()) returns {}, not the field's {}",
                    crate::print::type_name(returns),
                    crate::print::type_name(ty)
                ));
            }
            return Ok(());
        }
        let ok = match (default, ty) {
            (DefaultValue::Uuid, Type::Uuid)
            | (DefaultValue::Now, Type::Timestamp | Type::TimestampP(_)) => true,
            (DefaultValue::Literal(Value::Text(_)), Type::Text) => true,
            (DefaultValue::Literal(Value::Text(v)), Type::Varchar(n)) => {
                v.chars().count() as i64 <= *n
            }
            (DefaultValue::Literal(Value::Int(_)), Type::Int) => true,
            (DefaultValue::Literal(Value::Float(v)), Type::Float) => v.is_finite(),
            (DefaultValue::Literal(Value::Bool(_)), Type::Bool) => true,
            (DefaultValue::Literal(Value::Text(v)), Type::Enum(name)) => {
                self.enum_def(name).is_some_and(|e| e.values.contains(v))
            }
            _ => false,
        };
        if ok {
            Ok(())
        } else {
            err("@default does not fit the field type")
        }
    }
}

/// A `@@check` is one SQL expression over the model's own columns. The database checks
/// the rest (function names, types) when the schema is pushed.
fn check_expression(sql: &str, columns: &[String]) -> std::result::Result<(), String> {
    use sqlparser::{
        ast::{Expr, visit_expressions},
        dialect::PostgreSqlDialect,
        parser::Parser,
        tokenizer::Token,
    };
    use std::ops::ControlFlow;
    let mut parser = Parser::new(&PostgreSqlDialect {})
        .try_with_sql(sql)
        .map_err(|e| e.to_string())?;
    let expression = parser.parse_expr().map_err(|e| e.to_string())?;
    if parser.peek_token().token != Token::EOF {
        return Err("is more than one expression".into());
    }
    let unknown = visit_expressions(&expression, |e| match e {
        Expr::Identifier(name) if !columns.contains(&name.value) => {
            ControlFlow::Break(format!("unknown column `{}`", name.value))
        }
        Expr::CompoundIdentifier(_) | Expr::Subquery(_) | Expr::Exists { .. } => {
            ControlFlow::Break("names only this model's columns".into())
        }
        _ => ControlFlow::Continue(()),
    });
    match unknown {
        ControlFlow::Break(message) => Err(message),
        ControlFlow::Continue(()) => Ok(()),
    }
}
