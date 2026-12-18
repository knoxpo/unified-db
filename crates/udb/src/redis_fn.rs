//! The function library of a redis datasource: one Lua library, `udb_<datasource>`, that
//! `udb push` loads with `FUNCTION LOAD REPLACE`. Rust lays out each model (key, fields,
//! unique values, indexes, relations) and compiles each routine; `redis_fn.lua` is what
//! they run on; a client holds no storage logic and calls `FCALL`.
//!
//! Functions are the server's, not a database's: two schemas with a datasource of one name
//! on one server share, and overwrite, one library.
use crate::Result;
use std::fmt::Write as _;
use udb_schema::logic::{BinaryOp, Expr, QueryKind, Routine, RoutineKind, Stmt};
use udb_schema::redis::{conds, indexes, uniques};
use udb_schema::{DefaultValue, Model, ReferentialAction, Schema, Type, Value};

const RUNTIME: &str = include_str!("redis_fn.lua");

/// The library's name, and the start of every function's: `udb_cache_get`.
pub fn name(datasource: &str) -> String {
    format!("udb_{datasource}")
}

/// A Lua string literal.
fn text(s: &str) -> String {
    let mut out = String::from("\"");
    for b in s.bytes() {
        match b {
            b'"' | b'\\' => {
                out.push('\\');
                out.push(b as char);
            }
            b' '..=b'~' => out.push(b as char),
            other => {
                let _ = write!(out, "\\{other:03}");
            }
        }
    }
    out + "\""
}
fn list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|s| text(s)).collect();
    format!("{{{}}}", quoted.join(", "))
}

/// The tag a stored value of this type carries, and whether it is a list.
fn tag(ty: &Type) -> (&'static str, bool) {
    match ty {
        Type::Array(inner) => (tag(inner).0, true),
        Type::Bool => ("Bool", false),
        Type::Int => ("Int", false),
        Type::Float => ("Float", false),
        Type::Decimal { .. } => ("Decimal", false),
        Type::Text | Type::Varchar(_) | Type::Enum(_) => ("Text", false),
        Type::Bytes => ("Bytes", false),
        Type::Uuid => ("Uuid", false),
        Type::Timestamp | Type::TimestampP(_) => ("Timestamp", false),
        Type::Date => ("Date", false),
        Type::Time | Type::TimeP(_) => ("Time", false),
        Type::Interval => ("Interval", false),
        Type::Json | Type::Composite(_) => ("Json", false),
        Type::File | Type::Vector(_) => ("Unsupported", false),
    }
}

/// A literal default as the stored value of a field of type `ty`.
fn literal(ty: &Type, value: &Value, what: &str) -> Result<String> {
    let json = |v: serde_json::Value| v.to_string();
    Ok(match (tag(ty), value) {
        ((_, true), _) => return Err(format!("{what}: a list has no default on redis")),
        (("Bool", _), Value::Bool(v)) => format!("{{\"Bool\":{v}}}"),
        ((t @ ("Int" | "Timestamp" | "Date" | "Time"), _), Value::Int(v)) => {
            format!("{{\"{t}\":{v}}}")
        }
        (("Float", _), Value::Float(v)) => format!("{{\"Float\":{}}}", json((*v).into())),
        (("Float", _), Value::Int(v)) => format!("{{\"Float\":{v}}}"),
        (("Decimal", _), Value::Decimal { coefficient, scale }) => {
            format!("{{\"Decimal\":{{\"coefficient\":{coefficient},\"scale\":{scale}}}}}")
        }
        (("Text", _), Value::Text(v)) => format!("{{\"Text\":{}}}", json(v.as_str().into())),
        (("Json", _), Value::Json(v)) => format!("{{\"Json\":{v}}}"),
        _ => return Err(format!("{what}: this default cannot be stored on redis")),
    })
}

/// One model as the table the library reads.
fn model(schema: &Schema, m: &Model) -> Result<String> {
    let mut fields = Vec::new();
    for (name, s) in m.scalars() {
        let (t, array) = tag(&s.ty);
        let mut f = format!("t = {}", text(t));
        if s.nullable {
            f += ", n = true";
        }
        if array {
            f += ", a = true";
        }
        let mut base = &s.ty;
        while let Type::Array(inner) = base {
            base = inner;
        }
        if let Type::Enum(named) = base {
            let values = (schema.enums.iter().find(|e| e.name == *named))
                .map(|e| e.values.clone())
                .unwrap_or_default();
            let set: Vec<String> = values
                .iter()
                .map(|v| format!("[{}] = true", text(v)))
                .collect();
            let _ = write!(f, ", e = {{{}}}", set.join(", "));
        }
        let what = format!("{}.{name}", m.name);
        match &s.default {
            Some(DefaultValue::Now) => f += ", d = \"now\"",
            Some(DefaultValue::Uuid) => f += ", d = \"uuid\"",
            Some(DefaultValue::Literal(Value::Null)) | None => {}
            Some(DefaultValue::Literal(v)) => {
                let _ = write!(f, ", d = {}", text(&literal(&s.ty, v, &what)?));
            }
            Some(DefaultValue::Call(_) | DefaultValue::Sql(_) | DefaultValue::Sequence { .. }) => {
                return Err(format!(
                    "{what}: a function, SQL or sequence default is not supported on redis"
                ));
            }
        }
        fields.push(format!("[{}] = {{{f}}}", text(name)));
    }
    let order: Vec<String> = m.scalars().map(|(name, _)| name.to_string()).collect();
    let sets = |kind: &str, sets: Vec<Vec<String>>| -> String {
        let items: Vec<String> = (sets.iter())
            .map(|set| {
                let at = format!("{}@{kind}:{}", m.table, set.join(","));
                format!("{{at = {}, f = {}}}", text(&at), list(set))
            })
            .collect();
        format!("{{{}}}", items.join(", "))
    };
    let refs: Vec<String> = (m.relations().filter(|(_, r)| r.owns_key()))
        .map(|(_, r)| format!("{{m = {}, f = {}}}", text(&r.model), list(&r.fields)))
        .collect();
    // The rows that point at this model, each with what its relation does on a delete.
    let mut kids = Vec::new();
    for child in &schema.models {
        for (_, r) in child.relations().filter(|(_, r)| r.owns_key()) {
            if r.model == m.name {
                let on = match r.on_delete {
                    ReferentialAction::Restrict => "Restrict",
                    ReferentialAction::Cascade => "Cascade",
                    ReferentialAction::SetNull => "SetNull",
                    // Redis checks a delete as one step: no end of statement to defer to.
                    ReferentialAction::NoAction => "Restrict",
                };
                kids.push(format!(
                    "{{m = {}, f = {}, on = \"{on}\"}}",
                    text(&child.name),
                    list(&r.fields)
                ));
            }
        }
    }
    let ttl = m.ttl.map_or(String::new(), |ttl| format!(", ttl = {ttl}"));
    let page = m.paging.map_or(String::new(), |p| {
        let max = match p.offset {
            true => format!(", max = {}", p.max),
            false => String::new(),
        };
        format!(", page = {{cursor = {}{max}}}", p.cursor)
    });
    Ok(format!(
        "  [{name}] = {{name = {name}, p = {}, key = {}, order = {}{ttl}{page},\n    f = {{{}}},\n    u = {}, x = {}, refs = {{{}}}, kids = {{{}}}}},\n",
        text(&m.table),
        list(&m.primary_key),
        list(&order),
        fields.join(", "),
        sets("unique", uniques(m)),
        sets("index", indexes(m)),
        refs.join(", "),
        kids.join(", "),
        name = text(&m.name),
    ))
}

/// A routine's body as Lua over the runtime's helpers. `depth` numbers the row a query's
/// conditions are about, so a query inside a query names its own.
struct Compiler<'a> {
    schema: &'a Schema,
}
impl Compiler<'_> {
    fn field_tag(&self, model: &str, field: &str) -> Result<&'static str> {
        (self.schema.model(model))
            .and_then(|m| m.scalar(field))
            .map(|s| tag(&s.ty).0)
            .ok_or_else(|| format!("`{model}.{field}` is not a column"))
    }

    fn expr(&self, e: &Expr, depth: usize) -> Result<String> {
        let op = |op: &BinaryOp| match op {
            BinaryOp::Eq => "==",
            BinaryOp::Ne => "!=",
            BinaryOp::Lt => "<",
            BinaryOp::Le => "<=",
            BinaryOp::Gt => ">",
            BinaryOp::Ge => ">=",
            BinaryOp::Add => "+",
            BinaryOp::Sub => "-",
            BinaryOp::Mul => "*",
            BinaryOp::Div => "/",
            BinaryOp::Rem => "%",
            BinaryOp::And | BinaryOp::Or => "",
        };
        Ok(match e {
            Expr::Null => "nil".into(),
            Expr::Bool(v) => v.to_string(),
            Expr::Int(v) => v.to_string(),
            Expr::Float(_) => return Err("a Float is not supported in a redis routine".into()),
            Expr::Text(v) => text(v),
            Expr::Var(name) => format!("v_{name}"),
            Expr::Field { row, field } => format!("fld(v_{row}, {})", text(field)),
            Expr::Column { field, .. } => format!("fld(r{depth}, {})", text(field)),
            Expr::Not(inner) => format!("l_not({})", self.expr(inner, depth)?),
            Expr::Neg(inner) => format!("num(\"-\", 0, {})", self.expr(inner, depth)?),
            Expr::Binary {
                op: kind,
                left,
                right,
            } => {
                let (l, r) = (self.expr(left, depth)?, self.expr(right, depth)?);
                let null = **left == Expr::Null || **right == Expr::Null;
                match kind {
                    BinaryOp::And => format!("l_and({l}, {r})"),
                    BinaryOp::Or => format!("l_or({l}, {r})"),
                    BinaryOp::Eq | BinaryOp::Ne if null => {
                        let other = if **left == Expr::Null { r } else { l };
                        format!("isnull({other}, {})", *kind == BinaryOp::Eq)
                    }
                    BinaryOp::Eq
                    | BinaryOp::Ne
                    | BinaryOp::Lt
                    | BinaryOp::Le
                    | BinaryOp::Gt
                    | BinaryOp::Ge => format!("cmp(\"{}\", {l}, {r})", op(kind)),
                    _ => format!("num(\"{}\", {l}, {r})", op(kind)),
                }
            }
            Expr::Call {
                name,
                args,
                builtin,
            } => {
                let args: Vec<String> =
                    (args.iter().map(|a| self.expr(a, depth))).collect::<Result<_>>()?;
                let called = match (builtin, name.as_str()) {
                    (false, _) => format!("F[{}]", text(name)),
                    (true, "now") => "micros".into(),
                    (true, "epochSeconds") => "seconds".into(),
                    (true, "coalesce" | "length" | "abs" | "concat") => name.clone(),
                    (true, other) => {
                        return Err(format!("`{other}` is not supported in a redis routine"));
                    }
                };
                format!("{called}({})", args.join(", "))
            }
            Expr::Query {
                kind,
                model,
                value,
                filter,
            } => {
                let inner = depth + 1;
                let rows = |take: &str| self.scan(model, filter.as_deref(), inner, take);
                let value = match value {
                    Some(value) => self.expr(value, inner)?,
                    None => "nil".into(),
                };
                let agg = |kind: &str| -> Result<String> {
                    Ok(format!(
                        "agg(\"{kind}\", {}, function(r{inner}) return {value} end)",
                        rows("")?
                    ))
                };
                match kind {
                    QueryKind::Count => format!("#{}", rows("")?),
                    QueryKind::Exists => format!("(#{} > 0)", rows("take = 1, ")?),
                    QueryKind::Sum => agg("sum")?,
                    QueryKind::Min => agg("min")?,
                    QueryKind::Max => agg("max")?,
                    QueryKind::Avg => {
                        return Err("`avg` is not supported in a redis routine".into());
                    }
                }
            }
        })
    }

    /// `scan(…)` for the rows of `model` that pass `filter`: what an index can answer as
    /// conditions, the rest as a function of the row `r<depth>`.
    fn scan(&self, model: &str, filter: Option<&Expr>, depth: usize, take: &str) -> Result<String> {
        let (found, rest) = conds(filter);
        let mut parts = Vec::new();
        for c in &found {
            let op = match c.op {
                BinaryOp::Eq => "==",
                BinaryOp::Lt => "<",
                BinaryOp::Le => "<=",
                BinaryOp::Gt => ">",
                _ => ">=",
            };
            parts.push(format!(
                "{{{}, \"{op}\", encv(\"{}\", {}) or NULL}}",
                text(c.field),
                self.field_tag(model, c.field)?,
                self.expr(c.value, depth)?
            ));
        }
        let mut residual = Vec::new();
        for e in rest {
            residual.push(format!("truthy({})", self.expr(e, depth)?));
        }
        let filter = match residual.is_empty() {
            true => String::new(),
            false => format!(
                "filter = function(r{depth}) return {} end",
                residual.join(" and ")
            ),
        };
        Ok(format!(
            "scan(M[{}], {{{}}}, {{{take}{filter}}})",
            text(model),
            parts.join(", ")
        ))
    }

    /// `{["field"] = encv(…), …}`: a row or a patch from a statement's values.
    fn values(
        &self,
        model: &str,
        values: &[(String, Expr)],
        depth: usize,
        null: &str,
    ) -> Result<String> {
        let mut out = Vec::new();
        for (field, value) in values {
            out.push(format!(
                "[{}] = encv(\"{}\", {}){null}",
                text(field),
                self.field_tag(model, field)?,
                self.expr(value, depth)?
            ));
        }
        Ok(format!("{{{}}}", out.join(", ")))
    }

    fn block(&self, body: &[Stmt], depth: usize, out: &mut String) -> Result<()> {
        for s in body {
            match s {
                Stmt::Let { name, value, .. } => {
                    let _ = writeln!(out, "local v_{name} = {}", self.expr(value, depth)?);
                }
                Stmt::LetRow {
                    name,
                    model,
                    filter,
                } => {
                    let rows = self.scan(model, filter.as_ref(), depth + 1, "take = 1, ")?;
                    let _ = writeln!(
                        out,
                        "local v_{name} = {rows}[1]\nv_{name} = v_{name} and v_{name}[2]"
                    );
                }
                Stmt::Assign { name, value } => {
                    let _ = writeln!(out, "v_{name} = {}", self.expr(value, depth)?);
                }
                Stmt::If {
                    cond,
                    then,
                    otherwise,
                } => {
                    let _ = writeln!(out, "if truthy({}) then", self.expr(cond, depth)?);
                    self.block(then, depth, out)?;
                    if !otherwise.is_empty() {
                        out.push_str("else\n");
                        self.block(otherwise, depth, out)?;
                    }
                    out.push_str("end\n");
                }
                // Compiled by `routine`: it is the whole body, as the schema's check says.
                Stmt::For { chunk: Some(_), .. } => {
                    return Err("a loop with `chunk` is the whole body of a procedure".into());
                }
                Stmt::For {
                    row,
                    model,
                    filter,
                    body,
                    chunk: None,
                } => {
                    let rows = self.scan(model, filter.as_ref(), depth + 1, "")?;
                    let _ = writeln!(
                        out,
                        "for _, hit in ipairs(ordered(M[{}], {rows})) do\nlocal v_{row} = hit[2]",
                        text(model)
                    );
                    self.block(body, depth + 1, out)?;
                    out.push_str("end\n");
                }
                Stmt::Range {
                    var,
                    from,
                    to,
                    body,
                } => {
                    let _ = writeln!(
                        out,
                        "for v_{var} = {}, ({}) - 1 do",
                        self.expr(from, depth)?,
                        self.expr(to, depth)?
                    );
                    self.block(body, depth, out)?;
                    out.push_str("end\n");
                }
                Stmt::Return(Some(value)) => {
                    let _ = writeln!(out, "do return {} end", self.expr(value, depth)?);
                }
                Stmt::Return(None) => out.push_str("do return end\n"),
                Stmt::Raise(message) => {
                    let _ = writeln!(out, "fail(\"Raised\", {})", text(message));
                }
                Stmt::Insert { model, values } => {
                    let _ = writeln!(
                        out,
                        "insert(M[{}], {}, false)",
                        text(model),
                        self.values(model, values, depth, "")?
                    );
                }
                Stmt::Update {
                    model,
                    values,
                    filter,
                } => {
                    let inner = depth + 1;
                    let _ = writeln!(
                        out,
                        "for _, hit in ipairs({}) do\nlocal r{inner} = hit[2]\nupdate(M[{}], hit[1], r{inner}, {})\nend",
                        self.scan(model, Some(filter), inner, "")?,
                        text(model),
                        self.values(model, values, inner, " or NULL")?
                    );
                }
                Stmt::Delete { model, filter } => {
                    let _ = writeln!(
                        out,
                        "for _, hit in ipairs({}) do delete(M[{}], hit[1], hit[2]) end",
                        self.scan(model, Some(filter), depth + 1, "")?,
                        text(model)
                    );
                }
                Stmt::Call { name, args } => {
                    let args: Vec<String> =
                        (args.iter().map(|a| self.expr(a, depth))).collect::<Result<_>>()?;
                    let _ = writeln!(out, "F[{}]({})", text(name), args.join(", "));
                }
                Stmt::SetNew { .. }
                | Stmt::ReturnRows { .. }
                | Stmt::Set { .. }
                | Stmt::AfterCommit(_)
                | Stmt::Batch { .. } => {
                    return Err("this statement is not supported in a redis routine".into());
                }
            }
        }
        Ok(())
    }

    fn routine(&self, r: &Routine) -> Result<String> {
        let returns = match &r.kind {
            RoutineKind::Function { returns } => format!("\"{}\"", tag(returns).0),
            RoutineKind::Procedure => "nil".into(),
            _ => {
                return Err(format!(
                    "routine `{}` is not one a redis datasource runs",
                    r.name
                ));
            }
        };
        let mut params: Vec<String> = r.params.iter().map(|p| format!("v_{}", p.name)).collect();
        let types: Vec<String> = r.params.iter().map(|p| tag(&p.ty).0.to_string()).collect();
        let mut body = String::new();
        let context = |e: String| format!("routine `{}`: {e}", r.name);
        // A loop with `chunk`: one call reads at most that many rows along the index, from
        // where the call before stopped, runs the body on each, and hands back where it
        // stopped, or nothing at the end. The rows are read before the body runs, so what
        // the body writes does not move the place.
        let chunked = match r.body.as_slice() {
            [
                Stmt::For {
                    row,
                    model,
                    filter,
                    body: inner,
                    chunk: Some(rows),
                },
            ] => {
                let take = format!("take = {rows}, after = cursor, ");
                let scan = self
                    .scan(model, filter.as_ref(), 1, &take)
                    .map_err(context)?;
                let _ = writeln!(
                    body,
                    "local hits, last = {scan}\nfor _, hit in ipairs(hits) do\nlocal v_{row} = hit[2]"
                );
                self.block(inner, 1, &mut body).map_err(context)?;
                body.push_str("end\ndo return last end\n");
                params.push("cursor".into());
                ", true"
            }
            _ => {
                self.block(&r.body, 0, &mut body).map_err(context)?;
                ""
            }
        };
        Ok(format!(
            "F[{name}] = function({})\n{body}end\nroutine({name}, {}, {returns}, F[{name}]{chunked})\n",
            params.join(", "),
            list(&types),
            name = text(&r.name),
        ))
    }
}

/// One routine of `part` as the Lua the library holds for it, for `udb explain`.
pub fn routine(part: &Schema, routine: &Routine) -> Result<String> {
    Compiler { schema: part }.routine(routine)
}

/// The library text for one redis datasource's part of a schema (`Schema::narrow`).
pub fn library(part: &Schema) -> Result<String> {
    let source = part
        .datasource()
        .ok_or("the schema part has no datasource")?;
    let lib = name(&source.name);
    let mut out = format!("#!lua name={lib}\nlocal M\nM = {{\n");
    for m in &part.models {
        out += &model(part, m)?;
    }
    out += "}\n";
    out += &RUNTIME.replace("__LIB__", &lib);
    out += "local F = {}\n";
    let compiler = Compiler { schema: part };
    for r in &part.routines {
        if !matches!(r.kind, RoutineKind::Action { .. }) {
            out += &compiler.routine(r)?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_library_lays_out_models_and_compiles_routines() {
        let schema = udb_schema::parse(
            "datasource cache {\n  provider \"redis\"\n  url env(\"CACHE_URL\")\n}\n\
             enum Tier { basic gold }\n\
             model Session {\n  id Uuid @id @default(uuid())\n  token Text @unique\n  customerId Int\n  tier Tier @default(\"basic\")\n  at Timestamp @default(now())\n  @@map(\"session\")\n  @@index([customerId, at])\n  @@ttl(60)\n  @@paging(cursor, offset, max: 50)\n}\n\
             function active(customerId: Int): Int {\n  return count(Session where Session.customerId == customerId && Session.tier != \"gold\")\n}\n",
        )
        .unwrap();
        let lib = library(&schema).unwrap();
        assert!(lib.starts_with("#!lua name=udb_cache\n"), "{lib}");
        for part in [
            "p = \"session\", key = {\"id\"}",
            "ttl = 60",
            "page = {cursor = true, max = 50}",
            "[\"tier\"] = {t = \"Text\", e = {[\"basic\"] = true, [\"gold\"] = true}, d = \"{\\\"Text\\\":\\\"basic\\\"}\"}",
            "[\"id\"] = {t = \"Uuid\", d = \"uuid\"}",
            "u = {{at = \"session@unique:token\", f = {\"token\"}}}",
            "x = {{at = \"session@index:customerId,at\", f = {\"customerId\", \"at\"}}}",
            // What the index answers is a condition; the rest is checked on each row.
            "return #scan(M[\"Session\"], {{\"customerId\", \"==\", encv(\"Int\", v_customerId) or NULL}}, {filter = function(r1) return truthy(cmp(\"!=\", fld(r1, \"tier\"), \"gold\")) end})",
            "routine(\"active\", {\"Int\"}, \"Int\", F[\"active\"])",
            "redis.register_function('udb_cache_'",
        ] {
            assert!(lib.contains(part), "missing {part}\n{lib}");
        }
        assert_eq!(text("a\"b\\c\n\u{e9}"), "\"a\\\"b\\\\c\\010\\195\\169\"");
    }
}
