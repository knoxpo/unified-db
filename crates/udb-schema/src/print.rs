//! Canonical schema text. `parse(print(schema)) == schema` for every valid schema.
use crate::model::{CustomRank, FacetKind, PrefixMode, ReferentialAction, StoragePolicy, Value};
use crate::{ir::*, logic::condition_text, parse::default_index_name};
use std::fmt::Write;

fn quote(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}
fn list(names: &[String]) -> String {
    format!("[{}]", names.join(", "))
}
fn action(action: ReferentialAction) -> &'static str {
    match action {
        ReferentialAction::Restrict => "Restrict",
        ReferentialAction::Cascade => "Cascade",
        ReferentialAction::SetNull => "SetNull",
        ReferentialAction::NoAction => "NoAction",
    }
}
pub fn type_name(ty: &Type) -> String {
    match ty {
        Type::Bool => "Bool".into(),
        Type::Int => "Int".into(),
        Type::Decimal { precision, scale } => format!("Decimal({precision}, {scale})"),
        Type::Float => "Float".into(),
        Type::Text => "Text".into(),
        Type::Varchar(n) => format!("Varchar({n})"),
        Type::Vector(n) => format!("Vector({n})"),
        Type::Bytes => "Bytes".into(),
        Type::File => "File".into(),
        Type::Uuid => "Uuid".into(),
        Type::Timestamp => "Timestamp".into(),
        Type::TimestampP(p) => format!("Timestamp({p})"),
        Type::TimeP(p) => format!("Time({p})"),
        Type::Date => "Date".into(),
        Type::Time => "Time".into(),
        Type::Interval => "Interval".into(),
        Type::Json => "Json".into(),
        Type::Enum(name) | Type::Composite(name) => name.clone(),
        Type::Array(inner) => format!("{}[]", type_name(inner)),
    }
}

fn rank(rank: &CustomRank) -> String {
    format!(
        "{}: {}",
        rank.field,
        if rank.descending { "Desc" } else { "Asc" }
    )
}
/// The query-time arguments of `@@search`, each only when it differs from the default.
fn settings(attr: &mut String, set: &crate::model::SearchSettings) {
    let mut arg = |key: &str, value: String| {
        let _ = write!(attr, ", {key}: {value}");
    };
    let joined = |items: Vec<String>| format!("[{}]", items.join(", "));
    if !set.facets.is_empty() {
        let facets = set.facets.iter().map(|f| match f.kind {
            FacetKind::Terms => f.field.clone(),
            FacetKind::Histogram { interval } => format!("{}: {interval}", f.field),
        });
        arg("facets", joined(facets.collect()));
    }
    if let Some(sort) = &set.default_sort {
        arg("sort", joined(vec![rank(sort)]));
    }
    if !set.custom_ranking.is_empty() {
        arg(
            "rank",
            joined(set.custom_ranking.iter().map(rank).collect()),
        );
    }
    if !set.ranking.is_empty() {
        let rules = set.ranking.iter().map(|rule| format!("{rule:?}"));
        arg("ranking", joined(rules.collect()));
    }
    if set.typo.enabled {
        arg("typo", "true".into());
    }
    if set.prefix != PrefixMode::None {
        arg("prefix", format!("{:?}", set.prefix));
    }
    if let Some(field) = &set.distinct {
        arg("distinct", field.clone());
    }
    if let Some(limit) = set.default_limit {
        arg("limit", limit.to_string());
    }
    if !set.default_highlight.is_empty() {
        arg("highlight", list(&set.default_highlight));
    }
    if !set.attribute_order.is_empty() {
        arg("attributeOrder", list(&set.attribute_order));
    }
    if !set.snippets.is_empty() {
        let snippets = set
            .snippets
            .iter()
            .map(|(f, words)| format!("{f}: {words}"));
        arg("snippets", joined(snippets.collect()));
    }
}

pub fn print(schema: &Schema) -> String {
    let mut out = String::new();
    for d in &schema.datasources {
        let _ = writeln!(
            out,
            "datasource {} {{\n  provider {}",
            d.name,
            quote(d.provider.as_str())
        );
        if !d.versions.is_empty() {
            let versions: Vec<String> = d.versions.iter().map(u32::to_string).collect();
            let _ = writeln!(out, "  version {}", quote(&versions.join(", ")));
        }
        if let Some(var) = &d.url_env {
            let _ = writeln!(out, "  url env({})", quote(var));
        }
        if d.rules != RulesAt::Database {
            let _ = writeln!(out, "  rules {}", quote(d.rules.name()));
        }
        if !d.outbox.is_clock() {
            let _ = writeln!(out, "  outbox {}", quote(d.outbox.name()));
        }
        if let Some(cluster) = &d.cluster {
            out.push_str(&crate::cluster::text(cluster));
        }
        out.push_str("}\n\n");
    }
    for e in &schema.enums {
        let _ = writeln!(out, "enum {} {{", e.name);
        for value in &e.values {
            let _ = writeln!(out, "  {value}");
        }
        out.push_str("}\n\n");
    }
    for r in &schema.roles {
        match r.parents.is_empty() {
            true => {
                let _ = writeln!(out, "role {}", r.name);
            }
            false => {
                let _ = writeln!(out, "role {} inherits {}", r.name, r.parents.join(", "));
            }
        }
    }
    if !schema.roles.is_empty() {
        out.push('\n');
    }
    if let Some(id) = &schema.identity {
        let _ = writeln!(out, "auth from {} {{", id.model);
        let role = id.role.iter().map(|f| ("role", f.as_str()));
        let values = id.values.iter().map(|(n, f)| (n.as_str(), f.as_str()));
        let entries: Vec<(&str, &str)> = values.chain(role).collect();
        let width = entries.iter().map(|(n, _)| n.len()).max().unwrap_or(0);
        for (name, field) in entries {
            let _ = writeln!(out, "  {name:width$} = {field}");
        }
        out.push_str("}\n\n");
    } else if !schema.auth.is_empty() {
        out.push_str("auth {\n");
        for a in &schema.auth {
            let optional = if a.nullable { "?" } else { "" };
            let _ = writeln!(out, "  {} {}{optional}", a.name, type_name(&a.ty));
        }
        out.push_str("}\n\n");
    }
    for t in &schema.types {
        let _ = writeln!(out, "type {} {{", t.name);
        let members = t.fields.iter().map(|f| (f, false));
        for (f, extra) in members.chain(t.extra.iter().map(|f| (f, true))) {
            let optional = if f.nullable { "?" } else { "" };
            let name = if extra {
                format!("[{}]", f.name)
            } else {
                f.name.clone()
            };
            let mut line = format!("  {name} {}{optional}", type_name(&f.ty));
            // An Int bound is whole, so it prints without a fraction.
            let bound = |v: f64| match f.ty {
                Type::Int => format!("{}", v as i64),
                _ => format!("{v:?}"),
            };
            for (name, value) in [("min", f.min), ("max", f.max)] {
                if let Some(value) = value {
                    let _ = write!(line, " @{name}({})", bound(value));
                }
            }
            for (name, value) in [("minItems", f.min_items), ("maxItems", f.max_items)] {
                if let Some(value) = value {
                    let _ = write!(line, " @{name}({value})");
                }
            }
            let _ = writeln!(out, "{line}");
        }
        out.push_str("}\n\n");
    }
    for m in &schema.models {
        match &m.datasource {
            Some(source) => {
                let _ = writeln!(out, "model {} in {source} {{", m.name);
            }
            None => {
                let _ = writeln!(out, "model {} {{", m.name);
            }
        }
        let single_key = (m.primary_key.len() == 1).then(|| m.primary_key[0].as_str());
        for f in &m.fields {
            let mut line = format!("  {} ", f.name);
            match &f.kind {
                FieldKind::Scalar(s) => {
                    line += &type_name(&s.ty);
                    if s.nullable {
                        line.push('?');
                    }
                    if single_key == Some(f.name.as_str()) {
                        line += " @id";
                    }
                    if let Some(default) = &s.default {
                        let value = match default {
                            DefaultValue::Uuid => "uuid()".into(),
                            DefaultValue::Now => "now()".into(),
                            DefaultValue::Call(f) => format!("{f}()"),
                            DefaultValue::Literal(Value::Text(t))
                                if matches!(s.ty, Type::Enum(_)) =>
                            {
                                t.clone()
                            }
                            DefaultValue::Literal(Value::Text(t)) => quote(t),
                            DefaultValue::Literal(Value::Int(i)) => i.to_string(),
                            DefaultValue::Literal(Value::Float(v)) => format!("{v:?}"),
                            DefaultValue::Literal(Value::Bool(b)) => b.to_string(),
                            DefaultValue::Literal(_) => String::new(),
                            DefaultValue::Sql(sql) => format!("sql: {}", quote(sql)),
                            DefaultValue::Sequence { name, start, step } => {
                                let mut v = match name {
                                    Some(n) => format!("sequence: {}", quote(n)),
                                    None => "autoincrement()".into(),
                                };
                                if *start != 1 {
                                    let _ = write!(v, ", start: {start}");
                                }
                                if *step != 1 {
                                    let _ = write!(v, ", step: {step}");
                                }
                                v
                            }
                        };
                        let _ = write!(line, " @default({value})");
                    }
                    if s.column != f.name {
                        let _ = write!(line, " @map({})", quote(&s.column));
                    }
                    if let Some(was) = &s.was {
                        let _ = write!(line, " @was({})", quote(was));
                    }
                    if let Some(db) = s.db {
                        let _ = write!(line, " @db({})", db.name());
                    }
                    if s.updated_at {
                        line += " @updatedAt";
                    }
                    for d in &s.deny {
                        let _ = write!(line, " @deny({}, {})", ops(&d.ops), one_or_list(&d.roles));
                    }
                }
                FieldKind::Relation(r) => {
                    line += &r.model;
                    line += match r.arity {
                        Arity::One => "",
                        Arity::Optional => "?",
                        Arity::Many => "[]",
                    };
                    let mut args = Vec::new();
                    if let Some(name) = &r.name {
                        args.push(quote(name));
                    }
                    if r.owns_key() {
                        args.push(format!("fields: {}", list(&r.fields)));
                        args.push(format!("references: {}", list(&r.references)));
                        if r.on_delete != ReferentialAction::Restrict {
                            args.push(format!("onDelete: {}", action(r.on_delete)));
                        }
                    }
                    if !args.is_empty() {
                        let _ = write!(line, " @relation({})", args.join(", "));
                    }
                }
            }
            let _ = writeln!(out, "{line}");
        }
        if let Some(e) = &m.edge {
            for (end, name, model, fields) in [
                ("from", &e.from_name, &e.from_model, &e.from_fields),
                ("to", &e.to_name, &e.to_model, &e.to_fields),
            ] {
                let key = schema.model(model).map_or(&[][..], |t| &t.primary_key);
                let mut line = format!(
                    "  {name} {model} @edge({end}, fields: {}, references: {}",
                    list(fields),
                    list(key)
                );
                if e.on_delete != ReferentialAction::Restrict {
                    let _ = write!(line, ", onDelete: {}", action(e.on_delete));
                }
                let _ = writeln!(out, "{line})");
            }
        }
        for t in &m.traversals {
            let _ = writeln!(
                out,
                "  {} {}[] @edge({}.{})",
                t.name, t.model, t.edge, t.end
            );
        }
        let mut attrs = Vec::new();
        if single_key.is_none() {
            attrs.push(format!("@@id({})", list(&m.primary_key)));
        }
        attrs.extend(m.unique.iter().map(|u| format!("@@unique({})", list(u))));
        for i in &m.indexes {
            let mut attr = match i.expressions.is_empty() {
                true => format!("@@index({}", list(&i.fields)),
                false => {
                    let e: Vec<String> = i.expressions.iter().map(|e| quote(e)).collect();
                    format!("@@index(expressions: [{}]", e.join(", "))
                }
            };
            if !i.expressions.is_empty() || i.name != default_index_name(m, &i.fields) {
                let _ = write!(attr, ", name: {}", quote(&i.name));
            }
            if i.unique {
                attr += ", unique: true";
            }
            if !i.method.is_btree() {
                let _ = write!(attr, ", type: {}", i.method.name());
            }
            if !i.ops.is_empty() {
                let ops: Vec<String> = i
                    .ops
                    .iter()
                    .map(|(f, c)| format!("{f}: {}", quote(c)))
                    .collect();
                let _ = write!(attr, ", ops: [{}]", ops.join(", "));
            }
            if let Some(p) = &i.predicate {
                let _ = write!(attr, ", where: {}", quote(p));
            }
            attrs.push(attr + ")");
        }
        for i in &m.json_indexes {
            attrs.push(format!(
                "@@jsonIndex({}, {}, type: {}, name: {})",
                i.field,
                quote(&i.path),
                type_name(&i.ty),
                quote(&i.name)
            ));
        }
        for i in &m.vector_indexes {
            let filter = i
                .predicate
                .as_ref()
                .map_or(String::new(), |p| format!(", where: {}", quote(p)));
            attrs.push(format!(
                "@@vectorIndex({}, metric: {}, name: {}{filter})",
                i.field,
                i.metric,
                quote(&i.name)
            ));
        }
        for s in &m.search {
            let fields: Vec<String> = s
                .fields
                .iter()
                .map(|(f, w)| format!("{f}: {w:?}"))
                .collect();
            let mut attr = format!(
                "@@search(name: {}, fields: [{}]",
                quote(&s.name),
                fields.join(", ")
            );
            if s.k1 != 1.2 {
                let _ = write!(attr, ", k1: {:?}", s.k1);
            }
            if s.b != 0.75 {
                let _ = write!(attr, ", b: {:?}", s.b);
            }
            if s.analyzer != "unicode_v1" {
                let _ = write!(attr, ", analyzer: {}", quote(&s.analyzer));
            }
            if !s.stop_words.is_empty() {
                let words: Vec<String> = s.stop_words.iter().map(|w| quote(w)).collect();
                let _ = write!(attr, ", stopWords: [{}]", words.join(", "));
            }
            if let Some(column) = &s.stored {
                let _ = write!(attr, ", stored: {}", quote(column));
            }
            settings(&mut attr, &s.settings);
            attrs.push(attr + ")");
        }
        for g in &m.generated {
            attrs.push(format!(
                "@@generated(column: {}, type: {}, sql: {})",
                quote(&g.column),
                quote(&g.ty),
                quote(&g.sql)
            ));
        }
        if m.table != m.name {
            attrs.push(format!("@@map({})", quote(&m.table)));
        }
        if m.namespace != "public" {
            attrs.push(format!("@@namespace({})", quote(&m.namespace)));
        }
        attrs.extend(m.checks.iter().map(|c| format!("@@check({})", quote(c))));
        if m.tenant {
            attrs.push("@@tenant".into());
        }
        match &m.shard {
            Some(Shard::Key(key)) => attrs.push(format!("@@shard(key: {key})")),
            Some(Shard::Reference) => attrs.push("@@shard(reference)".into()),
            None => {}
        }
        if let Some(p) = &m.partition {
            let rest = match &p.by {
                PartitionBy::Range { every, ahead, keep } => {
                    let keep = keep.map_or(String::new(), |k| format!(", keep: {k}"));
                    format!(
                        "range: {}, every: {}, ahead: {ahead}{keep}",
                        p.field,
                        every.name()
                    )
                }
                PartitionBy::List { values } => {
                    let groups: Vec<String> = values
                        .iter()
                        .map(|(name, group)| {
                            let group: Vec<String> = group.iter().map(|v| quote(v)).collect();
                            format!("{name}: [{}]", group.join(", "))
                        })
                        .collect();
                    format!("list: {}, values: [{}]", p.field, groups.join(", "))
                }
                PartitionBy::Hash { count } => format!("hash: {}, count: {count}", p.field),
            };
            attrs.push(format!("@@partition({rest})"));
        }
        if m.storage == StoragePolicy::MemoryOnly {
            attrs.push("@@storage(MemoryOnly)".into());
        }
        if let Some(seconds) = m.ttl {
            attrs.push(format!("@@ttl({seconds})"));
        }
        if let Some(p) = m.paging {
            let mut parts = Vec::new();
            if p.cursor {
                parts.push("cursor".to_string());
            }
            if p.offset {
                parts.push("offset".to_string());
            }
            if p.max != crate::ir::Paging::MAX {
                parts.push(format!("max: {}", p.max));
            }
            attrs.push(format!("@@paging({})", parts.join(", ")));
        }
        if let Some(was) = &m.was {
            attrs.push(format!("@@was({})", quote(was)));
        }
        for r in m.rules.iter().filter(|r| r.name.is_none()) {
            let mut attr = format!("@@allow({}, {}", ops(&r.ops), one_or_list(&r.roles));
            for (key, cond) in [("where", &r.using), ("check", &r.check)] {
                if let Some(cond) = cond {
                    let _ = write!(attr, ", {key}: {}", condition_text(cond, &m.name));
                }
            }
            attrs.push(attr + ")");
        }
        if !attrs.is_empty() {
            out.push('\n');
        }
        for attr in attrs {
            let _ = writeln!(out, "  {attr}");
        }
        out.push_str("}\n\n");
    }
    for m in &schema.models {
        for r in &m.rules {
            let Some(name) = &r.name else { continue };
            let _ = writeln!(out, "policy {name} on {} {{", m.name);
            let _ = writeln!(out, "  roles {}", r.roles.join(", "));
            let _ = writeln!(out, "  allow {}", ops(&r.ops).trim_matches(['[', ']']));
            for (key, cond) in [("where", &r.using), ("check", &r.check)] {
                if let Some(cond) = cond {
                    let _ = writeln!(out, "  {key} {}", condition_text(cond, &m.name));
                }
            }
            out.push_str("}\n\n");
        }
    }
    for routine in &schema.routines {
        out += &crate::logic::routine_text(routine);
        out.push('\n');
    }
    for raw in &schema.sql {
        let tag = crate::raw_sql::tag(&raw.text);
        let _ = writeln!(out, "sql {tag}\n{}\n{tag}\n", raw.text);
    }
    for g in &schema.generators {
        let _ = writeln!(out, "generator {} {{", g.name);
        if g.provider != g.name {
            let _ = writeln!(out, "  provider {}", quote(&g.provider));
        }
        let _ = writeln!(out, "  output {}", quote(&g.output));
        for (key, value) in &g.options {
            let _ = writeln!(out, "  {key} {}", quote(value));
        }
        out.push_str("}\n\n");
    }
    out.truncate(out.trim_end().len());
    out.push('\n');
    // Laid out as the formatter would: columns aligned, routines indented.
    crate::lsp::format(&out).unwrap_or(out)
}

/// One name bare, several as a list.
fn one_or_list(names: &[String]) -> String {
    match names {
        [one] => one.clone(),
        _ => list(names),
    }
}
/// `all`, one operation, or a list of them.
fn ops(ops: &[Op]) -> String {
    if ops.len() == Op::ALL.len() {
        return "all".into();
    }
    let names: Vec<String> = ops.iter().map(|o| o.name().to_string()).collect();
    one_or_list(&names)
}
