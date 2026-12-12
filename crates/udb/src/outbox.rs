//! The outbox: the redis writes of actions, queued in PostgreSQL in the action's own
//! transaction and made after it commits.
//!
//! Each write is a row of [`OUTBOX`](crate::OUTBOX) with a version. Draining takes the rows
//! in version order, makes each by one `FCALL` of the redis datasource's library, and
//! deletes it. The library applies a write only when its version is newer than the one the
//! redis row holds, so a write made twice, or after a newer one, changes nothing: delivery
//! is at least once and the outcome for a row does not depend on the order of arrival.
//!
//! A generated client drains right after an action commits; `udb outbox drain` makes what a
//! client that died, or a Redis that was down, left behind.
use crate::{OUTBOX, Result, printable};
use postgres::Client;
use serde_json::{Value, json};

/// What waits in the outbox.
#[derive(Debug, PartialEq)]
pub struct Status {
    pub pending: i64,
    /// Seconds since the oldest write was queued.
    pub oldest_seconds: Option<f64>,
    /// The writes that were tried and failed: model, attempts, the last error.
    pub stuck: Vec<(String, i32, String)>,
}

/// Whether the database has an outbox: a schema whose actions write no redis has none.
pub fn exists(client: &mut Client) -> Result<bool> {
    let sql = format!("SELECT to_regclass('public.{OUTBOX}') IS NOT NULL");
    let row = client
        .query_one(sql.as_str(), &[])
        .map_err(|e| e.to_string())?;
    Ok(row.get(0))
}

pub fn status(client: &mut Client) -> Result<Status> {
    let counts = format!(
        "SELECT count(*), extract(epoch FROM now() - min(at))::float8 FROM public.{OUTBOX}"
    );
    let row = client
        .query_one(counts.as_str(), &[])
        .map_err(|e| e.to_string())?;
    let stuck = format!(
        "SELECT COALESCE(op->>'model', '?'), attempts::int4, COALESCE(error, '') FROM public.{OUTBOX} WHERE attempts > 0 ORDER BY v, id LIMIT 20"
    );
    let stuck = client
        .query(stuck.as_str(), &[])
        .map_err(|e| e.to_string())?;
    Ok(Status {
        pending: row.get(0),
        oldest_seconds: row.get(1),
        stuck: (stuck.iter())
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect(),
    })
}

/// The `FCALL` for one queued write: the function, then its arguments.
fn call(version: &str, op: &Value) -> Result<(String, Vec<String>)> {
    let text = |key: &str| {
        op[key]
            .as_str()
            .ok_or("the outbox holds a write udb cannot read")
    };
    let texts = |key: &str| -> Result<Vec<String>> {
        let items = op[key]
            .as_array()
            .ok_or("the outbox holds a write udb cannot read")?;
        (items.iter())
            .map(|v| {
                Ok(v.as_str()
                    .ok_or("the outbox holds a value that is not text")?
                    .to_string())
            })
            .collect()
    };
    let (shape, values) = match op.get("set") {
        Some(_) => (
            json!({"op": "set", "v": version, "f": op["f"]}),
            texts("set")?,
        ),
        None => (json!({"op": "delete", "v": version}), texts("del")?),
    };
    let mut args = vec![text("model")?.to_string(), shape.to_string()];
    args.extend(values);
    Ok((format!("udb_{}_apply", text("source")?), args))
}

/// Runs one `FCALL` on a redis datasource: its name, the function, the arguments.
pub type Apply<'a> = dyn FnMut(&str, &str, &[String]) -> Result<()> + 'a;

/// Makes the queued writes, oldest version first, a hundred to a transaction. `apply` runs
/// one `FCALL` on the redis datasource named. One drain runs at a time for a database;
/// another waits for it, up to five seconds. A write that fails is recorded with its error
/// and stays queued, and the drain goes on with the rest: the order between rows does not
/// matter, since the version of a row decides. Gives how many were made, how many failed,
/// and the first failure.
pub fn drain(client: &mut Client, apply: &mut Apply) -> Result<(u64, u64, Option<String>)> {
    let sql = |text: &str| text.replace("OUTBOX", &format!("public.{OUTBOX}"));
    let (mut made, mut failed, mut first) = (0, 0, None);
    // Past the rows this drain has seen, so one that failed is not tried again in this call.
    let mut after = (i64::MIN, String::new());
    loop {
        let mut tx = client.transaction().map_err(|e| e.to_string())?;
        tx.batch_execute(
            "SET LOCAL lock_timeout = '5s'; SELECT pg_advisory_xact_lock(hashtext('_udb_outbox'))",
        )
        .map_err(|e| e.to_string())?;
        let rows = tx
            .query(
                sql("SELECT id::text, v, op::text FROM OUTBOX WHERE (v, id::text) > ($1, $2) ORDER BY v, id::text LIMIT 100").as_str(),
                &[&after.0, &after.1],
            )
            .map_err(|e| e.to_string())?;
        for row in &rows {
            let (id, version, op): (String, i64, String) = (row.get(0), row.get(1), row.get(2));
            after = (version, id.clone());
            let op: Value = serde_json::from_str(&op).map_err(|e| e.to_string())?;
            let source = op["source"].as_str().unwrap_or_default().to_string();
            let (function, args) = call(&version.to_string(), &op)?;
            if let Err(error) = apply(&source, &function, &args) {
                // The server's words, bounded: they are stored and later printed.
                let error: String = printable(&error).chars().take(500).collect();
                tx.execute(
                    sql(
                        "UPDATE OUTBOX SET attempts = attempts + 1, error = $2 WHERE id::text = $1",
                    )
                    .as_str(),
                    &[&id, &error],
                )
                .map_err(|e| e.to_string())?;
                failed += 1;
                first.get_or_insert(error);
                continue;
            }
            // Made: it goes, and with it the older writes of the same redis row that are
            // still queued. The library would refuse them as older; left to wait, one could
            // outlive the version a delete leaves behind and bring the row back.
            let key = (op["model"].as_str(), op["k"].as_str());
            tx.execute(
                sql("DELETE FROM OUTBOX WHERE id::text = $1 OR (v < $2 AND op->>'source' = $3 AND op->>'model' = $4 AND op->>'k' = $5)").as_str(),
                &[&id, &version, &source, &key.0, &key.1],
            )
            .map_err(|e| e.to_string())?;
            made += 1;
        }
        tx.commit().map_err(|e| e.to_string())?;
        if rows.len() < 100 {
            return Ok((made, failed, first));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_queued_write_is_one_call_of_its_datasources_library() {
        let set = json!({"source": "cache", "model": "Session", "f": ["token", "n"], "set": ["{\"Text\":\"a\"}", "{\"Int\":7}"]});
        assert_eq!(
            call("1797000000000000001", &set).unwrap(),
            (
                "udb_cache_apply".to_string(),
                vec![
                    "Session".to_string(),
                    "{\"f\":[\"token\",\"n\"],\"op\":\"set\",\"v\":\"1797000000000000001\"}"
                        .to_string(),
                    "{\"Text\":\"a\"}".to_string(),
                    "{\"Int\":7}".to_string(),
                ]
            )
        );
        let delete = json!({"source": "cache", "model": "Session", "del": ["{\"Text\":\"a\"}"]});
        let (function, args) = call("9", &delete).unwrap();
        assert_eq!(function, "udb_cache_apply");
        assert_eq!(
            args,
            [
                "Session",
                "{\"op\":\"delete\",\"v\":\"9\"}",
                "{\"Text\":\"a\"}"
            ]
        );
        // What is not a write this udb queued is refused, not guessed at.
        assert!(call("1", &json!({"model": "Session", "set": [1]})).is_err());
        assert!(call("1", &json!({"source": "cache", "set": []})).is_err());
    }
}
