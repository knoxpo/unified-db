//! What a redis datasource holds beyond a row per key: unique values, indexes, relations and
//! routines, each with the one meaning the function library gives it. The checks here run
//! when the schema is read; `udb push` compiles the same model to that library.
//!
//! A query on a redis model is answered from its key, a unique value or an index, never by
//! walking every row: [`access`] says which, and refuses when there is none.
use crate::ir::{DefaultValue, Model, Schema, Type};
use crate::logic::{BinaryOp, Expr, QueryKind, Routine, RoutineKind, Stmt};

/// A type whose values order as bytes, so it can be a key, a unique value or an index field.
pub fn keyable(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Bool
            | Type::Int
            | Type::Text
            | Type::Varchar(_)
            | Type::Uuid
            | Type::Timestamp
            | Type::TimestampP(_)
            | Type::Date
            | Type::Time
            | Type::TimeP(_)
            | Type::Enum(_)
    )
}
const KEYABLE: &str = "Bool, Int, Text, Varchar, Uuid, Timestamp, Date, Time or an enum";

/// A type a routine on redis computes with.
fn computed(ty: &Type) -> bool {
    !matches!(ty, Type::Date | Type::Time | Type::TimeP(_)) && keyable(ty)
}

/// The field sets that hold one row each: `@unique`, `@@unique` and unique indexes.
pub fn uniques(m: &Model) -> Vec<Vec<String>> {
    let mut out = m.unique.clone();
    out.extend(
        m.indexes
            .iter()
            .filter(|x| x.unique && x.is_plain())
            .map(|x| x.fields.clone()),
    );
    out
}
/// The field lists of `@@index`.
pub fn indexes(m: &Model) -> Vec<Vec<String>> {
    (m.indexes.iter().filter(|x| !x.unique))
        .map(|x| x.fields.clone())
        .collect()
}

/// One part of a condition the key or an index can answer: `Model.field op value`, where
/// `value` uses no field of the model.
pub struct Cond<'a> {
    pub field: &'a str,
    pub op: BinaryOp,
    pub value: &'a Expr,
}

fn names_column(e: &Expr) -> bool {
    match e {
        Expr::Column { .. } => true,
        Expr::Not(inner) | Expr::Neg(inner) => names_column(inner),
        Expr::Binary { left, right, .. } => names_column(left) || names_column(right),
        Expr::Call { args, .. } => args.iter().any(names_column),
        _ => false,
    }
}

/// Splits a condition into the parts an index can answer and the rest, which is checked on
/// each row the index gave.
pub fn conds<'a>(filter: Option<&'a Expr>) -> (Vec<Cond<'a>>, Vec<&'a Expr>) {
    let (mut found, mut rest) = (Vec::new(), Vec::new());
    let mut todo: Vec<&Expr> = filter.into_iter().collect();
    while let Some(e) = todo.pop() {
        let Expr::Binary { op, left, right } = e else {
            rest.push(e);
            continue;
        };
        let flipped = match op {
            BinaryOp::And => {
                todo.push(right);
                todo.push(left);
                continue;
            }
            BinaryOp::Eq => BinaryOp::Eq,
            BinaryOp::Lt => BinaryOp::Gt,
            BinaryOp::Le => BinaryOp::Ge,
            BinaryOp::Gt => BinaryOp::Lt,
            BinaryOp::Ge => BinaryOp::Le,
            _ => {
                rest.push(e);
                continue;
            }
        };
        match (&**left, &**right) {
            (Expr::Column { field, .. }, value) if !names_column(value) => found.push(Cond {
                field,
                op: *op,
                value,
            }),
            (value, Expr::Column { field, .. }) if !names_column(value) => found.push(Cond {
                field,
                op: flipped,
                value,
            }),
            _ => rest.push(e),
        }
    }
    (found, rest)
}

/// Whether the key, a unique value or an index answers `conds` on `m`; the error names the
/// field and what would answer it.
pub fn access(m: &Model, source: &str, conds: &[Cond]) -> Result<(), String> {
    let eq = |f: &String| conds.iter().any(|c| c.field == f && c.op == BinaryOp::Eq);
    let any = |f: &String| conds.iter().any(|c| c.field == f);
    if m.primary_key.iter().all(eq) || uniques(m).iter().any(|u| u.iter().all(eq)) {
        return Ok(());
    }
    let walked = indexes(m);
    if walked.iter().any(|x| x.first().is_some_and(any)) || (conds.is_empty() && !walked.is_empty())
    {
        return Ok(());
    }
    let mut by: Vec<String> = m.primary_key.clone();
    by.extend(uniques(m).into_iter().flatten());
    by.extend(walked.iter().filter_map(|x| x.first().cloned()));
    by.dedup();
    let by: Vec<String> = by.iter().map(|f| format!("`{f}`")).collect();
    Err(match conds.first() {
        Some(c) => format!(
            "`{}.{}` has no index on datasource `{source}` (redis); add `@@index([{}])` or query by {}",
            m.name,
            c.field,
            c.field,
            by.join(", ")
        ),
        None => format!(
            "this reads `{}` by no key and no index on datasource `{source}` (redis); add an `@@index` or query by {}",
            m.name,
            by.join(", ")
        ),
    })
}

/// How the library finds the rows of a query: by the key, by a unique value, or along an
/// index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Path {
    Key,
    Unique(Vec<String>),
    /// The index's fields, how many of them from the first are fixed by an equality, and
    /// whether the next one is bounded by a range.
    Index {
        fields: Vec<String>,
        equal: usize,
        range: bool,
    },
}

/// The path the library takes for `conds` on `m`, chosen as its `scan` chooses: the key
/// when every field of it is fixed, else the first unique set that is, else the index with
/// the longest run of equalities from its first field. None when [`access`] refuses.
pub fn path(m: &Model, conds: &[Cond]) -> Option<Path> {
    let eq = |f: &String| conds.iter().any(|c| c.field == f && c.op == BinaryOp::Eq);
    if !m.primary_key.is_empty() && m.primary_key.iter().all(eq) {
        return Some(Path::Key);
    }
    if let Some(set) = uniques(m).into_iter().find(|u| u.iter().all(eq)) {
        return Some(Path::Unique(set));
    }
    let mut best: Option<(Vec<String>, usize)> = None;
    for fields in indexes(m) {
        let equal = fields.iter().take_while(|f| eq(f)).count();
        let first = (fields.first()).is_some_and(|f| conds.iter().any(|c| c.field == f));
        let longer = best.as_ref().is_none_or(|(_, run)| equal > *run);
        if (equal > 0 || first || conds.is_empty()) && longer {
            best = Some((fields, equal));
        }
    }
    best.map(|(fields, equal)| {
        let range = (fields.get(equal))
            .is_some_and(|next| (conds.iter()).any(|c| c.field == next && c.op != BinaryOp::Eq));
        Path::Index {
            fields,
            equal,
            range,
        }
    })
}

/// What a redis model uses that the library cannot hold exactly, after `model `Name`: `.
pub(crate) fn check_model(schema: &Schema, source: &str, m: &Model) -> Result<(), String> {
    let no = |what: &str| format!("{what} is not supported on datasource `{source}` (redis)");
    if !m.json_indexes.is_empty() {
        return Err(no("@@jsonIndex"));
    }
    if !m.vector_indexes.is_empty() {
        return Err(no("@@vectorIndex"));
    }
    if let Some((field, _)) = m.scalars().find(|(_, s)| s.db.is_some()) {
        return Err(no(&format!("`{field}`: @db")));
    }
    if !m.generated.is_empty() {
        return Err(no("@@generated"));
    }
    if let Some((field, _)) = m.scalars().find(|(_, s)| s.updated_at) {
        return Err(no(&format!("`{field}`: @updatedAt")));
    }
    if let Some(i) = m.indexes.iter().find(|i| !i.is_plain()) {
        return Err(no(&format!(
            "index `{}` (`type`, `ops`, `expressions` or `where`)",
            i.name
        )));
    }
    if m.edge.is_some() || !m.traversals.is_empty() {
        return Err(no("@edge"));
    }
    if m.paging.is_some() && indexes(m).is_empty() {
        return Err(format!(
            "@@paging pages the rows of an index, and `{}` has no `@@index`",
            m.name
        ));
    }
    if (m.scalars()).any(|(_, s)| s.default.as_ref().is_some_and(DefaultValue::is_database)) {
        return Err(no("@default with a function"));
    }
    let sets = [
        ("the key", vec![m.primary_key.clone()]),
        ("@unique", uniques(m)),
        ("@@index", indexes(m)),
    ];
    for (what, sets) in sets {
        for field in sets.iter().flatten() {
            let ok = m.scalar(field).is_some_and(|s| keyable(&s.ty));
            if !ok {
                return Err(format!(
                    "`{field}` is in {what}; on datasource `{source}` (redis) that takes {KEYABLE}"
                ));
            }
        }
    }
    for (name, r) in m.relations().filter(|(_, r)| r.owns_key()) {
        let Some(parent) = schema.model(&r.model) else {
            continue;
        };
        if r.references != parent.primary_key {
            return Err(format!(
                "relation `{name}` must reference the primary key of `{}` on datasource `{source}` (redis)",
                parent.name
            ));
        }
        if parent.ttl.is_some() {
            return Err(format!(
                "relation `{name}` is to `{}`, which has @@ttl: its rows vanish without their onDelete running",
                parent.name
            ));
        }
        let leads = |set: &Vec<String>| set.starts_with(&r.fields);
        if !(indexes(m).iter().any(leads) || uniques(m).contains(&r.fields)) {
            return Err(format!(
                "relation `{name}` needs `@@index([{}])` on datasource `{source}` (redis): the rows of one `{}` are found by it",
                r.fields.join(", "),
                parent.name
            ));
        }
    }
    Ok(())
}

/// Built-ins a redis routine may call: the ones whose meaning does not depend on the server.
pub const BUILTINS: [&str; 6] = ["now", "coalesce", "length", "abs", "concat", "epochSeconds"];

pub fn each_expr<'a>(e: &'a Expr, visit: &mut dyn FnMut(&'a Expr)) {
    visit(e);
    match e {
        Expr::Not(inner) | Expr::Neg(inner) => each_expr(inner, visit),
        Expr::Binary { left, right, .. } => {
            each_expr(left, visit);
            each_expr(right, visit);
        }
        Expr::Call { args, .. } => args.iter().for_each(|a| each_expr(a, visit)),
        Expr::Query { value, filter, .. } => {
            for inner in value.iter().chain(filter) {
                each_expr(inner, visit);
            }
        }
        _ => {}
    }
}

/// Every expression a statement holds itself, not those of the statements inside it.
pub fn exprs(s: &Stmt) -> Vec<&Expr> {
    match s {
        Stmt::Let { value, .. } | Stmt::Assign { value, .. } | Stmt::SetNew { value, .. } => {
            vec![value]
        }
        Stmt::LetRow { filter, .. }
        | Stmt::For { filter, .. }
        | Stmt::ReturnRows { filter, .. } => filter.iter().collect(),
        Stmt::If { cond, .. } => vec![cond],
        Stmt::Range { from, to, .. } => vec![from, to],
        Stmt::Return(value) => value.iter().collect(),
        Stmt::Insert { values, .. } | Stmt::Set { values, .. } => {
            values.iter().map(|(_, e)| e).collect()
        }
        Stmt::Update { values, filter, .. } => {
            values.iter().map(|(_, e)| e).chain([filter]).collect()
        }
        Stmt::Delete { filter, .. } => vec![filter],
        Stmt::Call { args, .. } => args.iter().collect(),
        Stmt::Batch { filter, .. } => filter.iter().collect(),
        Stmt::Raise(_) | Stmt::AfterCommit(_) => Vec::new(),
    }
}
pub fn blocks(s: &Stmt) -> Vec<&Vec<Stmt>> {
    match s {
        Stmt::If {
            then, otherwise, ..
        } => vec![then, otherwise],
        Stmt::For { body, .. } | Stmt::Range { body, .. } | Stmt::Batch { body, .. } => vec![body],
        Stmt::AfterCommit(body) => vec![body],
        _ => Vec::new(),
    }
}

/// Whether the routine writes, and whether it can raise, counting what it calls.
fn effects(r: &Routine, all: &[&Routine]) -> (bool, bool) {
    fn walk(body: &[Stmt], all: &[&Routine], depth: usize, out: &mut (bool, bool)) {
        for s in body {
            match s {
                Stmt::Insert { .. } | Stmt::Update { .. } | Stmt::Delete { .. } => out.0 = true,
                Stmt::Raise(_) => out.1 = true,
                Stmt::Call { name, .. } => called(name, all, depth, out),
                _ => {}
            }
            for e in exprs(s) {
                each_expr(e, &mut |e| {
                    if let Expr::Call {
                        name,
                        builtin: false,
                        ..
                    } = e
                    {
                        called(name, all, depth, out);
                    }
                });
            }
            for block in blocks(s) {
                walk(block, all, depth, out);
            }
        }
    }
    fn called(name: &str, all: &[&Routine], depth: usize, out: &mut (bool, bool)) {
        // A routine that calls itself, at any remove, adds nothing a first pass did not find.
        if depth < all.len()
            && let Some(r) = all.iter().find(|r| r.name == name)
        {
            walk(&r.body, all, depth + 1, out);
        }
    }
    let mut out = (false, false);
    walk(&r.body, all, 0, &mut out);
    out
}

/// What a routine over redis models does that one function call cannot do exactly, after
/// `routine `name`: `. `all` are the routines of the same datasource.
pub(crate) fn check_routine(
    schema: &Schema,
    source: &str,
    r: &Routine,
    all: &[&Routine],
) -> Result<(), String> {
    let no = |what: &str| format!("{what} is not supported on datasource `{source}` (redis)");
    let typed = |ty: &Type, what: &str| match computed(ty) {
        true => Ok(()),
        false => Err(format!(
            "{what} is {}; a routine on datasource `{source}` (redis) computes with Bool, Int, Text, Varchar, Uuid, Timestamp and enums",
            crate::print::type_name(ty)
        )),
    };
    match &r.kind {
        RoutineKind::Trigger { .. } => return Err(no("a trigger")),
        RoutineKind::Action { .. } => return Ok(()),
        RoutineKind::Function { returns } => typed(returns, "its result")?,
        RoutineKind::Procedure => {}
    }
    for p in &r.params {
        typed(&p.ty, &format!("parameter `{}`", p.name))?;
    }
    fn walk(
        schema: &Schema,
        source: &str,
        body: &[Stmt],
        all: &[&Routine],
        wrote: &mut bool,
    ) -> Result<(), String> {
        let no = |what: &str| format!("{what} is not supported on datasource `{source}` (redis)");
        let query = |model: &str, filter: Option<&Expr>| match schema.model(model) {
            Some(m) => access(m, source, &conds(filter).0),
            None => Ok(()),
        };
        let after = |what: &str| {
            format!(
                "{what} can fail after a write was made, and Redis does not undo a write; move the checks before the first write"
            )
        };
        for s in body {
            for e in exprs(s) {
                let mut found = Ok(());
                each_expr(e, &mut |e| {
                    let this = match e {
                        Expr::Float(_) => Err(no("a Float")),
                        Expr::Call {
                            name,
                            builtin: true,
                            ..
                        } if !BUILTINS.contains(&name.as_str()) => Err(no(&format!("`{name}`"))),
                        Expr::Query {
                            kind: QueryKind::Avg,
                            ..
                        } => Err(no("`avg`")),
                        Expr::Query { model, filter, .. } => query(model, filter.as_deref()),
                        Expr::Call {
                            name,
                            builtin: false,
                            ..
                        } => match all
                            .iter()
                            .find(|r| r.name == *name)
                            .map(|r| effects(r, all))
                        {
                            Some((_, true)) if *wrote => Err(after(&format!("`{name}`"))),
                            Some((true, _)) => {
                                *wrote = true;
                                Ok(())
                            }
                            _ => Ok(()),
                        },
                        _ => Ok(()),
                    };
                    if found.is_ok() {
                        found = this;
                    }
                });
                found?;
            }
            match s {
                Stmt::Let { ty, name, .. } if !computed(ty) => {
                    return Err(format!(
                        "`{name}` is {}; a routine on datasource `{source}` (redis) computes with Bool, Int, Text, Varchar, Uuid, Timestamp and enums",
                        crate::print::type_name(ty)
                    ));
                }
                Stmt::LetRow { model, filter, .. } | Stmt::For { model, filter, .. } => {
                    query(model, filter.as_ref())?
                }
                Stmt::Update { model, filter, .. } | Stmt::Delete { model, filter } => {
                    query(model, Some(filter))?;
                    *wrote = true;
                }
                Stmt::Insert { .. } => *wrote = true,
                Stmt::Raise(_) if *wrote => return Err(after("this `raise`")),
                Stmt::Call { name, .. } => {
                    if let Some(called) = all.iter().find(|r| r.name == *name) {
                        let (writes, raises) = effects(called, all);
                        if raises && *wrote {
                            return Err(after(&format!("`{name}`")));
                        }
                        *wrote |= writes;
                    }
                }
                Stmt::SetNew { .. }
                | Stmt::Set { .. }
                | Stmt::AfterCommit(_)
                | Stmt::Batch { .. }
                | Stmt::ReturnRows { .. } => return Err(no("this statement")),
                _ => {}
            }
            let looped = matches!(s, Stmt::For { .. } | Stmt::Range { .. });
            for block in blocks(s) {
                let mut inner = *wrote;
                walk(schema, source, block, all, &mut inner)?;
                // A second run of a loop's body comes after what the first one wrote.
                if looped && inner {
                    walk(schema, source, block, all, &mut inner)?;
                }
                *wrote |= inner;
            }
        }
        Ok(())
    }
    // A loop with `chunk` handles some rows a call and hands back where it stopped, so it is
    // all its procedure does: anything beside it would run again with every chunk.
    if crate::logic::has_chunk(&r.body) {
        let alone = matches!(r.kind, RoutineKind::Procedure) && crate::logic::chunked(r).is_some();
        let returns = |body: &[Stmt]| -> bool {
            fn any(body: &[Stmt]) -> bool {
                (body.iter())
                    .any(|s| matches!(s, Stmt::Return(_)) || blocks(s).into_iter().any(|b| any(b)))
            }
            any(body)
        };
        if !alone {
            return Err("a loop with `chunk` is the whole body of a procedure: each call handles one chunk and the client repeats it, so a statement beside it would run with every chunk".into());
        }
        if returns(&r.body) {
            return Err(
                "a loop with `chunk` takes no `return`: the call hands back where the loop stopped"
                    .into(),
            );
        }
    }
    walk(schema, source, &r.body, all, &mut false)
}
