//! `udb adopt`: takes over a database another tool made (Prisma's migrations, hand-written
//! SQL) without rewriting it. What the schema file declares and the database already holds,
//! proven the same by the server itself, is only marked as this tool's (`udb:` comments);
//! anything that would create, drop or change an object is refused and listed instead.
use crate::introspect::{self, sql};
use crate::pull::respelled;
use crate::{NOTED_DEFAULT, Result, State, diff, ident, literal, push, qualified};
use postgres::{Client, Transaction};

/// Statements an adoption may run: they mark, rename, replace a function with the schema's
/// text or set a column default, and never touch rows or shapes.
fn safe(statement: &str) -> bool {
    const PREFIXES: [&str; 8] = [
        "COMMENT ON ",
        "DO $udb$ BEGIN EXECUTE format('COMMENT ON ",
        "CREATE OR REPLACE FUNCTION ",
        "CREATE OR REPLACE PROCEDURE ",
        "CREATE SCHEMA IF NOT EXISTS ",
        "CREATE EXTENSION IF NOT EXISTS ",
        "CREATE SEQUENCE IF NOT EXISTS ",
        "ALTER SEQUENCE ",
    ];
    PREFIXES.iter().any(|p| statement.starts_with(p))
        || (statement.starts_with("ALTER TABLE ")
            && (statement.contains(" SET DEFAULT ") || statement.contains(" RENAME ")))
}

/// What `udb adopt` would run against `client`'s database for `desired`: the marking
/// statements, or every statement it refuses.
pub fn plan(
    tx: &mut Transaction<'_>,
    desired: &State,
) -> Result<std::result::Result<Vec<String>, Vec<String>>> {
    let mut live = introspect::state(tx)?;
    let mut marks = Vec::new();
    for (name, table) in &desired.tables {
        let Some(current) = live.tables.get_mut(name) else {
            continue;
        };
        let on = qualified(name);
        // An index of the same name whose definition the server prints the same.
        for (index_name, index) in &table.indexes {
            let Some(old) = current.indexes.get(index_name) else {
                continue;
            };
            if (old.unique, &old.def) == (index.unique, &index.def) || !index.is_expression() {
                continue;
            }
            let unique = if index.unique { "UNIQUE " } else { "" };
            let made = probe(
                tx,
                &on,
                &format!(
                    "CREATE {unique}INDEX udb_probe_index ON udb_probe {}",
                    index.def
                ),
                "SELECT pg_get_indexdef('udb_probe_index'::regclass)",
            )?;
            let live_def: String = sql(tx.query_one(
                "SELECT pg_get_indexdef(format('%I.%I', $1::text, $2::text)::regclass)",
                &[&name.0, index_name],
            ))?
            .get(0);
            if made.is_some_and(|m| {
                respelled(after_using(&m)) == respelled(after_using(&live_def))
                    && m.starts_with("CREATE UNIQUE") == live_def.starts_with("CREATE UNIQUE")
            }) {
                let old = current.indexes.get_mut(index_name).expect("found above");
                old.def = index.def.clone();
                marks.push(format!(
                    "COMMENT ON INDEX {}.{} IS {}",
                    ident(&name.0),
                    ident(index_name),
                    literal(&index.def)
                ));
            }
        }
        // A default or generated expression the server stores the same.
        for column in table.columns.iter().filter(|c| c.noted) {
            let Some(old) = current.columns.iter_mut().find(|c| c.name == column.name) else {
                continue;
            };
            let (Some(want), Some(have)) = (&column.default, &old.default) else {
                continue;
            };
            if old.noted || old.generated != column.generated {
                continue;
            }
            let c = ident(&column.name);
            let change = match column.generated {
                true => format!(
                    "ALTER TABLE udb_probe DROP COLUMN {c}, ADD COLUMN {c} {} GENERATED ALWAYS AS ({want}) STORED",
                    column.ty
                ),
                false => format!("ALTER TABLE udb_probe ALTER COLUMN {c} SET DEFAULT {want}"),
            };
            let read = format!(
                "SELECT pg_get_expr(d.adbin, d.adrelid) FROM pg_attrdef d JOIN pg_attribute a \
                 ON a.attrelid = d.adrelid AND a.attnum = d.adnum \
                 WHERE d.adrelid = 'udb_probe'::regclass AND a.attname = {}",
                literal(&column.name)
            );
            if probe(tx, &on, &change, &read)?.map(|m| respelled(&m)) == Some(respelled(have)) {
                old.default = Some(want.clone());
                old.noted = true;
                marks.push(format!(
                    "COMMENT ON COLUMN {on}.{c} IS {}",
                    literal(&format!("{NOTED_DEFAULT}{want}"))
                ));
            }
        }
        // A check of another name whose condition the server prints the same: renamed to
        // the schema's name, which carries a hash of the condition.
        let live_checks: Vec<(String, String)> = sql(tx.query(
            "SELECT conname::text, pg_get_constraintdef(oid) FROM pg_constraint \
             WHERE conrelid = $1::text::regclass AND contype = 'c'",
            &[&on],
        ))?
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
        // A printed condition need not print the same once read again (PostgreSQL flattens
        // `(a AND b) AND c`), so both sides are compared after one more read.
        let reprint = |tx: &mut Transaction<'_>, condition: &str| {
            probe(
                tx,
                &on,
                &format!(
                    "ALTER TABLE udb_probe ADD CONSTRAINT udb_probe_check CHECK ({condition})"
                ),
                "SELECT pg_get_constraintdef(oid) FROM pg_constraint \
                 WHERE conrelid = 'udb_probe'::regclass AND conname = 'udb_probe_check'",
            )
            .map(|m| m.map(|m| respelled(&m)))
        };
        let mut live_reprinted = Vec::new();
        for (n, d) in &live_checks {
            let condition = d.strip_prefix("CHECK (").and_then(|d| d.strip_suffix(')'));
            let again = match condition {
                Some(c) => reprint(tx, c)?,
                None => None,
            };
            live_reprinted.push((n.clone(), again));
        }
        for check in &table.checks {
            if current.checks.iter().any(|c| c.name == check.name) {
                continue;
            }
            let made = reprint(tx, &check.expr)?;
            let wanted = |n: &String| table.checks.iter().any(|c| &c.name == n);
            let Some((old, _)) = live_reprinted
                .iter()
                .find(|(n, d)| made.is_some() && *d == made && !wanted(n))
            else {
                continue;
            };
            marks.push(format!(
                "ALTER TABLE {on} RENAME CONSTRAINT {} TO {}",
                ident(old),
                ident(&check.name)
            ));
            if let Some(c) = current.checks.iter_mut().find(|c| &c.name == old) {
                c.name = check.name.clone();
            }
        }
        // A trigger of the same name that the schema's statement makes the same.
        for (trigger, (definition, create)) in &table.triggers {
            if current.triggers.contains_key(trigger) {
                continue;
            }
            let read = "SELECT pg_get_triggerdef(t.oid) FROM pg_trigger t \
                        WHERE t.tgrelid = $1::text::regclass AND t.tgname = $2 AND NOT t.tgisinternal";
            let Some(row) = sql(tx.query_opt(read, &[&on, trigger]))? else {
                continue;
            };
            let before: String = row.get(0);
            let mut inner = sql(tx.transaction())?;
            let drop_it = format!("DROP TRIGGER {} ON {on}", ident(trigger));
            let after = sql(inner.batch_execute(&drop_it))
                .and_then(|()| sql(inner.batch_execute(create)))
                .and_then(|()| sql(inner.query_one(read, &[&on, trigger])))
                .map(|row| row.get::<_, String>(0));
            sql(inner.rollback())?;
            if after.as_deref() == Ok(before.as_str()) {
                current
                    .triggers
                    .insert(trigger.clone(), (definition.clone(), String::new()));
                marks.push(format!(
                    "COMMENT ON TRIGGER {} ON {on} IS {}",
                    ident(trigger),
                    literal(&format!("udb:{definition}"))
                ));
            }
        }
    }
    let plan = diff::plan(desired, &live, false)?;
    let refused: Vec<String> = plan
        .statements
        .iter()
        .filter(|s| !safe(s))
        .cloned()
        .chain(plan.destructive.iter().map(|d| format!("-- would {d}")))
        .collect();
    if !refused.is_empty() {
        return Ok(Err(refused));
    }
    marks.extend(plan.statements);
    Ok(Ok(marks))
}

/// Runs `change` on an empty copy of `table`'s columns inside a savepoint and returns what
/// `read` then says, or `None` when the server refuses the change. Nothing stays.
fn probe(
    tx: &mut Transaction<'_>,
    table: &str,
    change: &str,
    read: &str,
) -> Result<Option<String>> {
    let mut inner = sql(tx.transaction())?;
    let found = sql(inner.batch_execute(&format!("CREATE TEMP TABLE udb_probe (LIKE {table})")))
        .and_then(|()| sql(inner.batch_execute(change)))
        .and_then(|()| sql(inner.query_opt(read, &[])))
        .map(|row| row.map(|r| r.get::<_, String>(0)));
    sql(inner.rollback())?;
    Ok(found.ok().flatten())
}

/// An index definition from `USING` on: the part that names neither the index nor its table.
fn after_using(def: &str) -> &str {
    def.find(" USING ").map_or(def, |at| &def[at..])
}

/// `udb adopt`: marks what matches in one transaction, recorded in the history, or changes
/// nothing and lists what does not.
pub fn adopt(client: &mut Client, schema: &udb_schema::Schema, source: &str) -> Result<()> {
    let desired = crate::desired(schema)?;
    let mut tx = sql(client.transaction())?;
    match plan(&mut tx, &desired)? {
        Err(refused) => {
            for statement in &refused {
                println!("{};", crate::printable(statement));
            }
            Err(format!(
                "the database differs from the schema in {} ways adopting cannot settle; \
                 change the schema file, or push them with `udb push`",
                refused.len()
            ))
        }
        Ok(marks) if marks.is_empty() => {
            println!("already up to date");
            Ok(())
        }
        Ok(marks) => {
            for statement in &marks {
                sql(tx.batch_execute(statement))?;
            }
            push::ledger(&mut tx, &marks.join(";\n"), source).map_err(|e| e.to_string())?;
            sql(tx.commit())?;
            println!("adopted: {} statements", marks.len());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_marking_and_function_statements_are_safe() {
        for s in [
            "COMMENT ON INDEX \"public\".\"x\" IS 'udb'",
            "CREATE OR REPLACE FUNCTION \"public\".\"f\"() RETURNS int AS $$ SELECT 1 $$",
            "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"a\" SET DEFAULT now()",
        ] {
            assert!(super::safe(s), "{s}");
        }
        for s in [
            "CREATE TABLE \"public\".\"t\" (\"a\" int)",
            "DROP INDEX \"public\".\"x\"",
            "CREATE INDEX \"x\" ON \"public\".\"t\" (\"a\")",
            "ALTER TABLE \"public\".\"t\" ADD COLUMN \"b\" int",
            "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"a\" TYPE bigint USING \"a\"::bigint",
            "ALTER TABLE \"public\".\"t\" DROP CONSTRAINT \"c\"",
        ] {
            assert!(!super::safe(s), "{s}");
        }
    }
}
