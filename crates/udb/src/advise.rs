//! `udb advise`: proposes how to split a schema's data, from the schema file and, when a
//! database is given, from its own statistics. It only reads.
//!
//! The rules are fixed and explained in each piece of advice, so a person or an agent can
//! check the reasoning, edit the schema file, and see the result with `udb diff` before
//! anything changes.
use crate::{Name, Partitioning, Result, State, range_pieces};
use postgres::GenericClient;
use serde::Serialize;
use std::collections::BTreeMap;
use udb_schema::StoragePolicy;
use udb_schema::{DefaultValue, Model, PartitionBy, Schema, Type};

/// Rows or bytes from which a table is large enough that splitting it pays.
const LARGE_ROWS: f64 = 10_000_000.0;
const LARGE_BYTES: i64 = 10 << 30;
/// Rows from which a table without a time field is worth hashing.
const HUGE_ROWS: f64 = 100_000_000.0;

/// What PostgreSQL's statistics say about one table (all tenants' copies summed).
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct TableStats {
    /// The planner's estimate; `None` before the table was ever analyzed.
    pub rows: Option<f64>,
    pub bytes: i64,
    pub inserts: i64,
    pub updates: i64,
    pub deletes: i64,
}
impl TableStats {
    fn large(&self) -> bool {
        self.rows.is_some_and(|r| r >= LARGE_ROWS) || self.bytes >= LARGE_BYTES
    }
    /// Rows are mostly added, rarely changed: the shape of a log.
    fn append_mostly(&self) -> bool {
        self.inserts > 0 && (self.updates + self.deletes) * 10 <= self.inserts
    }
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub tables: BTreeMap<Name, TableStats>,
    /// Partitioned tables whose default piece holds rows.
    pub default_rows: Vec<Name>,
}

/// Reads table sizes and write counts. A partitioned table counts its pieces.
/// `pg_partition_tree` is empty for a plain table, so the table itself is always counted.
pub fn stats(client: &mut impl GenericClient, live: &State) -> Result<Stats> {
    let query = "SELECT n.nspname::text, c.relname::text, \
           CASE WHEN c.relkind = 'p' THEN (SELECT sum(greatest(l.reltuples, 0))::float8 FROM pg_partition_tree(c.oid) t JOIN pg_class l ON l.oid = t.relid WHERE t.isleaf) \
                WHEN c.reltuples < 0 THEN NULL ELSE c.reltuples::float8 END, \
           (SELECT coalesce(sum(pg_total_relation_size(t.relid)), 0)::int8 FROM (SELECT c.oid AS relid UNION SELECT relid FROM pg_partition_tree(c.oid)) t), \
           (SELECT coalesce(sum(s.n_tup_ins), 0)::int8 FROM (SELECT c.oid AS relid UNION SELECT relid FROM pg_partition_tree(c.oid)) t JOIN pg_stat_user_tables s ON s.relid = t.relid), \
           (SELECT coalesce(sum(s.n_tup_upd), 0)::int8 FROM (SELECT c.oid AS relid UNION SELECT relid FROM pg_partition_tree(c.oid)) t JOIN pg_stat_user_tables s ON s.relid = t.relid), \
           (SELECT coalesce(sum(s.n_tup_del), 0)::int8 FROM (SELECT c.oid AS relid UNION SELECT relid FROM pg_partition_tree(c.oid)) t JOIN pg_stat_user_tables s ON s.relid = t.relid) \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p') AND NOT c.relispartition \
           AND n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'";
    let mut stats = Stats::default();
    let rows = client
        .query(query, &[])
        .map_err(|e| format!("PostgreSQL: {e}"))?;
    for row in rows {
        stats.tables.insert(
            (row.get(0), row.get(1)),
            TableStats {
                rows: row.get(2),
                bytes: row.get(3),
                inserts: row.get(4),
                updates: row.get(5),
                deletes: row.get(6),
            },
        );
    }
    for (name, table) in &live.tables {
        let Some(default) = table
            .partition
            .as_ref()
            .and_then(|p| p.children.iter().find(|(_, b)| *b == "DEFAULT"))
        else {
            continue;
        };
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM {})",
            crate::qualified(&(name.0.clone(), default.0.clone()))
        );
        let found: bool = client
            .query_one(&sql, &[])
            .map_err(|e| format!("PostgreSQL: {e}"))?
            .get(0);
        if found {
            stats.default_rows.push(name.clone());
        }
    }
    Ok(stats)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Serialize)]
pub struct Advice {
    /// `partition`, `tenant` or `upkeep`.
    pub kind: &'static str,
    /// The models the advice is about.
    pub models: Vec<String>,
    /// The schema text to add, when the advice is a schema change.
    pub change: Option<String>,
    /// Other schema changes the main one forces.
    pub also: Vec<String>,
    pub reason: String,
    /// What following the advice costs or breaks.
    pub cost: Vec<String>,
    pub confidence: Confidence,
    pub evidence: Option<TableStats>,
}

/// Statistics for a model: its table, or the sum of every tenant's copy.
fn model_stats(stats: &Stats, model: &Model) -> Option<TableStats> {
    let copies: Vec<&TableStats> = stats
        .tables
        .iter()
        .filter(|((schema, table), _)| {
            *table == model.table
                && match model.tenant {
                    true => schema.starts_with("t_"),
                    false => *schema == model.namespace,
                }
        })
        .map(|(_, s)| s)
        .collect();
    if copies.is_empty() {
        return None;
    }
    let mut sum = TableStats::default();
    for s in copies {
        sum.rows = match (sum.rows, s.rows) {
            (Some(a), Some(b)) => Some(a + b),
            (a, b) => a.or(b),
        };
        sum.bytes += s.bytes;
        sum.inserts += s.inserts;
        sum.updates += s.updates;
        sum.deletes += s.deletes;
    }
    Some(sum)
}

/// The field a model's rows are naturally ordered by in time, if any.
fn time_field(model: &Model) -> Option<String> {
    let times: Vec<(&str, bool)> = model
        .scalars()
        .filter(|(_, s)| {
            !s.nullable && matches!(s.ty, Type::Timestamp | Type::TimestampP(_) | Type::Date)
        })
        .map(|(name, s)| (name, s.default == Some(DefaultValue::Now)))
        .collect();
    const NAMES: [&str; 10] = [
        "createdAt",
        "created_at",
        "at",
        "occurredAt",
        "placedAt",
        "loggedAt",
        "timestamp",
        "time",
        "date",
        "sentAt",
    ];
    times
        .iter()
        .find(|(_, now)| *now)
        .or_else(|| times.iter().find(|(name, _)| NAMES.contains(name)))
        .map(|(name, _)| name.to_string())
}

/// Models whose name says they are written once and read by time.
fn log_like(name: &str) -> bool {
    [
        "Event", "Log", "Audit", "History", "Metric", "Message", "Visit", "Activity",
    ]
    .iter()
    .any(|w| name.ends_with(w))
}

/// Other models holding a key into `model`, as `Model.field`.
fn referenced_by(schema: &Schema, model: &Model) -> Vec<String> {
    let mut found = Vec::new();
    for other in &schema.models {
        for (field, r) in other.relations() {
            if r.owns_key() && r.model == model.name {
                found.push(format!("{}.{field}", other.name));
            }
        }
        if let Some(e) = &other.edge {
            for (name, end) in [(&e.from_name, &e.from_model), (&e.to_name, &e.to_model)] {
                if *end == model.name {
                    found.push(format!("{}.{name}", other.name));
                }
            }
        }
    }
    found
}

fn partition_advice(schema: &Schema, model: &Model, stats: Option<&TableStats>) -> Option<Advice> {
    if model.partition.is_some() || model.storage == StoragePolicy::MemoryOnly {
        return None;
    }
    let field = time_field(model);
    let referenced = referenced_by(schema, model);
    let mut cost: Vec<String> = referenced
        .iter()
        .map(|r| {
            format!(
                "{r} holds a key into {}; that key would need the partition field too",
                model.name
            )
        })
        .collect();
    let (change, field, confidence, reason) = match (&field, stats) {
        (Some(f), Some(s)) if s.large() && s.append_mostly() => {
            let every = match s.rows.is_some_and(|r| r >= 1e9) {
                true => "day",
                false => "month",
            };
            let confidence = match referenced.is_empty() {
                true => Confidence::High,
                false => Confidence::Medium,
            };
            (
                format!("@@partition(range: {f}, every: {every}, ahead: 3)"),
                f.clone(),
                confidence,
                format!(
                    "{} is large and rows are mostly added, not changed; one piece per {every} of `{f}` keeps indexes small, lets a query on `{f}` read only its pieces, and lets old pieces be dropped whole with keep",
                    model.name
                ),
            )
        }
        (Some(f), None) if log_like(&model.name) => (
            format!("@@partition(range: {f}, every: month, ahead: 3)"),
            f.clone(),
            Confidence::Low,
            format!(
                "{} reads like a log ordered by `{f}`; without statistics this is a guess, run with --url to check its size and write pattern",
                model.name
            ),
        ),
        (None, Some(s)) if s.rows.is_some_and(|r| r >= HUGE_ROWS) => {
            let key = model.primary_key.first()?.clone();
            (
                format!("@@partition(hash: {key}, count: 16)"),
                key.clone(),
                Confidence::Low,
                format!(
                    "{} is very large and has no time field; 16 hashed pieces spread it evenly, but only queries by `{key}` read one piece",
                    model.name
                ),
            )
        }
        _ => return None,
    };
    let mut also = Vec::new();
    if !model.primary_key.contains(&field) {
        let mut key = model.primary_key.clone();
        key.push(field.clone());
        also.push(format!("@@id([{}])", key.join(", ")));
        cost.push(format!(
            "the primary key grows to include `{field}`, so a lookup by the old key alone may read every piece"
        ));
    }
    for unique in model
        .unique
        .iter()
        .chain(model.indexes.iter().filter(|i| i.unique).map(|i| &i.fields))
        .filter(|u| !u.contains(&field))
    {
        cost.push(format!(
            "unique [{}] cannot be enforced across pieces without `{field}`; add it to the constraint or drop the constraint",
            unique.join(", ")
        ));
    }
    cost.push("the table must be created anew: push refuses to convert an existing table".into());
    Some(Advice {
        kind: "partition",
        models: vec![model.name.clone()],
        change: Some(change),
        also,
        reason,
        cost,
        confidence,
        evidence: stats.copied(),
    })
}

/// Shared models that each hold a key into the same organization-like model: candidates for
/// one schema per tenant.
fn tenant_advice(schema: &Schema) -> Vec<Advice> {
    const OWNERS: [&str; 7] = [
        "Organization",
        "Org",
        "Tenant",
        "Account",
        "Workspace",
        "Company",
        "Team",
    ];
    let mut by_owner: BTreeMap<&str, Vec<&Model>> = BTreeMap::new();
    for model in schema.models.iter().filter(|m| !m.tenant) {
        for (_, r) in model.relations().filter(|(_, r)| r.owns_key()) {
            if OWNERS.contains(&r.model.as_str()) {
                by_owner.entry(r.model.as_str()).or_default().push(model);
            }
        }
    }
    let mut advice = Vec::new();
    for (owner, models) in by_owner.into_iter().filter(|(_, m)| m.len() >= 2) {
        let names: Vec<String> = models.iter().map(|m| m.name.clone()).collect();
        let mut cost = vec![
            format!(
                "{owner} stays shared; each tenant is a schema, so thousands of tenants mean thousands of schemas to push"
            ),
            "queries across tenants need one query per schema".to_string(),
        ];
        for other in schema
            .models
            .iter()
            .filter(|m| !names.contains(&m.name) && m.name != owner)
        {
            for (field, r) in other.relations().filter(|(_, r)| r.owns_key()) {
                if names.contains(&r.model) {
                    cost.push(format!(
                        "{}.{field} holds a key into {}; {} would have to be @@tenant too",
                        other.name, r.model, other.name
                    ));
                }
            }
        }
        if !schema.routines.is_empty() {
            cost.push("routines cannot use tenant models yet".into());
        }
        advice.push(Advice {
            kind: "tenant",
            models: names.clone(),
            change: Some("@@tenant".into()),
            also: Vec::new(),
            reason: format!(
                "{} each belong to one {owner}; one schema per {owner} keeps every tenant's rows apart and lets a tenant be moved or deleted as a whole. Keeping them shared and filtering by the key is the alternative for many small tenants",
                names.join(", ")
            ),
            cost,
            confidence: Confidence::Medium,
            evidence: None,
        });
    }
    advice
}

/// Problems with tables already partitioned by range.
fn upkeep_advice(schema: &Schema, live: &State, stats: Option<&Stats>) -> Vec<Advice> {
    let mut advice = Vec::new();
    for model in &schema.models {
        let Some(partition) = &model.partition else {
            continue;
        };
        let name = (model.namespace.clone(), model.table.clone());
        let found = stats.and_then(|s| model_stats(s, model));
        if stats.is_some_and(|s| s.default_rows.contains(&name)) {
            advice.push(Advice {
                kind: "upkeep",
                models: vec![model.name.clone()],
                change: None,
                also: Vec::new(),
                reason: format!(
                    "{}'s default piece holds rows: they fall outside every piece, and making a piece for their period will fail until they are moved",
                    model.name
                ),
                cost: vec!["raise ahead, or move those rows before running udb partitions".into()],
                confidence: Confidence::High,
                evidence: found,
            });
        }
        let PartitionBy::Range { keep, .. } = &partition.by else {
            continue;
        };
        if let (
            Some(Partitioning {
                range: None,
                children,
                ..
            }),
            Some(today),
        ) = (
            live.tables.get(&name).and_then(|t| t.partition.as_ref()),
            live.today.as_deref(),
        ) && let Ok(Some(rule)) = crate::desired(schema).map(|d| {
            d.tables
                .get(&name)
                .and_then(|t| t.partition.as_ref())
                .and_then(|p| p.range)
        }) {
            let missing: Vec<String> = range_pieces(&model.table, &rule, today)
                .unwrap_or_default()
                .into_iter()
                .filter(|(piece, _)| !children.contains_key(piece))
                .map(|(piece, _)| piece)
                .collect();
            if !missing.is_empty() {
                advice.push(Advice {
                    kind: "upkeep",
                    models: vec![model.name.clone()],
                    change: None,
                    also: Vec::new(),
                    reason: format!(
                        "{} lacks the pieces {}; new rows for those periods land in the default piece",
                        model.name,
                        missing.join(", ")
                    ),
                    cost: vec!["run udb partitions on a schedule, for example daily from cron".into()],
                    confidence: Confidence::High,
                    evidence: found,
                });
            }
        }
        if keep.is_none() && found.is_some_and(|s| s.large()) {
            advice.push(Advice {
                kind: "upkeep",
                models: vec![model.name.clone()],
                change: Some("keep: 24".into()),
                also: Vec::new(),
                reason: format!(
                    "{} is large and keeps every piece; with keep, udb partitions --accept-data-loss drops old pieces whole instead of deleting rows",
                    model.name
                ),
                cost: vec!["rows older than keep periods are deleted".into()],
                confidence: Confidence::Low,
                evidence: found,
            });
        }
    }
    advice
}

/// All advice for `schema`, most confident first. `live` and `stats` come from a database;
/// without them the advice rests on the schema alone.
pub fn advise(schema: &Schema, live: Option<&State>, stats: Option<&Stats>) -> Vec<Advice> {
    let mut advice: Vec<Advice> = schema
        .models
        .iter()
        .filter_map(|m| {
            let found = stats.and_then(|s| model_stats(s, m));
            partition_advice(schema, m, found.as_ref())
        })
        .collect();
    advice.extend(tenant_advice(schema));
    if let Some(live) = live {
        advice.extend(upkeep_advice(schema, live, stats));
    }
    let rank = |a: &Advice| match a.confidence {
        Confidence::High => 0,
        Confidence::Medium => 1,
        Confidence::Low => 2,
    };
    advice.sort_by_key(rank);
    advice
}

/// The advice as text for a person.
pub fn text(advice: &[Advice]) -> String {
    if advice.is_empty() {
        return "no advice: nothing in the schema or its statistics calls for splitting data\n"
            .into();
    }
    let mut out = String::new();
    for a in advice {
        let confidence = match a.confidence {
            Confidence::High => "high",
            Confidence::Medium => "medium",
            Confidence::Low => "low",
        };
        out += &format!("{} [{confidence}] {}\n", a.kind, a.models.join(", "));
        if let Some(change) = &a.change {
            out += &format!("  add:    {change}\n");
        }
        for also in &a.also {
            out += &format!("  and:    {also}\n");
        }
        out += &format!("  why:    {}\n", a.reason);
        for cost in &a.cost {
            out += &format!("  cost:   {cost}\n");
        }
        if let Some(e) = &a.evidence {
            let rows = e.rows.map_or("unknown".into(), |r| format!("{r:.0}"));
            out += &format!(
                "  stats:  {rows} rows, {} bytes, {} inserts, {} updates, {} deletes\n",
                e.bytes, e.inserts, e.updates, e.deletes
            );
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(rows: f64, inserts: i64, updates: i64) -> TableStats {
        TableStats {
            rows: Some(rows),
            bytes: 0,
            inserts,
            updates,
            deletes: 0,
        }
    }

    /// Each rule fires on the shape it is for and stays quiet otherwise; every forced change
    /// and cost is named.
    #[test]
    fn advice_follows_size_write_pattern_and_keys() {
        let schema = udb_schema::parse(
            "model Org { id Int @id }\n\
             model Order { id Int @id orgId Int placedAt Timestamp @default(now()) org Org @relation(fields: [orgId], references: [id]) items Item[] @@unique([orgId, id]) }\n\
             model Item { id Int @id orderId Int orgId Int order Order @relation(fields: [orderId], references: [id]) org Org @relation(fields: [orgId], references: [id]) }\n\
             model AuditEvent { id Int @id at Timestamp }\n\
             model Blob { id Int @id body Bytes }",
        )
        .unwrap();
        let mut s = Stats::default();
        s.tables.insert(
            ("public".into(), "Order".into()),
            stats(5e7, 1_000_000, 1_000),
        );
        s.tables
            .insert(("public".into(), "Item".into()), stats(2e8, 10, 10));
        s.tables
            .insert(("public".into(), "Blob".into()), stats(2e8, 10, 10));
        s.tables
            .insert(("public".into(), "AuditEvent".into()), stats(10.0, 10, 0));
        let advice = advise(&schema, None, Some(&s));
        let order = advice.iter().find(|a| a.models == ["Order"]).unwrap();
        assert_eq!(
            order.change.as_deref(),
            Some("@@partition(range: placedAt, every: month, ahead: 3)")
        );
        assert_eq!(order.also, ["@@id([id, placedAt])"]);
        assert!(
            matches!(order.confidence, Confidence::Medium),
            "Item holds a key into Order"
        );
        assert!(
            order
                .cost
                .iter()
                .any(|c| c.starts_with("Item.order holds a key"))
        );
        assert!(
            order
                .cost
                .iter()
                .any(|c| c.starts_with("unique [orgId, id]"))
        );
        // Hashing for a huge table with no time field; nothing for a small log.
        let blob = advice.iter().find(|a| a.models == ["Blob"]).unwrap();
        assert_eq!(
            blob.change.as_deref(),
            Some("@@partition(hash: id, count: 16)")
        );
        assert!(!advice.iter().any(|a| a.models == ["AuditEvent"]));
        // Item and Order both belong to an Org.
        let tenant = advice.iter().find(|a| a.kind == "tenant").unwrap();
        assert_eq!(tenant.models, ["Order", "Item"]);
        // A table mostly updated is not a log, so no range advice.
        s.tables.insert(
            ("public".into(), "Order".into()),
            stats(5e7, 1_000, 1_000_000),
        );
        assert!(
            !advise(&schema, None, Some(&s))
                .iter()
                .any(|a| a.models == ["Order"])
        );
        // Without statistics only a log-like name gets a guess, marked low.
        let guess = advise(&schema, None, None);
        let audit = guess.iter().find(|a| a.models == ["AuditEvent"]);
        assert!(
            audit.is_some_and(|a| matches!(a.confidence, Confidence::Low)),
            "{guess:?}"
        );
        assert!(!guess.iter().any(|a| a.models == ["Order"]));
        // Text and JSON both carry it.
        assert!(text(&advice).contains("add:    @@partition(range: placedAt"));
        let json = serde_json::to_value(&advice).unwrap();
        assert_eq!(json[0]["confidence"], "medium");
        assert_eq!(
            text(&[]).lines().next().unwrap().split(':').next(),
            Some("no advice")
        );
    }
}
