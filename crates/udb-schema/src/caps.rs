//! What each kind of datasource can store, and the check that every model, and every
//! routine, asks only for what its datasource has. One table, so the parser, the language
//! server and each backend refuse the same things with the same words.

use crate::ir::{Datasource, Model, Result, Schema, SchemaError, Type};
use crate::model::StoragePolicy;
use std::collections::BTreeSet;

/// What a datasource of one provider supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    /// Relation fields, edges and traversals.
    pub relations: bool,
    pub unique: bool,
    /// `@@index`, `@@jsonIndex` and `@@vectorIndex`.
    pub indexes: bool,
    pub search: bool,
    pub partition: bool,
    pub tenant: bool,
    pub shard: bool,
    /// `@@allow`, `policy` blocks and `@deny`.
    pub rules: bool,
    pub checks: bool,
    /// Functions, procedures and triggers.
    pub routines: bool,
    pub defaults: bool,
    /// `@was` and `@@was`.
    pub renames: bool,
    pub namespaces: bool,
    pub memory_only: bool,
    /// `Vector` and `File` columns; a backend may still refuse one.
    pub special_types: bool,
    /// Columns of a declared `type`, whose shape the database checks.
    pub composites: bool,
    /// A primary key of several fields.
    pub composite_key: bool,
    pub ttl: bool,
    /// `@@paging`: a cursor or an offset on a client's query.
    pub paging: bool,
    /// A `cluster` block on the datasource: the server's replication.
    pub cluster: bool,
    /// `outbox` on the datasource: what versions the writes actions queue for it carry.
    pub outbox: bool,
    /// Actions run in it. Where they do not, an action can only queue writes for it.
    pub actions: bool,
    /// `chunk`: a loop over rows taken a number of rows a call.
    pub chunk: bool,
}

pub(crate) const POSTGRESQL: Caps = Caps {
    relations: true,
    unique: true,
    indexes: true,
    search: true,
    partition: true,
    tenant: true,
    shard: true,
    rules: true,
    checks: true,
    routines: true,
    defaults: true,
    renames: true,
    namespaces: true,
    memory_only: true,
    special_types: true,
    composites: true,
    composite_key: true,
    ttl: false,
    paging: false,
    cluster: true,
    outbox: false,
    actions: true,
    chunk: false,
};

// A row is one hash; unique values, indexes, defaults and relations are kept by the function
// library `udb push` loads (`crate::redis` says what each may hold).
pub(crate) const REDIS: Caps = Caps {
    relations: true,
    unique: true,
    indexes: true,
    search: false,
    partition: false,
    tenant: false,
    shard: false,
    rules: false,
    checks: false,
    routines: true,
    defaults: true,
    renames: true,
    namespaces: false,
    memory_only: false,
    special_types: false,
    composites: false,
    composite_key: true,
    ttl: true,
    paging: true,
    cluster: false,
    outbox: true,
    actions: false,
    chunk: true,
};

/// What `source` supports: its engine's answer (see [`crate::dialect`]).
pub fn of(source: &Datasource) -> Caps {
    crate::dialect::of(source.provider).caps()
}

fn holds(ty: &Type, wanted: fn(&Type) -> bool) -> bool {
    match ty {
        Type::Array(inner) => holds(inner, wanted),
        other => wanted(other),
    }
}

/// The first thing `m` uses that `caps` lacks, as the schema writes it.
fn unsupported(m: &Model, caps: Caps) -> Option<&'static str> {
    let scalar = |test: fn(&crate::ir::Scalar) -> bool| m.scalars().any(|(_, s)| test(s));
    let checks = [
        (caps.relations, m.relations().next().is_some(), "a relation"),
        (
            caps.relations,
            m.edge.is_some() || !m.traversals.is_empty(),
            "@edge",
        ),
        (caps.unique, !m.unique.is_empty(), "@unique"),
        (caps.indexes, !m.indexes.is_empty(), "@@index"),
        (caps.indexes, !m.json_indexes.is_empty(), "@@jsonIndex"),
        (caps.indexes, !m.vector_indexes.is_empty(), "@@vectorIndex"),
        (caps.search, !m.search.is_empty(), "@@search"),
        (caps.partition, m.partition.is_some(), "@@partition"),
        (caps.tenant, m.tenant, "@@tenant"),
        (caps.shard, m.shard.is_some(), "@@shard"),
        (caps.rules, !m.rules.is_empty(), "@@allow"),
        (caps.rules, scalar(|s| !s.deny.is_empty()), "@deny"),
        (caps.checks, !m.checks.is_empty(), "@@check"),
        (caps.defaults, scalar(|s| s.default.is_some()), "@default"),
        (caps.renames, scalar(|s| s.was.is_some()), "@was"),
        (caps.renames, m.was.is_some(), "@@was"),
        (caps.namespaces, m.namespace != "public", "@@namespace"),
        (
            caps.memory_only,
            m.storage == StoragePolicy::MemoryOnly,
            "@@storage(MemoryOnly)",
        ),
        (
            caps.special_types,
            scalar(|s| holds(&s.ty, |t| matches!(t, Type::Vector(_) | Type::File))),
            "a Vector or File column",
        ),
        (
            caps.composites,
            scalar(|s| holds(&s.ty, |t| matches!(t, Type::Composite(_)))),
            "a column of a declared type",
        ),
        (
            caps.composite_key,
            m.primary_key.len() > 1,
            "a primary key of several fields",
        ),
        (caps.ttl, m.ttl.is_some(), "@@ttl"),
        (caps.paging, m.paging.is_some(), "@@paging"),
    ];
    checks
        .into_iter()
        .find(|(supported, used, _)| *used && !supported)
        .map(|(_, _, what)| what)
}

/// Every model is in a declared datasource and uses only what it supports; relations, edges,
/// rule conditions and routines stay inside one datasource.
pub(crate) fn check(schema: &Schema) -> Result<()> {
    for m in &schema.models {
        let at = |what: String| SchemaError::new(format!("model `{}`: {what}", m.name));
        let Some(source) = schema.datasource_of(m) else {
            return match &m.datasource {
                Some(name) => Err(at(format!("datasource `{name}` is not declared"))),
                None if schema.datasources.len() > 1 => Err(at(format!(
                    "the schema has several datasources; write `model {} in NAME`",
                    m.name
                ))),
                // No datasource at all: the command run picks the database, as before.
                None if m.ttl.is_some() => Err(at("@@ttl needs a redis datasource".into())),
                None if m.paging.is_some() => Err(at("@@paging needs a redis datasource".into())),
                None => continue,
            };
        };
        if let Some(what) = unsupported(m, of(source)) {
            return Err(at(format!(
                "{what} is not supported on datasource `{}` ({})",
                source.name, source.provider
            )));
        }
        crate::dialect::of(source.provider)
            .check_model(schema, &source.name, m)
            .map_err(at)?;
        for name in crate::deps::model(m).names {
            let other = schema.model(&name).and_then(|o| schema.datasource_of(o));
            if let Some(other) = other
                && other.name != source.name
            {
                return Err(at(format!(
                    "`{name}` is in datasource `{}`; a relation, edge or rule stays inside one datasource, and this model is in `{}`",
                    other.name, source.name
                )));
            }
        }
    }
    for routine in &schema.routines {
        // `chunk` is the library's: a loop there can stop and be taken up again by the next
        // call. Anywhere else it is refused, not run as a plain loop.
        if crate::logic::has_chunk(&routine.body) {
            let redis = !matches!(routine.kind, crate::logic::RoutineKind::Action { .. })
                && (crate::logic::models(routine).iter())
                    .filter_map(|name| schema.model(name))
                    .all(|m| schema.datasource_of(m).is_some_and(|d| of(d).chunk));
            if !redis {
                return Err(SchemaError::new(format!(
                    "routine `{}`: `chunk` is for a loop over the rows of a redis model; in PostgreSQL a loop runs inside one transaction, and `batch` makes it set-based",
                    routine.name
                )));
            }
        }
        // Whatever the caller is, and whether or not it names a model itself.
        for name in crate::logic::calls(routine) {
            let chunked =
                |r: &&crate::logic::Routine| r.name == name && crate::logic::chunked(r).is_some();
            if schema.routines.iter().any(|r| chunked(&r)) {
                return Err(SchemaError::new(format!(
                    "routine `{}`: `{name}` runs in chunks that a client repeats; a routine that called it would run the first chunk only",
                    routine.name
                )));
            }
        }
        // An action is placed by the checker, at the word that names each model.
        if matches!(routine.kind, crate::logic::RoutineKind::Action { .. }) {
            continue;
        }
        let sources: BTreeSet<&str> = crate::logic::models(routine)
            .iter()
            .filter_map(|name| schema.model(name))
            .filter_map(|m| schema.datasource_of(m))
            .map(|d| d.name.as_str())
            .collect();
        let at = |what: String| SchemaError::new(format!("routine `{}`: {what}", routine.name));
        let mut names = sources.iter();
        match (names.next(), names.next()) {
            (Some(a), Some(b)) => {
                return Err(at(format!(
                    "uses models of datasources `{a}` and `{b}`; a routine runs inside one database"
                )));
            }
            (Some(name), None) => {
                let source = schema.datasources.iter().find(|d| d.name == **name);
                if let Some(source) = source.filter(|d| !of(d).routines) {
                    return Err(at(format!(
                        "functions, procedures and triggers are not supported on datasource `{}` ({})",
                        source.name, source.provider
                    )));
                }
                if let Some(source) = source {
                    let all: Vec<&crate::logic::Routine> = (schema.routines.iter())
                        .filter(|r| {
                            !matches!(r.kind, crate::logic::RoutineKind::Action { .. })
                                && (crate::logic::models(r).iter())
                                    .filter_map(|m| schema.model(m))
                                    .filter_map(|m| schema.datasource_of(m))
                                    .all(|d| d.name == source.name)
                        })
                        .collect();
                    crate::dialect::of(source.provider)
                        .check_routine(schema, &source.name, routine, &all)
                        .map_err(at)?;
                }
            }
            _ => {}
        }
    }
    // A counter orders the writes of one database, so one database's actions write the
    // datasource: two counters would give versions that say nothing about each other.
    let counted = |d: &&Datasource| d.outbox == crate::ir::OutboxVersions::Counter;
    for source in schema.datasources.iter().filter(counted) {
        let hosts: BTreeSet<&str> = (schema.routines.iter())
            .filter(|r| {
                (crate::logic::models(r).iter())
                    .filter_map(|m| schema.model(m))
                    .filter_map(|m| schema.datasource_of(m))
                    .any(|d| d.name == source.name)
            })
            .filter_map(|r| crate::logic::action_host(schema, r))
            .collect();
        let mut hosts = hosts.iter();
        if let (Some(a), Some(b)) = (hosts.next(), hosts.next()) {
            return Err(SchemaError::new(format!(
                "datasource `{}`: `outbox \"counter\"` keeps one counter, in one database, and actions of `{a}` and `{b}` both write it; write it from one, or use `outbox \"clock\"`",
                source.name
            )));
        }
    }
    Ok(())
}
