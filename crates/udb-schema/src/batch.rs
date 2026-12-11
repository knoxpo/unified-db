//! `batch(datasource, rows, (row) => { … })`: what its body lowers to, and the proof that
//! running it as set-based statements gives what running it row by row gives.
//!
//! Row by row, run `k` sees what runs before it wrote. Set-based, every statement sees the
//! rows as they were before it. The two agree when no run reads or rewrites what another
//! run wrote, and that is what [`plan`] proves from the schema's keys, or refuses with the
//! reason. The rules are conservative: a body that is independent in fact but not by these
//! rules is refused, never run wrongly.
//!
//! The shape accepted: reads first (`let x = findOne(Model, key)`, a join), then checks
//! (`if (condition) { raise("…") }`), then writes (`insert`, `update`, `delete`), one per
//! model.
use crate::{
    ir::*,
    logic::{BinaryOp, Expr, Routine, RoutineKind, Stmt},
    model::ReferentialAction,
};
use std::collections::BTreeSet;

/// A step of the proof, or the reason it fails.
type Proved<T> = std::result::Result<T, String>;

/// A `let` row: its name, its model and the key that finds it.
pub type Join<'a> = (&'a str, &'a str, &'a Expr);

/// A `batch` body as set-based statements, in the order they run.
pub struct Plan<'a> {
    /// `let name = findOne(Model, key)`: at most one row per source row, a left join.
    pub joins: Vec<Join<'a>>,
    /// `if (condition) { raise(message) }`, in order.
    pub checks: Vec<(&'a Expr, &'a str)>,
    /// `insert`, `update` and `delete`, in order.
    pub writes: Vec<&'a Stmt>,
}

/// What an expression refers to.
#[derive(Default)]
struct Uses<'a> {
    /// Rows whose fields it reads: the loop's row, a `let` row, `new`, an outer row.
    rows: BTreeSet<&'a str>,
    /// Fields of the loop's row.
    fields: BTreeSet<&'a str>,
    /// Models whose columns it names.
    columns: BTreeSet<&'a str>,
    /// Models it queries.
    queries: BTreeSet<&'a str>,
    /// A declared function it calls.
    call: Option<&'a str>,
}

fn uses<'a>(expr: &'a Expr, row: &str, out: &mut Uses<'a>) {
    match expr {
        Expr::Field { row: of, field } => {
            out.rows.insert(of);
            if of == row {
                out.fields.insert(field);
            }
        }
        // A row as a whole, as in `product == null`.
        Expr::Var(name) => {
            out.rows.insert(name);
        }
        Expr::Column { model, .. } => {
            out.columns.insert(model);
        }
        Expr::Not(inner) | Expr::Neg(inner) => uses(inner, row, out),
        Expr::Binary { left, right, .. } => {
            uses(left, row, out);
            uses(right, row, out);
        }
        Expr::Call {
            name,
            args,
            builtin,
        } => {
            if !builtin {
                out.call = Some(name);
            }
            args.iter().for_each(|a| uses(a, row, out));
        }
        Expr::Query {
            model,
            value,
            filter,
            ..
        } => {
            out.queries.insert(model);
            // Its own columns are its own; what it reads from outside still counts.
            let mut inner = Uses::default();
            [value, filter]
                .into_iter()
                .flatten()
                .for_each(|e| uses(e, row, &mut inner));
            out.rows.extend(inner.rows);
            out.fields.extend(inner.fields);
            out.queries.extend(inner.queries);
            out.call = out.call.or(inner.call);
        }
        _ => {}
    }
}

fn conjuncts(expr: &Expr) -> Vec<&Expr> {
    match expr {
        Expr::Binary {
            op: BinaryOp::And,
            left,
            right,
        } => [conjuncts(left), conjuncts(right)].concat(),
        other => vec![other],
    }
}

/// `Model.field == value` with no column of any model in the value: the field and value.
fn equality<'a>(expr: &'a Expr, model: &str) -> Option<(&'a str, &'a Expr)> {
    let Expr::Binary {
        op: BinaryOp::Eq,
        left,
        right,
    } = expr
    else {
        return None;
    };
    let side = |column: &'a Expr, value: &'a Expr| match column {
        Expr::Column { model: of, field } if of == model => {
            let mut found = Uses::default();
            uses(value, "", &mut found);
            (found.columns.is_empty() && *value != Expr::Null).then_some((field.as_str(), value))
        }
        _ => None,
    };
    side(left, right).or_else(|| side(right, left))
}

/// Whether `fields` hold a key of `model`: its primary key or a unique index.
fn covers(model: &Model, fields: &BTreeSet<&str>) -> bool {
    let held =
        |key: &Vec<String>| !key.is_empty() && key.iter().all(|k| fields.contains(k.as_str()));
    held(&model.primary_key) || model.unique.iter().any(held)
}

fn list(fields: &BTreeSet<&str>) -> String {
    let names: Vec<&str> = fields.iter().copied().collect();
    match names.is_empty() {
        true => "no field of the row".into(),
        false => names.join(", "),
    }
}

/// What a body statement is called in a message.
fn named(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::Let { .. } => "a `let` of a value",
        Stmt::LetRow { .. } => "`findOne`",
        Stmt::Assign { .. } => "an assignment, which carries a value from one row to the next",
        Stmt::SetNew { .. } => "`new.field = …`",
        Stmt::If { .. } => "an `if` that does more than `raise`",
        Stmt::For { .. } | Stmt::Range { .. } => "a loop inside it",
        Stmt::Return(_) | Stmt::ReturnRows { .. } => "`return`",
        Stmt::Set { .. } | Stmt::AfterCommit(_) => "a redis write",
        Stmt::Raise(_) => "a `raise` outside an `if`",
        Stmt::Insert { .. } => "`insert`",
        Stmt::Update { .. } => "`update`",
        Stmt::Delete { .. } => "`delete`",
        Stmt::Call { .. } => "a procedure call, which may read what another row wrote",
        Stmt::Batch { .. } => "a `batch`",
    }
}

/// The proof's state: the loop, and what the body has read and written so far.
struct Proof<'s, 'a> {
    schema: &'s Schema,
    row: &'s str,
    source: &'s Model,
    /// Fields of the source its condition pins to one value.
    pinned: BTreeSet<&'s str>,
    plan: Plan<'a>,
    written: Vec<&'a str>,
}

impl<'s, 'a> Proof<'s, 'a> {
    fn model(&self, name: &str) -> Proved<&'s Model> {
        (self.schema.model(name)).ok_or_else(|| format!("unknown model {name}"))
    }
    /// A value: the row, what is fixed outside the loop and, with `lets`, the `let` rows.
    fn plain(&self, expr: &'a Expr, what: &str, lets: bool) -> Proved<Uses<'a>> {
        let mut found = Uses::default();
        uses(expr, self.row, &mut found);
        if let Some(name) = found.call {
            return Err(format!(
                "{what} calls `{name}`, which may read what another row wrote"
            ));
        }
        if let Some(queried) = found.queries.iter().next() {
            return Err(format!(
                "{what} queries `{queried}`, which is read again for every row"
            ));
        }
        let joined = |name: &&&str| self.plan.joins.iter().any(|(j, ..)| *j == **name);
        if !lets && let Some(name) = found.rows.iter().find(joined) {
            return Err(format!(
                "{what} uses `{name}`; a key is built from the row `{}` and from values fixed outside the loop",
                self.row
            ));
        }
        Ok(found)
    }
    /// The key a statement finds its row of `target` by: equalities that hold a key. Gives
    /// the key's fields and the fields of the loop's row its values use.
    fn key(
        &self,
        target: &Model,
        filter: Option<&'a Expr>,
        what: &str,
    ) -> Proved<(BTreeSet<&'a str>, BTreeSet<&'a str>)> {
        let parts = filter.map(conjuncts).unwrap_or_default();
        let pairs: Option<Vec<(&str, &Expr)>> =
            parts.iter().map(|c| equality(c, &target.name)).collect();
        let pairs = pairs.filter(|p| !p.is_empty()).ok_or_else(|| {
            format!(
                "{what} must name its `{}` row by equality on a key, as in `{{ id: {}.field }}`",
                target.name, self.row
            )
        })?;
        let (mut fields, mut of_row) = (BTreeSet::new(), BTreeSet::new());
        for (field, value) in pairs {
            fields.insert(field);
            of_row.extend(self.plain(value, what, false)?.fields);
        }
        if !covers(target, &fields) {
            return Err(format!(
                "{what} may match several `{0}` rows: ({1}) is not the key or a unique index of `{0}`",
                target.name,
                list(&fields)
            ));
        }
        Ok((fields, of_row))
    }
    /// A `let` row is read again by every statement, so one over a model written earlier
    /// would be read after that write.
    fn fresh(&self, found: &Uses, own: &str, what: &str) -> Proved<()> {
        for (name, of, _) in &self.plan.joins {
            if found.rows.contains(name) && *of != own && self.written.contains(of) {
                return Err(format!(
                    "{what} uses `{name}`, a row of `{of}`, after the `batch` wrote `{of}`; write `{of}` last or read what is needed from `{}`",
                    self.row
                ));
            }
        }
        Ok(())
    }
    fn target(&self, name: &str, what: &str) -> Proved<&'s Model> {
        if name == self.source.name {
            return Err(format!(
                "{what} writes `{name}`, the model the `batch` loops over"
            ));
        }
        if self.written.contains(&name) {
            return Err(format!(
                "`{name}` is written twice; a `batch` writes a model once"
            ));
        }
        self.model(name)
    }
    /// A delete, or an update of a referenced field, reaches the rows that refer to `target`
    /// through their foreign keys. Those rows must not be ones the batch reads.
    fn referenced(
        &self,
        target: &Model,
        values: Option<&[(String, Expr)]>,
        what: &str,
    ) -> Proved<()> {
        let read = |name: &str| {
            name == self.source.name || self.plan.joins.iter().any(|(_, of, _)| *of == name)
        };
        let others = (self.schema.models.iter()).filter(|m| m.name != target.name && read(&m.name));
        for other in others {
            for (_, relation) in other.relations() {
                if relation.model != target.name || !relation.owns_key() {
                    continue;
                }
                let reached = match values {
                    None => relation.on_delete != ReferentialAction::Restrict,
                    Some(values) => values.iter().any(|(f, _)| relation.references.contains(f)),
                };
                if reached {
                    return Err(format!(
                        "{what} reaches rows of `{0}` through their foreign key, and the `batch` reads `{0}`",
                        other.name
                    ));
                }
            }
        }
        Ok(())
    }
    fn statement(&mut self, stmt: &'a Stmt) -> Proved<()> {
        const ORDER: &str = "in a `batch`, reads and checks come before the writes";
        match stmt {
            Stmt::LetRow {
                name,
                model: of,
                filter,
            } => {
                let what = format!("`let {name}`");
                if !self.plan.writes.is_empty() {
                    return Err(format!("{what} comes after a write; {ORDER}"));
                }
                self.key(self.model(of)?, filter.as_ref(), &what)?;
                let filter = filter.as_ref().expect("a key was found in it");
                self.plan.joins.push((name, of, filter));
            }
            Stmt::If {
                cond,
                then,
                otherwise,
            } if otherwise.is_empty() && matches!(then.as_slice(), [Stmt::Raise(_)]) => {
                let [Stmt::Raise(message)] = then.as_slice() else {
                    unreachable!("the guard saw one `raise`");
                };
                if !self.plan.writes.is_empty() {
                    return Err(format!("a check comes after a write; {ORDER}"));
                }
                let found = self.plain(cond, "a check", true)?;
                if let Some(of) = found.columns.iter().next() {
                    return Err(format!("a check names `{of}` outside a query"));
                }
                self.plan.checks.push((cond, message));
            }
            Stmt::Update {
                model: of,
                values,
                filter,
            } => {
                let what = format!("`update({of}, …)`");
                let to = self.target(of, &what)?;
                let (fields, of_row) = self.key(to, Some(filter), &what)?;
                // Two source rows must not find the same row to update.
                let mut distinct: BTreeSet<&str> = of_row.clone();
                distinct.extend(&self.pinned);
                if !covers(self.source, &distinct) {
                    let wanted: Vec<&str> = distinct.iter().copied().collect();
                    return Err(format!(
                        "two rows of `{0}` may name the same `{of}`: ({1}) is not unique among the rows looped over. Add `@@unique([{2}])` to `{0}` if it is",
                        self.source.name,
                        list(&of_row),
                        wanted.join(", ")
                    ));
                }
                for (field, value) in values {
                    if fields.contains(field.as_str()) {
                        return Err(format!(
                            "{what} changes `{field}`, which is how it finds its row"
                        ));
                    }
                    let found = self.plain(value, &what, true)?;
                    if let Some(other) = found.columns.iter().find(|m| **m != of.as_str()) {
                        return Err(format!("{what} names `{other}` outside a query"));
                    }
                    self.fresh(&found, of, &what)?;
                }
                self.referenced(to, Some(values), &what)?;
                self.written.push(of);
                self.plan.writes.push(stmt);
            }
            Stmt::Delete { model: of, filter } => {
                let what = format!("`delete({of}, …)`");
                let to = self.target(of, &what)?;
                self.key(to, Some(filter), &what)?;
                self.referenced(to, None, &what)?;
                self.written.push(of);
                self.plan.writes.push(stmt);
            }
            Stmt::Insert { model: of, values } => {
                let what = format!("`insert({of}, …)`");
                self.target(of, &what)?;
                if self.plan.joins.iter().any(|(_, read, _)| read == of) {
                    return Err(format!(
                        "{what} adds rows of `{of}`, which the `batch` also reads with `findOne`"
                    ));
                }
                if values.is_empty() {
                    return Err(format!("{what} takes nothing from the row"));
                }
                for (_, value) in values {
                    let found = self.plain(value, &what, true)?;
                    if let Some(other) = found.columns.iter().next() {
                        return Err(format!("{what} names `{other}` outside a query"));
                    }
                    self.fresh(&found, of, &what)?;
                }
                self.written.push(of);
                self.plan.writes.push(stmt);
            }
            other => return Err(format!("it holds {}", named(other))),
        }
        Ok(())
    }
}

/// The set-based form of a `batch` over the rows of `source` that match `filter`, each named
/// `row` in `body`; or why its runs cannot be shown to be independent.
pub fn plan<'a>(
    schema: &Schema,
    row: &str,
    source: &str,
    filter: Option<&Expr>,
    body: &'a [Stmt],
) -> Proved<Plan<'a>> {
    let from = (schema.model(source)).ok_or_else(|| format!("unknown model {source}"))?;
    let unbound = |value: &Expr| {
        let mut found = Uses::default();
        uses(value, row, &mut found);
        !found.rows.contains(row)
    };
    let pinned = (filter.map(conjuncts).unwrap_or_default().into_iter())
        .filter_map(|c| equality(c, source))
        .filter(|(_, value)| unbound(value))
        .map(|(field, _)| field)
        .collect();
    let mut proof = Proof {
        schema,
        row,
        source: from,
        pinned,
        plan: Plan {
            joins: Vec::new(),
            checks: Vec::new(),
            writes: Vec::new(),
        },
        written: Vec::new(),
    };
    for stmt in body {
        proof.statement(stmt)?;
    }
    // Every statement reads the rows looped over again, so nothing it writes may decide them.
    if let Some(filter) = filter {
        let mut found = Uses::default();
        uses(filter, row, &mut found);
        if let Some(name) = found.call.filter(|_| !proof.written.is_empty()) {
            return Err(format!(
                "the rows looped over are chosen by `{name}`, which may read what the `batch` writes"
            ));
        }
        if let Some(queried) = found.queries.iter().find(|q| proof.written.contains(q)) {
            return Err(format!(
                "the rows looped over are chosen by a query of `{queried}`, which the `batch` writes"
            ));
        }
    }
    Ok(proof.plan)
}

/// Every `batch` in `body`: the model looped over and its body.
fn batches<'a>(body: &'a [Stmt], out: &mut Vec<(&'a str, &'a [Stmt])>) {
    for stmt in body {
        match stmt {
            Stmt::Batch { model, body, .. } => out.push((model, body)),
            Stmt::If {
                then, otherwise, ..
            } => {
                batches(then, out);
                batches(otherwise, out);
            }
            Stmt::For { body, .. } | Stmt::Range { body, .. } => batches(body, out),
            _ => {}
        }
    }
}

/// The models a body writes itself.
fn writes<'a>(body: &'a [Stmt], out: &mut BTreeSet<&'a str>) {
    for stmt in body {
        match stmt {
            Stmt::Insert { model, .. }
            | Stmt::Update { model, .. }
            | Stmt::Delete { model, .. } => {
                out.insert(model);
            }
            Stmt::If {
                then, otherwise, ..
            } => {
                writes(then, out);
                writes(otherwise, out);
            }
            Stmt::For { body, .. } | Stmt::Range { body, .. } | Stmt::Batch { body, .. } => {
                writes(body, out)
            }
            _ => {}
        }
    }
}

/// The models written when `models` are written: by their triggers, by the routines those
/// call, and by the triggers of what those write, to the end.
fn reached<'a>(schema: &'a Schema, models: &BTreeSet<&'a str>) -> BTreeSet<&'a str> {
    let (mut out, mut done): (BTreeSet<&str>, BTreeSet<&str>) = Default::default();
    let mut seen: BTreeSet<&str> = models.clone();
    let mut models: Vec<&str> = models.iter().copied().collect();
    let mut pending: Vec<&'a Routine> = Vec::new();
    loop {
        for model in models.drain(..) {
            pending.extend(schema.routines.iter().filter(
                |r| matches!(&r.kind, RoutineKind::Trigger { model: on, .. } if on == model),
            ));
        }
        let Some(routine) = pending.pop() else {
            return out;
        };
        if !done.insert(&routine.name) {
            continue;
        }
        let mut written = BTreeSet::new();
        writes(&routine.body, &mut written);
        for model in written {
            out.insert(model);
            if seen.insert(model) {
                models.push(model);
            }
        }
        let called = crate::logic::calls(routine);
        pending.extend(schema.routines.iter().filter(|r| called.contains(&r.name)));
    }
}

/// With every routine of the schema known: no trigger fired by a `batch`'s writes may
/// write what the batch reads or writes, or its runs are not independent after all. Gives
/// the routine and the reason.
pub(crate) fn triggers(schema: &Schema) -> std::result::Result<(), (String, String)> {
    for routine in &schema.routines {
        let mut found = Vec::new();
        batches(&routine.body, &mut found);
        for (source, body) in found {
            let mut written = BTreeSet::new();
            writes(body, &mut written);
            let mut held: BTreeSet<&str> = written.clone();
            held.insert(source);
            for stmt in body {
                if let Stmt::LetRow { model, .. } = stmt {
                    held.insert(model);
                }
            }
            let reached = reached(schema, &written);
            if let Some(model) = reached.iter().find(|m| held.contains(*m)) {
                return Err((
                    routine.name.clone(),
                    format!(
                        "the `batch` in `{}` cannot run as set-based statements: a trigger its writes fire writes `{model}`, which the `batch` reads or writes; use `each` to run it row by row",
                        routine.name
                    ),
                ));
            }
        }
    }
    Ok(())
}
