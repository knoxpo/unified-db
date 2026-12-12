//! `udb explain`: what a routine becomes in its database, read from the schema alone.
//!
//! For each function, procedure, trigger and action: how a client runs it and in how many
//! round trips, what each statement that reaches the data does, and the text `udb push`
//! loads. For a redis routine each query is shown with the path the library takes (the
//! key, a unique value or an index) and the commands that path runs, with their complexity
//! from Redis's own documentation: Redis has no planner to ask. For PostgreSQL the server
//! plans each statement when it runs; what is known here is which statements run once and
//! which once per row.
//!
//! Nothing is connected to and nothing is measured: these are the commands, not their times.
use crate::{Result, logic, redis_fn};
use serde_json::{Value, json};
use udb_schema::logic::{Expr, QueryKind, Routine, RoutineKind, Stmt};
use udb_schema::redis::{Path, blocks, conds, each_expr, exprs, indexes, path, uniques};
use udb_schema::{Model, Provider, Schema, type_name};

/// One statement that reaches the data, `depth` blocks inside the routine's body.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub depth: usize,
    pub statement: String,
    pub how: Vec<String>,
}

/// One routine as its database runs it.
#[derive(Debug, Clone, PartialEq)]
pub struct Explained {
    pub name: String,
    /// `function`, `procedure`, `trigger` or `action`.
    pub kind: &'static str,
    /// The routine as the schema declares it: `procedure forget(customerId: Int)`.
    pub declared: String,
    pub datasource: String,
    pub provider: Provider,
    /// What a client sends to run it.
    pub call: String,
    /// Round trips, and what holds together.
    pub cost: String,
    pub steps: Vec<Step>,
    /// The text `udb push` loads for it.
    pub emitted: String,
}

impl Explained {
    pub fn json(&self) -> Value {
        let steps: Vec<Value> = (self.steps.iter())
            .map(|s| json!({"depth": s.depth, "statement": s.statement, "how": s.how}))
            .collect();
        json!({
            "name": self.name,
            "kind": self.kind,
            "declared": self.declared,
            "datasource": self.datasource,
            "provider": self.provider.as_str(),
            "call": self.call,
            "cost": self.cost,
            "steps": steps,
            "emitted": self.emitted,
        })
    }

    /// The routine in full, as `udb explain FILE NAME` prints it.
    pub fn text(&self) -> String {
        let mut out = format!(
            "{}    datasource {} ({})\n  call  {}\n  cost  {}\n",
            self.declared, self.datasource, self.provider, self.call, self.cost
        );
        for step in &self.steps {
            let pad = "  ".repeat(step.depth + 1);
            out += &format!("{pad}{}\n", step.statement);
            for line in &step.how {
                out += &format!("{pad}    {line}\n");
            }
        }
        out += "  emitted\n";
        for line in self.emitted.lines() {
            out += &format!("    | {line}\n");
        }
        out
    }

    /// One line, for the list of every routine.
    pub fn line(&self) -> String {
        let loops = (self.steps.iter())
            .filter(|s| s.statement.starts_with("for "))
            .count();
        format!(
            "{}    datasource {} ({})    {} statements reach the data, {loops} loops    {}",
            self.declared,
            self.datasource,
            self.provider,
            self.steps.len(),
            self.call
        )
    }
}

struct Walk<'a> {
    part: &'a Schema,
    provider: Provider,
    /// The redis datasources whose writes this part's actions queue, by model.
    queued: Vec<(&'a str, &'a str)>,
}

impl Walk<'_> {
    fn model(&self, name: &str) -> Option<&Model> {
        (self.part.model(name)).or_else(|| self.part.action_models.iter().find(|m| m.name == name))
    }

    /// How the rows of `model` that pass `filter` are found.
    fn read(&self, model: &str, filter: Option<&Expr>, how: &mut Vec<String>) {
        let Some(m) = self.model(model) else { return };
        if self.provider != Provider::Redis {
            how.push(format!(
                "reads \"{}\"{}: PostgreSQL plans it when it runs",
                m.table,
                if filter.is_some() {
                    " by its condition"
                } else {
                    ", every row"
                }
            ));
            return;
        }
        let (found, rest) = conds(filter);
        let fixed = |fields: &[String]| fields.join(", ");
        let used: Vec<&str> = match path(m, &found) {
            Some(Path::Key) => {
                how.push(format!(
                    "by the key ({}): HGETALL {}:<key>, O(fields)",
                    fixed(&m.primary_key),
                    m.table
                ));
                m.primary_key.iter().map(String::as_str).collect()
            }
            Some(Path::Unique(set)) => {
                how.push(format!(
                    "by the unique value ({}): HGET {}@unique:{}, O(1); then HGETALL {}:<key>, O(fields)",
                    fixed(&set),
                    m.table,
                    set.join(","),
                    m.table
                ));
                found
                    .iter()
                    .filter(|c| set.iter().any(|f| f == c.field))
                    .map(|c| c.field)
                    .collect()
            }
            Some(Path::Index {
                fields,
                equal,
                range,
            }) => {
                let mut bounds = match equal {
                    0 => "the whole index".to_string(),
                    _ => format!("equality on {}", fixed(&fields[..equal])),
                };
                if range {
                    bounds += &format!(", a range on {}", fields[equal]);
                }
                how.push(format!(
                    "along the index ({}), {bounds}: ZRANGEBYLEX {}@index:{}, O(log N + M) for the M entries in that range of N; then HGETALL per entry, O(fields)",
                    fixed(&fields),
                    m.table,
                    fields.join(",")
                ));
                let upto = equal + usize::from(range);
                found
                    .iter()
                    .filter(|c| fields[..upto].iter().any(|f| f == c.field))
                    .map(|c| c.field)
                    .collect()
            }
            None => {
                how.push("no key, unique value or index answers this: refused when it runs".into());
                Vec::new()
            }
        };
        // Every condition is checked again on the row; the ones the path did not use are
        // the only filter there is for them.
        let mut residual: Vec<&str> = (found.iter())
            .filter(|c| !used.contains(&c.field))
            .map(|c| c.field)
            .collect();
        residual.dedup();
        if !residual.is_empty() || !rest.is_empty() {
            let mut parts = Vec::new();
            if !residual.is_empty() {
                parts.push(format!("on {}", residual.join(", ")));
            }
            if !rest.is_empty() {
                parts.push(format!("{} the index cannot order", rest.len()));
            }
            how.push(format!(
                "residual: conditions {} are checked on each row read",
                parts.join(" and ")
            ));
        }
    }

    /// What writing one row of `model` runs.
    fn write(&self, kind: &str, model: &str, how: &mut Vec<String>) {
        let Some(m) = self.model(model) else { return };
        if let Some((_, source)) = self.queued.iter().find(|(name, _)| *name == model) {
            let versions = match self.part.outbox_counters.iter().any(|d| d == source) {
                true => {
                    "the timeline, then the database's counter (its row is held until the commit)"
                }
                false => "the clock",
            };
            how.push(format!(
                "queues one row of _udb_outbox in this transaction; version: {versions}"
            ));
            how.push(format!(
                "after the commit a drain makes it: FCALL udb_{source}_apply, one round trip, and one DELETE of the outbox row"
            ));
            return;
        }
        if self.provider != Provider::Redis {
            how.push(format!("writes \"{}\"", m.table));
            return;
        }
        let (u, x) = (uniques(m).len(), indexes(m).len());
        let parents = m.relations().filter(|(_, r)| r.owns_key()).count();
        let kids: Vec<String> = (self.part.models.iter())
            .flat_map(|child| {
                (child.relations())
                    .filter(|(_, r)| r.owns_key() && r.model == m.name)
                    .map(|(_, r)| format!("{} ({:?})", child.name, r.on_delete))
                    .collect::<Vec<_>>()
            })
            .collect();
        let row = format!("{}:<key>", m.table);
        let mut parts = Vec::new();
        match kind {
            "delete" => {
                if !kids.is_empty() {
                    parts.push(format!(
                        "the rows that refer to it are found first, along their index: {}",
                        kids.join(", ")
                    ));
                }
                if u > 0 {
                    parts.push(format!("HGET and HDEL ×{u} (unique values), O(1)"));
                }
                if x > 0 {
                    parts.push(format!("ZREM ×{x} (index entries), O(log N)"));
                }
                parts.push(format!("DEL {row}"));
            }
            _ => {
                if kind == "insert" {
                    parts.push(format!("HGETALL {row} (the key must be free), O(fields)"));
                }
                if u > 0 {
                    parts.push(format!("HGET ×{u} (each unique value must be free), O(1)"));
                }
                if parents > 0 {
                    parts.push(format!("EXISTS ×{parents} (each parent row), O(1)"));
                }
                if kind == "update" && u > 0 {
                    parts.push(format!("HDEL ×{u}, O(1)"));
                }
                if kind == "update" && x > 0 {
                    parts.push(format!("ZREM ×{x}, O(log N)"));
                }
                parts.push(format!("DEL and HSET {row}, O(fields)"));
                if m.ttl.is_some() {
                    parts.push("EXPIRE".into());
                }
                if u > 0 {
                    parts.push(format!("HSET ×{u} (unique values), O(1)"));
                }
                if x > 0 {
                    parts.push(format!("ZADD ×{x} (index entries), O(log N)"));
                }
            }
        }
        how.push(format!("per row: {}", parts.join("; ")));
    }

    fn walk(&self, body: &[Stmt], depth: usize, out: &mut Vec<Step>) {
        for s in body {
            let mut how = Vec::new();
            let of = |filter: &Option<Expr>| match filter {
                Some(_) => " where …",
                None => "",
            };
            let statement = match s {
                Stmt::Let { name, .. } => format!("let {name} = …"),
                Stmt::LetRow {
                    name,
                    model,
                    filter,
                } => {
                    self.read(model, filter.as_ref(), &mut how);
                    how.push("the first row found, or none".into());
                    format!("let {name} = one({model}{})", of(filter))
                }
                Stmt::Assign { name, .. } => format!("{name} = …"),
                Stmt::SetNew { field, .. } => format!("new.{field} = …"),
                Stmt::If { .. } => "if (…)".into(),
                Stmt::For {
                    row,
                    model,
                    filter,
                    chunk: Some(rows),
                    ..
                } => {
                    self.read(model, filter.as_ref(), &mut how);
                    how.push(format!(
                        "at most {rows} rows a call, in the order of the index; the call answers where it stopped and the client calls again from there"
                    ));
                    how.push("not atomic across calls: another client's writes may fall between two chunks, and a failure leaves the chunks before it made".into());
                    format!("for ({row} in {model}{} chunk {rows})", of(filter))
                }
                Stmt::For {
                    row, model, filter, ..
                } => {
                    self.read(model, filter.as_ref(), &mut how);
                    how.push(match self.provider {
                        Provider::Redis => "every matching row is read, then put in key order, before the body runs: unbounded, in the one call".into(),
                        Provider::Postgresql => "row by row: the body's statements run once per row".into(),
                    });
                    format!("for ({row} in {model}{})", of(filter))
                }
                Stmt::Range { var, .. } => format!("for ({var} in …..…)"),
                Stmt::Return(_) => "return …".into(),
                Stmt::ReturnRows { model, filter } => {
                    self.read(model, filter.as_ref(), &mut how);
                    format!("return all({model}{})", of(filter))
                }
                Stmt::Set { model, .. } => {
                    self.write("set", model, &mut how);
                    format!("set {model} {{ … }}")
                }
                Stmt::Raise(message) => {
                    how.push(match self.provider {
                        Provider::Redis => {
                            "fails the call; the schema allows it only before the first write"
                                .into()
                        }
                        Provider::Postgresql => {
                            "fails the call and rolls its transaction back".into()
                        }
                    });
                    format!("raise {message:?}")
                }
                Stmt::Insert { model, .. } => {
                    self.write("insert", model, &mut how);
                    format!("insert {model} {{ … }}")
                }
                Stmt::Update { model, filter, .. } => {
                    self.read(model, Some(filter), &mut how);
                    self.write("update", model, &mut how);
                    format!("update {model} … where …")
                }
                Stmt::Delete { model, filter } => {
                    if !self.queued.iter().any(|(name, _)| name == model) {
                        self.read(model, Some(filter), &mut how);
                    }
                    self.write("delete", model, &mut how);
                    format!("delete {model} where …")
                }
                Stmt::Call { name, .. } => {
                    how.push(format!("runs `{name}` inside this call: no round trip"));
                    format!("{name}(…)")
                }
                Stmt::AfterCommit(_) => "afterCommit(…)".into(),
                Stmt::Batch {
                    source,
                    row,
                    model,
                    filter,
                    ..
                } => {
                    self.read(model, filter.as_ref(), &mut how);
                    how.push(
                        "set-based: each statement of the body runs once, for all the rows".into(),
                    );
                    format!("batch {source}: for ({row} in {model}{})", of(filter))
                }
            };
            // The aggregates and calls inside the statement's own expressions.
            for e in exprs(s) {
                each_expr(e, &mut |e| match e {
                    Expr::Query {
                        kind,
                        model,
                        filter,
                        ..
                    } => {
                        let kind = match kind {
                            QueryKind::Count => "count",
                            QueryKind::Exists => "exists",
                            QueryKind::Sum => "sum",
                            QueryKind::Min => "min",
                            QueryKind::Max => "max",
                            QueryKind::Avg => "avg",
                        };
                        let mut lines = Vec::new();
                        self.read(model, filter.as_deref(), &mut lines);
                        how.push(format!(
                            "{kind}({model}{})",
                            of(&filter.as_deref().cloned())
                        ));
                        how.extend(lines.into_iter().map(|line| format!("  {line}")));
                        if self.provider == Provider::Redis {
                            how.push("  every matching row is read to answer it".into());
                        }
                    }
                    Expr::Call {
                        name,
                        builtin: false,
                        ..
                    } => how.push(format!("calls `{name}` inside this call: no round trip")),
                    _ => {}
                });
            }
            let at = out.len();
            out.push(Step {
                depth,
                statement,
                how,
            });
            for block in blocks(s) {
                self.walk(block, depth + 1, out);
            }
            // A statement that neither reaches the data nor holds one that does says nothing.
            if out.len() == at + 1 && out[at].how.is_empty() {
                out.pop();
            }
        }
    }
}

fn explain_one(schema: &Schema, part: &Schema, routine: &Routine) -> Result<Explained> {
    let source = part.datasource();
    let provider = source.map_or(Provider::Postgresql, |d| d.provider);
    let datasource = source.map_or("(the database named by --url)", |d| d.name.as_str());
    let params: Vec<String> = (routine.params.iter())
        .map(|p| format!("{}: {}", p.name, type_name(&p.ty)))
        .collect();
    let places: Vec<String> = (1..=routine.params.len())
        .map(|i| format!("${i}"))
        .collect();
    let name = &routine.name;
    let queued: Vec<(&str, &str)> = (part.action_models.iter())
        .filter_map(|m| Some((m.name.as_str(), schema.datasource_of(m)?.name.as_str())))
        .collect();
    let writes_redis = (logic_models(routine).iter()).any(|m| queued.iter().any(|(q, _)| q == m));
    let (kind, declared, call, cost, emitted) = match (&routine.kind, provider) {
        (RoutineKind::Function { .. } | RoutineKind::Procedure, Provider::Redis) => {
            let kind = match routine.kind {
                RoutineKind::Procedure => "procedure",
                _ => "function",
            };
            let values: Vec<String> = routine
                .params
                .iter()
                .map(|p| format!("<{}>", p.name))
                .collect();
            (
                kind,
                format!("{kind} {name}({})", params.join(", ")),
                format!(
                    "FCALL {}_fn_{name} 0 <16 random bytes> {}{}",
                    redis_fn::name(datasource),
                    values.join(" "),
                    match udb_schema::logic::chunked(routine) {
                        Some(_) => " <where the call before stopped>",
                        None => "",
                    }
                ),
                match udb_schema::logic::chunked(routine) {
                    Some(rows) => format!("1 round trip for every {rows} rows; each call runs alone on the server, the calls together do not"),
                    None => "1 round trip; the function runs alone on the server, so nothing reads a part of it; a failure after a write undoes nothing".to_string(),
                },
                redis_fn::routine(part, routine)?,
            )
        }
        (_, Provider::Redis) => {
            return Err(format!("`{name}` is not a routine a redis datasource runs"));
        }
        (kind, Provider::Postgresql) => {
            let compiled = logic::compile(part, routine)?;
            let called = format!("public.{}({})", crate::ident(name), places.join(", "));
            let (kind, call, cost) = match kind {
                RoutineKind::Function { .. } => (
                    "function",
                    format!("SELECT {called}"),
                    "1 round trip, 1 statement".to_string(),
                ),
                RoutineKind::Procedure => (
                    "procedure",
                    format!("CALL {called}"),
                    "1 round trip, 1 statement; all of it commits or none".to_string(),
                ),
                RoutineKind::Trigger { .. } => (
                    "trigger",
                    (compiled.trigger.as_ref()).map_or(String::new(), |(_, create)| create.clone()),
                    "no round trip of its own: it runs once per row inside the statement that fires it".to_string(),
                ),
                RoutineKind::Action { .. } => (
                    "action",
                    format!("BEGIN; SELECT {called}; COMMIT"),
                    match writes_redis {
                        true => "1 transaction; then the drain: 1 read of the outbox, and 1 FCALL and 1 DELETE per queued write. The two are not one transaction: a write Redis refuses stays queued".to_string(),
                        false => "1 transaction; it queues nothing for redis".to_string(),
                    },
                ),
            };
            let declared = match &routine.kind {
                RoutineKind::Trigger { model, .. } => format!("trigger {name} on {model}"),
                _ => format!("{kind} {name}({})", params.join(", ")),
            };
            (kind, declared, call, cost, compiled.create)
        }
    };
    let mut steps = Vec::new();
    Walk {
        part,
        provider,
        queued,
    }
    .walk(&routine.body, 0, &mut steps);
    Ok(Explained {
        name: name.clone(),
        kind,
        declared,
        datasource: datasource.to_string(),
        provider,
        call,
        cost,
        steps,
        emitted,
    })
}

fn logic_models(routine: &Routine) -> std::collections::BTreeSet<String> {
    udb_schema::logic::models(routine)
}

/// Every routine of `schema`, or the one called `name`, as its datasource runs it.
pub fn explain(schema: &Schema, name: Option<&str>) -> Result<Vec<Explained>> {
    let parts: Vec<Schema> = match schema.datasources.len() {
        0 | 1 => vec![schema.clone()],
        _ => (schema.datasources.iter())
            .map(|d| schema.narrow(&d.name))
            .collect(),
    };
    let mut out = Vec::new();
    for part in &parts {
        for routine in &part.routines {
            if name.is_none_or(|name| name == routine.name) {
                out.push(explain_one(schema, part, routine)?);
            }
        }
    }
    match (name, out.is_empty()) {
        (Some(name), true) => Err(format!("the schema has no routine `{name}`")),
        _ => Ok(out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = "datasource main {\n  provider \"postgresql\"\n  url env(\"MAIN\")\n}\n\ndatasource cache {\n  provider \"redis\"\n  outbox \"counter\"\n  url env(\"CACHE\")\n}\n\nmodel Customer in main {\n  id Int @id\n  name Text\n}\n\nmodel Order in main {\n  id Int @id\n  customerId Int\n  total Int\n}\n\nmodel Team in cache {\n  id Int @id\n}\n\nmodel Visit in cache {\n  id Int @id\n  token Text @unique\n  customerId Int\n  at Int\n  tier Text\n  teamId Int?\n  team Team? @relation(fields: [teamId], references: [id], onDelete: Cascade)\n\n  @@index([customerId, at])\n  @@index([teamId])\n  @@ttl(60)\n}\n\nfunction recent(customerId: Int, since: Int): Int {\n  return count(Visit where Visit.customerId == customerId && Visit.at >= since && Visit.tier != \"bot\")\n}\n\nprocedure forget(customerId: Int) {\n  delete Visit where Visit.customerId == customerId\n}\n\nprocedure rename(token: Text, tier: Text) {\n  update Visit set { tier: tier } where Visit.token == token\n}\n\nprocedure disband(id: Int) {\n  delete Team where Team.id == id\n}\n\nprocedure sweep(customerId: Int) {\n  for (v in Visit where Visit.customerId == customerId chunk 100) {\n    delete Visit where Visit.id == v.id\n  }\n}\n\nfunction spent(customerId: Int): Int {\n  let total = 0\n  for (o in Order where Order.customerId == customerId) {\n    total = total + o.total\n  }\n  return total\n}\n\naction see(id: Int) {\n  let c = one(Customer where Customer.id == id)\n  if (c == null) {\n    raise \"no such customer\"\n  }\n  set Visit { id: c.id, token: c.name, customerId: c.id, at: 1, tier: \"web\" }\n}\n";

    fn one(name: &str) -> Explained {
        let schema = udb_schema::parse(SCHEMA).unwrap();
        explain(&schema, Some(name)).unwrap().remove(0)
    }
    fn how(e: &Explained) -> String {
        let lines: Vec<&str> = (e.steps.iter())
            .flat_map(|s| s.how.iter().map(String::as_str))
            .collect();
        lines.join("\n")
    }

    /// A redis query is shown with the path the library takes and the conditions left to
    /// check on each row; a write with the commands its unique values and indexes cost.
    #[test]
    fn a_redis_routine_shows_its_path_its_residual_and_its_commands() {
        let recent = one("recent");
        assert_eq!(
            (recent.kind, recent.provider, recent.call.as_str()),
            (
                "function",
                Provider::Redis,
                "FCALL udb_cache_fn_recent 0 <16 random bytes> <customerId> <since>"
            )
        );
        let text = how(&recent);
        assert!(text.contains("along the index (customerId, at), equality on customerId, a range on at: ZRANGEBYLEX Visit@index:customerId,at, O(log N + M)"), "{text}");
        assert!(
            text.contains(
                "residual: conditions 1 the index cannot order are checked on each row read"
            ),
            "{text}"
        );
        assert!(
            recent
                .emitted
                .contains("F[\"recent\"] = function(v_customerId, v_since)")
        );

        let forget = how(&one("forget"));
        assert!(
            forget.contains("equality on customerId: ZRANGEBYLEX"),
            "{forget}"
        );
        assert!(forget.contains("per row: HGET and HDEL ×1 (unique values), O(1); ZREM ×2 (index entries), O(log N); DEL Visit:<key>"), "{forget}");

        let rename = how(&one("rename"));
        assert!(rename.contains("by the unique value (token): HGET Visit@unique:token, O(1); then HGETALL Visit:<key>"), "{rename}");
        assert!(rename.contains("per row: HGET ×1 (each unique value must be free), O(1); EXISTS ×1 (each parent row), O(1); HDEL ×1, O(1); ZREM ×2, O(log N); DEL and HSET Visit:<key>, O(fields); EXPIRE; HSET ×1 (unique values), O(1); ZADD ×2 (index entries), O(log N)"), "{rename}");

        // A loop with `chunk` is a call per chunk, and says the calls together are not whole.
        let sweep = one("sweep");
        assert!(
            sweep
                .call
                .ends_with("<customerId> <where the call before stopped>"),
            "{}",
            sweep.call
        );
        assert!(
            sweep.cost.starts_with("1 round trip for every 100 rows"),
            "{}",
            sweep.cost
        );
        assert_eq!(
            sweep.steps[0].statement,
            "for (v in Visit where … chunk 100)"
        );
        assert!(how(&sweep).contains("not atomic across calls"));
        assert!(
            sweep.emitted.contains("{take = 100, after = cursor, })")
                && sweep.emitted.contains("F[\"sweep\"], true)"),
            "{}",
            sweep.emitted
        );

        // The rows a relation removes with a row are part of what its delete costs.
        let disband = how(&one("disband"));
        assert!(
            disband.contains("by the key (id): HGETALL Team:<key>"),
            "{disband}"
        );
        assert!(
            disband.contains(
                "the rows that refer to it are found first, along their index: Visit (Cascade)"
            ),
            "{disband}"
        );
    }

    /// A PostgreSQL routine shows which statements run once per row, and an action the
    /// writes it queues for redis and what versions them.
    #[test]
    fn a_postgresql_routine_shows_its_loops_and_an_action_its_queued_writes() {
        let spent = one("spent");
        assert_eq!(
            (spent.call.as_str(), spent.cost.as_str()),
            ("SELECT public.\"spent\"($1)", "1 round trip, 1 statement")
        );
        assert_eq!(spent.steps.len(), 1, "{:?}", spent.steps);
        assert_eq!(spent.steps[0].statement, "for (o in Order where …)");
        assert!(how(&spent).contains("row by row: the body's statements run once per row"));
        assert!(
            spent
                .emitted
                .starts_with("CREATE OR REPLACE FUNCTION \"public\".\"spent\"")
        );

        let see = one("see");
        assert_eq!((see.kind, see.datasource.as_str()), ("action", "main"));
        assert!(
            see.cost.contains("1 FCALL and 1 DELETE per queued write"),
            "{}",
            see.cost
        );
        let text = how(&see);
        assert!(text.contains("queues one row of _udb_outbox in this transaction; version: the timeline, then the database's counter"), "{text}");
        assert!(text.contains("FCALL udb_cache_apply"), "{text}");
        let statements: Vec<&str> = see.steps.iter().map(|s| s.statement.as_str()).collect();
        assert_eq!(
            statements,
            [
                "let c = one(Customer where …)",
                "if (…)",
                "raise \"no such customer\"",
                "set Visit { … }"
            ]
        );
        assert_eq!(see.steps[2].depth, 1);

        // Every routine, and a name the schema does not have.
        let schema = udb_schema::parse(SCHEMA).unwrap();
        let all = explain(&schema, None).unwrap();
        assert_eq!(all.len(), 7);
        assert!(
            all.iter()
                .all(|e| e.json()["emitted"].as_str().is_some_and(|t| !t.is_empty()))
        );
        assert_eq!(
            explain(&schema, Some("nope")).unwrap_err(),
            "the schema has no routine `nope`"
        );
    }
}
