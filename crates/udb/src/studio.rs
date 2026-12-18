//! The Studio's database side. `udb studio FILE` starts the web interface in `studio/`,
//! which runs `udb _studio-session FILE` and talks to it in lines of JSON: one request,
//! one reply. Connection URLs are read from the environment here and never sent on.
use crate::{Name, Result, Table, ident, introspect, qualified, redis::Redis, redis::Reply, stats};
use postgres::{Client, SimpleQueryMessage};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{BufRead, Write},
    path::{Path, PathBuf},
    time::Instant,
};
use udb_schema::{Schema, StoragePolicy};

/// Page sizes the data view offers.
const PAGE_SIZES: [u64; 3] = [25, 50, 100];
const MAX_PAGE: u64 = 10_000;
/// The most rows a console statement shows.
const MAX_ROWS: usize = 5_000;
/// The most characters of one value sent to the browser; the rest is counted, not sent.
const MAX_CELL: usize = 4_096;
/// The most keys one page of a Redis model looks through.
const MAX_SCAN: usize = 20_000;
const MAX_REQUEST: usize = 1024 * 1024;
/// The most rows one relationship adds to one record of the graph.
const GRAPH_FAN: usize = 25;
const MAX_NODES: usize = 200;
const MAX_HOPS: u64 = 3;
/// The most rows a graph statement returns: a record arrives once for each way it is reached.
const GRAPH_ROWS: usize = 5_000;
/// The name of the one PostgreSQL database of a schema without a `datasource` block.
const DEFAULT: &str = "default";
/// Commands that would change what the shared connection is, or never answer.
const REFUSED: [&str; 14] = [
    "AUTH",
    "CLIENT",
    "HELLO",
    "MONITOR",
    "PSUBSCRIBE",
    "PSYNC",
    "QUIT",
    "RESET",
    "SELECT",
    "SHUTDOWN",
    "SSUBSCRIBE",
    "SUBSCRIBE",
    "SYNC",
    "WAIT",
];

fn sql<T>(result: std::result::Result<T, postgres::Error>) -> Result<T> {
    result.map_err(|e| match e.as_db_error() {
        Some(db) => format!("PostgreSQL: {}", db.message()),
        None => format!("PostgreSQL: {e}"),
    })
}

/// One value for the browser: `null`, or text cut to [`MAX_CELL`] characters.
fn cell(text: Option<&str>) -> Value {
    match text {
        None => Value::Null,
        Some(text) => match text.char_indices().nth(MAX_CELL) {
            None => text.into(),
            Some((at, _)) => format!(
                "{}… (+{} characters)",
                &text[..at],
                text[at..].chars().count()
            )
            .into(),
        },
    }
}

/// A table's name as the Studio shows and sends it: bare in `public`, else `schema.table`.
fn shown(name: &Name) -> String {
    match name.0.as_str() {
        "public" => name.1.clone(),
        schema => format!("{schema}.{}", name.1),
    }
}

/// The statement behind one page of a table. Every name in it comes from the database's own
/// catalog and is quoted; a page is one of [`PAGE_SIZES`] rows, read one past to see whether
/// more follow. The primary key ends the order, so pages do not overlap.
pub fn browse_query(
    tables: &BTreeMap<Name, Table>,
    table: &str,
    page: u64,
    page_size: u64,
    sort: Option<&str>,
    descending: bool,
) -> Result<(String, Vec<String>)> {
    let (name, found) = tables
        .iter()
        .find(|(name, _)| shown(name) == table)
        .ok_or_else(|| format!("the database has no table `{table}`"))?;
    if !PAGE_SIZES.contains(&page_size) || page > MAX_PAGE {
        return Err("a page is 25, 50 or 100 rows, up to page 10000".into());
    }
    let columns: Vec<String> = found.columns.iter().map(|c| c.name.clone()).collect();
    if columns.is_empty() {
        return Err(format!("table `{table}` has no columns"));
    }
    let mut order = Vec::new();
    if let Some(sort) = sort {
        if !columns.iter().any(|c| c == sort) {
            return Err(format!("table `{table}` has no column `{sort}`"));
        }
        let direction = if descending { " DESC" } else { "" };
        order.push(format!("{}{direction} NULLS LAST", ident(sort)));
    }
    order.extend(
        found
            .primary_key
            .iter()
            .filter(|key| sort != Some(key.as_str()))
            .map(|key| ident(key)),
    );
    let order = match order.is_empty() {
        true => String::new(),
        false => format!(" ORDER BY {}", order.join(", ")),
    };
    let select: Vec<String> = columns
        .iter()
        .map(|c| format!("{}::text", ident(c)))
        .collect();
    Ok((
        format!(
            "SELECT {} FROM {}{order} LIMIT {} OFFSET {}",
            select.join(", "),
            qualified(name),
            page_size + 1,
            page * page_size
        ),
        columns,
    ))
}

/// A row of `table` read from parameter `$n`, a JSON object of column values. PostgreSQL
/// converts each value to its column's type, so no statement spells a type or a value.
fn record(table: &Name, n: usize) -> String {
    format!(
        "jsonb_populate_record(NULL::{}, ${n}::text::jsonb)",
        qualified(table)
    )
}

fn find<'a>(tables: &'a BTreeMap<Name, Table>, table: &str) -> Result<(&'a Name, &'a Table)> {
    tables
        .iter()
        .find(|(name, _)| shown(name) == table)
        .ok_or_else(|| format!("the database has no table `{table}`"))
}

/// The statement of one record change: `insert` takes the new values as `$1`; `update` the
/// changed values as `$1` and the key as `$2`; `delete` the key as `$1`. A row is found by
/// its whole primary key, so a table without one is changed in the console instead.
pub fn write_query(
    tables: &BTreeMap<Name, Table>,
    table: &str,
    change: &str,
    columns: &[String],
) -> Result<String> {
    let (name, found) = find(tables, table)?;
    if let Some(unknown) = columns
        .iter()
        .find(|c| !found.columns.iter().any(|known| &known.name == *c))
    {
        return Err(format!("table `{table}` has no column `{unknown}`"));
    }
    let list = |names: &[String]| {
        names
            .iter()
            .map(|c| ident(c))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let at = |n: usize| {
        if found.primary_key.is_empty() {
            return Err(format!(
                "table `{table}` has no primary key to find one row by; change it in the SQL console"
            ));
        }
        let key = list(&found.primary_key);
        Ok(format!(
            "WHERE ({key}) = (SELECT {key} FROM {})",
            record(name, n)
        ))
    };
    let (target, set) = (qualified(name), list(columns));
    match change {
        "insert" if columns.is_empty() => Ok(format!("INSERT INTO {target} DEFAULT VALUES")),
        "insert" => Ok(format!(
            "INSERT INTO {target} ({set}) SELECT {set} FROM {}",
            record(name, 1)
        )),
        "update" if columns.is_empty() => Err("nothing was changed".into()),
        "update" => Ok(format!(
            "UPDATE {target} SET ({set}) = (SELECT {set} FROM {}) {}",
            record(name, 1),
            at(2)?
        )),
        "delete" => Ok(format!("DELETE FROM {target} {}", at(1)?)),
        _ => Err("a record change is insert, update or delete".into()),
    }
}

/// The form's values as the JSON object [`record`] reads. A value is text as PostgreSQL
/// prints it or null; a JSON column's text is the JSON itself.
fn record_json(found: &Table, values: &Value) -> Result<(Vec<String>, String)> {
    let mut object = serde_json::Map::new();
    let empty = serde_json::Map::new();
    let values = match values {
        Value::Null => &empty,
        other => other
            .as_object()
            .ok_or("values are an object of column values")?,
    };
    for (column, value) in values {
        let json = found
            .columns
            .iter()
            .any(|c| &c.name == column && matches!(c.ty.as_str(), "json" | "jsonb"));
        let value = match value {
            Value::Null => Value::Null,
            Value::String(text) if json => {
                serde_json::from_str(text).map_err(|e| format!("`{column}` is not JSON: {e}"))?
            }
            Value::String(text) => text.as_str().into(),
            _ => return Err(format!("`{column}` is text or null")),
        };
        object.insert(column.clone(), value);
    }
    Ok((
        object.keys().cloned().collect(),
        Value::Object(object).to_string(),
    ))
}

/// The one statement behind a graph: a recursive walk from the start rows along foreign
/// keys, a step a hop. Each row is a record (table, row, key) and the reference it was
/// reached by, from the row that holds the foreign key to the row it names. `key` is the SQL
/// expression of the start record's key as JSON, a parameter or a quoted literal, placed at
/// its one position; without it the table's first rows start the walk.
pub fn graph_query(
    tables: &BTreeMap<Name, Table>,
    table: &str,
    key: Option<&str>,
    hops: u64,
    outbound: bool,
    inbound: bool,
) -> Result<String> {
    let (start, found) = find(tables, table)?;
    if hops == 0 || hops > MAX_HOPS {
        return Err(format!("a graph follows 1 to {MAX_HOPS} hops"));
    }
    let list = |alias: &str, names: &[String]| {
        names
            .iter()
            .map(|c| format!("{alias}.{}", ident(c)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    // A record's identity: its primary key values, or the whole row without one.
    let key_of = |t: &Name, alias: &str| match tables[t].primary_key.as_slice() {
        [] => format!("jsonb_build_array(to_jsonb({alias}))"),
        key => format!("jsonb_build_array({})", list(alias, key)),
    };
    let key_in = |t: &Name| match tables[t].primary_key.as_slice() {
        [] => "jsonb_build_array(w.rec)".to_string(),
        key => format!(
            "jsonb_build_array({})",
            key.iter()
                .map(|c| format!("w.rec -> {}", crate::literal(c)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let named = |t: &Name| format!("{}::text", crate::literal(&shown(t)));
    let first = match (key, found.primary_key.as_slice()) {
        (Some(_), []) => return Err(format!("table `{table}` has no primary key to start from")),
        (Some(value), key) => format!(
            "WHERE ({}) = (SELECT {} FROM jsonb_populate_record(NULL::{}, {value}) r)",
            list("t", key),
            list("r", key),
            qualified(start)
        ),
        (None, []) => format!("LIMIT {GRAPH_FAN}"),
        (None, key) => format!("ORDER BY {} LIMIT {GRAPH_FAN}", list("t", key)),
    };
    let none = "NULL::text, NULL::jsonb, NULL::text, NULL::jsonb, NULL::text";
    let start_rows = format!(
        "SELECT {}, to_jsonb(t), {}, 0, {none}\n  FROM (SELECT * FROM {} t {first}) t",
        named(start),
        key_of(start, "t"),
        qualified(start)
    );
    let mut steps = Vec::new();
    for (child, definition) in tables {
        for key in &definition.foreign_keys {
            let parent = &key.parent;
            if !tables.contains_key(parent) {
                continue;
            }
            let label = crate::literal(&key.columns.join(", "));
            let ends = |from: String, to: String| {
                format!(
                    "{}, {from}, {}, {to}, {label}::text",
                    named(child),
                    named(parent)
                )
            };
            // `w` is the row that holds the foreign key: step to the row it names.
            if outbound {
                steps.push(format!(
                    "SELECT {}, to_jsonb(t), {}, {}\n      FROM {} t\n      WHERE w.tbl = {} AND ({}) = (SELECT {} FROM jsonb_populate_record(NULL::{}, w.rec) r)",
                    named(parent),
                    key_of(parent, "t"),
                    ends(key_in(child), key_of(parent, "t")),
                    qualified(parent),
                    named(child),
                    list("t", &key.parent_columns),
                    list("r", &key.columns),
                    qualified(child),
                ));
            }
            // `w` is the row a foreign key names: step to the rows that hold it.
            if inbound {
                steps.push(format!(
                    "(SELECT {}, to_jsonb(t), {}, {}\n      FROM {} t\n      WHERE w.tbl = {} AND ({}) = (SELECT {} FROM jsonb_populate_record(NULL::{}, w.rec) r)\n      LIMIT {})",
                    named(child),
                    key_of(child, "t"),
                    ends(key_of(child, "t"), key_in(parent)),
                    qualified(child),
                    named(parent),
                    list("t", &key.columns),
                    list("r", &key.parent_columns),
                    qualified(parent),
                    GRAPH_FAN + 1,
                ));
            }
        }
    }
    let columns = "tbl, rec::text, id::text, from_tbl, from_id::text, to_tbl, to_id::text, label";
    if steps.is_empty() {
        return Ok(format!(
            "WITH walk(tbl, rec, id, depth, from_tbl, from_id, to_tbl, to_id, label) AS (\n  {start_rows}\n)\nSELECT {columns} FROM walk"
        ));
    }
    Ok(format!(
        "WITH RECURSIVE walk(tbl, rec, id, depth, from_tbl, from_id, to_tbl, to_id, label) AS (\n  {start_rows}\n  UNION\n  SELECT n.tbl, n.rec, n.id, w.depth + 1, n.from_tbl, n.from_id, n.to_tbl, n.to_id, n.label\n  FROM walk w\n  CROSS JOIN LATERAL (\n    {}\n  ) n(tbl, rec, id, from_tbl, from_id, to_tbl, to_id, label)\n  WHERE w.depth < {hops}\n)\nSELECT {columns} FROM walk LIMIT {}",
        steps.join("\n    UNION ALL\n    "),
        GRAPH_ROWS + 1
    ))
}

/// The generated clients' reading of the same graph, as TypeScript and as Go. A client
/// walks a graph with `reach`, over the traversals a model declares on edge models; plain
/// foreign keys are relations, read with `include` (TypeScript) or a loader (Go). `None`
/// when no model of the schema is stored in the table.
pub fn client_query(
    schema: &Schema,
    table: &str,
    key: Option<&serde_json::Map<String, Value>>,
    hops: u64,
    outbound: bool,
    inbound: bool,
) -> Option<(String, String)> {
    let model = schema
        .models
        .iter()
        .find(|m| table == m.table || table == format!("{}.{}", m.namespace, m.table))?;
    let upper = |name: &str| {
        let mut letters = name.chars();
        letters
            .next()
            .map(|first| first.to_uppercase().chain(letters).collect::<String>())
            .unwrap_or_default()
    };
    let lower = |name: &str| {
        let mut letters = name.chars();
        letters
            .next()
            .map(|first| first.to_lowercase().chain(letters).collect::<String>())
            .unwrap_or_default()
    };
    // Relations to include from `at`, nested until the hops run out.
    fn include(
        schema: &Schema,
        at: &udb_schema::Model,
        left: u64,
        outbound: bool,
        inbound: bool,
        depth: usize,
        from: Option<&str>,
    ) -> String {
        let pad = "  ".repeat(depth);
        at.relations()
            .filter(|(_, r)| if r.owns_key() { outbound } else { inbound })
            // Not straight back to the model this one was reached from.
            .filter(|(_, r)| from != Some(r.model.as_str()) || r.model == at.name)
            .map(|(name, r)| {
                let inner = schema
                    .models
                    .iter()
                    .find(|m| m.name == r.model)
                    .filter(|_| left > 1)
                    .map(|target| {
                        include(
                            schema,
                            target,
                            left - 1,
                            outbound,
                            inbound,
                            depth + 2,
                            Some(&at.name),
                        )
                    })
                    .unwrap_or_default();
                match inner.is_empty() {
                    true => format!("{pad}  {name}: true,\n"),
                    false => format!(
                        "{pad}  {name}: {{\n{pad}    include: {{\n{inner}{pad}    }},\n{pad}  }},\n"
                    ),
                }
            })
            .collect()
    }
    // A value as both languages write it: a number bare, anything else a quoted string.
    let value = |field: &str, text: &Value| -> String {
        let numeric = model
            .scalar(field)
            .is_some_and(|s| matches!(udb_schema::type_name(&s.ty).as_str(), "Int" | "Float"));
        match text.as_str() {
            Some(text) if numeric && text.parse::<f64>().is_ok() => text.to_string(),
            _ => text.to_string(),
        }
    };
    // The request names columns; the clients name fields.
    let filter: Option<Vec<(String, String)>> = key.map(|key| {
        key.iter()
            .filter_map(|(column, text)| {
                let field = model.scalars().find(|(_, s)| &s.column == column)?.0;
                Some((field.to_string(), value(field, text)))
            })
            .collect()
    });
    let relations: Vec<&str> = model
        .relations()
        .filter(|(_, r)| if r.owns_key() { outbound } else { inbound })
        .map(|(name, _)| name)
        .collect();
    // The start record's key for `reach`: written out, or the first record read.
    let start = |each: &dyn Fn(&str) -> String| -> Vec<String> {
        model
            .primary_key
            .iter()
            .map(|f| {
                filter
                    .as_ref()
                    .and_then(|pairs| pairs.iter().find(|(field, _)| field == f))
                    .map(|(_, value)| value.clone())
                    .unwrap_or_else(|| each(f))
            })
            .collect()
    };
    // A traversal that ends on another model cannot be walked on from there.
    let steps = |t: &udb_schema::Traversal| if t.model == model.name { hops } else { 1 };
    // Models the relations lead to within the hops, nearest first, that declare traversals
    // of their own: the edge models the graph walks through on the way.
    let mut near: Vec<(&udb_schema::Model, u64, &str)> = Vec::new();
    let mut seen = vec![model.name.as_str()];
    let mut frontier = vec![model];
    for distance in 1..=hops {
        let mut next = Vec::new();
        for at in frontier {
            for (via, r) in at
                .relations()
                .filter(|(_, r)| if r.owns_key() { outbound } else { inbound })
            {
                let Some(target) = schema.models.iter().find(|m| m.name == r.model) else {
                    continue;
                };
                if !seen.contains(&target.name.as_str()) {
                    seen.push(&target.name);
                    next.push(target);
                    if !target.traversals.is_empty() {
                        near.push((target, distance, via));
                    }
                }
            }
        }
        frontier = next;
    }
    let why = match (model.traversals.is_empty(), near.is_empty()) {
        (true, true) => format!(
            "// {} declares no traversal over an edge model, and neither does a model\n// within {hops} hop{}: there is nothing to reach. Its foreign keys are relations.\n",
            model.name,
            if hops == 1 { "" } else { "s" }
        ),
        (true, false) => format!(
            "// {} declares no traversal over an edge model: its foreign keys are\n// relations. The models they lead to are reached below.\n",
            model.name
        ),
        (false, _) => "// Graph: traversals over edge models, from one record's key.\n".to_string(),
    };
    // What `reach` on a model the relations led to looks like, in each language.
    let further =
        |call: &dyn Fn(&udb_schema::Model, &udb_schema::Traversal, u64) -> String| -> String {
            near.iter()
                .map(|(at, distance, via)| {
                    let left = hops - distance;
                    // A model the graph ends on has no hop left: its reach is the next step.
                    let then = match left {
                        0 => "The graph ends there; to walk on from each one",
                        _ => "From each one the query reads",
                    };
                    format!(
                        "// Graph: {} is {distance} hop{} away through `{via}`. {then}:\n{}\n",
                        at.name,
                        if *distance == 1 { "" } else { "s" },
                        at.traversals
                            .iter()
                            .map(|t| call(at, t, if t.model == at.name { left.max(1) } else { 1 }))
                            .collect::<String>()
                    )
                })
                .collect()
        };

    let name = lower(&model.name);
    let mut ts = why.clone();
    let from = start(&|f| format!("records[0].{f}")).join(", ");
    for t in &model.traversals {
        ts.push_str(&format!(
            "const {} = await db.{name}.reach.{}([{from}], {{ hops: {} }});\n",
            t.name,
            t.name,
            steps(t)
        ));
    }
    if !model.traversals.is_empty() {
        ts.push_str("\n// Relations: the foreign keys of the same records.\n");
    }
    let included = include(schema, model, hops, outbound, inbound, 1, None);
    let included = match included.is_empty() {
        true => String::new(),
        false => format!("  include: {{\n{included}  }},\n"),
    };
    let head = match &filter {
        Some(pairs) => format!(
            "  where: {{ {} }},\n",
            pairs
                .iter()
                .map(|(f, v)| format!("{f}: {v}"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        None => {
            let order: Vec<String> = model
                .primary_key
                .iter()
                .map(|f| format!("{f}: \"asc\""))
                .collect();
            match order.is_empty() {
                true => format!("  take: {GRAPH_FAN},\n"),
                false => format!(
                    "  orderBy: {{ {} }},\n  take: {GRAPH_FAN},\n",
                    order.join(", ")
                ),
            }
        }
    };
    let read = format!("const records = await db.{name}.findMany({{\n{head}{included}}});\n");
    // `reach` from the first record needs the records first.
    let ts = match (filter.is_some(), model.traversals.is_empty()) {
        (false, false) => format!("{read}\n{ts}").replacen(
            "\n// Relations: the foreign keys of the same records.\n",
            "",
            1,
        ),
        _ => format!("{ts}{read}"),
    };

    let package = schema
        .generators
        .iter()
        .find(|g| g.provider == "go")
        .and_then(|g| g.options.get("package").cloned())
        .unwrap_or_else(|| "db".into());
    let db = if package == "db" { "client" } else { "db" };
    let (model_name, cols) = (
        upper(&model.name),
        format!("{package}.{}Cols", upper(&model.name)),
    );
    let query = match &filter {
        Some(pairs) => {
            let mut conditions = pairs
                .iter()
                .map(|(f, v)| format!("{cols}.{}.Eq({v})", upper(f)));
            let first = conditions
                .next()
                .unwrap_or_else(|| format!("{package}.All()"));
            let rest: String = conditions.map(|c| format!(".\n\t\tAnd({c})")).collect();
            format!("\tWhere: {first}{rest},\n")
        }
        None => {
            let order: Vec<String> = model
                .primary_key
                .iter()
                .map(|f| format!("{cols}.{}.Asc()", upper(f)))
                .collect();
            match order.is_empty() {
                true => format!("\tLimit: {GRAPH_FAN},\n"),
                false => format!(
                    "\tOrderBy: []{package}.OrderBy{{{}}},\n\tLimit:   {GRAPH_FAN},\n",
                    order.join(", ")
                ),
            }
        }
    };
    let read =
        format!("records, err := {db}.{model_name}.FindMany(ctx, {package}.Query{{\n{query}}})\n");
    let mut loads: String = relations
        .iter()
        .map(|r| format!("err = {db}.Load{model_name}{}(ctx, records)\n", upper(r)))
        .collect();
    if hops > 1 && !relations.is_empty() {
        loads.push_str("// A further hop: call the loaders of the records just loaded.\n");
    }
    let from = start(&|f| format!("records[0].{}", upper(f))).join(", ");
    let reaches: String = model
        .traversals
        .iter()
        .map(|t| {
            format!(
                "{}, err := {db}.Reach{model_name}{}(ctx, {from}, {})\n",
                t.name,
                upper(&t.name),
                steps(t)
            )
        })
        .collect();
    let go = match (filter.is_some(), model.traversals.is_empty()) {
        (_, true) => format!("{why}{read}{loads}"),
        (true, false) => format!(
            "{why}{reaches}\n// Relations: the foreign keys of the same records.\n{read}{loads}"
        ),
        (false, false) => format!("{read}{loads}\n{why}{reaches}"),
    };
    let key_of = |at: &udb_schema::Model, field: &dyn Fn(&str) -> String| {
        at.primary_key
            .iter()
            .map(|f| format!("{}.{}", lower(&at.name), field(f)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    // The graph part goes first, right under the opening comment, where it is seen.
    let lead = |text: String, far: String| match text.strip_prefix(why.as_str()) {
        Some(rest) => format!("{why}{far}{rest}"),
        None => format!("{text}\n{far}"),
    };
    let ts = lead(
        ts,
        further(&|at, t, left| {
            format!(
                "const {} = await db.{}.reach.{}([{}], {{ hops: {left} }});\n",
                t.name,
                lower(&at.name),
                t.name,
                key_of(at, &|f| f.to_string())
            )
        }),
    );
    let go = lead(
        go,
        further(&|at, t, left| {
            format!(
                "{}, err := {db}.Reach{}{}(ctx, {}, {left})\n",
                t.name,
                upper(&at.name),
                upper(&t.name),
                key_of(at, &|f| upper(f))
            )
        }),
    );
    Some((ts, go))
}

/// A console line as Redis arguments: words, with `"…"` and `'…'` holding spaces. Inside
/// double quotes `\"`, `\\`, `\n`, `\r` and `\t` are escapes.
pub fn redis_args(line: &str) -> Result<Vec<String>> {
    let (mut args, mut current, mut open) = (Vec::new(), String::new(), false);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' | '\'' => {
                open = true;
                loop {
                    match chars.next() {
                        None => return Err(format!("a {c} quote is not closed")),
                        Some(end) if end == c => break,
                        Some('\\') if c == '"' => current.push(match chars.next() {
                            Some('n') => '\n',
                            Some('r') => '\r',
                            Some('t') => '\t',
                            Some(other) => other,
                            None => return Err("a \" quote is not closed".into()),
                        }),
                        Some(other) => current.push(other),
                    }
                }
            }
            c if c.is_whitespace() => {
                if open || !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                    open = false;
                }
            }
            c => current.push(c),
        }
    }
    if open || !current.is_empty() {
        args.push(current);
    }
    match args.first() {
        None => Err("write a Redis command, such as HGETALL task:1".into()),
        Some(command) if REFUSED.contains(&command.to_ascii_uppercase().as_str()) => Err(format!(
            "{} would change or block the connection the Studio shares; use redis-cli for it",
            command.to_ascii_uppercase()
        )),
        Some(_) => Ok(args),
    }
}

/// A reply inside another reply, as one line of text.
fn reply_text(reply: &Reply) -> Value {
    fn nested(reply: &Reply) -> Value {
        match reply {
            Reply::Nil => Value::Null,
            Reply::Int(n) => json!(n),
            Reply::Text(text) => json!(text),
            Reply::Array(items) => items.iter().map(nested).collect(),
        }
    }
    match reply {
        Reply::Nil => Value::Null,
        Reply::Int(n) => cell(Some(&n.to_string())),
        Reply::Text(text) => cell(Some(text)),
        array => cell(Some(&nested(array).to_string())),
    }
}

/// A reply as the rows the console shows: an array is a numbered list.
fn reply_rows(reply: &Reply) -> (Vec<&'static str>, Vec<Vec<Value>>, bool) {
    match reply {
        Reply::Array(items) => (
            vec!["#", "value"],
            items
                .iter()
                .take(MAX_ROWS)
                .enumerate()
                .map(|(i, item)| vec![json!((i + 1).to_string()), reply_text(item)])
                .collect(),
            items.len() > MAX_ROWS,
        ),
        scalar => (vec!["result"], vec![vec![reply_text(scalar)]], false),
    }
}

struct Source {
    name: String,
    redis: bool,
    /// The datasource's own part of the schema.
    part: Schema,
    /// The variable that holds its URL.
    url_env: String,
}

pub struct Session {
    sources: Vec<Source>,
    postgres: BTreeMap<String, Client>,
    redis: BTreeMap<String, Redis>,
    /// What `catalog` last read, which is what `browse` may name.
    tables: BTreeMap<String, BTreeMap<Name, Table>>,
}

impl Session {
    pub fn open(file: &str) -> Result<Self> {
        let source = std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
        let schema =
            udb_schema::parse_at(&source, Path::new(file)).map_err(|e| format!("{file}:{e}"))?;
        let sources = match schema.datasources.is_empty() {
            true => vec![Source {
                name: DEFAULT.into(),
                redis: false,
                part: schema.clone(),
                url_env: "DATABASE_URL".into(),
            }],
            false => schema
                .datasources
                .iter()
                .map(|d| Source {
                    name: d.name.clone(),
                    redis: d.provider == udb_schema::Provider::Redis,
                    part: schema.narrow(&d.name),
                    // DATABASE_URL would name none of several in particular.
                    url_env: match (&d.url_env, schema.datasources.len()) {
                        (Some(name), _) => name.clone(),
                        (None, 1) => "DATABASE_URL".into(),
                        (None, _) => String::new(),
                    },
                })
                .collect(),
        };
        Ok(Session {
            sources,
            postgres: BTreeMap::new(),
            redis: BTreeMap::new(),
            tables: BTreeMap::new(),
        })
    }

    fn source(&self, request: &Value) -> Result<&Source> {
        let name = request["datasource"].as_str().unwrap_or_default();
        self.sources
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| format!("the schema declares no datasource `{name}`"))
    }

    fn url(source: &Source) -> Result<String> {
        if source.url_env.is_empty() {
            return Err(format!(
                "datasource `{}` needs `url env(\"NAME\")`: the schema has several, so DATABASE_URL names none of them",
                source.name
            ));
        }
        std::env::var(&source.url_env).map_err(|_| {
            format!(
                "datasource `{}` reads its URL from {}, which is not set; set it and start the Studio again",
                source.name, source.url_env
            )
        })
    }

    /// The datasource's connection, made on first use and again after it broke.
    fn postgres(&mut self, name: &str) -> Result<&mut Client> {
        if self.postgres.get(name).is_some_and(|c| c.is_closed()) {
            self.postgres.remove(name);
        }
        if !self.postgres.contains_key(name) {
            let source = self
                .sources
                .iter()
                .find(|s| s.name == name)
                .ok_or("no such datasource")?;
            let mut client = introspect::connect(&Self::url(source)?)?;
            let caps = introspect::caps(&mut client)?;
            if !source.part.datasources.is_empty() {
                introspect::check_version(&source.part, &caps)?;
            }
            self.postgres.insert(name.into(), client);
        }
        Ok(self.postgres.get_mut(name).expect("inserted above"))
    }

    /// Runs `work` on the datasource's Redis connection. A failure drops the connection, so
    /// a timed-out or half-read reply never answers the next command.
    fn redis<T>(&mut self, name: &str, work: impl FnOnce(&mut Redis) -> Result<T>) -> Result<T> {
        if !self.redis.contains_key(name) {
            let source = self
                .sources
                .iter()
                .find(|s| s.name == name)
                .ok_or("no such datasource")?;
            self.redis
                .insert(name.into(), Redis::connect(&Self::url(source)?)?);
        }
        let result = work(self.redis.get_mut(name).expect("inserted above"));
        // Reconnecting is cheap; telling a server's error reply from a broken stream is not.
        if result.is_err() {
            self.redis.remove(name);
        }
        result
    }

    fn sources(&self) -> Value {
        let sources: Vec<Value> = self
            .sources
            .iter()
            .map(|s| {
                let declared = s.part.datasource();
                json!({
                    "name": s.name,
                    "provider": if s.redis { "redis" } else { "postgresql" },
                    "versions": declared.map(|d| d.versions.clone()).unwrap_or_default(),
                    "url_env": s.url_env,
                    "configured": !s.url_env.is_empty() && std::env::var_os(&s.url_env).is_some(),
                    "models": s.part.models.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({"kind": "Sources", "sources": sources})
    }

    fn catalog(&mut self, request: &Value) -> Result<Value> {
        let source = self.source(request)?;
        let name = source.name.clone();
        if source.redis {
            // A model is the hashes under its key prefix; the schema file is their catalog.
            let tables: Vec<Value> = source
                .part
                .models
                .iter()
                .map(|m| {
                    let columns: Vec<Value> = m
                        .scalars()
                        .map(|(field, s)| json!({"name": field, "data_type": udb_schema::type_name(&s.ty), "nullable": s.nullable}))
                        .collect();
                    json!({
                        "name": m.table, "model": m.name, "columns": columns,
                        "primary_key": m.primary_key, "foreign_keys": [], "storage": "Durable",
                        "ttl": m.ttl,
                    })
                })
                .collect();
            return Ok(json!({"kind": "Catalog", "tables": tables}));
        }
        let models: BTreeMap<String, String> = source
            .part
            .models
            .iter()
            .map(|m| (m.table.clone(), m.name.clone()))
            .collect();
        let state = introspect::state(self.postgres(&name)?)?;
        let enums: Vec<Value> = state
            .enums
            .iter()
            .map(|(name, values)| json!({"name": name, "values": values}))
            .collect();
        let live = state.tables;
        let tables: Vec<Value> = live
            .iter()
            .map(|(table, found)| {
                let columns: Vec<Value> = found
                    .columns
                    .iter()
                    .map(|c| json!({"name": c.name, "data_type": c.ty, "nullable": c.nullable}))
                    .collect();
                let keys: Vec<Value> = found
                    .foreign_keys
                    .iter()
                    .map(|k| json!({"columns": k.columns, "parent_table": shown(&k.parent), "parent_columns": k.parent_columns}))
                    .collect();
                let storage = match found.unlogged {
                    true => StoragePolicy::MemoryOnly,
                    false => StoragePolicy::Durable,
                };
                json!({
                    "name": shown(table), "namespace": table.0, "columns": columns,
                    "model": (table.0 == "public").then(|| models.get(&table.1)).flatten(),
                    "primary_key": found.primary_key, "foreign_keys": keys, "storage": storage,
                    // udb's own bookkeeping, such as the migration history.
                    "system": table.1.starts_with("_udb_"),
                })
            })
            .collect();
        self.tables.insert(name, live);
        Ok(json!({"kind": "Catalog", "tables": tables, "enums": enums}))
    }

    fn browse(&mut self, request: &Value) -> Result<Value> {
        let source = self.source(request)?;
        let (name, redis) = (source.name.clone(), source.redis);
        let table = request["table"]
            .as_str()
            .ok_or("browse needs a table")?
            .to_string();
        let page = request["page"].as_u64().unwrap_or(0);
        let page_size = request["page_size"].as_u64().unwrap_or(PAGE_SIZES[0]);
        if redis {
            return self.browse_keys(&name, &table, page, page_size);
        }
        if !self.tables.contains_key(&name) {
            self.catalog(request)?;
        }
        let (query, columns) = browse_query(
            &self.tables[&name],
            &table,
            page,
            page_size,
            request["sort"].as_str(),
            request["descending"].as_bool().unwrap_or(false),
        )?;
        let found = sql(self.postgres(&name)?.query(&query, &[]))?;
        let rows: Vec<Vec<Value>> = found
            .iter()
            .take(page_size as usize)
            .map(|row| {
                (0..columns.len())
                    .map(|i| cell(row.get::<_, Option<&str>>(i)))
                    .collect()
            })
            .collect();
        Ok(
            json!({"kind": "Rows", "columns": columns, "rows": rows, "more": found.len() > page_size as usize}),
        )
    }

    /// One page of a Redis model: the hashes under its prefix, as `SCAN` finds them. `SCAN`
    /// has no order and no offset, so a page is counted from the start of the scan.
    fn browse_keys(&mut self, name: &str, table: &str, page: u64, page_size: u64) -> Result<Value> {
        if !PAGE_SIZES.contains(&page_size) || page > MAX_PAGE {
            return Err("a page is 25, 50 or 100 rows, up to page 10000".into());
        }
        let source = self
            .sources
            .iter()
            .find(|s| s.name == name)
            .ok_or("no such datasource")?;
        let model = source
            .part
            .models
            .iter()
            .find(|m| m.table == table)
            .ok_or_else(|| format!("datasource `{name}` has no model stored as `{table}`"))?;
        let fields: Vec<String> = model
            .scalars()
            .map(|(field, _)| field.to_string())
            .collect();
        let (skip, want) = ((page * page_size) as usize, page_size as usize + 1);
        let prefix = format!("{table}:");
        self.redis(name, |redis| {
            let (mut keys, mut cursor, mut seen) = (Vec::new(), "0".to_string(), 0usize);
            loop {
                let reply = redis.command(&["SCAN", &cursor, "MATCH", &format!("{prefix}*"), "COUNT", "500"])?;
                let [next, batch] = reply.items() else {
                    return Err("Redis: SCAN answered in an unexpected shape".into());
                };
                keys.extend(batch.items().iter().filter_map(Reply::text).map(str::to_string));
                seen += batch.items().len().max(1);
                cursor = next.text().unwrap_or("0").to_string();
                if cursor == "0" || keys.len() >= skip + want || seen >= MAX_SCAN {
                    break;
                }
            }
            let scanned_out = cursor != "0" && keys.len() < skip + want;
            let more = keys.len() > skip + want - 1;
            let mut rows = Vec::new();
            for key in keys.iter().skip(skip).take(want - 1) {
                let hash = redis.command(&["HGETALL", key])?;
                let stored: BTreeMap<&str, &str> = hash
                    .items()
                    .chunks(2)
                    .filter_map(|pair| Some((pair.first()?.text()?, pair.get(1)?.text()?)))
                    .collect();
                // -1 is a key without an expiry; -2 one that expired since the scan.
                let ttl = match redis.command(&["TTL", key])? {
                    Reply::Int(seconds) if seconds >= 0 => cell(Some(&seconds.to_string())),
                    _ => Value::Null,
                };
                let mut row = vec![cell(key.strip_prefix(&prefix)), ttl];
                row.extend(fields.iter().map(|f| cell(stored.get(f.as_str()).copied())));
                rows.push(row);
            }
            let mut columns = vec!["key".to_string(), "ttl".to_string()];
            columns.extend(fields.iter().cloned());
            Ok(json!({
                "kind": "Rows", "columns": columns, "rows": rows, "more": more,
                "note": scanned_out.then(|| format!("stopped after looking through {MAX_SCAN} keys")),
            }))
        })
    }

    /// One console entry: SQL statements for PostgreSQL, one command for Redis.
    fn query(&mut self, request: &Value) -> Result<Value> {
        let source = self.source(request)?;
        let (name, redis) = (source.name.clone(), source.redis);
        let query = request["query"].as_str().ok_or("query needs text")?;
        if redis {
            let args = redis_args(query)?;
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            return self.redis(&name, |redis| {
                let reply = redis.command(&args)?;
                let (columns, rows, truncated) = reply_rows(&reply);
                Ok(json!({"kind": "Rows", "columns": columns, "rows": rows, "truncated": truncated}))
            });
        }
        // ponytail: the driver holds the whole result before the row limit applies. Read
        // through a portal if someone's SELECT of a huge table makes that matter.
        let messages = sql(self.postgres(&name)?.simple_query(query))?;
        let (mut columns, mut rows, mut affected, mut truncated) =
            (Vec::new(), Vec::new(), 0u64, false);
        for message in &messages {
            match message {
                // Each statement's result replaces the one before: the console shows the last.
                SimpleQueryMessage::RowDescription(described) => {
                    columns = described.iter().map(|c| c.name().to_string()).collect();
                    rows.clear();
                    truncated = false;
                }
                SimpleQueryMessage::Row(row) if rows.len() < MAX_ROWS => {
                    rows.push((0..row.len()).map(|i| cell(row.get(i))).collect::<Vec<_>>());
                }
                SimpleQueryMessage::Row(_) => truncated = true,
                SimpleQueryMessage::CommandComplete(count) => affected = *count,
                _ => {}
            }
        }
        // A statement that changed something invalidates what `browse` knows of the tables.
        self.tables.remove(&name);
        Ok(match columns.is_empty() {
            true => json!({"kind": "Done", "affected": affected}),
            false => {
                json!({"kind": "Rows", "columns": columns, "rows": rows, "truncated": truncated})
            }
        })
    }

    /// One record change from the data view's form, in a transaction that keeps it only
    /// when it changed exactly the one row.
    fn write(&mut self, request: &Value, change: &str) -> Result<Value> {
        let source = self.source(request)?;
        let (name, redis) = (source.name.clone(), source.redis);
        let table = request["table"]
            .as_str()
            .ok_or("a record change needs a table")?
            .to_string();
        // Several records are deleted together: every key removes its one row, or none goes.
        let keys: Vec<Value> = match request["keys"].as_array() {
            Some(keys) if change == "delete" && keys.len() <= 100 => keys.clone(),
            Some(_) => return Err("up to 100 records are deleted at once".into()),
            None => vec![request["key"].clone()],
        };
        if redis {
            // ponytail: Redis keys go one by one, not atomically; MULTI if that matters.
            for key in &keys {
                let mut one = request.clone();
                one["key"] = key.clone();
                self.write_hash(&name, &table, &one, change)?;
            }
            return Ok(json!({"kind": "Done", "affected": keys.len()}));
        }
        if !self.tables.contains_key(&name) {
            self.catalog(request)?;
        }
        let (_, found) = find(&self.tables[&name], &table)?;
        let (columns, values) = record_json(found, &request["values"])?;
        let keys = keys
            .iter()
            .map(|key| Ok(record_json(found, key)?.1))
            .collect::<Result<Vec<String>>>()?;
        let query = write_query(&self.tables[&name], &table, change, &columns)?;
        let mut work = sql(self.postgres(&name)?.transaction())?;
        for key in &keys {
            let affected = sql(match change {
                "insert" if columns.is_empty() => work.execute(&query, &[]),
                "insert" => work.execute(&query, &[&values]),
                "update" => work.execute(&query, &[&values, key]),
                _ => work.execute(&query, &[key]),
            })?;
            if affected != 1 {
                return Err(format!(
                    "a change matched {affected} rows, so nothing was changed"
                ));
            }
        }
        sql(work.commit())?;
        Ok(json!({"kind": "Done", "affected": keys.len()}))
    }

    /// A record change on a Redis model: its hash under `table:key`.
    fn write_hash(
        &mut self,
        name: &str,
        table: &str,
        request: &Value,
        change: &str,
    ) -> Result<Value> {
        let source = self
            .sources
            .iter()
            .find(|s| s.name == name)
            .ok_or("no such datasource")?;
        let model = source
            .part
            .models
            .iter()
            .find(|m| m.table == table)
            .ok_or_else(|| format!("datasource `{name}` has no model stored as `{table}`"))?;
        let ttl = model.ttl;
        let fields: Vec<&str> = model.scalars().map(|(field, _)| field).collect();
        let empty = serde_json::Map::new();
        let values = request["values"].as_object().unwrap_or(&empty);
        let (mut set, mut unset) = (Vec::new(), Vec::new());
        for (field, value) in values {
            if !fields.contains(&field.as_str()) {
                return Err(format!("model `{table}` has no field `{field}`"));
            }
            match value {
                Value::Null => unset.push(field.as_str()),
                Value::String(text) => set.extend([field.as_str(), text.as_str()]),
                _ => return Err(format!("`{field}` is text or null")),
            }
        }
        let id = request["key"]["key"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or("a record needs its key")?;
        let key = format!("{table}:{id}");
        self.redis(name, |redis| {
            let exists = redis.command(&["EXISTS", &key])? == Reply::Int(1);
            match change {
                "insert" if exists => return Err(format!("`{key}` already exists")),
                "insert" if set.is_empty() => return Err("a hash needs at least one field".into()),
                "update" | "delete" if !exists => return Err(format!("`{key}` is gone")),
                "delete" => {
                    redis.command(&["DEL", &key])?;
                }
                "insert" | "update" => {
                    if !set.is_empty() {
                        let mut args = vec!["HSET", key.as_str()];
                        args.extend(&set);
                        redis.command(&args)?;
                    }
                    if !unset.is_empty() {
                        let mut args = vec!["HDEL", key.as_str()];
                        args.extend(&unset);
                        redis.command(&args)?;
                    }
                    if let (true, Some(seconds)) = (change == "insert", ttl) {
                        redis.command(&["EXPIRE", &key, &seconds.to_string()])?;
                    }
                }
                _ => return Err("a record change is insert, update or delete".into()),
            }
            Ok(json!({"kind": "Done", "affected": 1}))
        })
    }

    /// The records around a start record, following foreign keys: `outbound` to the rows a
    /// record points at, `inbound` to the rows that point at it, up to [`MAX_HOPS`] steps.
    /// Without a start key the table's first rows start it. One statement reads it all.
    fn graph(&mut self, request: &Value) -> Result<Value> {
        let source = self.source(request)?;
        if source.redis {
            return Err("a Redis datasource has no foreign keys to follow".into());
        }
        let name = source.name.clone();
        let table = request["table"]
            .as_str()
            .ok_or("graph needs a table")?
            .to_string();
        let hops = request["hops"].as_u64().unwrap_or(1).clamp(1, MAX_HOPS);
        // Read again each time: a foreign key added since the last look is an edge.
        self.catalog(request)?;
        let tables = self.tables[&name].clone();
        let (_, found) = find(&tables, &table)?;
        let key = match request["key"].as_object().filter(|key| !key.is_empty()) {
            Some(_) => Some(record_json(found, &request["key"])?.1),
            None => None,
        };
        let client_text = client_query(
            &self
                .sources
                .iter()
                .find(|s| s.name == name)
                .ok_or("no such datasource")?
                .part,
            &table,
            request["key"].as_object().filter(|key| !key.is_empty()),
            hops,
            request["outbound"].as_bool().unwrap_or(true),
            request["inbound"].as_bool().unwrap_or(true),
        );
        let build = |start: Option<&str>| {
            graph_query(
                &tables,
                &table,
                start,
                hops,
                request["outbound"].as_bool().unwrap_or(true),
                request["inbound"].as_bool().unwrap_or(true),
            )
        };
        let query = build(key.as_ref().map(|_| "$1::text::jsonb"))?;
        // The preview is the same statement built with the start key written in as a quoted
        // literal at its one position, so it runs as shown.
        let statement = match &key {
            Some(key) => build(Some(&format!("{}::jsonb", crate::literal(key))))?,
            None => query.clone(),
        };
        let client = self.postgres(&name)?;
        let rows = sql(match &key {
            Some(key) => client.query(&query, &[key]),
            None => client.query(&query, &[]),
        })?;
        let json = |text: Option<&str>| -> Result<Value> {
            match text {
                Some(text) => serde_json::from_str(text).map_err(|e| format!("PostgreSQL: {e}")),
                None => Ok(Value::Null),
            }
        };
        let (mut nodes, mut edges) = (Vec::new(), Vec::<Value>::new());
        let mut seen: Vec<(String, Value)> = Vec::new();
        // How many rows one relationship has already added to one record.
        let mut fan: BTreeMap<String, usize> = BTreeMap::new();
        let mut partial = rows.len() > GRAPH_ROWS;
        for row in rows.iter().take(GRAPH_ROWS) {
            let (at, record) = (row.get::<_, &str>(0), json(row.get(1))?);
            let id = (at.to_string(), json(row.get(2))?);
            let edge = match row.get::<_, Option<&str>>(3) {
                None => None,
                Some(from_table) => Some(json!({
                    "from_table": from_table, "from": json(row.get(4))?,
                    "to_table": row.get::<_, &str>(5), "to": json(row.get(6))?,
                    "label": row.get::<_, &str>(7),
                })),
            };
            if !seen.contains(&id) {
                // The row that points at a record arrives through that record: count it there.
                let crowded = edge.as_ref().is_some_and(|edge| {
                    let count = fan
                        .entry(format!(
                            "{}{}{}{}",
                            edge["to_table"], edge["to"], edge["from_table"], edge["label"]
                        ))
                        .or_default();
                    *count += 1;
                    edge["from_table"] == at && edge["from"] == id.1 && *count > GRAPH_FAN
                });
                if crowded || seen.len() >= MAX_NODES {
                    partial = true;
                    continue;
                }
                let shown_row: serde_json::Map<String, Value> = record
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(column, value)| {
                        let text = match value {
                            Value::Null => None,
                            Value::String(text) => Some(text.clone()),
                            other => Some(other.to_string()),
                        };
                        (column.clone(), cell(text.as_deref()))
                    })
                    .collect();
                nodes.push(json!({"table": at, "key": id.1, "row": shown_row}));
                seen.push(id);
            }
            if let Some(edge) = edge {
                let end = |table: &str, key: &str| {
                    seen.iter()
                        .any(|(t, k)| *t == edge[table] && *k == edge[key])
                };
                if end("from_table", "from") && end("to_table", "to") && !edges.contains(&edge) {
                    edges.push(edge);
                }
            }
        }
        Ok(json!({
            "kind": "Graph", "nodes": nodes, "edges": edges, "partial": partial,
            "statements": [statement],
            "client": client_text.map(|(typescript, go)| json!({"typescript": typescript, "go": go})),
        }))
    }

    /// The diagrams `udb generate` writes for this datasource's part of the schema, as
    /// Mermaid text: entities, classes, use cases and one sequence a model with rules.
    fn diagrams(&self, request: &Value) -> Result<Value> {
        use udb_schema::diagram::{Format, Kind, generate};
        let source = self.source(request)?;
        let files =
            generate(&source.part, Format::Mermaid, &Kind::ALL).map_err(|e| e.to_string())?;
        let diagrams: Vec<Value> = files
            .iter()
            .map(|file| json!({"name": file.path.trim_end_matches(".mmd"), "source": file.body}))
            .collect();
        Ok(json!({"kind": "Diagrams", "diagrams": diagrams}))
    }

    fn stats(&mut self, request: &Value) -> Result<Value> {
        let source = self.source(request)?;
        let (name, redis) = (source.name.clone(), source.redis);
        let source_part = source.part.clone();
        let sample = match redis {
            true => stats::Sample::Redis(self.redis(&name, stats::redis)?),
            false => stats::Sample::Postgresql(Box::new({
                let declared = crate::cluster::declared_of(&source_part)?;
                stats::postgres(self.postgres(&name)?, declared.as_ref())?
            })),
        };
        Ok(json!({"kind": "Stats", "stats": sample}))
    }

    /// Answers one request. Every reply carries the request's id and how long it took.
    pub fn answer(&mut self, request: &Value) -> Value {
        let started = Instant::now();
        let result = match request["action"].as_str() {
            Some("sources") => Ok(self.sources()),
            Some("catalog") => self.catalog(request),
            Some("browse") => self.browse(request),
            Some("query") => self.query(request),
            Some("stats") => self.stats(request),
            Some(change @ ("insert" | "update" | "delete")) => self.write(request, change),
            Some("graph") => self.graph(request),
            Some("diagrams") => self.diagrams(request),
            _ => Err("unknown action".into()),
        };
        let mut reply = match result {
            Ok(reply) => reply,
            Err(error) => json!({"error": error}),
        };
        reply["ok"] = json!(reply.get("error").is_none());
        reply["request_id"] = request["request_id"].clone();
        reply["elapsed_ms"] = json!(started.elapsed().as_millis() as u64);
        reply
    }
}

/// Reads requests, one JSON object a line, and writes one reply line for each.
pub fn serve(file: &str, mut input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut session = Session::open(file)?;
    loop {
        let mut line = Vec::new();
        let read = std::io::Read::take(&mut input, MAX_REQUEST as u64 + 1)
            .read_until(b'\n', &mut line)
            .map_err(|e| e.to_string())?;
        if read == 0 {
            return Ok(());
        }
        if line.len() > MAX_REQUEST {
            return Err("a Studio request is at most 1 MiB".into());
        }
        let reply = match serde_json::from_slice::<Value>(&line) {
            Ok(request) if request.is_object() => session.answer(&request),
            _ => json!({"ok": false, "error": "a request is one JSON object on a line"}),
        };
        writeln!(output, "{reply}")
            .and_then(|()| output.flush())
            .map_err(|e| e.to_string())?;
    }
}

/// Where the web interface lives: `UDB_STUDIO_DIR`, else `studio/` of the checkout this
/// binary was built from.
fn directory() -> Result<PathBuf> {
    let directory = match std::env::var_os("UDB_STUDIO_DIR") {
        Some(directory) => PathBuf::from(directory),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("../../studio"),
    };
    match directory.join("server.ts").is_file() {
        true => Ok(directory),
        false => Err(format!(
            "the Studio's files are not at {}; set UDB_STUDIO_DIR to the studio directory",
            directory.display()
        )),
    }
}

/// Starts the web interface and waits for it. The schema is read first, so a mistake in it
/// is reported here and not in a browser.
pub fn launch(file: &str, port: u16, open: bool) -> Result<()> {
    Session::open(file)?;
    let directory = directory()?;
    let bun = |args: &[&str]| {
        std::process::Command::new("bun")
            .args(args)
            .current_dir(&directory)
            .status()
            .map_err(|e| format!("the Studio runs on Bun, which did not start ({e}); install it from https://bun.sh"))
    };
    if !directory.join("node_modules").is_dir()
        && !bun(&["install", "--frozen-lockfile"])?.success()
    {
        return Err("bun install failed in the Studio directory".into());
    }
    let label = file;
    let file = std::fs::canonicalize(file).map_err(|e| format!("{file}: {e}"))?;
    let bridge = std::env::current_exe().map_err(|e| e.to_string())?;
    let (file, bridge, port) = (
        file.to_string_lossy(),
        bridge.to_string_lossy(),
        port.to_string(),
    );
    let mut args = vec![
        "run",
        "server.ts",
        "--schema",
        &file,
        "--bridge",
        &bridge,
        "--port",
        &port,
        // The path as it was typed, for the start message.
        "--label",
        label,
    ];
    if open {
        args.push("--open");
    }
    match bun(&args)?.success() {
        true => Ok(()),
        false => Err("the Studio stopped with an error".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Column, ForeignKey};

    fn tables() -> BTreeMap<Name, Table> {
        let column = |name: &str| Column {
            name: name.into(),
            ty: "text".into(),
            nullable: true,
            default: None,
            was: None,
            noted: false,
            sequence: None,
            generated: false,
        };
        let orders = Table {
            columns: vec![column("id"), column("placed at"), column("we\"ird")],
            primary_key: vec!["id".into()],
            ..Table::default()
        };
        let logs = Table {
            columns: vec![column("line")],
            ..Table::default()
        };
        [
            (("public".to_string(), "orders".to_string()), orders),
            (("t_acme".to_string(), "logs".to_string()), logs),
        ]
        .into()
    }

    #[test]
    fn a_record_change_names_only_catalog_columns_and_finds_one_row_by_its_key() {
        let tables = tables();
        let record = "jsonb_populate_record(NULL::\"public\".\"orders\", $";
        assert_eq!(
            write_query(&tables, "orders", "update", &["we\"ird".into()]).unwrap(),
            format!(
                "UPDATE \"public\".\"orders\" SET (\"we\"\"ird\") = (SELECT \"we\"\"ird\" FROM {record}1::text::jsonb)) \
                 WHERE (\"id\") = (SELECT \"id\" FROM {record}2::text::jsonb))"
            )
        );
        assert_eq!(
            write_query(&tables, "orders", "delete", &[]).unwrap(),
            format!(
                "DELETE FROM \"public\".\"orders\" WHERE (\"id\") = (SELECT \"id\" FROM {record}1::text::jsonb))"
            )
        );
        assert_eq!(
            write_query(&tables, "t_acme.logs", "insert", &[]).unwrap(),
            "INSERT INTO \"t_acme\".\"logs\" DEFAULT VALUES"
        );
        for (table, change, columns) in [
            ("orders", "update", vec!["id = 1; --"]),
            ("orders", "update", vec![]),
            ("orders", "truncate", vec!["id"]),
            ("orders\"", "insert", vec!["id"]),
            // No primary key: no way to say which row.
            ("t_acme.logs", "update", vec!["line"]),
            ("t_acme.logs", "delete", vec![]),
        ] {
            let columns: Vec<String> = columns.into_iter().map(String::from).collect();
            assert!(
                write_query(&tables, table, change, &columns).is_err(),
                "{table} {change}"
            );
        }
        // A value is data: it travels as a parameter, and only a JSON column's text is parsed.
        let (columns, values) = record_json(
            &tables[&("public".into(), "orders".into())],
            &json!({"id": "1'; DROP", "placed at": null}),
        )
        .unwrap();
        assert_eq!(columns, ["id", "placed at"]);
        assert_eq!(values, r#"{"id":"1'; DROP","placed at":null}"#);
    }

    #[test]
    fn a_graph_is_one_statement_that_names_only_catalog_tables() {
        let mut tables = tables();
        let key = ForeignKey {
            name: "fk".into(),
            columns: vec!["we\"ird".into()],
            parent: ("public".into(), "orders".into()),
            parent_columns: vec!["id".into()],
            on_delete: 'r',
        };
        tables
            .get_mut(&("t_acme".to_string(), "logs".to_string()))
            .unwrap()
            .foreign_keys = vec![key];
        let both = graph_query(&tables, "orders", Some("$1::text::jsonb"), 2, true, true).unwrap();
        assert!(both.starts_with("WITH RECURSIVE walk("), "{both}");
        assert_eq!(both.matches("$1").count(), 1);
        // One step out along the key and one step in, each guarded by the table it leaves.
        assert!(both.contains("WHERE w.tbl = 't_acme.logs'::text AND (t.\"id\") = (SELECT r.\"we\"\"ird\" FROM jsonb_populate_record(NULL::\"t_acme\".\"logs\", w.rec) r)"), "{both}");
        assert!(both.contains("WHERE w.tbl = 'orders'::text AND (t.\"we\"\"ird\") = (SELECT r.\"id\" FROM jsonb_populate_record(NULL::\"public\".\"orders\", w.rec) r)\n      LIMIT 26)"), "{both}");
        assert!(both.contains("WHERE w.depth < 2") && both.ends_with("LIMIT 5001"));
        let out = graph_query(&tables, "orders", None, 1, true, false).unwrap();
        assert_eq!(out.matches("UNION ALL").count(), 0);
        assert!(
            out.contains("ORDER BY t.\"id\" LIMIT 25") && !out.contains("$1"),
            "{out}"
        );
        // Nothing to follow: the start rows alone, without recursion.
        let alone = graph_query(&tables, "orders", None, 1, false, false).unwrap();
        assert!(alone.starts_with("WITH walk("), "{alone}");
        for (table, key, hops) in [
            ("orders'; DROP TABLE orders; --", None, 1),
            ("orders", None, 0),
            ("orders", None, MAX_HOPS + 1),
            // No primary key to find the start record by.
            ("t_acme.logs", Some("$1::text::jsonb"), 1),
        ] {
            assert!(
                graph_query(&tables, table, key, hops, true, true).is_err(),
                "{table}"
            );
        }
    }

    #[test]
    fn the_client_query_walks_edge_models_by_traversal() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/store/schema.udb");
        let schema = udb_schema::parse_file(&path).unwrap();
        let key = json!({"id": "1"});
        let (ts, go) = client_query(&schema, "customers", key.as_object(), 2, true, true).unwrap();
        // Reach comes first. Customer to customer can go on; a wishlist ends on products.
        assert!(
            ts.starts_with("// Graph: traversals over edge models"),
            "{ts}"
        );
        assert!(
            ts.contains("db.customer.reach.following([1], { hops: 2 })"),
            "{ts}"
        );
        assert!(
            ts.contains("db.customer.reach.wishlist([1], { hops: 1 })"),
            "{ts}"
        );
        assert!(
            ts.contains("where: { id: 1 }") && ts.contains("    orders: {\n      include: {"),
            "{ts}"
        );
        // The Go client's own names: the generator block's package, a method a traversal.
        assert!(
            go.contains("following, err := db.ReachCustomerFollowing(ctx, 1, 2)"),
            "{go}"
        );
        assert!(
            go.contains("wishlist, err := db.ReachCustomerWishlist(ctx, 1, 1)"),
            "{go}"
        );
        assert!(go.contains("Where: store.CustomerCols.Id.Eq(1),"), "{go}");
        assert!(
            go.contains("err = db.LoadCustomerOrders(ctx, records)"),
            "{go}"
        );
        // Without a start key the records are read first, and reach starts from one of them.
        let (ts, go) = client_query(&schema, "customers", None, 1, true, true).unwrap();
        assert!(
            ts.starts_with("const records = await db.customer.findMany({"),
            "{ts}"
        );
        assert!(
            ts.contains("reach.following([records[0].id], { hops: 1 })"),
            "{ts}"
        );
        assert!(
            go.contains("db.ReachCustomerFollowing(ctx, records[0].Id, 1)"),
            "{go}"
        );
        // A model without a traversal still leads to ones that have them: categories hold
        // products, and a product is reached from over edge models with the hops left.
        let (ts, go) = client_query(&schema, "categories", None, 3, true, true).unwrap();
        assert!(ts.starts_with("// Category declares no traversal over an edge model: its foreign keys are\n// relations. The models they lead to are reached below.\n"), "{ts}");
        assert!(
            ts.contains(
                "relations. The models they lead to are reached below.\n// Graph: Product is 1 hop away through `products`. From each one the query reads:\n"
            ),
            "{ts}"
        );
        assert!(
            ts.contains("await db.product.reach.addOns([product.id], { hops: 2 });"),
            "{ts}"
        );
        assert!(
            ts.contains("await db.product.reach.suppliers([product.id], { hops: 1 });"),
            "{ts}"
        );
        assert!(
            go.contains("addOns, err := db.ReachProductAddOns(ctx, product.Id, 2)"),
            "{go}"
        );
        // One hop ends on the products: their reach is shown as the step after the graph.
        let (ts, go) = client_query(&schema, "categories", None, 1, true, true).unwrap();
        assert!(ts.contains("// Graph: Product is 1 hop away through `products`. The graph ends there; to walk on from each one:\n"), "{ts}");
        assert!(
            ts.contains("await db.product.reach.addOns([product.id], { hops: 1 });"),
            "{ts}"
        );
        assert!(
            go.contains("suppliers, err := db.ReachProductSuppliers(ctx, product.Id, 1)"),
            "{go}"
        );
        // Outbound only, a category leads to no model with a traversal: nothing to reach.
        let (ts, _) = client_query(&schema, "categories", None, 1, true, false).unwrap();
        assert!(
            !ts.contains(".reach.") && ts.contains("within 1 hop:"),
            "{ts}"
        );
    }

    #[test]
    fn the_client_query_names_fields_and_quotes_values() {
        let schema = udb_schema::parse(
            "model Author {\n  id Int @id\n  name Text\n  posts Post[]\n}\n\
             model Post {\n  id Int @id\n  title Text\n  authorId Int @map(\"author\")\n  author Author @relation(fields: [authorId], references: [id])\n  @@map(\"posts\")\n}\n",
        )
        .unwrap();
        let why = "// Author declares no traversal over an edge model, and neither does a model\n// within 2 hops: there is nothing to reach. Its foreign keys are relations.\n";
        let (ts, go) = client_query(&schema, "Author", None, 2, true, true).unwrap();
        assert_eq!(
            ts,
            format!(
                "{why}const records = await db.author.findMany({{\n  orderBy: {{ id: \"asc\" }},\n  take: 25,\n  include: {{\n    posts: true,\n  }},\n}});\n"
            )
        );
        assert_eq!(
            go,
            format!(
                "{why}records, err := client.Author.FindMany(ctx, db.Query{{\n\tOrderBy: []db.OrderBy{{db.AuthorCols.Id.Asc()}},\n\tLimit:   25,\n}})\nerr = client.LoadAuthorPosts(ctx, records)\n// A further hop: call the loaders of the records just loaded.\n"
            )
        );
        // The request names the column; the clients name the field, and a number is bare.
        let key = json!({"author": "7", "id": "3"});
        let (ts, go) = client_query(&schema, "posts", key.as_object(), 1, true, false).unwrap();
        assert!(ts.ends_with("const records = await db.post.findMany({\n  where: { authorId: 7, id: 3 },\n  include: {\n    author: true,\n  },\n});\n"), "{ts}");
        assert!(go.ends_with("records, err := client.Post.FindMany(ctx, db.Query{\n\tWhere: db.PostCols.AuthorId.Eq(7).\n\t\tAnd(db.PostCols.Id.Eq(3)),\n})\nerr = client.LoadPostAuthor(ctx, records)\n"), "{go}");
        // Text stays a quoted string, whatever it holds; a direction with nothing reads no relation.
        let text = json!({"title": "a\"; drop"});
        let (ts, go) = client_query(&schema, "posts", text.as_object(), 1, false, true).unwrap();
        assert!(
            ts.ends_with("findMany({\n  where: { title: \"a\\\"; drop\" },\n});\n"),
            "{ts}"
        );
        assert!(
            go.ends_with("Where: db.PostCols.Title.Eq(\"a\\\"; drop\"),\n})\n"),
            "{go}"
        );
        assert!(client_query(&schema, "not_in_schema", None, 1, true, true).is_none());
    }

    #[test]
    fn a_page_names_only_catalog_tables_and_columns_and_is_bounded() {
        let tables = tables();
        let (query, columns) =
            browse_query(&tables, "orders", 2, 25, Some("placed at"), true).unwrap();
        assert_eq!(
            query,
            "SELECT \"id\"::text, \"placed at\"::text, \"we\"\"ird\"::text FROM \"public\".\"orders\" \
             ORDER BY \"placed at\" DESC NULLS LAST, \"id\" LIMIT 26 OFFSET 50"
        );
        assert_eq!(columns, ["id", "placed at", "we\"ird"]);
        // Sorting by the key does not name it twice; a table without a key has no order.
        let (by_key, _) = browse_query(&tables, "orders", 0, 50, Some("id"), false).unwrap();
        assert!(
            by_key.ends_with("ORDER BY \"id\" NULLS LAST LIMIT 51 OFFSET 0"),
            "{by_key}"
        );
        let (plain, _) = browse_query(&tables, "t_acme.logs", 0, 100, None, false).unwrap();
        assert_eq!(
            plain,
            "SELECT \"line\"::text FROM \"t_acme\".\"logs\" LIMIT 101 OFFSET 0"
        );
        for (table, page, size, sort) in [
            ("orders; DROP TABLE orders", 0, 25, None),
            ("\"orders\"", 0, 25, None),
            ("logs", 0, 25, None),
            ("orders", 0, 25, Some("id; DROP TABLE orders")),
            ("orders", 0, 25, Some("id DESC")),
            ("orders", 0, 26, None),
            ("orders", 0, 1_000_000, None),
            ("orders", MAX_PAGE + 1, 25, None),
        ] {
            assert!(
                browse_query(&tables, table, page, size, sort, false).is_err(),
                "{table} {page} {size} {sort:?}"
            );
        }
    }

    #[test]
    fn a_console_line_splits_into_arguments_and_connection_commands_are_refused() {
        assert_eq!(redis_args("HGETALL task:1").unwrap(), ["HGETALL", "task:1"]);
        assert_eq!(
            redis_args("  SET  k \"a b\\n\\\"c\\\"\" 'd \"e\" \\n' \"\" ").unwrap(),
            ["SET", "k", "a b\n\"c\"", "d \"e\" \\n", ""]
        );
        for wrong in ["", "   ", "GET \"open", "GET 'open", "GET \"x\\"] {
            assert!(redis_args(wrong).is_err(), "{wrong:?}");
        }
        for refused in [
            "select 1",
            "SUBSCRIBE news",
            "Monitor",
            "hello 3",
            "client reply off",
            "auth x",
        ] {
            let error = redis_args(refused).unwrap_err();
            assert!(error.contains("redis-cli"), "{refused}: {error}");
        }
    }

    #[test]
    fn replies_become_rows_and_long_values_are_cut_not_dropped() {
        let reply = Reply::Array(vec![
            Reply::Text("a".into()),
            Reply::Nil,
            Reply::Int(3),
            Reply::Array(vec![Reply::Text("x".into()), Reply::Int(1), Reply::Nil]),
        ]);
        let (columns, rows, truncated) = reply_rows(&reply);
        assert_eq!((columns, truncated), (vec!["#", "value"], false));
        assert_eq!(
            json!(rows),
            json!([["1", "a"], ["2", null], ["3", "3"], ["4", "[\"x\",1,null]"]])
        );
        assert_eq!(json!(reply_rows(&Reply::Nil).1), json!([[null]]));
        let many = Reply::Array(vec![Reply::Int(1); MAX_ROWS + 1]);
        let (_, rows, truncated) = reply_rows(&many);
        assert_eq!((rows.len(), truncated), (MAX_ROWS, true));

        assert_eq!(cell(None), Value::Null);
        assert_eq!(cell(Some("é")), json!("é"));
        let long = "é".repeat(MAX_CELL + 10);
        let cut = cell(Some(&long));
        let cut = cut.as_str().unwrap();
        assert!(
            cut.starts_with(&"é".repeat(MAX_CELL)) && cut.ends_with("… (+10 characters)"),
            "{}",
            cut.len()
        );
    }

    #[test]
    fn a_session_lists_sources_and_answers_mistakes_without_a_server() {
        let directory = tempfile::tempdir().unwrap();
        let file = directory.path().join("schema.udb");
        std::fs::write(
            &file,
            "datasource main {\n  provider \"postgresql\"\n  url env(\"UDB_STUDIO_TEST_UNSET_PG\")\n}\n\
             datasource cache {\n  provider \"redis\"\n  url env(\"UDB_STUDIO_TEST_UNSET_REDIS\")\n}\n\
             model User in main {\n  id Int @id\n}\n\
             model Session in cache {\n  id Text @id\n  user Int\n  @@map(\"sess\")\n  @@ttl(60)\n}\n",
        )
        .unwrap();
        let requests = [
            json!({"request_id": "1", "action": "sources"}),
            json!({"request_id": "2", "action": "catalog", "datasource": "cache"}),
            json!({"request_id": "3", "action": "catalog", "datasource": "nope"}),
            json!({"request_id": "4", "action": "stats", "datasource": "main"}),
            json!({"request_id": "5", "action": "query", "datasource": "cache", "query": "SELECT 1"}),
            json!({"request_id": "6", "action": "drop everything"}),
        ];
        let mut input: Vec<u8> = requests
            .iter()
            .flat_map(|r| format!("{r}\n").into_bytes())
            .collect();
        input.extend_from_slice(b"not json\n[1]\n");
        let mut output = Vec::new();
        serve(file.to_str().unwrap(), &input[..], &mut output).unwrap();
        let replies: Vec<Value> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(replies.len(), 8, "one reply a request");
        // Diagrams come from the schema file alone: no server is asked.
        let drawn = Session::open(file.to_str().unwrap())
            .unwrap()
            .answer(&json!({"action": "diagrams", "datasource": "main"}));
        let names: Vec<&str> = drawn["diagrams"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["name"].as_str().unwrap())
            .collect();
        assert!(names.starts_with(&["er", "class"]), "{drawn}");
        assert!(
            drawn["diagrams"][1]["source"]
                .as_str()
                .unwrap()
                .contains("classDiagram")
        );
        let sources = &replies[0]["sources"];
        assert_eq!(
            (
                sources[0]["name"].as_str(),
                sources[0]["provider"].as_str(),
                sources[0]["configured"].as_bool()
            ),
            (Some("main"), Some("postgresql"), Some(false))
        );
        assert_eq!(sources[1]["models"], json!(["Session"]));
        // The URL variable is named, and nothing the environment holds is sent.
        assert_eq!(sources[1]["url_env"], "UDB_STUDIO_TEST_UNSET_REDIS");
        let cache = &replies[1]["tables"][0];
        assert_eq!(
            (cache["name"].as_str(), cache["ttl"].as_u64()),
            (Some("sess"), Some(60))
        );
        assert_eq!(
            cache["columns"][1],
            json!({"name": "user", "data_type": "Int", "nullable": false})
        );
        assert!(
            replies[2]["error"]
                .as_str()
                .unwrap()
                .contains("no datasource `nope`")
        );
        assert!(
            replies[3]["error"]
                .as_str()
                .unwrap()
                .contains("UDB_STUDIO_TEST_UNSET_PG, which is not set")
        );
        assert!(replies[4]["error"].as_str().unwrap().contains("redis-cli"));
        for (reply, id) in replies.iter().zip(["1", "2", "3", "4", "5", "6"]) {
            assert_eq!(reply["request_id"], id);
            assert_eq!(reply["ok"], json!(reply.get("error").is_none()));
        }
        assert_eq!(
            (replies[6]["ok"].as_bool(), replies[7]["ok"].as_bool()),
            (Some(false), Some(false))
        );
        assert!(Session::open("/nonexistent/schema.udb").is_err());
    }
}
