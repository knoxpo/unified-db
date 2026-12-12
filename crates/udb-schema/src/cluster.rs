//! The `cluster { … }` block of a `postgresql` datasource: what its server's replication
//! should be. It declares; `udb push` verifies it and applies what a statement can apply.
//!
//! The checker keeps no table of PostgreSQL parameters: whether a name exists and what it
//! takes is asked of the server. What is refused here is what is wrong whatever the server:
//! a name set twice, a connection string in a value, a standby the `synchronous` line names
//! and the block does not declare.
use crate::{
    ir::*,
    model::StoragePolicy,
    parse::{Parser, Pos, Tok, at},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Cluster {
    /// `system { name "value" }`: server parameters, `ALTER SYSTEM SET`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub system: Vec<(String, String)>,
    /// `database { name "value" }`: `ALTER DATABASE … SET`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub database: Vec<(String, String)>,
    /// `synchronous "any 1 (eu, us)"`: becomes `synchronous_standby_names`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synchronous: Option<Synchronous>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub standbys: Vec<Standby>,
    /// `reader env("NAME")`: a read endpoint whose servers the primary cannot name. Only
    /// that there is one is embedded; the variable is tooling's.
    #[serde(default)]
    pub reader: bool,
    #[serde(default, skip_serializing)]
    pub reader_env: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub publications: Vec<Publication>,
    /// `subscription name { from source.publication  connect env("NAME") }`: this datasource
    /// receives the rows of a publication another datasource of the schema declares.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscriptions: Vec<Subscription>,
    /// `manage "verify"`: compare and report, change nothing on the server.
    #[serde(default)]
    pub verify_only: bool,
}
/// The receiving side of logical replication. The published models become mirrors in this
/// datasource: tables a push creates here, which replication fills and clients only read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Subscription {
    pub name: String,
    /// The datasource that publishes, and its publication.
    pub source: String,
    pub publication: String,
    /// The variable holding the address this server reaches the publisher at. Tooling only.
    #[serde(default, skip_serializing)]
    pub connect_env: Option<String>,
}

/// `first N (a, b)`, in priority order, or `any N (a, b)`, a quorum.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Synchronous {
    pub quorum: bool,
    pub count: u32,
    pub names: Vec<String>,
}
impl Synchronous {
    /// As PostgreSQL's `synchronous_standby_names` spells it.
    pub fn text(&self) -> String {
        let method = if self.quorum { "any" } else { "first" };
        format!("{method} {} ({})", self.count, self.names.join(", "))
    }
}

/// A physical standby: a second server that infrastructure makes and push verifies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Standby {
    /// Its `application_name`, which is how the primary lists it.
    pub name: String,
    /// The physical replication slot on the primary it streams through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
    /// How far behind it may be, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lag_ms: Option<u64>,
    /// Whether it has a `url`, so a client may read from it.
    #[serde(default)]
    pub routed: bool,
    #[serde(default, skip_serializing)]
    pub url_env: Option<String>,
}

/// `publication name { tables A, B }`: models of the datasource, published for logical
/// replication.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Publication {
    pub name: String,
    pub tables: Vec<String>,
}

/// A name PostgreSQL takes unquoted for a slot, a standby or a parameter.
fn plain(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 63
        && bytes
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// `5s`, `250ms`, `5min`, `1h` as milliseconds.
pub fn duration_ms(text: &str) -> Option<u64> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let amount: u64 = text[..digits].parse().ok()?;
    let unit = match &text[digits..] {
        "ms" => 1,
        "s" => 1_000,
        "min" => 60_000,
        "h" => 3_600_000,
        _ => return None,
    };
    amount.checked_mul(unit)
}

/// Milliseconds in the largest unit that holds them exactly, as [`duration_ms`] reads.
pub fn duration_text(ms: u64) -> String {
    let units = [(3_600_000, "h"), (60_000, "min"), (1_000, "s")];
    match units
        .iter()
        .find(|(size, _)| ms > 0 && ms.is_multiple_of(*size))
    {
        Some((size, unit)) => format!("{}{unit}", ms / size),
        None => format!("{ms}ms"),
    }
}

fn string(p: &mut Parser) -> Result<String> {
    match p.peek().cloned() {
        Some(Tok::Str(value)) => {
            p.i += 1;
            Ok(value)
        }
        _ => at(p.pos(), "expected a quoted string"),
    }
}

/// `env("NAME")`: the variable that holds a connection URL.
fn env(p: &mut Parser, key: &str, key_pos: Pos) -> Result<String> {
    let call = (p.ident().ok(), p.eat('('));
    let name = string(p).ok();
    match (call, name, p.eat(')')) {
        ((Some(word), true), Some(name), true) if word == "env" => Ok(name),
        _ => at(
            key_pos,
            format!("write `{key} env(\"NAME\")`: the URL is read from that environment variable"),
        ),
    }
}

/// `{ name "value" … }`: parameters, each once.
fn settings(p: &mut Parser, block: &str) -> Result<Vec<(String, String)>> {
    let start = p.pos();
    p.expect('{')?;
    let mut out: Vec<(String, String)> = Vec::new();
    while !p.eat('}') {
        let (pos, name) = (p.pos(), p.ident()?);
        if !plain(&name) {
            return at(pos, format!("`{name}` is not a parameter name"));
        }
        if out.iter().any(|(held, _)| *held == name) {
            return at(pos, format!("`{name}` is set twice"));
        }
        let value = string(p)?;
        if name == "synchronous_standby_names" {
            return at(
                pos,
                "`synchronous_standby_names` comes from the `synchronous` line; set that",
            );
        }
        // A connection string holds a host and often a password; those come from the
        // environment and are never written in a schema file.
        let lower = value.to_lowercase();
        let address = ["://", "host=", "password=", "hostaddr="];
        if name.contains("conninfo") || address.iter().any(|part| lower.contains(part)) {
            return at(
                pos,
                format!("`{name}` holds a connection string, which a schema file never does"),
            );
        }
        // The server runs such a value as a shell command, as its own operating-system
        // user. A schema file declares replication; it never hands a server a command.
        if name.ends_with("_command") {
            return at(
                pos,
                format!(
                    "`{name}` is a command the server would run; set it on the server, not in a schema file"
                ),
            );
        }
        // Nor code to load, nor the file that says who may connect.
        let loads = name.ends_with("_library")
            || name.ends_with("_libraries")
            || name == "dynamic_library_path"
            || name == "jit_provider";
        if loads || ["hba_file", "ident_file"].contains(&name.as_str()) {
            return at(
                pos,
                format!(
                    "`{name}` decides what code the server loads or who may connect; set it on the server, not in a schema file"
                ),
            );
        }
        out.push((name, value));
    }
    if out.is_empty() {
        return at(start, format!("`{block}` sets nothing"));
    }
    Ok(out)
}

/// `first N (a, b)` or `any N (a, b)`.
fn synchronous(text: &str, pos: Pos) -> Result<Synchronous> {
    let shape = || {
        at(
            pos,
            "write `synchronous \"any 1 (eu, us)\"` or `\"first 1 (eu, us)\"`",
        )
    };
    let Some((head, rest)) = text.split_once('(') else {
        return shape();
    };
    let Some(inside) = rest.trim_end().strip_suffix(')') else {
        return shape();
    };
    let mut words = head.split_whitespace();
    let quorum = match words.next() {
        Some("any") => true,
        Some("first") => false,
        _ => return shape(),
    };
    let count = words.next().and_then(|n| n.parse::<u32>().ok());
    let (Some(count), None) = (count, words.next()) else {
        return shape();
    };
    let names: Vec<String> = inside.split(',').map(|n| n.trim().to_string()).collect();
    if count == 0 || names.iter().any(|n| !plain(n)) {
        return shape();
    }
    if count as usize > names.len() {
        return at(
            pos,
            format!("`synchronous` asks for {count} of {} standbys", names.len()),
        );
    }
    Ok(Synchronous {
        quorum,
        count,
        names,
    })
}

/// After `cluster`: the block.
pub(crate) fn parse(p: &mut Parser) -> Result<Cluster> {
    let start = p.pos();
    p.expect('{')?;
    let mut cluster = Cluster::default();
    let mut seen: Vec<String> = Vec::new();
    let mut synchronous_at = start;
    while !p.eat('}') {
        let (pos, key) = (p.pos(), p.ident()?);
        let once = !matches!(key.as_str(), "standby" | "publication" | "subscription");
        if once && seen.contains(&key) {
            return at(pos, format!("`{key}` is set twice"));
        }
        seen.push(key.clone());
        match key.as_str() {
            "system" => cluster.system = settings(p, "system")?,
            "database" => cluster.database = settings(p, "database")?,
            "synchronous" => {
                synchronous_at = pos;
                cluster.synchronous = Some(synchronous(&string(p)?, pos)?);
            }
            "manage" => {
                cluster.verify_only = match string(p)?.as_str() {
                    "auto" => false,
                    "verify" => true,
                    other => {
                        return at(pos, format!("manage `{other}`: use \"auto\" or \"verify\""));
                    }
                }
            }
            "reader" => {
                cluster.reader_env = Some(env(p, "reader", pos)?);
                cluster.reader = true;
            }
            "standby" => {
                let (name_pos, name) = (p.pos(), p.ident()?);
                if !plain(&name) {
                    return at(
                        name_pos,
                        format!(
                            "`{name}`: a standby is named by its application_name, in lowercase letters, digits and `_`"
                        ),
                    );
                }
                if cluster.standbys.iter().any(|s| s.name == name) {
                    return at(name_pos, format!("standby `{name}` is declared twice"));
                }
                let mut standby = Standby {
                    name,
                    slot: None,
                    lag_ms: None,
                    routed: false,
                    url_env: None,
                };
                p.expect('{')?;
                let mut set: Vec<String> = Vec::new();
                while !p.eat('}') {
                    let (key_pos, key) = (p.pos(), p.ident()?);
                    if set.contains(&key) {
                        return at(key_pos, format!("`{key}` is set twice"));
                    }
                    set.push(key.clone());
                    match key.as_str() {
                        "slot" => {
                            let slot = string(p)?;
                            if !plain(&slot) {
                                return at(
                                    key_pos,
                                    format!("slot `{slot}`: use lowercase letters, digits and `_`"),
                                );
                            }
                            standby.slot = Some(slot);
                        }
                        "lag" => {
                            let text = string(p)?;
                            standby.lag_ms = Some(duration_ms(&text).ok_or(()).or_else(|()| {
                                at(
                                    key_pos,
                                    format!("lag `{text}`: write a duration such as \"5s\", \"250ms\" or \"5min\""),
                                )
                            })?);
                        }
                        "url" => {
                            standby.url_env = Some(env(p, "url", key_pos)?);
                            standby.routed = true;
                        }
                        other => {
                            return at(
                                key_pos,
                                format!("a standby takes slot, lag and url, not `{other}`"),
                            );
                        }
                    }
                }
                cluster.standbys.push(standby);
            }
            "publication" => {
                let (name_pos, name) = (p.pos(), p.ident()?);
                if !plain(&name) {
                    return at(
                        name_pos,
                        format!("publication `{name}`: use lowercase letters, digits and `_`"),
                    );
                }
                if cluster.publications.iter().any(|held| held.name == name) {
                    return at(name_pos, format!("publication `{name}` is declared twice"));
                }
                p.expect('{')?;
                let tables_pos = p.pos();
                if p.ident()? != "tables" {
                    return at(tables_pos, "a publication takes `tables A, B`");
                }
                let mut tables: Vec<String> = Vec::new();
                loop {
                    let (pos, table) = (p.pos(), p.ident()?);
                    if tables.contains(&table) {
                        return at(pos, format!("`{table}` is listed twice"));
                    }
                    tables.push(table);
                    if !p.eat(',') {
                        break;
                    }
                }
                p.expect('}')?;
                cluster.publications.push(Publication { name, tables });
            }
            "subscription" => {
                let (name_pos, name) = (p.pos(), p.ident()?);
                if !plain(&name) {
                    return at(
                        name_pos,
                        format!("subscription `{name}`: use lowercase letters, digits and `_`"),
                    );
                }
                if cluster.subscriptions.iter().any(|held| held.name == name) {
                    return at(name_pos, format!("subscription `{name}` is declared twice"));
                }
                let mut subscription = Subscription {
                    name,
                    source: String::new(),
                    publication: String::new(),
                    connect_env: None,
                };
                p.expect('{')?;
                let mut set: Vec<String> = Vec::new();
                while !p.eat('}') {
                    let (key_pos, key) = (p.pos(), p.ident()?);
                    if set.contains(&key) {
                        return at(key_pos, format!("`{key}` is set twice"));
                    }
                    set.push(key.clone());
                    match key.as_str() {
                        "from" => {
                            subscription.source = p.ident()?;
                            if p.peek() != Some(&crate::parse::Tok::Op(".")) {
                                return at(key_pos, "`from` takes `datasource.publication`");
                            }
                            p.skip();
                            subscription.publication = p.ident()?;
                        }
                        "connect" => {
                            subscription.connect_env = Some(env(p, "connect", key_pos)?);
                        }
                        other => {
                            return at(
                                key_pos,
                                format!("a subscription takes from and connect, not `{other}`"),
                            );
                        }
                    }
                }
                if subscription.source.is_empty() || subscription.connect_env.is_none() {
                    return at(
                        name_pos,
                        format!(
                            "subscription `{}` needs `from datasource.publication` and `connect env(\"NAME\")`",
                            subscription.name
                        ),
                    );
                }
                cluster.subscriptions.push(subscription);
            }

            other => {
                return at(
                    pos,
                    format!(
                        "a cluster takes system, database, synchronous, standby, reader, publication, subscription and manage, not `{other}`"
                    ),
                );
            }
        }
    }
    if seen.is_empty() {
        return at(start, "an empty `cluster` declares nothing; leave it out");
    }
    if let Some(sync) = &cluster.synchronous {
        let declared = |name: &String| cluster.standbys.iter().any(|s| s.name == *name);
        if let Some(name) = sync.names.iter().find(|name| !declared(name)) {
            return at(
                synchronous_at,
                format!("`synchronous` names `{name}`, which is not a standby declared here"),
            );
        }
    }
    let slots: Vec<&String> = cluster
        .standbys
        .iter()
        .filter_map(|s| s.slot.as_ref())
        .collect();
    if let Some(slot) =
        (slots.iter().enumerate()).find_map(|(at, s)| slots[..at].contains(s).then_some(s))
    {
        return at(start, format!("slot `{slot}` is given to two standbys"));
    }
    Ok(cluster)
}

/// What needs the whole schema: a publication's tables are models of its datasource that
/// PostgreSQL can publish, and nothing routes reads beside a sharded model yet. Gives the
/// message.
pub(crate) fn check(schema: &Schema, source: &Datasource) -> std::result::Result<(), String> {
    let Some(cluster) = &source.cluster else {
        return Ok(());
    };
    let held = |m: &&Model| {
        schema
            .datasource_of(m)
            .is_some_and(|d| d.name == source.name)
    };
    for publication in &cluster.publications {
        for table in &publication.tables {
            let what = format!("publication `{}`: `{table}`", publication.name);
            let Some(model) = schema.models.iter().filter(held).find(|m| m.name == *table) else {
                return Err(format!(
                    "{what} is not a model of datasource `{}`",
                    source.name
                ));
            };
            if model.primary_key.is_empty() {
                return Err(format!(
                    "{what} has no primary key, so an update or delete of it would fail once published"
                ));
            }
            if model.storage == StoragePolicy::MemoryOnly {
                return Err(format!(
                    "{what} is MemoryOnly, and an unlogged table is not published"
                ));
            }
            if model.tenant {
                return Err(format!("{what} is @@tenant, which has a table per tenant"));
            }
        }
    }
    for subscription in &cluster.subscriptions {
        let what = format!("subscription `{}`", subscription.name);
        if subscription.source == source.name {
            return Err(format!(
                "{what} is from its own datasource `{}`",
                source.name
            ));
        }
        let published = (schema.datasources.iter())
            .find(|d| d.name == subscription.source)
            .and_then(|d| d.cluster.as_ref())
            .and_then(|c| (c.publications.iter()).find(|p| p.name == subscription.publication));
        let Some(published) = published else {
            return Err(format!(
                "{what}: datasource `{}` declares no publication `{}`",
                subscription.source, subscription.publication
            ));
        };
        for table in &published.tables {
            let Some(model) = schema.model(table) else {
                continue;
            };
            // A mirror is a plain table that replication fills.
            let unsupported = [
                (model.partition.is_some(), "@@partition"),
                (model.shard.is_some(), "@@shard"),
                (model.namespace != "public", "@@namespace"),
            ];
            if let Some((_, what_not)) = unsupported.iter().find(|(used, _)| *used) {
                return Err(format!(
                    "{what}: `{table}` is {what_not}, which a mirror does not carry yet"
                ));
            }
            // Two models of one table name in this datasource cannot both exist.
            if (schema.models.iter().filter(held)).any(|m| m.table == model.table) {
                return Err(format!(
                    "{what}: `{table}` would be mirrored into table `{}`, which a model of datasource `{}` already has",
                    model.table, source.name
                ));
            }
        }
    }
    let routed = cluster.reader || cluster.standbys.iter().any(|s| s.routed);
    if let Some(model) = schema
        .models
        .iter()
        .filter(held)
        .find(|m| m.shard.is_some())
        && routed
    {
        return Err(format!(
            "`{}` is @@shard: a standby `url` and `reader` are refused beside a sharded model until routing is tested on a multi-node cluster",
            model.name
        ));
    }
    Ok(())
}

/// The block in schema form, indented inside its datasource.
pub(crate) fn text(cluster: &Cluster) -> String {
    use std::fmt::Write as _;
    let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let mut out = String::from("\n  cluster {\n");
    for (block, settings) in [("system", &cluster.system), ("database", &cluster.database)] {
        if settings.is_empty() {
            continue;
        }
        let _ = writeln!(out, "    {block} {{");
        for (name, value) in settings {
            let _ = writeln!(out, "      {name} {}", quote(value));
        }
        out.push_str("    }\n");
    }
    if let Some(sync) = &cluster.synchronous {
        let _ = writeln!(out, "    synchronous {}", quote(&sync.text()));
    }
    for standby in &cluster.standbys {
        let _ = writeln!(out, "    standby {} {{", standby.name);
        if let Some(slot) = &standby.slot {
            let _ = writeln!(out, "      slot {}", quote(slot));
        }
        if let Some(lag) = standby.lag_ms {
            let _ = writeln!(out, "      lag {}", quote(&duration_text(lag)));
        }
        if let Some(var) = &standby.url_env {
            let _ = writeln!(out, "      url env({})", quote(var));
        }
        out.push_str("    }\n");
    }
    if let Some(var) = &cluster.reader_env {
        let _ = writeln!(out, "    reader env({})", quote(var));
    }
    for publication in &cluster.publications {
        let _ = writeln!(
            out,
            "    publication {} {{\n      tables {}\n    }}",
            publication.name,
            publication.tables.join(", ")
        );
    }
    for subscription in &cluster.subscriptions {
        let _ = writeln!(
            out,
            "    subscription {} {{\n      from {}.{}",
            subscription.name, subscription.source, subscription.publication
        );
        if let Some(var) = &subscription.connect_env {
            let _ = writeln!(out, "      connect env({})", quote(var));
        }
        out.push_str("    }\n");
    }
    if cluster.verify_only {
        out.push_str("    manage \"verify\"\n");
    }
    out.push_str("  }\n");
    out
}

/// Whether a datasource's clients may read from somewhere other than its primary: the block
/// names a standby with a `url`, or a `reader`.
pub fn routed(source: &Datasource) -> bool {
    (source.cluster.as_ref()).is_some_and(|c| c.reader || c.standbys.iter().any(|s| s.routed))
}

/// Whether a function only reads, so a client may run it on a standby: its body has no
/// write, calls no procedure and only functions that themselves only read, and names no
/// `MemoryOnly` model, whose table a standby does not have. The proof is conservative: a
/// function it cannot show to be read-only stays on the primary.
pub fn reads_only(schema: &Schema, routine: &crate::logic::Routine) -> bool {
    use crate::logic::{Expr, Routine, RoutineKind, Stmt};
    fn clean(schema: &Schema, body: &[Stmt], seen: &mut Vec<String>) -> bool {
        body.iter().all(|s| {
            let writes = matches!(
                s,
                Stmt::Insert { .. }
                    | Stmt::Update { .. }
                    | Stmt::Delete { .. }
                    | Stmt::Set { .. }
                    | Stmt::SetNew { .. }
                    | Stmt::AfterCommit(_)
                    | Stmt::Batch { .. }
                    | Stmt::Call { .. }
            );
            let mut calls = true;
            for e in crate::redis::exprs(s) {
                crate::redis::each_expr(e, &mut |e| {
                    if let Expr::Call {
                        name,
                        builtin: false,
                        ..
                    } = e
                    {
                        calls &= function(schema, name, seen);
                    }
                });
            }
            let inner = crate::redis::blocks(s);
            !writes && calls && inner.into_iter().all(|block| clean(schema, block, seen))
        })
    }
    fn function(schema: &Schema, name: &str, seen: &mut Vec<String>) -> bool {
        // One already being looked at adds nothing: its own body decides.
        if seen.iter().any(|s| s == name) {
            return true;
        }
        let Some(called) = schema.routines.iter().find(|r| r.name == name) else {
            return false;
        };
        seen.push(name.to_string());
        whole(schema, called, seen)
    }
    fn whole(schema: &Schema, r: &Routine, seen: &mut Vec<String>) -> bool {
        let stored = |name: &String| {
            (schema.model(name)).is_none_or(|m| m.storage != crate::StoragePolicy::MemoryOnly)
        };
        matches!(r.kind, RoutineKind::Function { .. })
            && crate::logic::models(r).iter().all(stored)
            && clean(schema, &r.body, seen)
    }
    whole(schema, routine, &mut vec![routine.name.clone()])
}
