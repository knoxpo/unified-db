//! `udb push` for a `redis` datasource.
//!
//! Redis has no catalog, so what a push recorded is the introspection: the hash `udb:meta`
//! holds the row format, and each model as it was last pushed, by key prefix. A push checks
//! the server, compares the file with that record, removes the keys of a model the file no
//! longer has (only when told to), and writes the record with a history entry.
//!
//! It cannot be one transaction: removing a model's keys walks the keyspace. It is a
//! sequence of steps that are each safe to run again. The record is written last, in one
//! `MULTI`, so a push that stops early leaves the old record and the next push plans the
//! same steps.
//!
//! A push also loads the datasource's function library (`redis_fn`), carries `@@was` and
//! `@was` renames, and rebuilds the unique values and index entries of a model whose shape
//! changed. While it rebuilds, `udb:meta` holds `building` and the library answers no call.
use crate::Result;
use crate::redis::{Redis, Reply};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use udb_schema::Schema;

/// What a push records. `udb` is no model's prefix, so these are no model's keys.
pub const META: &str = "udb:meta";
pub const HISTORY: &str = "udb:history";
/// The row format this udb's clients read and write: a field is its tagged value in JSON.
pub const FORMAT: &str = "1";

/// The models a push last recorded, by key prefix.
pub type Recorded = BTreeMap<String, Value>;

#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// The library text to load, when the server's differs.
    pub library: Option<String>,
    /// `@@was`: key prefixes renamed, old to new.
    pub renames: Vec<(String, String)>,
    /// `@was`: fields renamed, as model, key prefix, old name, new name.
    pub refields: Vec<(String, String, String, String)>,
    /// Models whose unique values and index entries are rebuilt, as name and key prefix.
    pub reindex: Vec<(String, String)>,
    /// Key prefixes whose keys are removed: models the file no longer has, with `--prune`.
    pub remove: Vec<String>,
    /// What `remove` loses, one line per model; a push needs `--accept-data-loss` for them.
    pub destructive: Vec<String>,
    pub notes: Vec<String>,
    /// What `udb:meta` holds after the push.
    pub record: Recorded,
    /// Whether the record differs from what is there.
    pub changed: bool,
}

impl Plan {
    /// The steps as lines, for `udb diff` and the history entry.
    pub fn steps(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.library.is_some() {
            out.push("load the function library".to_string());
        }
        for (old, new) in &self.renames {
            out.push(format!("rename keys {old}:* to {new}:*"));
        }
        for (model, _, old, new) in &self.refields {
            out.push(format!("rename field {model}.{old} to {new}"));
        }
        for (model, _) in &self.reindex {
            out.push(format!("rebuild the unique values and indexes of {model}"));
        }
        out.extend((self.remove.iter()).map(|prefix| format!("remove keys {prefix}:*")));
        if self.changed {
            out.push(format!(
                "record {} models in {META}, format {FORMAT}",
                self.record.len()
            ));
        }
        out
    }
}

/// The part's models by key prefix, as they are recorded.
fn models(part: &Schema) -> Result<Recorded> {
    let mut out = Recorded::new();
    for model in &part.models {
        if model.table == "udb" {
            return Err(format!(
                "model `{}`: the key prefix `udb` holds what udb records; give the model another @@map",
                model.name
            ));
        }
        let value = serde_json::to_value(model).map_err(|e| e.to_string())?;
        out.insert(model.table.clone(), value);
    }
    Ok(out)
}

/// One `INFO` field.
fn info<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    text.lines()
        .filter_map(|line| line.trim_end().split_once(':'))
        .find(|(field, _)| *field == name)
        .map(|(_, value)| value)
}

/// Refuses a server this part cannot be pushed to: a major version the datasource does not
/// list (7 or later when it lists none), a Redis Cluster, or data in another row format.
pub fn check(redis: &mut Redis, part: &Schema) -> Result<()> {
    let source = part
        .datasource()
        .ok_or("the schema part has no datasource")?;
    let reply = redis.command(&["INFO"])?;
    let text = reply.text().ok_or("Redis: INFO did not answer with text")?;
    let version = info(text, "redis_version").ok_or("Redis: INFO reported no redis_version")?;
    let major: u32 = (version.split('.').next())
        .and_then(|major| major.parse().ok())
        .ok_or("Redis: INFO reported a version that is not a number")?;
    let listed: Vec<String> = source.versions.iter().map(u32::to_string).collect();
    if !source.versions.is_empty() && !source.versions.contains(&major) {
        return Err(format!(
            "the server is Redis {major}; the schema's datasource `{}` is for version {} only",
            source.name,
            listed.join(", ")
        ));
    }
    if major < 7 {
        return Err(format!(
            "the server is Redis {major}; datasource `{}` needs Redis 7 or later",
            source.name
        ));
    }
    if info(text, "cluster_enabled") == Some("1") {
        return Err(format!(
            "the server is a Redis Cluster; datasource `{}` is one server, and a cluster is not supported",
            source.name
        ));
    }
    match redis.command(&["HGET", META, "format"])? {
        Reply::Nil => Ok(()),
        reply if reply.text() == Some(FORMAT) => Ok(()),
        reply => Err(format!(
            "the server's rows are in format {}; this udb reads and writes format {FORMAT}",
            printable(reply.text().unwrap_or("?"))
        )),
    }
}

/// Text the server supplied, bounded and without control characters.
fn printable(text: &str) -> String {
    (text.chars().take(40))
        .filter(|c| !c.is_control())
        .collect()
}

/// A key prefix a model can have: an ASCII identifier, and not udb's own.
fn plain(prefix: &str) -> bool {
    let mut bytes = prefix.bytes();
    prefix != "udb"
        && prefix.len() <= 200
        && bytes
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// What the last push recorded; empty when nothing was pushed.
pub fn recorded(redis: &mut Redis) -> Result<Recorded> {
    match redis.command(&["HGET", META, "models"])? {
        Reply::Nil => Ok(Recorded::new()),
        reply => {
            let text = reply.text().ok_or("Redis: udb:meta models is not text")?;
            let found: Recorded =
                serde_json::from_str(text).map_err(|e| format!("Redis: udb:meta models: {e}"))?;
            // The record is the server's text. A prefix becomes a `SCAN` pattern and decides
            // which keys a prune removes, so only what a schema could have written is taken.
            match found.keys().find(|prefix| !plain(prefix)) {
                Some(_) => Err("Redis: udb:meta records a key prefix that is not a model's: an ASCII identifier other than `udb`; nothing was changed".into()),
                None => Ok(found),
            }
        }
    }
}

/// Compares the part with the record. A model the file no longer has keeps its keys and its
/// place in the record until `prune`.
pub fn plan(
    part: &Schema,
    recorded: &Recorded,
    loaded: Option<&str>,
    interrupted: bool,
    prune: bool,
) -> Result<Plan> {
    let wanted = models(part)?;
    let mut plan = Plan::default();
    let library = crate::redis_fn::library(part)?;
    if loaded != Some(library.as_str()) {
        plan.library = Some(library);
    }
    let name = |model: &Value| model["name"].as_str().unwrap_or("?").to_string();
    let has = |model: &Value, field: &str| {
        (model["fields"].as_array().into_iter().flatten()).any(|f| f["name"] == field)
    };
    let indexed = |model: &Value| {
        ["unique", "indexes"]
            .iter()
            .any(|key| model[key].as_array().is_some_and(|sets| !sets.is_empty()))
    };
    for m in &part.models {
        // `@@was("old")`: the rows under the old prefix are this model's.
        let old = (m.was.as_ref()).filter(|old| {
            recorded.contains_key(*old) && !recorded.contains_key(&m.table) && plain(old)
        });
        if let Some(old) = old {
            plan.renames.push((old.clone(), m.table.clone()));
        }
        let before = recorded.get(old.unwrap_or(&m.table));
        for (field, s) in m.scalars() {
            let renamed = (s.was.as_ref())
                .filter(|was| before.is_some_and(|before| has(before, was) && !has(before, field)));
            if let Some(was) = renamed {
                let (model, prefix) = (m.name.clone(), m.table.clone());
                plan.refields
                    .push((model, prefix, was.clone(), field.to_string()));
            }
        }
        let now = &wanted[&m.table];
        // A push that stopped while rebuilding left `building` set: every index is rebuilt.
        let changed = before != Some(now) && (indexed(now) || before.is_some_and(indexed));
        if changed || (interrupted && indexed(now)) {
            plan.reindex.push((m.name.clone(), m.table.clone()));
        }
    }
    for (prefix, model) in recorded {
        match wanted.get(prefix) {
            Some(now) if now == model => {}
            Some(now) => plan.notes.push(format!(
                "model `{}` changed: rows already written keep the shape they were written with",
                name(now)
            )),
            None if plan.renames.iter().any(|(old, _)| old == prefix) => {}
            None if prune => {
                plan.remove.push(prefix.clone());
                plan.destructive.push(format!(
                    "model `{}` is gone from the schema: its keys `{prefix}:*` are removed",
                    name(model)
                ));
            }
            None => {
                plan.notes.push(format!(
                    "model `{}` is not in the schema; its keys `{prefix}:*` are kept (remove them with --prune)",
                    name(model)
                ));
                plan.record.insert(prefix.clone(), model.clone());
            }
        }
    }
    plan.record.extend(wanted);
    plan.changed = plan.record != *recorded;
    Ok(plan)
}

/// Hands every key that begins with `lead` to `each`, in chunks. The keys are a snapshot of
/// each chunk, so `each` may remove or rename them.
fn each_key(
    redis: &mut Redis,
    lead: &str,
    mut each: impl FnMut(&mut Redis, &[String]) -> Result<()>,
) -> Result<()> {
    let pattern = format!("{lead}*");
    let mut cursor = "0".to_string();
    loop {
        let reply = redis.command(&["SCAN", &cursor, "MATCH", &pattern, "COUNT", "500"])?;
        let [next, keys] = reply.items() else {
            return Err("Redis: SCAN did not answer with a cursor and keys".into());
        };
        // Only keys that begin with the lead itself, whatever the pattern matched.
        let keys: Vec<String> = (keys.items().iter())
            .filter_map(Reply::text)
            .filter(|key| key.starts_with(lead))
            .map(str::to_string)
            .collect();
        if !keys.is_empty() {
            each(redis, &keys)?;
        }
        cursor = next.text().unwrap_or("0").to_string();
        if cursor == "0" {
            return Ok(());
        }
    }
}

/// Removes every key that begins with `lead`. Safe to run again: it removes what is left.
fn remove(redis: &mut Redis, lead: &str) -> Result<u64> {
    let mut removed = 0;
    each_key(redis, lead, |redis, keys| {
        let mut command = vec!["UNLINK"];
        command.extend(keys.iter().map(String::as_str));
        if let Reply::Int(count) = redis.command(&command)? {
            removed += count as u64;
        }
        Ok(())
    })?;
    Ok(removed)
}

/// Calls a maintenance function of the library with the keys of every row of `prefix`.
fn each_row(
    redis: &mut Redis,
    function: &str,
    model: &str,
    prefix: &str,
    shape: &str,
) -> Result<()> {
    let lead = format!("{prefix}:");
    each_key(redis, &lead, |redis, keys| {
        let mut command = vec!["FCALL", function, "0", model, shape];
        command.extend(keys.iter().map(|key| &key[lead.len()..]));
        redis.command(&command).map(|_| ())
    })
}

/// The text of the library `name` as the server holds it. A server without functions is
/// refused by name: nothing falls back to commands sent one by one.
pub fn loaded(redis: &mut Redis, name: &str) -> Result<Option<String>> {
    let reply = redis
        .command(&["FUNCTION", "LIST", "LIBRARYNAME", name, "WITHCODE"])
        .map_err(|e| {
            format!("the server has no Redis Functions ({e}); a redis datasource needs Redis 7 or later, or Valkey, with FUNCTION")
        })?;
    for library in reply.items() {
        let field = |name: &str| {
            (library.items().chunks(2))
                .find(|pair| pair[0].text() == Some(name))
                .and_then(|pair| pair.get(1))
                .and_then(Reply::text)
        };
        if field("library_name") == Some(name) {
            return Ok(field("library_code").map(str::to_string));
        }
    }
    Ok(None)
}

/// Runs the plan: the library, the renames, the rebuilt indexes and the removals, then the
/// record and its history entry in one `MULTI`. `source` is the schema file's text. Gives
/// the number of keys removed.
pub fn apply(redis: &mut Redis, plan: &Plan, lib: &str, source: &str) -> Result<u64> {
    let rebuilds =
        !(plan.renames.is_empty() && plan.refields.is_empty() && plan.reindex.is_empty());
    if rebuilds {
        redis.command(&["HSET", META, "building", "1"])?;
    }
    if let Some(library) = &plan.library {
        redis.command(&["FUNCTION", "LOAD", "REPLACE", library])?;
    }
    for (old, new) in &plan.renames {
        let lead = format!("{old}:");
        each_key(redis, &lead, |redis, keys| {
            for key in keys {
                let to = format!("{new}:{}", &key[lead.len()..]);
                redis.command(&["RENAME", key, &to])?;
            }
            Ok(())
        })?;
        remove(redis, &format!("{old}@"))?;
    }
    for (model, prefix, from, to) in &plan.refields {
        let shape = json!({"from": from, "to": to}).to_string();
        each_row(redis, &format!("{lib}_refield"), model, prefix, &shape)?;
    }
    for (model, prefix) in &plan.reindex {
        remove(redis, &format!("{prefix}@unique:"))?;
        remove(redis, &format!("{prefix}@index:"))?;
        each_row(redis, &format!("{lib}_reindex"), model, prefix, "{}")?;
    }
    let mut removed = 0;
    for prefix in &plan.remove {
        removed += remove(redis, &format!("{prefix}:"))?;
        removed += remove(redis, &format!("{prefix}@"))?;
    }
    if plan.steps().is_empty() {
        return Ok(removed);
    }
    let record: Map<String, Value> = plan.record.clone().into_iter().collect();
    let models = Value::Object(record).to_string();
    let now = redis.command(&["TIME"])?;
    let seconds = now.items().first().and_then(Reply::text).unwrap_or("0");
    let entry = json!({"at": seconds, "steps": plan.steps(), "schema": source}).to_string();
    redis.command(&["MULTI"])?;
    redis.command(&["HSET", META, "format", FORMAT, "models", &models])?;
    redis.command(&["HDEL", META, "building"])?;
    redis.command(&["RPUSH", HISTORY, &entry])?;
    redis.command(&["EXEC"])?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(models: &str) -> Schema {
        let text = format!(
            "datasource cache {{\n  provider \"redis\"\n  url env(\"CACHE_URL\")\n}}\n{models}"
        );
        udb_schema::parse(&text).unwrap()
    }
    const SESSION: &str = "model Session {\n  token Text @id\n  n Int\n  @@map(\"session\")\n}\n";
    const COUNTER: &str = "model Counter {\n  id Int @id\n  hits Int\n}\n";

    #[test]
    fn a_plan_records_what_changed_and_removes_only_with_prune() {
        let both = part(&format!("{SESSION}{COUNTER}"));
        let lib = |part: &Schema| crate::redis_fn::library(part).unwrap();
        let (both_lib, one_lib) = (lib(&both), lib(&part(SESSION)));
        let first = plan(&both, &Recorded::new(), Some(&both_lib), false, false).unwrap();
        assert!(first.changed && first.remove.is_empty() && first.notes.is_empty());
        assert_eq!(first.steps(), ["record 2 models in udb:meta, format 1"]);
        // The same file again plans nothing.
        let again = plan(&both, &first.record, Some(&both_lib), false, true).unwrap();
        assert_eq!((again.changed, again.steps().len()), (false, 0));

        // A model the file drops keeps its keys and its record until --prune.
        let one = part(SESSION);
        let kept = plan(&one, &first.record, Some(&one_lib), false, false).unwrap();
        assert!(kept.remove.is_empty() && kept.destructive.is_empty() && !kept.changed);
        assert_eq!(
            kept.notes,
            [
                "model `Counter` is not in the schema; its keys `Counter:*` are kept (remove them with --prune)"
            ]
        );
        let pruned = plan(&one, &first.record, Some(&one_lib), false, true).unwrap();
        assert_eq!(pruned.remove, ["Counter"]);
        assert_eq!(
            pruned.destructive,
            ["model `Counter` is gone from the schema: its keys `Counter:*` are removed"]
        );
        assert!(pruned.changed && !pruned.record.contains_key("Counter"));

        // A changed model is said, not converted: nothing rewrites rows yet.
        let wider = part(&SESSION.replace("n Int", "n Int\n  m Int?"));
        let changed = plan(&wider, &first.record, None, false, false).unwrap();
        assert!(changed.changed);
        assert!(
            changed
                .notes
                .iter()
                .any(|n| n.starts_with("model `Session` changed"))
        );

        assert!(plain("session") && plain("_a1"));
        for bad in ["*", "a*", "a:b", "udb", "", "a[b]", "a?", "a\\b", "1a"] {
            assert!(!plain(bad), "{bad}");
        }
        let own = part("model Own {\n  id Int @id\n  @@map(\"udb\")\n}\n");
        assert!(
            plan(&own, &Recorded::new(), None, false, false)
                .unwrap_err()
                .contains("the key prefix `udb` holds what udb records")
        );
    }
}
