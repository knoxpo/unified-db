//! `udb pull`: a schema file from a live PostgreSQL database. Every table, column, key, index,
//! default, function and trigger that has an exact form in the language is written; anything
//! else is left out and listed, never approximated.
use crate::introspect::{self, sql};
use crate::{Name, Result, State, Table};
use postgres::GenericClient;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

/// The schema text and what was left out, each with the reason.
pub struct Pulled {
    pub text: String,
    pub skipped: Vec<String>,
}

fn quote(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn valid(name: &str) -> bool {
    udb_schema::valid_name(name) && !udb_schema::SCALARS.contains(&name)
}

/// The schema type and `@db` storage of a column type as `format_type` spells it.
fn scalar(ty: &str, enums: &BTreeSet<String>) -> Option<(String, Option<&'static str>)> {
    if let Some(item) = ty.strip_suffix("[]") {
        let (inner, db) = scalar(item, enums)?;
        return Some((format!("{inner}[]"), db));
    }
    if let Some(name) = ty.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
        return enums.contains(name).then(|| (name.to_string(), None));
    }
    let precision =
        |rest: &str| -> Option<u8> { rest.strip_prefix('(')?.split(')').next()?.parse().ok() };
    let time = |base: &str, p: Option<u8>| match p {
        None | Some(6) => Some(base.to_string()),
        Some(p) if p <= 5 => Some(format!("{base}({p})")),
        _ => None,
    };
    Some(match ty {
        "bigint" => ("Int".into(), None),
        "integer" => ("Int".into(), Some("Int32")),
        "smallint" => ("Int".into(), Some("Int16")),
        "double precision" => ("Float".into(), None),
        "real" => ("Float".into(), Some("Float32")),
        "boolean" => ("Bool".into(), None),
        "text" => ("Text".into(), None),
        "bytea" => ("Bytes".into(), None),
        "uuid" => ("Uuid".into(), None),
        "date" => ("Date".into(), None),
        "interval" => ("Interval".into(), None),
        "jsonb" => ("Json".into(), None),
        "timestamp with time zone" => ("Timestamp".into(), None),
        "timestamp without time zone" => ("Timestamp".into(), Some("NoTimeZone")),
        "time without time zone" => ("Time".into(), None),
        _ => {
            if let Some(n) = ty
                .strip_prefix("character varying(")
                .and_then(|r| r.strip_suffix(')'))
            {
                (format!("Varchar({n})"), None)
            } else if let Some(r) = ty.strip_prefix("numeric(") {
                let (p, s) = r.strip_suffix(')')?.split_once(',')?;
                let p: u8 = p.parse().ok()?;
                (p <= 38).then_some(())?;
                (format!("Decimal({p}, {s})"), None)
            } else if let Some(r) = ty.strip_prefix("timestamp(") {
                let p = precision(&ty[9..]);
                match r.split_once(')')?.1 {
                    " with time zone" => (time("Timestamp", p)?, None),
                    " without time zone" => (time("Timestamp", p)?, Some("NoTimeZone")),
                    _ => return None,
                }
            } else if ty.starts_with("time(") && ty.ends_with(" without time zone") {
                (time("Time", precision(&ty[4..]))?, None)
            } else if let Some(n) = ty.strip_prefix("vector(").and_then(|r| r.strip_suffix(')')) {
                (format!("Vector({n})"), None)
            } else {
                return None;
            }
        }
    })
}

/// A column default as the language writes it.
fn default(text: &str, ty: &str) -> String {
    let t = text.trim();
    if let Some(seq) = t
        .strip_prefix("nextval('")
        .and_then(|r| r.strip_suffix("'::regclass)"))
        .filter(|_| ty == "Int")
    {
        let seq = seq.trim_matches('"').replace("\"\"", "\"");
        return format!("@default(sequence: {})", quote(&seq));
    }
    match t {
        "now()" | "CURRENT_TIMESTAMP" if ty.starts_with("Timestamp") => {
            return "@default(now())".into();
        }
        "gen_random_uuid()" if ty == "Uuid" => return "@default(uuid())".into(),
        "true" | "false" if ty == "Bool" => return format!("@default({t})"),
        _ => {}
    }
    // `'VALUE'::"Enum"`: a value of the column's enum.
    if let Some(value) = t
        .strip_prefix('\'')
        .and_then(|r| r.strip_suffix(&format!("'::\"{ty}\"")))
        && valid(value)
    {
        return format!("@default({value})");
    }
    if t.parse::<i64>().is_ok() && ty == "Int" {
        return format!("@default({t})");
    }
    // `'text'::text`: a text literal of a text column.
    if let Some(inner) = t.strip_prefix('\'').and_then(|r| {
        r.strip_suffix("'::text")
            .or_else(|| r.strip_suffix("'::character varying"))
    }) && !inner.contains('\'')
        && (ty == "Text" || ty.starts_with("Varchar"))
    {
        return format!("@default({})", quote(inner));
    }
    format!(
        "@default(sql: {})",
        quote(&readable(t, &[]).unwrap_or_else(|| t.to_string()))
    )
}

/// SQL text as the schema's checker reads it: PostgreSQL prints `btrim`, `ltrim` and `rtrim`
/// as `TRIM(BOTH|LEADING|TRAILING FROM …)`, which the checker's parser lacks, so they are
/// written as the calls they stand for. `None` when the text still cannot be read.
pub(crate) fn respelled(sql: &str) -> String {
    sql.replace("TRIM(BOTH FROM ", "btrim(")
        .replace("TRIM(LEADING FROM ", "ltrim(")
        .replace("TRIM(TRAILING FROM ", "rtrim(")
}

fn readable(sql: &str, columns: &[String]) -> Option<String> {
    let text = respelled(sql);
    udb_schema::check_expression(&text, columns)
        .ok()
        .map(|()| text)
}

/// A check constraint's condition from `CHECK (…)`.
fn check_condition(def: &str) -> Option<&str> {
    def.strip_prefix("CHECK (")?.strip_suffix(')')
}

/// The parts of an index definition from `USING` on: method, elements, condition.
fn index_parts(def: &str) -> Option<(String, Vec<String>, Option<String>)> {
    let rest = &def[def.find("USING ")? + 6..];
    let (method, rest) = rest.split_once(' ')?;
    let rest = rest.strip_prefix('(')?;
    let (mut depth, mut end) = (1usize, None);
    let mut in_quote = false;
    for (i, c) in rest.char_indices() {
        match c {
            '\'' => in_quote = !in_quote,
            '(' if !in_quote => depth += 1,
            ')' if !in_quote => {
                depth -= 1;
                if depth == 0 {
                    end = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let end = end?;
    let (inside, after) = (&rest[..end], rest[end + 1..].trim());
    let mut elements = Vec::new();
    let (mut depth, mut start, mut in_quote) = (0usize, 0, false);
    for (i, c) in inside.char_indices() {
        match c {
            '\'' => in_quote = !in_quote,
            '(' if !in_quote => depth += 1,
            ')' if !in_quote => depth -= 1,
            ',' if depth == 0 && !in_quote => {
                elements.push(inside[start..i].trim().to_string());
                start = i + 1;
            }
            _ => {}
        }
    }
    elements.push(inside[start..].trim().to_string());
    let predicate = match after {
        "" => None,
        w => Some({
            // PostgreSQL parenthesizes a condition unless it is a bare column.
            let c = w.strip_prefix("WHERE ")?.trim();
            c.strip_prefix('(')
                .and_then(|c| c.strip_suffix(')'))
                .unwrap_or(c)
                .to_string()
        }),
    };
    Some((method.to_string(), elements, predicate))
}

/// One element of an index: a column (with an operator class) or an expression.
fn element(
    text: &str,
    columns: &BTreeMap<String, String>,
) -> Option<(Option<String>, Option<String>, Option<String>)> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let unquote = |w: &str| w.trim_matches('"').to_string();
    match words.as_slice() {
        [col] if columns.contains_key(&unquote(col)) => {
            Some((Some(columns[&unquote(col)].clone()), None, None))
        }
        [col, class] if columns.contains_key(&unquote(col)) && !class.contains('(') => Some((
            Some(columns[&unquote(col)].clone()),
            Some(class.trim_matches('"').to_string()),
            None,
        )),
        _ if text.contains(" DESC") || text.contains(" NULLS ") || text.contains(" COLLATE ") => {
            None
        }
        _ => Some((
            None,
            None,
            Some(
                text.strip_prefix('(')
                    .and_then(|t| t.strip_suffix(')'))
                    .unwrap_or(text)
                    .to_string(),
            ),
        )),
    }
}

fn pascal(name: &str) -> String {
    let mut c = name.chars();
    c.next().map_or(String::new(), |f| {
        f.to_uppercase().collect::<String>() + c.as_str()
    })
}
fn camel(name: &str) -> String {
    let mut c = name.chars();
    c.next().map_or(String::new(), |f| {
        f.to_lowercase().collect::<String>() + c.as_str()
    })
}

/// Reads `client`'s database and writes it as a schema file.
pub fn pull(client: &mut impl GenericClient) -> Result<Pulled> {
    let live: State = introspect::state(client)?;
    let mut skipped = Vec::new();
    let enums: BTreeSet<String> = live.enums.keys().cloned().collect();
    let mut out = String::new();
    for (name, values) in &live.enums {
        if !valid(name) || values.iter().any(|v| !valid(v)) {
            skipped.push(format!("enum {name}: a name the language cannot write"));
            continue;
        }
        let _ = writeln!(out, "enum {name} {{\n  {}\n}}\n", values.join("\n  "));
    }
    // Which tables become models, and their names.
    let mut models: BTreeMap<Name, String> = BTreeMap::new();
    let mut fields: BTreeMap<Name, BTreeMap<String, String>> = BTreeMap::new();
    for (name, table) in &live.tables {
        let what = crate::qualified(name);
        let reason = if name.1.starts_with("_udb_") || name.1 == "_prisma_migrations" {
            Some("a migration history, not data the schema declares")
        } else if table.primary_key.is_empty() {
            Some("no primary key")
        } else if table.partition.is_some() || table.shard.is_some() {
            Some("partitioned or sharded tables are not read yet")
        } else if name.0.starts_with("t_") {
            Some("a tenant schema")
        } else {
            None
        };
        if let Some(reason) = reason {
            if !name.1.starts_with("_udb_") {
                skipped.push(format!("table {what}: {reason}"));
            }
            continue;
        }
        let bad = table
            .columns
            .iter()
            .find(|c| !valid(&c.name) || (!c.generated && scalar(&c.ty, &enums).is_none()));
        if let Some(c) = bad {
            skipped.push(format!(
                "table {what}: column {} of type {} has no exact form",
                c.name, c.ty
            ));
            continue;
        }
        let mut model = pascal(&name.1);
        while !valid(&model) || models.values().any(|m| *m == model) || enums.contains(&model) {
            model.push('_');
        }
        models.insert(name.clone(), model);
        fields.insert(
            name.clone(),
            table
                .columns
                .iter()
                .filter(|c| !c.generated)
                .map(|c| (c.name.clone(), c.name.clone()))
                .collect(),
        );
    }
    // Relations: each foreign key between two models, and its back-reference.
    let mut extra: BTreeMap<Name, Vec<String>> = BTreeMap::new();
    let mut pairs: BTreeMap<(String, String), usize> = BTreeMap::new();
    for (name, table) in &live.tables {
        for key in &table.foreign_keys {
            if let (Some(a), Some(b)) = (models.get(name), models.get(&key.parent)) {
                let pair = if a <= b {
                    (a.clone(), b.clone())
                } else {
                    (b.clone(), a.clone())
                };
                *pairs.entry(pair).or_default() += 1;
            }
        }
    }
    for (name, table) in &live.tables {
        let Some(model) = models.get(name).cloned() else {
            continue;
        };
        for key in &table.foreign_keys {
            let Some(parent) = models.get(&key.parent).cloned() else {
                skipped.push(format!(
                    "foreign key {} on {}: its table is not a model",
                    key.name,
                    crate::qualified(name)
                ));
                continue;
            };
            let parent_table = &live.tables[&key.parent];
            let one = |cols: &[String], t: &Table| {
                let mut c = cols.to_vec();
                c.sort();
                let same = |set: &[String]| {
                    let mut s = set.to_vec();
                    s.sort();
                    s == c
                };
                same(&t.primary_key)
                    || t.indexes.values().any(|i| {
                        i.unique
                            && i.def.starts_with('(')
                            && same(&crate::introspect::plain_columns(&i.def))
                    })
            };
            if !one(&key.parent_columns, parent_table) {
                skipped.push(format!(
                    "foreign key {}: it references neither a key nor a unique set",
                    key.name
                ));
                continue;
            }
            let action = match key.on_delete {
                'c' => "Cascade",
                'n' => "SetNull",
                'r' => "Restrict",
                'a' => "NoAction",
                _ => {
                    skipped.push(format!(
                        "foreign key {}: ON DELETE SET DEFAULT has no form in the language",
                        key.name
                    ));
                    continue;
                }
            };
            let pair = if model <= parent {
                (model.clone(), parent.clone())
            } else {
                (parent.clone(), model.clone())
            };
            let named = pairs.get(&pair).copied().unwrap_or(0) > 1 || model == parent;
            let label = if named {
                format!("{}, ", quote(&key.name))
            } else {
                String::new()
            };
            let nullable = table
                .columns
                .iter()
                .filter(|c| key.columns.contains(&c.name))
                .any(|c| c.nullable);
            let taken = |n: &str, at: &Name, extra: &BTreeMap<Name, Vec<String>>| {
                fields[at].contains_key(n)
                    || extra
                        .get(at)
                        .is_some_and(|v| v.iter().any(|l| l.split(' ').next() == Some(n)))
            };
            let mut field = camel(&parent);
            while taken(&field, name, &extra) {
                field.push('_');
            }
            let line = format!(
                "{field} {parent}{} @relation({label}fields: [{}], references: [{}], onDelete: {action})",
                if nullable { "?" } else { "" },
                key.columns.join(", "),
                key.parent_columns.join(", ")
            );
            extra.entry(name.clone()).or_default().push(line);
            let mut back = camel(&model);
            let list = !one(&key.columns, table);
            if list {
                back.push('s');
            }
            while taken(&back, &key.parent, &extra) {
                back.push('_');
            }
            let named = if named {
                format!(" @relation({})", quote(&key.name))
            } else {
                String::new()
            };
            let line = format!("{back} {model}{}{named}", if list { "[]" } else { "?" });
            extra.entry(key.parent.clone()).or_default().push(line);
        }
    }
    // Check expressions and generated expressions, as the server prints them.
    let checks: Vec<(String, String, String)> = sql(client.query(
        "SELECT n.nspname::text, c.relname::text, pg_get_constraintdef(x.oid) FROM pg_constraint x \
         JOIN pg_class c ON c.oid = x.conrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE x.contype = 'c' AND x.conislocal",
        &[],
    ))?
    .iter()
    .map(|r| (r.get(0), r.get(1), r.get(2)))
    .collect();
    for (name, model) in &models {
        let table = &live.tables[name];
        let _ = writeln!(out, "model {model} {{");
        let single = (table.primary_key.len() == 1).then(|| table.primary_key[0].clone());
        for c in table.columns.iter().filter(|c| !c.generated) {
            let (ty, db) = scalar(&c.ty, &enums).expect("checked above");
            let mut line = format!("  {} {ty}{}", c.name, if c.nullable { "?" } else { "" });
            if single.as_deref() == Some(c.name.as_str()) {
                line += " @id";
            }
            if let Some(d) = &c.default {
                let _ = write!(line, " {}", default(d, &ty));
            }
            if let Some(db) = db {
                let _ = write!(line, " @db({db})");
            }
            let _ = writeln!(out, "{line}");
        }
        for line in extra.get(name).into_iter().flatten() {
            let _ = writeln!(out, "  {line}");
        }
        if model != &name.1 {
            let _ = writeln!(out, "  @@map({})", quote(&name.1));
        }
        if name.0 != "public" {
            let _ = writeln!(out, "  @@namespace({})", quote(&name.0));
        }
        if single.is_none() {
            let _ = writeln!(out, "  @@id([{}])", table.primary_key.join(", "));
        }
        let own: Vec<String> = (table.columns.iter())
            .filter(|c| !c.generated)
            .map(|c| c.name.clone())
            .collect();
        let every: Vec<String> = table.columns.iter().map(|c| c.name.clone()).collect();
        for c in table.columns.iter().filter(|c| c.generated) {
            let raw = c.default.clone().unwrap_or_default();
            let Some(expr) = readable(&raw, &own) else {
                skipped.push(format!(
                    "generated column {}: `{raw}` cannot be checked",
                    c.name
                ));
                continue;
            };
            let _ = writeln!(
                out,
                "  @@generated(column: {}, type: {}, sql: {})",
                quote(&c.name),
                quote(&c.ty),
                quote(&expr)
            );
        }
        let columns: BTreeMap<String, String> = table
            .columns
            .iter()
            .filter(|c| !c.generated)
            .map(|c| (c.name.clone(), c.name.clone()))
            .collect();
        for (index_name, index) in &table.indexes {
            let attr = if !index.def.starts_with('(') {
                let parts = index_parts(&index.def).and_then(|(method, elements, predicate)| {
                    let method = match method.as_str() {
                        "btree" => None,
                        "hash" => Some("Hash"),
                        "gin" => Some("Gin"),
                        "gist" => Some("Gist"),
                        "brin" => Some("Brin"),
                        _ => return None,
                    };
                    let read: Option<Vec<_>> =
                        elements.iter().map(|e| element(e, &columns)).collect();
                    let read = read?;
                    let all_fields = read.iter().all(|(f, _, _)| f.is_some());
                    let all_exprs = read.iter().all(|(f, _, _)| f.is_none());
                    let mut attr = match (all_fields, all_exprs) {
                        (true, _) => format!(
                            "@@index([{}]",
                            read.iter()
                                .map(|(f, _, _)| f.clone().unwrap_or_default())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                        (_, true) => format!(
                            "@@index(expressions: [{}]",
                            read.iter()
                                .map(|(_, _, e)| {
                                    readable(e.as_deref().unwrap_or_default(), &every)
                                        .map(|e| quote(&e))
                                })
                                .collect::<Option<Vec<_>>>()?
                                .join(", ")
                        ),
                        _ => return None,
                    };
                    let _ = write!(attr, ", name: {}", quote(index_name));
                    if index.unique {
                        attr += ", unique: true";
                    }
                    if let Some(m) = method {
                        let _ = write!(attr, ", type: {m}");
                    }
                    let ops: Vec<String> = read
                        .iter()
                        .filter_map(|(f, o, _)| {
                            Some(format!("{}: {}", f.as_ref()?, quote(o.as_ref()?)))
                        })
                        .collect();
                    if !ops.is_empty() {
                        let _ = write!(attr, ", ops: [{}]", ops.join(", "));
                    }
                    if let Some(p) = predicate {
                        let p = readable(&p, &every)?;
                        let _ = write!(attr, ", where: {}", quote(&p));
                    }
                    Some(attr + ")")
                });
                match parts {
                    Some(a) => a,
                    None => {
                        skipped.push(format!(
                            "index {index_name}: {} has no exact form",
                            index.def
                        ));
                        continue;
                    }
                }
            } else {
                let cols = crate::introspect::plain_columns(&index.def);
                format!(
                    "@@index([{}], name: {}{})",
                    cols.join(", "),
                    quote(index_name),
                    if index.unique { ", unique: true" } else { "" }
                )
            };
            let _ = writeln!(out, "  {attr}");
        }
        for (_, _, def) in checks
            .iter()
            .filter(|(n, t, _)| (n, t) == (&name.0, &name.1))
        {
            match check_condition(def).and_then(|e| readable(e, &own)) {
                Some(expr) => {
                    let _ = writeln!(out, "  @@check({})", quote(&expr));
                }
                None => skipped.push(format!(
                    "check on {}: `{def}` cannot be checked",
                    crate::qualified(name)
                )),
            }
        }
        let _ = writeln!(out, "}}\n");
    }
    // Functions and procedures in public that no extension owns, and the models' triggers.
    let functions = sql(client.query(
        "SELECT p.proname::text, pg_get_functiondef(p.oid), \
                count(*) OVER (PARTITION BY p.proname) > 1 \
         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE n.nspname = 'public' AND p.prokind IN ('f', 'p') \
           AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_proc'::regclass \
                           AND d.objid = p.oid AND d.deptype = 'e') \
         ORDER BY 1",
        &[],
    ))?;
    for row in functions {
        let (name, def, overloaded): (String, String, bool) = (row.get(0), row.get(1), row.get(2));
        if overloaded {
            skipped.push(format!("function {name}: overloaded"));
            continue;
        }
        let tag = udb_schema::raw_sql::tag(&def);
        let _ = writeln!(out, "sql {tag}\n{}\n{tag}\n", def.trim());
    }
    let triggers = sql(client.query(
        "SELECT n.nspname::text, c.relname::text, pg_get_triggerdef(t.oid) FROM pg_trigger t \
         JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE NOT t.tgisinternal ORDER BY 1, 2, t.tgname",
        &[],
    ))?;
    for row in triggers {
        let name: Name = (row.get(0), row.get(1));
        let def: String = row.get(2);
        if models.contains_key(&name) {
            let tag = udb_schema::raw_sql::tag(&def);
            let _ = writeln!(out, "sql {tag} {def} {tag}\n");
        }
    }
    // What the parser refuses is a gap in this reader, reported as one.
    let text = udb_schema::format(&out)
        .map_err(|e| format!("udb pull wrote a file it cannot read back: {e}\n{out}"))?;
    Ok(Pulled { text, skipped })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_types_map_exactly_or_not_at_all() {
        let enums = BTreeSet::from(["Role".to_string()]);
        for (ty, want) in [
            ("integer", Some(("Int", Some("Int32")))),
            (
                "timestamp(3) without time zone",
                Some(("Timestamp(3)", Some("NoTimeZone"))),
            ),
            ("timestamp(6) with time zone", Some(("Timestamp", None))),
            ("numeric(10,2)", Some(("Decimal(10, 2)", None))),
            ("\"Role\"[]", Some(("Role[]", None))),
            ("text[]", Some(("Text[]", None))),
            ("json", None),
            ("numeric", None),
            ("numeric(65,30)", None),
            ("citext", None),
        ] {
            let got = scalar(ty, &enums);
            assert_eq!(got.as_ref().map(|(t, d)| (t.as_str(), *d)), want, "{ty}");
        }
    }

    #[test]
    fn index_definitions_split_into_method_elements_and_condition() {
        let (m, e, p) = index_parts(
            "CREATE UNIQUE INDEX x ON public.t USING btree (state, lower(email)) WHERE (state = 'a,b'::text)",
        )
        .unwrap();
        assert_eq!(
            (m.as_str(), e, p.as_deref()),
            (
                "btree",
                vec!["state".to_string(), "lower(email)".into()],
                Some("state = 'a,b'::text")
            )
        );
        assert_eq!(
            default("nextval('\"Task_id_seq\"'::regclass)", "Int"),
            "@default(sequence: \"Task_id_seq\")"
        );
        assert_eq!(default("'open'::text", "Text"), "@default(\"open\")");
        assert_eq!(
            default("(gen_random_uuid())::text", "Text"),
            "@default(sql: \"(gen_random_uuid())::text\")"
        );
    }
}
