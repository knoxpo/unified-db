//! Compiles the schema language's routines to PL/pgSQL.
//!
//! Every name in the output comes from the schema through `ident`, every text value through
//! `literal`; nothing from the schema file is pasted in as SQL. Variables and parameters are
//! emitted as `"_v_name"` and every column is qualified by its table alias, so a variable
//! can never be read as a column or the other way round.
use crate::{Name, Result, hash, ident, literal, pg_type, qualified};
use std::{collections::BTreeMap, fmt::Write as _};
use udb_schema::{
    Model, Schema, Type,
    logic::{BinaryOp, Event, Expr, QueryKind, Returns, Routine, RoutineKind, Stmt},
};

/// A routine as PostgreSQL objects.
#[derive(Debug, Clone)]
pub struct Compiled {
    /// `f` function, `p` procedure, `t` trigger function.
    pub kind: char,
    /// Parameter types in order, as `DROP FUNCTION name(…)` and `COMMENT ON` name them.
    pub args: String,
    /// What a caller depends on: kind, parameter types and result. A change needs a drop.
    pub signature: String,
    /// `CREATE OR REPLACE FUNCTION|PROCEDURE …`.
    pub create: String,
    /// The table and `CREATE TRIGGER …` for a trigger.
    pub trigger: Option<(Name, String)>,
    /// Extensions the routine needs installed.
    pub extensions: Vec<&'static str>,
    /// Tables whose row type it declares: PostgreSQL resolves them when the function is made.
    pub rows: Vec<Name>,
}

/// A parameter, variable or result type. Enums are named with their schema: a routine runs
/// with `search_path` pinned to `pg_catalog`, so nothing it names is found through the path.
fn routine_type(ty: &Type) -> Result<String> {
    match ty {
        Type::Enum(name) => Ok(qualified(&("public".into(), name.clone()))),
        other => pg_type(other),
    }
}

fn var(name: &str) -> String {
    ident(&format!("_v_{name}"))
}

/// A routine runs in `public` with a pinned search path, so it names one table per model; a
/// tenant model has one per tenant and is refused.
fn table(model: &Model) -> Result<Name> {
    if model.tenant {
        return Err(format!(
            "`{}` is @@tenant; a routine cannot use a tenant model yet",
            model.name
        ));
    }
    Ok((model.namespace.clone(), model.table.clone()))
}

/// What a variable holds: a value of a schema type, or a row of a model.
#[derive(Clone)]
enum Holds {
    Value(Type),
    Row(String),
}

struct Compiler<'a> {
    schema: &'a Schema,
    /// The trigger's model, for `new` and `old`.
    trigger: Option<&'a Model>,
    vars: BTreeMap<String, Holds>,
    /// Models being queried, innermost last, with their aliases.
    scopes: Vec<(String, String)>,
    /// Inside a `batch`: its row and its `let` rows, each with the alias of the table it is
    /// a row of in the statement being written, and its model.
    joined: Vec<(String, String, String)>,
    aliases: usize,
    /// A condition of a model Citus spreads over its nodes: Citus refuses a subquery in a
    /// policy on a distributed table, so an auth value is read without one.
    spread: bool,
    /// Extensions the compiled body calls into.
    extensions: std::collections::BTreeSet<&'static str>,
}

impl<'a> Compiler<'a> {
    fn model(&self, name: &str) -> Result<&'a Model> {
        self.schema
            .model(name)
            .or_else(|| self.schema.action_models.iter().find(|m| m.name == name))
            .ok_or_else(|| format!("unknown model {name}"))
    }
    /// Whether an action queues writes to `model` for redis rather than making them here.
    fn queued(&self, model: &Model) -> bool {
        let held = |m: &&Model| m.name == model.name;
        self.schema.action_models.iter().any(|m| held(&m))
            || (self.schema.datasource_of(model))
                .is_some_and(|d| d.provider == udb_schema::Provider::Redis)
    }
    /// Puts `values`, one per column in `columns`, into `_udb_raw` as text, each read once,
    /// and refuses a null key before anything is queued.
    fn raw(
        &mut self,
        out: &mut String,
        pad: &str,
        model: &Model,
        columns: &[(&str, &udb_schema::Scalar)],
        values: &[(String, Expr)],
    ) -> Result<()> {
        let mut parts = Vec::new();
        for (field, scalar) in columns {
            let ty = match &scalar.ty {
                Type::Varchar(_) | Type::Enum(_) => "text".to_string(),
                other => pg_type(other)?,
            };
            let value = match values.iter().find(|(name, _)| name == field) {
                Some((_, value)) => self.expr(value)?,
                None => "NULL".into(),
            };
            parts.push(format!("(({value})::{ty})::text"));
        }
        let _ = writeln!(out, "{pad}_udb_raw := ARRAY[{}]::text[];", parts.join(", "));
        let refuse = |out: &mut String, test: String, message: String| {
            let _ = writeln!(
                out,
                "{pad}IF {test} THEN RAISE EXCEPTION USING MESSAGE = {}; END IF;",
                literal(&message)
            );
        };
        for (at, (field, scalar)) in columns.iter().enumerate() {
            let (at, what) = (at + 1, format!("{}.{field}", model.name));
            if model.primary_key.iter().any(|k| k == field) {
                refuse(
                    out,
                    format!("_udb_raw[{at}] IS NULL"),
                    format!("{what}: a key is not null"),
                );
            } else if !scalar.nullable {
                refuse(
                    out,
                    format!("_udb_raw[{at}] IS NULL"),
                    format!("{what} is required"),
                );
            }
            if let Type::Enum(name) = &scalar.ty {
                let values = &(self.schema.enum_def(name))
                    .ok_or_else(|| format!("unknown enum {name}"))?
                    .values;
                let known: Vec<String> = values.iter().map(|v| literal(v)).collect();
                refuse(
                    out,
                    format!("_udb_raw[{at}] NOT IN ({})", known.join(", ")),
                    format!("{what} is not one of {}", values.join(", ")),
                );
            }
            if scalar.ty == Type::Float {
                refuse(
                    out,
                    format!("_udb_raw[{at}] IN ('NaN', 'Infinity', '-Infinity')"),
                    format!("{what}: a non-finite number cannot be stored"),
                );
            }
        }
        Ok(())
    }
    /// An action's result as the one value it returns.
    fn result(result: Option<String>) -> String {
        match result {
            Some(result) => format!("RETURN jsonb_build_object('result', {result});"),
            None => "RETURN '{}'::jsonb;".into(),
        }
    }
    /// Queues one redis write in the outbox, in the action's own transaction: it commits or
    /// rolls back with everything else. Its version orders it among the writes of its row,
    /// as the redis datasource asks (`outbox`): the clock, then its place in this action; or
    /// the server's timeline, then the database's counter.
    fn enqueue(&self, pad: &str, model: &Model, what: &str) -> Result<String> {
        let source = (model.datasource.as_deref())
            .ok_or_else(|| format!("`{}` names no datasource", model.name))?;
        // ponytail: one row holds the counter, so actions that write redis take turns from
        // their first write to their commit. That is what makes the order the commit order;
        // a sequence would not wait, and would not be it.
        let (step, version) = match self.schema.outbox_counters.iter().any(|d| d == source) {
            true => (
                format!(
                    "INSERT INTO \"public\".{counter} (\"id\", \"n\") VALUES (1, 1) ON CONFLICT (\"id\") DO UPDATE SET \"n\" = {counter}.\"n\" + 1 RETURNING \"n\" INTO _udb_n;",
                    counter = ident(crate::OUTBOX_COUNTER)
                ),
                // The timeline is in the name of the write-ahead log file being written. It
                // grows with every promotion, so what a new primary queues is newer than
                // anything the old one did, whatever its counter had reached.
                "('x' || substr(pg_walfile_name(pg_current_wal_lsn()), 1, 8))::bit(32)::bigint * 1000000000000000 + _udb_n",
            ),
            false => (
                "_udb_n := _udb_n + 1;".to_string(),
                "(extract(epoch FROM clock_timestamp()) * 1000000)::bigint * 1000 + _udb_n",
            ),
        };
        Ok(format!(
            "{pad}{step}\n{pad}INSERT INTO \"public\".{} (\"id\", \"v\", \"op\", \"attempts\", \"at\") VALUES (gen_random_uuid(), {version}, jsonb_build_object('source', {}, 'model', {}, {what}), 0, clock_timestamp());",
            ident(crate::OUTBOX),
            literal(source),
            literal(&model.name)
        ))
    }
    /// A row as a JSON array of its columns as text, in the model's field order.
    fn row(model: &Model, from: &str) -> String {
        let columns: Vec<String> = (model.scalars())
            .map(|(_, s)| format!("{from}.{}::text", ident(&s.column)))
            .collect();
        format!("jsonb_build_array({})", columns.join(", "))
    }
    fn column(&self, model: &Model, field: &str) -> Result<String> {
        let scalar = model
            .scalar(field)
            .ok_or_else(|| format!("`{}` has no field `{field}`", model.name))?;
        Ok(ident(&scalar.column))
    }
    /// Runs `work` with `model` in scope under a fresh alias, which it is given.
    fn scoped<T>(
        &mut self,
        model: &Model,
        work: impl FnOnce(&mut Self, &str) -> Result<T>,
    ) -> Result<T> {
        self.aliases += 1;
        let alias = format!("_t{}", self.aliases);
        self.scopes.push((model.name.clone(), alias.clone()));
        let result = work(self, &alias);
        self.scopes.pop();
        result
    }
    /// The schema type of a value where it is plain to see; enough to tell an enum from text.
    fn static_type(&self, expr: &Expr) -> Option<Type> {
        let scalar = |model: &Model, field: &str| model.scalar(field).map(|s| s.ty.clone());
        match expr {
            Expr::Text(_) => Some(Type::Text),
            Expr::Var(name) => match self.vars.get(name) {
                Some(Holds::Value(ty)) => Some(ty.clone()),
                _ => None,
            },
            Expr::Column { model, field } => scalar(self.schema.model(model)?, field),
            Expr::Field { row, field } => match row.as_str() {
                "auth" => self
                    .schema
                    .auth
                    .iter()
                    .find(|a| &a.name == field)
                    .map(|a| a.ty.clone()),
                "new" | "old" => scalar(self.trigger?, field),
                _ if self.joined.iter().any(|(name, ..)| name == row) => {
                    let (_, _, model) = self.joined.iter().rev().find(|(n, ..)| n == row)?;
                    scalar(self.schema.model(model)?, field)
                }
                _ => match self.vars.get(row) {
                    Some(Holds::Row(model)) => scalar(self.schema.model(model)?, field),
                    _ => None,
                },
            },
            Expr::Call {
                name,
                builtin: true,
                ..
            } if matches!(name.as_str(), "lower" | "upper" | "concat") => Some(Type::Text),
            _ => None,
        }
    }
    fn filter(&mut self, filter: &Option<Box<Expr>>) -> Result<String> {
        match filter {
            Some(filter) => Ok(format!(" WHERE {}", self.expr(filter)?)),
            None => Ok(String::new()),
        }
    }
    fn expr(&mut self, expr: &Expr) -> Result<String> {
        Ok(match expr {
            Expr::Null => "NULL".into(),
            Expr::Bool(value) => if *value { "TRUE" } else { "FALSE" }.into(),
            Expr::Int(value) => value.to_string(),
            Expr::Float(value) => format!("{value:?}::float8"),
            Expr::Text(value) => literal(value),
            // A `batch` row as a whole is its table's alias: null when no row was found.
            Expr::Var(name) => match self.joined.iter().rev().find(|(n, ..)| n == name) {
                Some((_, alias, _)) => alias.clone(),
                None => var(name),
            },
            Expr::Field { row, field } if self.joined.iter().any(|(name, ..)| name == row) => {
                let found = self.joined.iter().rev().find(|(n, ..)| n == row);
                let (_, alias, model) = found.cloned().ok_or("a batch row")?;
                format!("{alias}.{}", self.column(self.model(&model)?, field)?)
            }
            Expr::Field { row, field } => match row.as_str() {
                "auth" => {
                    let value = self
                        .schema
                        .auth
                        .iter()
                        .find(|a| &a.name == field)
                        .ok_or_else(|| format!("`auth` has no value `{field}`"))?;
                    // Unset, or set to the empty string, it is null. A scalar subquery is
                    // evaluated once per statement, not once per row a policy filters; on a
                    // table Citus spreads it is left out (see `spread`).
                    format!(
                        "({}NULLIF(pg_catalog.current_setting({}, TRUE), '')::{})",
                        if self.spread { "" } else { "SELECT " },
                        literal(&setting(field)),
                        routine_type(&value.ty)?
                    )
                }
                "new" | "old" => {
                    let model = self
                        .trigger
                        .ok_or("`new` and `old` exist only in a trigger")?;
                    format!("{}.{}", row.to_uppercase(), self.column(model, field)?)
                }
                _ => {
                    let Some(Holds::Row(model)) = self.vars.get(row).cloned() else {
                        return Err(format!("`{row}` is not a row"));
                    };
                    format!("{}.{}", var(row), self.column(self.model(&model)?, field)?)
                }
            },
            Expr::Column { model, field } => {
                let alias = self
                    .scopes
                    .iter()
                    .rev()
                    .find(|(name, _)| name == model)
                    .map(|(_, alias)| alias.clone())
                    .ok_or_else(|| {
                        format!("`{model}.{field}` is used outside a query over `{model}`")
                    })?;
                format!("{alias}.{}", self.column(self.model(model)?, field)?)
            }
            Expr::Not(inner) => format!("(NOT {})", self.expr(inner)?),
            Expr::Neg(inner) => format!("(-{})", self.expr(inner)?),
            Expr::Binary { op, left, right } => {
                let comparison = matches!(
                    op,
                    BinaryOp::Eq
                        | BinaryOp::Ne
                        | BinaryOp::Lt
                        | BinaryOp::Le
                        | BinaryOp::Gt
                        | BinaryOp::Ge
                );
                // `x == null` asks whether x is null; SQL's `= NULL` would be unknown.
                if matches!(op, BinaryOp::Eq | BinaryOp::Ne)
                    && (**left == Expr::Null || **right == Expr::Null)
                {
                    let other = if **left == Expr::Null { right } else { left };
                    let not = if *op == BinaryOp::Ne { " NOT" } else { "" };
                    return Ok(format!("({} IS{not} NULL)", self.expr(other)?));
                }
                let (mut a, mut b) = (self.expr(left)?, self.expr(right)?);
                // PostgreSQL compares an enum with a text literal but not with a text value.
                let is_enum = |e: &Expr| matches!(self.static_type(e), Some(Type::Enum(_)));
                let is_text =
                    |e: &Expr| matches!(self.static_type(e), Some(Type::Text | Type::Varchar(_)));
                let text_value = |e: &Expr| is_text(e) && !matches!(e, Expr::Text(_));
                if comparison
                    && ((is_enum(left) && text_value(right))
                        || (is_enum(right) && text_value(left)))
                {
                    (a, b) = (format!("{a}::text"), format!("{b}::text"));
                }
                let symbol = match op {
                    BinaryOp::Or => "OR",
                    BinaryOp::And => "AND",
                    BinaryOp::Eq => "=",
                    BinaryOp::Ne => "<>",
                    BinaryOp::Lt => "<",
                    BinaryOp::Le => "<=",
                    BinaryOp::Gt => ">",
                    BinaryOp::Ge => ">=",
                    BinaryOp::Add => "+",
                    BinaryOp::Sub => "-",
                    BinaryOp::Mul => "*",
                    BinaryOp::Div => "/",
                    BinaryOp::Rem => "%",
                };
                format!("({a} {symbol} {b})")
            }
            Expr::Call {
                name,
                args,
                builtin,
            } => {
                let parts = args
                    .iter()
                    .map(|a| self.expr(a))
                    .collect::<Result<Vec<_>>>()?;
                let args = parts.join(", ");
                let arg = |i: usize| parts.get(i).cloned().unwrap_or_default();
                match (builtin, name.as_str()) {
                    // Positions are 0-based in the schema language, 1-based in PostgreSQL.
                    (true, "substring") => format!(
                        "substr({}, ({})::int + 1, ({})::int)",
                        arg(0),
                        arg(1),
                        arg(2)
                    ),
                    (true, "padStart") => {
                        format!("lpad({}, ({})::int, {})", arg(0), arg(1), arg(2))
                    }
                    (true, "toHex") => format!("to_hex({})", arg(0)),
                    (true, "hex") => format!("encode({}, 'hex')", arg(0)),
                    (true, "byteAt") => format!("get_byte({}, ({})::int)::bigint", arg(0), arg(1)),
                    // pgcrypto's, which the push installs in `public`.
                    (true, "randomBytes") => {
                        self.extensions.insert("pgcrypto");
                        format!("public.gen_random_bytes(({})::int)", arg(0))
                    }
                    (true, "epochSeconds") => "floor(extract(epoch FROM now()))::bigint".into(),
                    // The others carry PostgreSQL's names and meanings.
                    (true, _) => format!("{name}({args})"),
                    (false, _) => {
                        format!("{}({args})", qualified(&("public".into(), name.clone())))
                    }
                }
            }
            Expr::Query {
                kind,
                model,
                value,
                filter,
            } => {
                let model = self.model(model)?;
                let from = qualified(&table(model)?);
                self.scoped(model, |c, alias| {
                    let filter = c.filter(filter)?;
                    let value = match value {
                        Some(value) => c.expr(value)?,
                        None => String::new(),
                    };
                    Ok(match kind {
                        QueryKind::Count => {
                            format!("(SELECT count(*) FROM {from} AS {alias}{filter})")
                        }
                        QueryKind::Exists => {
                            format!("(EXISTS (SELECT 1 FROM {from} AS {alias}{filter}))")
                        }
                        QueryKind::Sum | QueryKind::Min | QueryKind::Max | QueryKind::Avg => {
                            let name = format!("{kind:?}").to_lowercase();
                            format!("(SELECT {name}({value}) FROM {from} AS {alias}{filter})")
                        }
                    })
                })?
            }
        })
    }
    fn values(
        &mut self,
        model: &Model,
        values: &[(String, Expr)],
    ) -> Result<Vec<(String, String)>> {
        values
            .iter()
            .map(|(field, value)| Ok((self.column(model, field)?, self.expr(value)?)))
            .collect()
    }
    /// What a trigger gives back where it ends: the row to write for `before`, nothing for
    /// `after` (PostgreSQL ignores it).
    fn trigger_end(kind: &RoutineKind) -> String {
        match kind {
            RoutineKind::Trigger { before: false, .. } => "RETURN NULL;".into(),
            RoutineKind::Trigger { events, .. } if events == &[Event::Delete] => {
                "RETURN OLD;".into()
            }
            RoutineKind::Trigger { events, .. } if events.contains(&Event::Delete) => {
                "IF TG_OP = 'DELETE' THEN RETURN OLD; END IF; RETURN NEW;".into()
            }
            _ => "RETURN NEW;".into(),
        }
    }
    fn body(
        &mut self,
        out: &mut String,
        body: &[Stmt],
        kind: &RoutineKind,
        depth: usize,
    ) -> Result<()> {
        let pad = "  ".repeat(depth);
        for stmt in body {
            match stmt {
                Stmt::Let { name, value, .. } | Stmt::Assign { name, value } => {
                    let _ = writeln!(out, "{pad}{} := {};", var(name), self.expr(value)?);
                }
                Stmt::LetRow {
                    name,
                    model,
                    filter,
                } => {
                    let model = self.model(model)?;
                    let (from, order) = (qualified(&table(model)?), self.order(model)?);
                    let filter = filter.clone().map(Box::new);
                    let select = self.scoped(model, |c, alias| {
                        let filter = c.filter(&filter)?;
                        Ok(format!(
                            "SELECT {alias}.* INTO {} FROM {from} AS {alias}{filter} ORDER BY {}",
                            var(name),
                            order(alias)
                        ))
                    })?;
                    let _ = writeln!(out, "{pad}{select} LIMIT 1;");
                }
                Stmt::SetNew { field, value } => {
                    let model = self.trigger.ok_or("`new` exists only in a trigger")?;
                    let _ = writeln!(
                        out,
                        "{pad}NEW.{} := {};",
                        self.column(model, field)?,
                        self.expr(value)?
                    );
                }
                Stmt::If {
                    cond,
                    then,
                    otherwise,
                } => {
                    let _ = writeln!(out, "{pad}IF {} THEN", self.expr(cond)?);
                    self.body(out, then, kind, depth + 1)?;
                    if !otherwise.is_empty() {
                        let _ = writeln!(out, "{pad}ELSE");
                        self.body(out, otherwise, kind, depth + 1)?;
                    }
                    let _ = writeln!(out, "{pad}END IF;");
                }
                Stmt::For { chunk: Some(_), .. } => {
                    return Err("`chunk` is not supported in PostgreSQL".into());
                }
                Stmt::For {
                    row,
                    model,
                    filter,
                    body,
                    chunk: None,
                } => {
                    let model = self.model(model)?;
                    let (from, order) = (qualified(&table(model)?), self.order(model)?);
                    let filter = filter.clone().map(Box::new);
                    let select = self.scoped(model, |c, alias| {
                        let filter = c.filter(&filter)?;
                        Ok(format!(
                            "SELECT {alias}.* FROM {from} AS {alias}{filter} ORDER BY {}",
                            order(alias)
                        ))
                    })?;
                    let _ = writeln!(out, "{pad}FOR {} IN {select} LOOP", var(row));
                    self.body(out, body, kind, depth + 1)?;
                    let _ = writeln!(out, "{pad}END LOOP;");
                }
                // `to` is excluded; PostgreSQL's integer FOR includes its upper bound.
                Stmt::Range {
                    var: name,
                    from,
                    to,
                    body,
                } => {
                    let (from, to) = (self.expr(from)?, self.expr(to)?);
                    let _ = writeln!(out, "{pad}FOR {} IN {from}..({to}) - 1 LOOP", var(name));
                    self.body(out, body, kind, depth + 1)?;
                    let _ = writeln!(out, "{pad}END LOOP;");
                }
                Stmt::Return(Some(value)) => {
                    let value = match kind {
                        RoutineKind::Action {
                            returns: Some(Returns::Value(ty)),
                            ..
                        } => Self::result(Some(format!(
                            "(({})::{})::text",
                            self.expr(value)?,
                            routine_type(ty)?
                        ))),
                        // A row variable that found nothing is a row of nulls: no row.
                        RoutineKind::Action {
                            returns: Some(Returns::Row(model)),
                            ..
                        } => {
                            let (model, Expr::Var(name)) = (self.model(model)?, value) else {
                                return Err("an action returns a row variable".into());
                            };
                            let key = self.column(model, &model.primary_key[0])?;
                            let row = var(name);
                            Self::result(Some(format!(
                                "CASE WHEN {row}.{key} IS NULL THEN NULL ELSE {} END",
                                Self::row(model, &row)
                            )))
                        }
                        _ => format!("RETURN {};", self.expr(value)?),
                    };
                    let _ = writeln!(out, "{pad}{value}");
                }
                Stmt::ReturnRows { model, filter } => {
                    let model = self.model(model)?;
                    let (from, order) = (qualified(&table(model)?), self.order(model)?);
                    let filter = filter.clone().map(Box::new);
                    let rows = self.scoped(model, |c, alias| {
                        Ok(format!(
                            "(SELECT COALESCE(jsonb_agg({} ORDER BY {}), '[]'::jsonb) FROM {from} AS {alias}{})",
                            Self::row(model, alias),
                            order(alias),
                            c.filter(&filter)?
                        ))
                    })?;
                    let _ = writeln!(out, "{pad}{}", Self::result(Some(rows)));
                }
                Stmt::Set { model, values } => {
                    let model = self.model(model)?;
                    let columns: Vec<_> = model.scalars().collect();
                    self.raw(out, &pad, model, &columns, values)?;
                    let tagged = columns
                        .iter()
                        .enumerate()
                        .map(|(at, (_, scalar))| {
                            tagged(&scalar.ty, &format!("_udb_raw[{}]", at + 1))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    let names: Vec<String> = columns.iter().map(|(f, _)| literal(f)).collect();
                    // `k` names the redis row, so a drain can tell the writes of one row.
                    let key = (columns.iter())
                        .position(|(f, _)| model.primary_key[0] == *f)
                        .ok_or("a redis model has a key")?;
                    let what = format!(
                        "'k', {}, 'f', jsonb_build_array({}), 'set', jsonb_build_array({})",
                        tagged[key],
                        names.join(", "),
                        tagged.join(", ")
                    );
                    let _ = writeln!(out, "{}", self.enqueue(&pad, model, &what)?);
                }
                Stmt::Delete { model, filter } if self.queued(self.model(model)?) => {
                    let model = self.model(model)?;
                    let Expr::Binary { right, .. } = filter else {
                        return Err("a redis row is deleted by its key".into());
                    };
                    let key = &model.primary_key[0];
                    let scalar = (model.scalar(key)).ok_or("a redis model has a key")?;
                    let value = [(key.clone(), (**right).clone())];
                    self.raw(out, &pad, model, &[(key.as_str(), scalar)], &value)?;
                    let key = tagged(&scalar.ty, "_udb_raw[1]")?;
                    let what = format!("'k', {key}, 'del', jsonb_build_array({key})");
                    let _ = writeln!(out, "{}", self.enqueue(&pad, model, &what)?);
                }
                Stmt::Return(None) => {
                    let end = match kind {
                        RoutineKind::Trigger { .. } => Self::trigger_end(kind),
                        RoutineKind::Action { .. } => Self::result(None),
                        _ => "RETURN;".into(),
                    };
                    let _ = writeln!(out, "{pad}{end}");
                }
                // USING MESSAGE takes the text as it is; a `%` in it is not a placeholder.
                Stmt::Raise(message) => {
                    let _ = writeln!(
                        out,
                        "{pad}RAISE EXCEPTION USING MESSAGE = {};",
                        literal(message)
                    );
                }
                Stmt::Insert { model, values } => {
                    let model = self.model(model)?;
                    let pairs = self.values(model, values)?;
                    let columns: Vec<&str> = pairs.iter().map(|(c, _)| c.as_str()).collect();
                    let exprs: Vec<&str> = pairs.iter().map(|(_, e)| e.as_str()).collect();
                    let into = qualified(&table(model)?);
                    let _ = match pairs.is_empty() {
                        true => writeln!(out, "{pad}INSERT INTO {into} DEFAULT VALUES;"),
                        false => writeln!(
                            out,
                            "{pad}INSERT INTO {into} ({}) VALUES ({});",
                            columns.join(", "),
                            exprs.join(", ")
                        ),
                    };
                }
                Stmt::Update {
                    model,
                    values,
                    filter,
                } => {
                    let model = self.model(model)?;
                    let into = qualified(&table(model)?);
                    let filter = Some(Box::new(filter.clone()));
                    let statement = self.scoped(model, |c, alias| {
                        let set: Vec<String> = c
                            .values(model, values)?
                            .into_iter()
                            .map(|(column, value)| format!("{column} = {value}"))
                            .collect();
                        Ok(format!(
                            "UPDATE {into} AS {alias} SET {}{}",
                            set.join(", "),
                            c.filter(&filter)?
                        ))
                    })?;
                    let _ = writeln!(out, "{pad}{statement};");
                }
                Stmt::Delete { model, filter } => {
                    let model = self.model(model)?;
                    let from = qualified(&table(model)?);
                    let filter = Some(Box::new(filter.clone()));
                    let statement = self.scoped(model, |c, alias| {
                        Ok(format!(
                            "DELETE FROM {from} AS {alias}{}",
                            c.filter(&filter)?
                        ))
                    })?;
                    let _ = writeln!(out, "{pad}{statement};");
                }
                Stmt::Call { name, args } => {
                    let args = args
                        .iter()
                        .map(|a| self.expr(a))
                        .collect::<Result<Vec<_>>>()?
                        .join(", ");
                    let _ = writeln!(
                        out,
                        "{pad}CALL {}({args});",
                        qualified(&("public".into(), name.clone()))
                    );
                }
                // The writes inside are queued where they stand; the client makes them
                // after the commit, as it does for one written without `afterCommit`.
                Stmt::AfterCommit(inner) => self.body(out, inner, kind, depth)?,
                Stmt::Batch {
                    row,
                    model,
                    filter,
                    body,
                    ..
                } => self.batch(out, &pad, row, model, filter.as_ref(), body)?,
            }
        }
        Ok(())
    }
    /// A `batch` as set-based statements: one that finds the first check to fail, in the
    /// order the row loop would meet it, then one per write. `udb_schema::batch::plan` has
    /// shown that they give what the row loop gives.
    fn batch(
        &mut self,
        out: &mut String,
        pad: &str,
        row: &str,
        model: &str,
        filter: Option<&Expr>,
        body: &[Stmt],
    ) -> Result<()> {
        let plan = udb_schema::batch::plan(self.schema, row, model, filter, body)
            .map_err(|reason| format!("a `batch` cannot run as set-based statements: {reason}"))?;
        let source = self.model(model)?;
        let order = self.order(source)?;
        let alias = |c: &mut Self| {
            c.aliases += 1;
            format!("_t{}", c.aliases)
        };
        // The rows looped over, each `let` row joined to the row that names it.
        let from = alias(self);
        self.scopes.push((source.name.clone(), from.clone()));
        let chosen = filter.map(|f| self.expr(f));
        self.scopes.pop();
        let chosen = chosen.transpose()?.unwrap_or_else(|| "TRUE".into());
        let outer = self.joined.len();
        self.joined
            .push((row.to_string(), from.clone(), model.to_string()));
        let mut rows = format!("{} AS {from}", qualified(&table(source)?));
        for (name, of, key) in &plan.joins {
            let read = self.model(of)?;
            let to = alias(self);
            self.scopes.push((read.name.clone(), to.clone()));
            let on = self.expr(key);
            self.scopes.pop();
            let _ = write!(
                rows,
                " LEFT JOIN {} AS {to} ON {}",
                qualified(&table(read)?),
                on?
            );
            self.joined.push((name.to_string(), to, of.to_string()));
        }
        if !plan.checks.is_empty() {
            let failed = (plan.checks.iter())
                .map(|(cond, _)| self.expr(cond))
                .collect::<Result<Vec<_>>>()?;
            let cases: Vec<String> = (failed.iter().enumerate())
                .map(|(at, cond)| format!("WHEN {cond} THEN {}", at + 1))
                .collect();
            let _ = writeln!(
                out,
                "{pad}SELECT CASE {} END INTO _udb_check FROM {rows} WHERE {chosen} AND ({}) ORDER BY {} LIMIT 1;",
                cases.join(" "),
                failed.join(" OR "),
                order(&from)
            );
            for (at, (_, message)) in plan.checks.iter().enumerate() {
                let _ = writeln!(
                    out,
                    "{pad}IF _udb_check = {} THEN RAISE EXCEPTION USING MESSAGE = {}; END IF;",
                    at + 1,
                    literal(message)
                );
            }
        }
        for write in &plan.writes {
            let (Stmt::Insert { model: of, .. }
            | Stmt::Update { model: of, .. }
            | Stmt::Delete { model: of, .. }) = write
            else {
                return Err("a batch writes with insert, update or delete".into());
            };
            let target = self.model(of)?;
            let (into, to) = (qualified(&table(target)?), alias(self));
            self.scopes.push((target.name.clone(), to.clone()));
            let statement = match write {
                Stmt::Insert { values, .. } => self.values(target, values).map(|pairs| {
                    let columns: Vec<&str> = pairs.iter().map(|(c, _)| c.as_str()).collect();
                    let exprs: Vec<&str> = pairs.iter().map(|(_, e)| e.as_str()).collect();
                    format!(
                        "INSERT INTO {into} ({}) SELECT {} FROM {rows} WHERE {chosen} ORDER BY {}",
                        columns.join(", "),
                        exprs.join(", "),
                        order(&from)
                    )
                }),
                Stmt::Update { values, filter, .. } => {
                    self.values(target, values).and_then(|pairs| {
                        let set: Vec<String> = (pairs.iter())
                            .map(|(column, value)| format!("{column} = {value}"))
                            .collect();
                        Ok(format!(
                            "UPDATE {into} AS {to} SET {} FROM {rows} WHERE {chosen} AND {}",
                            set.join(", "),
                            self.expr(filter)?
                        ))
                    })
                }
                Stmt::Delete { filter, .. } => self.expr(filter).map(|key| {
                    format!("DELETE FROM {into} AS {to} USING {rows} WHERE {chosen} AND {key}")
                }),
                _ => unreachable!("the pattern above took the three writes"),
            };
            self.scopes.pop();
            let _ = writeln!(out, "{pad}{};", statement?);
        }
        self.joined.truncate(outer);
        Ok(())
    }
    /// The model's primary key as an ORDER BY over an alias, so loops and `one` are stable.
    fn order(&self, model: &Model) -> Result<impl Fn(&str) -> String + use<>> {
        let key = model
            .columns(&model.primary_key)
            .ok_or("a primary key names an undeclared field")?;
        Ok(move |alias: &str| {
            key.iter()
                .map(|c| format!("{alias}.{}", ident(c)))
                .collect::<Vec<_>>()
                .join(", ")
        })
    }
}

/// The text a client stores in redis for a column of type `ty`: its wire value as compact
/// JSON, from the column's text form in `raw`. It reads back as what the key-value clients
/// write, and is the same bytes except that a Float may spell its exponent differently.
fn tagged(ty: &Type, raw: &str) -> Result<String> {
    let wrap = |tag: &str, value: String| format!("'{{\"{tag}\":' || {value} || '}}'");
    let value = match ty {
        Type::Bool => wrap("Bool", raw.into()),
        Type::Int => wrap("Int", raw.into()),
        Type::Float => wrap("Float", raw.into()),
        Type::Text | Type::Varchar(_) | Type::Enum(_) => {
            wrap("Text", format!("to_json({raw})::text"))
        }
        // Microseconds since the epoch, exact: whole seconds, then the fraction.
        Type::Timestamp => wrap(
            "Timestamp",
            format!(
                "(floor(extract(epoch FROM {raw}::timestamptz))::bigint * 1000000 + extract(microseconds FROM {raw}::timestamptz)::bigint % 1000000)::text"
            ),
        ),
        Type::Uuid => wrap(
            "Uuid",
            format!(
                "(SELECT '[' || string_agg(get_byte(uuid_send({raw}::uuid), _b)::text, ',' ORDER BY _b) || ']' FROM generate_series(0, 15) AS _b)"
            ),
        ),
        other => {
            return Err(format!(
                "an action cannot write a {} column to redis yet",
                udb_schema::type_name(other)
            ));
        }
    };
    Ok(format!(
        "CASE WHEN {raw} IS NULL THEN '\"Null\"' ELSE {value} END"
    ))
}

/// Variables a body declares, in order, with what they hold.
fn declared(body: &[Stmt], out: &mut Vec<(String, Holds)>) {
    for stmt in body {
        match stmt {
            Stmt::Let { name, ty, .. } => out.push((name.clone(), Holds::Value(ty.clone()))),
            Stmt::LetRow { name, model, .. } => out.push((name.clone(), Holds::Row(model.clone()))),
            Stmt::If {
                then, otherwise, ..
            } => {
                declared(then, out);
                declared(otherwise, out);
            }
            // A `batch` declares nothing: its rows are tables in set-based statements.
            Stmt::For {
                row, model, body, ..
            } => {
                out.push((row.clone(), Holds::Row(model.clone())));
                declared(body, out);
            }
            // PostgreSQL declares an integer FOR's variable itself; declaring it as well only
            // gives the compiler its type.
            Stmt::Range { var, body, .. } => {
                out.push((var.clone(), Holds::Value(Type::Int)));
                declared(body, out);
            }
            _ => {}
        }
    }
}

/// A dollar-quote tag that does not occur in `body`.
pub(crate) fn tag(body: &str) -> String {
    let mut n = 0;
    loop {
        let tag = if n == 0 {
            "$udb$".to_string()
        } else {
            format!("$udb{n}$")
        };
        if !body.contains(&tag) {
            return tag;
        }
        n += 1;
    }
}

pub fn compile(schema: &Schema, routine: &Routine) -> Result<Compiled> {
    let trigger = match &routine.kind {
        RoutineKind::Trigger { model, .. } => Some(
            schema
                .model(model)
                .ok_or_else(|| format!("unknown model {model}"))?,
        ),
        _ => None,
    };
    let mut c = Compiler {
        schema,
        trigger,
        vars: BTreeMap::new(),
        scopes: Vec::new(),
        joined: Vec::new(),
        aliases: 0,
        extensions: Default::default(),
        spread: false,
    };
    let context = |e: String| format!("{}: {e}", routine.name);
    let mut params = Vec::new();
    for param in &routine.params {
        let ty = routine_type(&param.ty).map_err(context)?;
        c.vars
            .insert(param.name.clone(), Holds::Value(param.ty.clone()));
        params.push((var(&param.name), ty));
    }
    let mut locals = Vec::new();
    declared(&routine.body, &mut locals);
    let (mut declare, mut rows) = (String::new(), Vec::new());
    for (name, holds) in &locals {
        let ty = match holds {
            Holds::Value(ty) => routine_type(ty).map_err(context)?,
            Holds::Row(model) => {
                let on = table(c.model(model).map_err(context)?).map_err(context)?;
                let ty = format!("{}%ROWTYPE", qualified(&on));
                rows.push(on);
                ty
            }
        };
        let _ = writeln!(declare, "  {} {ty};", var(name));
        c.vars.insert(name.clone(), holds.clone());
    }
    let mut body = String::new();
    c.body(&mut body, &routine.body, &routine.kind, 1)
        .map_err(context)?;
    // Which check of a `batch` failed first.
    if body.contains(" INTO _udb_check ") {
        declare.push_str("  _udb_check integer;\n");
    }
    let (kind, returns) = match &routine.kind {
        RoutineKind::Function { returns } => ('f', Some(routine_type(returns).map_err(context)?)),
        RoutineKind::Procedure => ('p', None),
        // Every path ends by returning the result; the redis writes are rows of the outbox.
        RoutineKind::Action { returns, .. } => {
            if returns.is_none() {
                let _ = writeln!(body, "  {}", Compiler::result(None));
            }
            declare.push_str("  _udb_n bigint := 0;\n  _udb_raw text[];\n");
            ('f', Some("jsonb".to_string()))
        }
        RoutineKind::Trigger { .. } => {
            let _ = writeln!(body, "  {}", Compiler::trigger_end(&routine.kind));
            ('t', Some("trigger".to_string()))
        }
    };
    let declare = if declare.is_empty() {
        String::new()
    } else {
        format!("DECLARE\n{declare}")
    };
    let source = format!("\n{declare}BEGIN\n{body}END\n");
    let tag = tag(&source);
    let name = qualified(&("public".into(), routine.name.clone()));
    let signature: Vec<String> = params.iter().map(|(n, t)| format!("{n} {t}")).collect();
    let args: Vec<&str> = params.iter().map(|(_, t)| t.as_str()).collect();
    let header = match &returns {
        Some(returns) => format!(
            "FUNCTION {name}({}) RETURNS {returns}",
            signature.join(", ")
        ),
        None => format!("PROCEDURE {name}({})", signature.join(", ")),
    };
    // A routine runs as whoever calls it or fires its trigger, with their search_path. Pinned
    // to pg_catalog, no schema on that path can put a closer-typed `upper(varchar)` or
    // operator in front of the built-in one; everything else the body names is qualified.
    // An action hands values back as text, which must read the same whoever calls it.
    let pinned = match &routine.kind {
        RoutineKind::Action { .. } => {
            " SET TimeZone = 'UTC' SET DateStyle = 'ISO' SET IntervalStyle = 'iso_8601' SET bytea_output = 'hex' SET extra_float_digits = 1"
        }
        _ => "",
    };
    let create = format!(
        "CREATE OR REPLACE {header} LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp{pinned} AS {tag}{source}{tag}"
    );
    let trigger = match &routine.kind {
        RoutineKind::Trigger {
            before,
            events,
            when,
            ..
        } => {
            let model = trigger.expect("a trigger has its model");
            let events: Vec<&str> = events
                .iter()
                .map(|e| match e {
                    Event::Insert => "INSERT",
                    Event::Update => "UPDATE",
                    Event::Delete => "DELETE",
                })
                .collect();
            let when = match when {
                Some(cond) => format!(" WHEN ({})", c.expr(cond).map_err(context)?),
                None => String::new(),
            };
            let timing = if *before { "BEFORE" } else { "AFTER" };
            let on = table(model)?;
            let create = format!(
                "CREATE TRIGGER {} {timing} {} ON {} FOR EACH ROW{when} EXECUTE FUNCTION {name}()",
                ident(&routine.name),
                events.join(" OR "),
                qualified(&on)
            );
            Some((on, create))
        }
        _ => None,
    };
    let signature = hash(&format!(
        "{kind}({}){}",
        args.join(","),
        returns.unwrap_or_default()
    ));
    Ok(Compiled {
        kind,
        args: args.join(", "),
        signature,
        create,
        trigger,
        extensions: c.extensions.into_iter().collect(),
        rows,
    })
}

/// The transaction setting an `auth` value is read from: `udb.` and its name in lower case,
/// as PostgreSQL folds setting names. Clients set it with `set_config(name, value, true)`.
pub fn setting(name: &str) -> String {
    format!("udb.{}", name.to_lowercase())
}

/// A rule's condition as SQL for `CREATE POLICY` on `model`'s table `table`: its columns
/// qualified by the table's name, `auth.x` read from the transaction's settings. A query
/// inside gets its own alias, so the protected row's columns are never captured.
pub fn condition(schema: &Schema, model: &Model, table: &str, expr: &Expr) -> Result<String> {
    let mut c = Compiler {
        schema,
        trigger: None,
        vars: BTreeMap::new(),
        scopes: vec![(model.name.clone(), ident(table))],
        joined: Vec::new(),
        aliases: 0,
        extensions: Default::default(),
        spread: model.shard.is_some(),
    };
    c.expr(expr)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The store example's routines emit the same PL/pgSQL written as function forms as
    /// they did written as keyword forms: only the spelling changed.
    #[test]
    fn function_forms_emit_what_the_keyword_forms_emitted() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let store = root.join("examples/store");
        let modern = udb_schema::parse_file(&store.join("schema.udb")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        for entry in std::fs::read_dir(&store).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "udb") {
                std::fs::copy(&path, dir.path().join(path.file_name().unwrap())).unwrap();
            }
        }
        let keywords = root.join("crates/udb-schema/src/testdata/store-logic-keywords.udb");
        std::fs::copy(keywords, dir.path().join("logic.udb")).unwrap();
        let old = udb_schema::parse_file(&dir.path().join("schema.udb")).unwrap();
        let (modern, old) = (modern.narrow("store"), old.narrow("store"));
        assert!(modern.routines.len() >= 11 && modern.routines.len() == old.routines.len());
        for (new, old_routine) in modern.routines.iter().zip(&old.routines) {
            let (new_sql, old_sql) = (compile(&modern, new), compile(&old, old_routine));
            assert_eq!(
                new_sql.unwrap().create,
                old_sql.unwrap().create,
                "{}",
                new.name
            );
        }
    }

    /// A batch is statements over the whole set: one that finds the first check to fail,
    /// then one per write, and no loop.
    #[test]
    fn a_batch_compiles_to_set_based_statements() {
        let source = "datasource main {\n  provider \"postgresql\"\n}\nmodel Product in main {\n  id Int @id\n  stock Int\n}\nmodel Item in main {\n  orderId Int\n  productId Int\n  qty Int\n\n  @@id([orderId, productId])\n}\nmodel Log in main {\n  productId Int @id\n  qty Int\n}\nfn ship(orderId: Int) {\n  batch(main, findMany(Item, { orderId: orderId }), (item) => {\n    let product = findOne(Product, { id: item.productId })\n    if (product == null) {\n      raise(\"no such product\")\n    }\n    if (product.stock < item.qty) {\n      raise(\"not enough stock\")\n    }\n    update(Product, { id: item.productId }, (p) => { stock: p.stock - item.qty })\n    insert(Log, { productId: item.productId, qty: item.qty })\n  })\n}\nfn shipEach(orderId: Int) {\n  each(findMany(Item, { orderId: orderId }), (item) => {\n    update(Product, { id: item.productId }, (p) => { stock: p.stock - item.qty })\n  })\n}\n";
        let schema = udb_schema::parse(source).unwrap();
        let ship = compile(&schema, &schema.routines[0]).unwrap().create;
        let rows = "\"public\".\"Item\" AS _t1 LEFT JOIN \"public\".\"Product\" AS _t2 ON (_t2.\"id\" = _t1.\"productId\")";
        let chosen = "(_t1.\"orderId\" = \"_v_orderId\")";
        let expected = [
            "  _udb_check integer;".to_string(),
            format!(
                "  SELECT CASE WHEN (_t2 IS NULL) THEN 1 WHEN (_t2.\"stock\" < _t1.\"qty\") THEN 2 END INTO _udb_check FROM {rows} WHERE {chosen} AND ((_t2 IS NULL) OR (_t2.\"stock\" < _t1.\"qty\")) ORDER BY _t1.\"orderId\", _t1.\"productId\" LIMIT 1;"
            ),
            "  IF _udb_check = 1 THEN RAISE EXCEPTION USING MESSAGE = 'no such product'; END IF;"
                .to_string(),
            "  IF _udb_check = 2 THEN RAISE EXCEPTION USING MESSAGE = 'not enough stock'; END IF;"
                .to_string(),
            format!(
                "  UPDATE \"public\".\"Product\" AS _t3 SET \"stock\" = (_t3.\"stock\" - _t1.\"qty\") FROM {rows} WHERE {chosen} AND (_t3.\"id\" = _t1.\"productId\");"
            ),
            format!(
                "  INSERT INTO \"public\".\"Log\" (\"productId\", \"qty\") SELECT _t1.\"productId\", _t1.\"qty\" FROM {rows} WHERE {chosen} ORDER BY _t1.\"orderId\", _t1.\"productId\";"
            ),
        ];
        for line in &expected {
            assert!(ship.lines().any(|l| l == line), "{line}\nnot in\n{ship}");
        }
        assert!(
            !ship.contains("LOOP") && !ship.contains("_v_item"),
            "{ship}"
        );
        let each = compile(&schema, &schema.routines[1]).unwrap().create;
        assert!(each.contains("LOOP"));
    }
}
