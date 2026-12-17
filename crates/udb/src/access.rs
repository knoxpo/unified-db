//! Roles, grants and row-level security from a schema's `role` declarations, `@@allow`
//! rules, `policy` blocks and `@deny` columns.
//!
//! Each role becomes a PostgreSQL role without login, commented `udb:` so that only roles
//! this tool made are ever changed. A rule becomes table privileges for its roles and one
//! permissive policy per command; `@deny` narrows a role's privilege to the other columns.
//! Row security is enabled on a table with rules but not forced, so the table's owner (the
//! login that pushes, and the app's login when it is the same) is not restricted: requests
//! are restricted by switching to a role for the transaction, as the clients' `as` does.
use crate::{MAX_IDENT, Name, Result, State, hash, ident, literal, logic, qualified};
use postgres::GenericClient;
use std::collections::{BTreeMap, BTreeSet};
use udb_schema::{Model, Op, Rule, Schema, logic::Expr};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Access {
    /// Roles this tool manages, with their parents. Live: the roles commented `udb:`.
    pub roles: BTreeMap<String, BTreeSet<String>>,
    /// Live only: every role on the server, to refuse taking over one this tool did not make.
    pub existing: BTreeSet<String>,
    /// Managed roles that may log in. Desired: every role, when a model is spread over Citus
    /// nodes, since Citus connects to its workers as the role a transaction switched to.
    pub login: BTreeSet<String>,
    pub tables: BTreeMap<Name, TableAccess>,
    /// `USAGE` on a schema other than `public`: (schema, role).
    pub usage: BTreeSet<(String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TableAccess {
    /// Row-level security is enabled.
    pub rls: bool,
    /// Live only: the table has a policy this tool did not make, so its row security is
    /// someone else's too and is never turned off.
    pub foreign: bool,
    /// Policies this tool manages, by name: the hash of the statement that makes it, and
    /// (desired only) the statement.
    pub policies: BTreeMap<String, (String, String)>,
    /// (role, privilege, column), the column empty for the whole table. Live: managed roles.
    pub grants: BTreeSet<(String, String, String)>,
}

fn command(op: Op) -> &'static str {
    match op {
        Op::Read => "SELECT",
        Op::Create => "INSERT",
        Op::Update => "UPDATE",
        Op::Delete => "DELETE",
    }
}

/// A name PostgreSQL keeps whole: past 63 bytes, a prefix and a hash of the rest.
fn fit(name: String) -> String {
    if name.len() <= MAX_IDENT {
        return name;
    }
    let mut cut = 54;
    while !name.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}_{}", &name[..cut], hash(&name))
}

/// The policies one rule becomes: `FOR ALL` when it allows everything, else one per
/// operation, named after the rule (or, unnamed, after what it allows and to whom).
fn policies(schema: &Schema, model: &Model, rule: &Rule) -> Result<Vec<(String, String)>> {
    let table = (model.namespace.clone(), model.table.clone());
    let base = rule.name.clone().unwrap_or_else(|| {
        let ops: Vec<&str> = match rule.ops.len() == Op::ALL.len() {
            true => vec!["all"],
            false => rule.ops.iter().map(|o| o.name()).collect(),
        };
        format!("allow_{}_{}", ops.join("_"), rule.roles.join("_"))
    });
    let sql = |e: &Option<Expr>| {
        e.as_ref()
            .map(|e| logic::condition(schema, model, &model.table, e))
            .transpose()
    };
    let (using, check) = (sql(&rule.using)?, sql(&rule.check)?);
    let roles: Vec<String> = rule.roles.iter().map(|r| ident(r)).collect();
    let commands: Vec<Option<Op>> = match rule.ops.len() == Op::ALL.len() {
        true => vec![None],
        false => rule.ops.iter().copied().map(Some).collect(),
    };
    let mut out = Vec::new();
    for op in &commands {
        let name = match (commands.len(), op) {
            (1, _) | (_, None) => base.clone(),
            (_, Some(op)) => format!("{base}_{}", op.name()),
        };
        // `where` limits the rows a command finds, `check` the rows it writes. Without a
        // `check`, an update's new row must still pass `where`, PostgreSQL's default.
        let (find, write) = match op {
            Some(Op::Read | Op::Delete) => (Some(using.as_deref().unwrap_or("TRUE")), None),
            Some(Op::Create) => (None, Some(check.as_deref().unwrap_or("TRUE"))),
            Some(Op::Update) | None => (Some(using.as_deref().unwrap_or("TRUE")), check.as_deref()),
        };
        let mut create = format!(
            "CREATE POLICY {} ON {} AS PERMISSIVE FOR {} TO {}",
            ident(&fit(name.clone())),
            qualified(&table),
            op.map_or("ALL", command),
            roles.join(", ")
        );
        if let Some(find) = find {
            create += &format!(" USING ({find})");
        }
        if let Some(write) = write {
            create += &format!(" WITH CHECK ({write})");
        }
        out.push((fit(name), create));
    }
    Ok(out)
}

/// Every role `role` inherits from, directly or through its parents.
fn ancestors(schema: &Schema, role: &str) -> BTreeSet<String> {
    let (mut found, mut todo) = (BTreeSet::new(), vec![role.to_string()]);
    while let Some(r) = todo.pop() {
        for parent in schema
            .roles
            .iter()
            .filter(|x| x.name == r)
            .flat_map(|x| &x.parents)
        {
            if found.insert(parent.clone()) {
                todo.push(parent.clone());
            }
        }
    }
    found
}

/// What a schema asks for. `schema` has its models placed in the namespaces their tables
/// live in, tenant models in the tenant's schema.
pub fn desired(schema: &Schema) -> Result<Access> {
    let mut access = Access::default();
    for role in &schema.roles {
        if role.name.len() > MAX_IDENT {
            return Err(format!(
                "role {} is longer than PostgreSQL's {MAX_IDENT} bytes",
                role.name
            ));
        }
        let parents = role.parents.iter().cloned().collect();
        access.roles.insert(role.name.clone(), parents);
    }
    if schema.models.iter().any(|m| m.shard.is_some()) {
        access.login = access.roles.keys().cloned().collect();
    }
    for model in &schema.models {
        let mut table = TableAccess {
            rls: !model.rules.is_empty(),
            ..TableAccess::default()
        };
        for rule in &model.rules {
            for (name, create) in policies(schema, model, rule)? {
                // Two unnamed rules allowing the same to the same roles: number the second.
                let mut unique = name.clone();
                let mut n = 2;
                while table.policies.contains_key(&unique) {
                    unique = fit(format!("{name}_{n}"));
                    n += 1;
                }
                let create = match unique == name {
                    true => create,
                    false => create.replacen(&ident(&name), &ident(&unique), 1),
                };
                table.policies.insert(unique, (hash(&create), create));
            }
        }
        // Each role's operations, from every rule naming it.
        let mut ops: BTreeMap<&str, BTreeSet<Op>> = BTreeMap::new();
        for rule in &model.rules {
            for role in &rule.roles {
                ops.entry(role)
                    .or_default()
                    .extend(rule.ops.iter().copied());
            }
        }
        for (role, ops) in ops {
            for op in ops {
                let denied: Vec<&str> = model
                    .scalars()
                    .filter(|(_, s)| {
                        s.deny
                            .iter()
                            .any(|d| d.ops.contains(&op) && d.roles.iter().any(|r| r == role))
                    })
                    .map(|(_, s)| s.column.as_str())
                    .collect();
                let privilege = command(op).to_string();
                if denied.is_empty() {
                    table.grants.insert((role.into(), privilege, String::new()));
                    continue;
                }
                // Every column but the denied ones; only reading and updating are denied.
                for (_, s) in model
                    .scalars()
                    .filter(|(_, s)| !denied.contains(&s.column.as_str()))
                {
                    table
                        .grants
                        .insert((role.into(), privilege.clone(), s.column.clone()));
                }
            }
            if model.namespace != "public" {
                access.usage.insert((model.namespace.clone(), role.into()));
            }
        }
        // A role holds its parents' privileges too: a column denied to it must not be
        // granted to any role it inherits, or the deny would not hold.
        for (field, s) in model.scalars() {
            for deny in &s.deny {
                for role in &deny.roles {
                    for ancestor in ancestors(schema, role) {
                        for op in &deny.ops {
                            let reaches = table.grants.iter().any(|(r, p, c)| {
                                *r == ancestor
                                    && p == command(*op)
                                    && (c.is_empty() || *c == s.column)
                            });
                            if reaches {
                                return Err(format!(
                                    "model {}: `{field}` is denied to {role} for {op}, but {role} inherits {ancestor}, \
                                     which may {op} it: deny it to {ancestor} too, or stop {role} inheriting {ancestor}",
                                    model.name,
                                    op = op.name()
                                ));
                            }
                        }
                    }
                }
            }
        }
        if table != TableAccess::default() {
            let name = (model.namespace.clone(), model.table.clone());
            access.tables.insert(name, table);
        }
    }
    Ok(access)
}

fn sql<T>(result: std::result::Result<T, postgres::Error>) -> Result<T> {
    result.map_err(|e| match e.as_db_error() {
        Some(db) => format!("PostgreSQL: {}", db.message()),
        None => format!("PostgreSQL: {e}"),
    })
}

const TABLES: &str = "c.relkind IN ('r', 'p') AND NOT c.relispartition \
     AND n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'";

/// What the database holds: managed roles, row security, managed policies, and the
/// privileges managed roles hold on tables and schemas.
pub fn live(client: &mut impl GenericClient) -> Result<Access> {
    let mut access = Access::default();
    let roles = "SELECT r.rolname::text, d.description, r.rolcanlogin FROM pg_roles r \
                 LEFT JOIN pg_shdescription d ON d.objoid = r.oid \
                 AND d.classoid = 'pg_authid'::regclass";
    for row in sql(client.query(roles, &[]))? {
        let (name, comment): (String, Option<String>) = (row.get(0), row.get(1));
        if comment.is_some_and(|c| c.starts_with("udb:")) {
            access.roles.insert(name.clone(), BTreeSet::new());
            if row.get::<_, bool>(2) {
                access.login.insert(name.clone());
            }
        }
        access.existing.insert(name);
    }
    let members = "SELECT p.rolname::text, c.rolname::text FROM pg_auth_members m \
                   JOIN pg_roles p ON p.oid = m.roleid JOIN pg_roles c ON c.oid = m.member";
    for row in sql(client.query(members, &[]))? {
        let (parent, child): (String, String) = (row.get(0), row.get(1));
        if access.roles.contains_key(&parent)
            && let Some(parents) = access.roles.get_mut(&child)
        {
            parents.insert(parent);
        }
    }
    let managed = |role: &str| access.roles.contains_key(role);
    let mut tables: BTreeMap<Name, TableAccess> = BTreeMap::new();
    let rls = format!(
        "SELECT n.nspname::text, c.relname::text FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relrowsecurity AND {TABLES}"
    );
    for row in sql(client.query(rls.as_str(), &[]))? {
        tables.entry((row.get(0), row.get(1))).or_default().rls = true;
    }
    let foreign = format!(
        "SELECT DISTINCT n.nspname::text, c.relname::text FROM pg_policy p \
         JOIN pg_class c ON c.oid = p.polrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_description d ON d.objoid = p.oid AND d.classoid = 'pg_policy'::regclass \
         WHERE (d.description IS NULL OR d.description NOT LIKE 'udb:%') AND {TABLES}"
    );
    for row in sql(client.query(foreign.as_str(), &[]))? {
        tables.entry((row.get(0), row.get(1))).or_default().foreign = true;
    }
    let policies = format!(
        "SELECT n.nspname::text, c.relname::text, p.polname::text, d.description \
         FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_description d ON d.objoid = p.oid AND d.classoid = 'pg_policy'::regclass \
         WHERE d.description LIKE 'udb:%' AND {TABLES}"
    );
    for row in sql(client.query(policies.as_str(), &[]))? {
        let comment: String = row.get(3);
        let hash = comment.trim_start_matches("udb:").to_string();
        let table = tables.entry((row.get(0), row.get(1))).or_default();
        table.policies.insert(row.get(2), (hash, String::new()));
    }
    let grants = format!(
        "SELECT n.nspname::text, c.relname::text, g.rolname::text, a.privilege_type::text, '' \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         CROSS JOIN LATERAL aclexplode(c.relacl) a JOIN pg_roles g ON g.oid = a.grantee \
         WHERE {TABLES} \
         UNION ALL \
         SELECT n.nspname::text, c.relname::text, g.rolname::text, a.privilege_type::text, \
         t.attname::text FROM pg_attribute t JOIN pg_class c ON c.oid = t.attrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         CROSS JOIN LATERAL aclexplode(t.attacl) a JOIN pg_roles g ON g.oid = a.grantee \
         WHERE t.attnum > 0 AND NOT t.attisdropped AND {TABLES}"
    );
    for row in sql(client.query(grants.as_str(), &[]))? {
        let role: String = row.get(2);
        if managed(&role) {
            let table = tables.entry((row.get(0), row.get(1))).or_default();
            table.grants.insert((role, row.get(3), row.get(4)));
        }
    }
    let usage = "SELECT n.nspname::text, g.rolname::text FROM pg_namespace n \
                 CROSS JOIN LATERAL aclexplode(n.nspacl) a JOIN pg_roles g ON g.oid = a.grantee \
                 WHERE a.privilege_type = 'USAGE'";
    for row in sql(client.query(usage, &[]))? {
        let role: String = row.get(1);
        if managed(&role) {
            access.usage.insert((row.get(0), role));
        }
    }
    access.tables = tables;
    Ok(access)
}

/// Statements to run before the rest of a push, and after it.
///
/// Before: dropping managed policies that changed, or every one when the rest of the push
/// changes anything, since a policy can stand in the way of altering a column or replacing
/// a function it uses. After: roles and memberships, privileges, row security, policies.
// ponytail: dropping every policy when anything else changes trades a few statements for
// not tracking which columns and functions each policy uses.
pub fn plan(
    desired: &State,
    live: &State,
    rebuild: bool,
    notes: &mut Vec<String>,
) -> Result<(Vec<String>, Vec<String>)> {
    let (want, have) = (&desired.access, &live.access);
    let (mut before, mut after) = (Vec::new(), Vec::new());
    // A role of a schema with a model Citus spreads may log in: Citus connects to each
    // worker as the role a transaction switched to, and a statement on a distributed table
    // fails for one that may not. It is given no password, so where it can log in is what
    // each node's pg_hba.conf allows without one. LOGIN is given and never taken back here:
    // roles belong to the whole server, and another database's schema may need it.
    for role in want.login.difference(&have.login) {
        notes.push(format!(
            "role {role} may log in, as Citus connects to its workers as it; it has no password, so each \
             node's pg_hba.conf decides where from"
        ));
        if have.roles.contains_key(role) {
            after.push(format!("ALTER ROLE {} LOGIN", ident(role)));
        }
    }
    for role in want.roles.keys() {
        if have.roles.contains_key(role) {
            continue;
        }
        if have.existing.contains(role) {
            return Err(format!(
                "role {role} already exists and was not made by udb push: rename the role in the schema file, \
                 or let this schema manage it with COMMENT ON ROLE {} IS 'udb:'",
                ident(role)
            ));
        }
        let name = ident(role);
        let login = match want.login.contains(role) {
            true => "LOGIN",
            false => "NOLOGIN",
        };
        after.push(format!("CREATE ROLE {name} {login}"));
        after.push(format!("COMMENT ON ROLE {name} IS 'udb:'"));
        // The pushing login may switch to it; it does not take on the role's privileges or
        // policies itself.
        after.push(format!(
            "GRANT {name} TO CURRENT_USER WITH INHERIT FALSE, SET TRUE"
        ));
    }
    let none = BTreeSet::new();
    for (role, parents) in &want.roles {
        let held = have.roles.get(role).unwrap_or(&none);
        for parent in parents.difference(held) {
            after.push(format!("GRANT {} TO {}", ident(parent), ident(role)));
        }
        for parent in held.difference(parents) {
            after.push(format!("REVOKE {} FROM {}", ident(parent), ident(role)));
        }
    }
    for (role, held) in have
        .roles
        .iter()
        .filter(|(r, _)| !want.roles.contains_key(*r))
    {
        // Memberships belong to the whole server: only one in a role this schema declares is
        // this schema's to take back, since it would carry that role's access here.
        for parent in held.iter().filter(|p| want.roles.contains_key(*p)) {
            after.push(format!("REVOKE {} FROM {}", ident(parent), ident(role)));
        }
        notes.push(format!(
            "role {role} is not in the schema file; its privileges here are revoked, and the role is kept \
             because roles belong to the whole server: DROP ROLE {} when no database uses it",
            ident(role)
        ));
    }
    let empty = TableAccess::default();
    // A table the file no longer declares but that stays (no --prune) keeps no managed
    // policy or privilege. Its row security stays on, so it fails closed. Done first, while
    // it still has its old name and before any drop.
    let renamed: BTreeSet<Name> = desired
        .tables
        .iter()
        .filter_map(|(name, t)| t.was.as_ref().map(|w| (name.0.clone(), w.clone())))
        .collect();
    for (name, table) in &have.tables {
        let gone = !desired.tables.contains_key(name) && !renamed.contains(name);
        if !gone || !live.tables.contains_key(name) {
            continue;
        }
        for policy in table.policies.keys() {
            before.push(format!(
                "DROP POLICY {} ON {}",
                ident(policy),
                qualified(name)
            ));
        }
        for (role, privilege, column) in &table.grants {
            let on = match column.is_empty() {
                true => format!("{privilege} ON {}", qualified(name)),
                false => format!("{privilege} ({}) ON {}", ident(column), qualified(name)),
            };
            before.push(format!("REVOKE {on} FROM {}", ident(role)));
        }
    }
    let (mut privileges, mut security, mut made) = (Vec::new(), Vec::new(), Vec::new());
    for (name, table) in &desired.tables {
        let want_table = want.tables.get(name).unwrap_or(&empty);
        // A renamed table keeps its policies and privileges under the new name.
        let was = table.was.as_ref().map(|w| (name.0.clone(), w.clone()));
        let (live_name, have_table) = match (have.tables.get(name), &was) {
            (Some(t), _) => (name, t),
            (None, Some(was)) if live.tables.contains_key(was) => {
                (was, have.tables.get(was).unwrap_or(&empty))
            }
            _ => (name, &empty),
        };
        let mut kept = BTreeSet::new();
        for (policy, (hash, _)) in &have_table.policies {
            let same = want_table
                .policies
                .get(policy)
                .is_some_and(|w| &w.0 == hash);
            if same && !rebuild {
                kept.insert(policy);
                continue;
            }
            before.push(format!(
                "DROP POLICY {} ON {}",
                ident(policy),
                qualified(live_name)
            ));
        }
        for (policy, (hash, create)) in &want_table.policies {
            if kept.contains(policy) {
                continue;
            }
            made.push(create.clone());
            made.push(format!(
                "COMMENT ON POLICY {} ON {} IS {}",
                ident(policy),
                qualified(name),
                literal(&format!("udb:{hash}"))
            ));
        }
        match (want_table.rls, have_table.rls) {
            (true, false) => security.push(format!(
                "ALTER TABLE {} ENABLE ROW LEVEL SECURITY",
                qualified(name)
            )),
            // Only where this tool's policies were: row security someone else turned on stays.
            (false, true) if !have_table.policies.is_empty() && !have_table.foreign => security
                .push(format!(
                    "ALTER TABLE {} DISABLE ROW LEVEL SECURITY",
                    qualified(name)
                )),
            _ => {}
        }
        let on = |privilege: &str, column: &str| match column.is_empty() {
            true => format!("{privilege} ON {}", qualified(name)),
            false => format!("{privilege} ({}) ON {}", ident(column), qualified(name)),
        };
        for (role, privilege, column) in want_table.grants.difference(&have_table.grants) {
            privileges.push(format!(
                "GRANT {} TO {}",
                on(privilege, column),
                ident(role)
            ));
        }
        let columns: BTreeSet<&str> = table.columns.iter().map(|c| c.name.as_str()).collect();
        for (role, privilege, column) in have_table.grants.difference(&want_table.grants) {
            // A dropped column took its privileges along; a renamed one keeps them.
            if column.is_empty() || columns.contains(column.as_str()) {
                privileges.push(format!(
                    "REVOKE {} FROM {}",
                    on(privilege, column),
                    ident(role)
                ));
            }
        }
    }
    for (schema, role) in want.usage.difference(&have.usage) {
        privileges.push(format!(
            "GRANT USAGE ON SCHEMA {} TO {}",
            ident(schema),
            ident(role)
        ));
    }
    for (schema, role) in have.usage.difference(&want.usage) {
        if desired.schemas.contains(schema) {
            privileges.push(format!(
                "REVOKE USAGE ON SCHEMA {} FROM {}",
                ident(schema),
                ident(role)
            ));
        }
    }
    after.extend(privileges);
    after.extend(security);
    after.extend(made);
    Ok((before, after))
}

/// Whether a condition reads another model. A client applies a rule's condition as written,
/// so a query inside it would see rows its own rules hide: with `rules "client"` that is
/// refused rather than enforced more loosely than the database would.
fn queries(e: &Expr) -> bool {
    match e {
        Expr::Query { .. } => true,
        Expr::Not(inner) | Expr::Neg(inner) => queries(inner),
        Expr::Binary { left, right, .. } => queries(left) || queries(right),
        Expr::Call { args, .. } => args.iter().any(queries),
        _ => false,
    }
}

/// Each model's rules for each role, compiled for generated clients, as PostgreSQL would
/// apply its policies and column privileges: a role has its own rules and those of the roles
/// it inherits, rules combine with OR, and a rule without a condition allows every row. An
/// update's new row must pass the rule's `check`, or its `where` without one. A column is
/// hidden from a role when every role granting it that operation is denied the column.
pub fn client_rules(
    schema: &Schema,
) -> Result<BTreeMap<String, BTreeMap<String, udb_schema::ClientRules>>> {
    let client_only = schema
        .datasource()
        .is_some_and(|d| d.rules == udb_schema::RulesAt::Client);
    let mut out = BTreeMap::new();
    for model in &schema.models {
        let sql = |e: &Option<Expr>| -> Result<Option<String>> {
            match e {
                Some(e) if client_only && queries(e) => Err(format!(
                    "model `{}`: a rule's condition reads another model, which a client cannot check as the database would; use rules \"both\" or \"database\"",
                    model.name
                )),
                Some(e) => Ok(Some(logic::condition(schema, model, &model.table, e)?)),
                None => Ok(None),
            }
        };
        let mut compiled = Vec::new();
        for rule in &model.rules {
            compiled.push((rule, sql(&rule.using)?, sql(&rule.check)?));
        }
        let mut roles = BTreeMap::new();
        for role in &schema.roles {
            let mut set = ancestors(schema, &role.name);
            set.insert(role.name.clone());
            let set = &set;
            let applies = |op: Op| {
                compiled.iter().filter(move |(r, _, _)| {
                    r.ops.contains(&op) && r.roles.iter().any(|n| set.contains(n))
                })
            };
            // OR of each rule's condition; a rule without one allows every row.
            let any = |parts: Vec<Option<String>>| -> Option<String> {
                if parts.is_empty() {
                    return None;
                }
                match parts.iter().any(Option::is_none) {
                    true => Some("TRUE".into()),
                    false => Some(
                        parts
                            .into_iter()
                            .map(|p| format!("({})", p.unwrap_or_default()))
                            .collect::<Vec<_>>()
                            .join(" OR "),
                    ),
                }
            };
            let using = |op| any(applies(op).map(|(_, u, _)| u.clone()).collect());
            let rules = udb_schema::ClientRules {
                read: using(Op::Read),
                create: any(applies(Op::Create).map(|(_, _, c)| c.clone()).collect()),
                update: using(Op::Update),
                update_check: any(applies(Op::Update)
                    .map(|(_, u, c)| c.clone().or_else(|| u.clone()))
                    .collect()),
                delete: using(Op::Delete),
                deny_read: hidden(schema, model, &role.name, Op::Read),
                deny_update: hidden(schema, model, &role.name, Op::Update),
            };
            roles.insert(role.name.clone(), rules);
        }
        out.insert(model.name.clone(), roles);
    }
    Ok(out)
}

/// The columns of `model` `role` may not read (or update): those denied to every role in
/// `role`'s line that a rule grants the operation.
fn hidden(schema: &Schema, model: &Model, role: &str, op: Op) -> Vec<String> {
    let mut line = ancestors(schema, role);
    line.insert(role.to_string());
    let granting: Vec<&String> = line
        .iter()
        .filter(|r| {
            model
                .rules
                .iter()
                .any(|rule| rule.ops.contains(&op) && rule.roles.contains(r))
        })
        .collect();
    if granting.is_empty() {
        return Vec::new();
    }
    model
        .scalars()
        .filter(|(_, s)| {
            granting.iter().all(|r| {
                s.deny
                    .iter()
                    .any(|d| d.ops.contains(&op) && d.roles.contains(r))
            })
        })
        .map(|(_, s)| s.column.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = "datasource db {\n  provider \"postgresql\"\n  rules    \"client\"\n}\nrole customer\nrole staff\nrole admin inherits staff\nauth {\n  userId Int\n}\nmodel Order {\n  id         Int  @id\n  customerId Int\n  note       Text @deny(read, staff)\n  @@allow(read, customer, where: customerId == auth.userId)\n  @@allow(read, customer, where: id < 0)\n  @@allow(create, customer, check: customerId == auth.userId)\n  @@allow(update, customer, where: customerId == auth.userId)\n  @@allow(all, staff)\n}\n";

    /// Rules combine as PostgreSQL's permissive policies and column privileges do: OR across a
    /// role's rules, a rule without a condition is every row, inherited roles bring theirs,
    /// an update's new row passes `check` or else `where`, and a column is hidden when every
    /// role granting the operation is denied it.
    #[test]
    fn client_rules_combine_as_the_database_would() {
        let schema = udb_schema::parse(SCHEMA).unwrap();
        let rules = client_rules(&schema).unwrap();
        let order = &rules["Order"];
        let me = "(SELECT NULLIF(pg_catalog.current_setting('udb.userid', TRUE), '')::bigint)";
        let own = format!("(\"Order\".\"customerId\" = {me})");
        let customer = &order["customer"];
        assert_eq!(
            customer.read.as_deref(),
            Some(format!("({own}) OR ((\"Order\".\"id\" < 0))").as_str())
        );
        assert_eq!(
            customer.create.as_deref(),
            Some(format!("({own})").as_str())
        );
        assert_eq!(
            customer.update.as_deref(),
            Some(format!("({own})").as_str())
        );
        // Without a `check`, the updated row must still pass `where`.
        assert_eq!(customer.update_check, customer.update);
        assert_eq!(customer.delete, None);
        assert!(customer.deny_read.is_empty());
        // `all` with no condition is every row; admin has staff's rules and its hidden column.
        for role in ["staff", "admin"] {
            let r = &order[role];
            assert_eq!(
                (r.read.as_deref(), r.delete.as_deref()),
                (Some("TRUE"), Some("TRUE")),
                "{role}"
            );
            assert_eq!(r.deny_read, ["note"], "{role}");
        }
        // A condition that queries another model is refused when only the client checks.
        let querying = SCHEMA.replace("where: id < 0", "where: exists(Order where Order.id == 1)");
        let error = client_rules(&udb_schema::parse(&querying).unwrap()).unwrap_err();
        assert!(error.to_string().contains("reads another model"), "{error}");
        let both = querying.replace("rules    \"client\"", "rules    \"both\"");
        assert!(client_rules(&udb_schema::parse(&both).unwrap()).is_ok());
    }
}
