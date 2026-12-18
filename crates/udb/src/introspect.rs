//! Reads a live PostgreSQL database into a [`State`].
use crate::{Check, Column, ForeignKey, Function, Index, Partitioning, Result, State, idents};
use postgres::Client;
use std::sync::Arc;

/// Tables in user schemas that no extension owns.
/// Partitioned tables count; their partitions are read as part of them, not as tables.
const USER_TABLE: &str = "c.relkind IN ('r', 'p') AND NOT c.relispartition AND n.nspname !~ '^pg_' AND n.nspname <> 'information_schema' \
     AND NOT EXISTS (SELECT 1 FROM pg_depend x WHERE x.classid = 'pg_class'::regclass \
                     AND x.objid = c.oid AND x.deptype = 'e')";

pub struct Caps {
    /// `server_version_num`, such as 170004.
    pub version: i32,
    /// Whether the `vector` extension can be created.
    pub vector: bool,
}

pub(crate) fn sql<T>(result: std::result::Result<T, postgres::Error>) -> Result<T> {
    result.map_err(|e| match e.as_db_error() {
        Some(db) => format!("PostgreSQL: {}", db.message()),
        None => format!("PostgreSQL: {e}"),
    })
}

/// Connects with TLS when the server offers it, verified against the system's root
/// certificates. `sslmode=require` in the URL refuses a plaintext connection.
pub fn connect(url: &str) -> Result<Client> {
    sql(Client::connect(
        url,
        tokio_postgres_rustls::MakeRustlsConnect::new(tls()?),
    ))
}

/// `connect`, to another database of the same server.
pub fn connect_db(url: &str, database: &str) -> Result<Client> {
    let mut config: postgres::Config = url.parse().map_err(|e| format!("PostgreSQL: {e}"))?;
    sql(config
        .dbname(database)
        .connect(tokio_postgres_rustls::MakeRustlsConnect::new(tls()?)))
}

/// TLS for a client: servers are verified against the system's root certificates.
pub(crate) fn tls() -> Result<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    Ok(rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| e.to_string())?
    .with_root_certificates(roots)
    .with_no_client_auth())
}

/// Refuses servers older than PostgreSQL 17.
pub fn caps(client: &mut Client) -> Result<Caps> {
    let row = sql(client.query_one(
        "SELECT current_setting('server_version_num')::int4, \
         EXISTS (SELECT 1 FROM pg_available_extensions WHERE name = 'vector')",
        &[],
    ))?;
    let caps = Caps {
        version: row.get(0),
        vector: row.get(1),
    };
    if caps.version < 170_000 {
        return Err(format!(
            "PostgreSQL 17 or later is required; the server is {}",
            caps.version / 10_000
        ));
    }
    Ok(caps)
}

pub fn state(client: &mut impl postgres::GenericClient) -> Result<State> {
    let mut state = State::default();
    for row in sql(client.query("SELECT nspname::text FROM pg_namespace", &[]))? {
        state.schemas.insert(row.get(0));
    }
    for row in sql(client.query("SELECT extname::text FROM pg_extension", &[]))? {
        state.extensions.insert(row.get(0));
    }
    // Read after the tables below; Citus's own local tables (`n`, not `t`) are not sharded.
    let shards = state.extensions.contains("citus").then_some(
        "SELECT n.nspname::text, c.relname::text, p.partmethod::text, \
           column_to_column_name(p.logicalrelid, p.partkey)::text \
         FROM pg_dist_partition p JOIN pg_class c ON c.oid = p.logicalrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE p.partmethod = 'h' OR p.repmodel = 't'",
    );
    let enums = "SELECT t.typname::text, ARRAY(SELECT e.enumlabel::text FROM pg_enum e \
                 WHERE e.enumtypid = t.oid ORDER BY e.enumsortorder) \
                 FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
                 WHERE t.typtype = 'e' AND n.nspname = 'public'";
    for row in sql(client.query(enums, &[]))? {
        state.enums.insert(row.get(0), row.get(1));
    }
    // An enum is spelled "Name" whatever the search path; everything else as format_type.
    let columns = format!(
        "SELECT n.nspname::text, c.relname::text, a.attname::text, \
           CASE WHEN et.typtype = 'e' \
                THEN '\"' || et.typname || '\"' || CASE WHEN t.typcategory = 'A' THEN '[]' ELSE '' END \
                ELSE format_type(a.atttypid, a.atttypmod) END, \
           a.attnotnull, pg_get_expr(d.adbin, d.adrelid), c.relpersistence = 'u', \
           col_description(c.oid, a.attnum), coalesce(a.attgenerated = 's', false) \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped \
         LEFT JOIN pg_type t ON t.oid = a.atttypid \
         LEFT JOIN pg_type et ON et.oid = CASE WHEN t.typcategory = 'A' THEN t.typelem ELSE t.oid END \
         LEFT JOIN pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum \
         WHERE {USER_TABLE} ORDER BY 1, 2, a.attnum"
    );
    for row in sql(client.query(&columns, &[]))? {
        let table = state.tables.entry((row.get(0), row.get(1))).or_default();
        table.unlogged = row.get(6);
        if let Some(name) = row.get::<_, Option<String>>(2) {
            let default: Option<String> = row.get(5);
            // A default this crate wrote as SQL text is compared as written, from the comment.
            let written = row
                .get::<_, Option<String>>(7)
                .and_then(|c| c.strip_prefix(crate::NOTED_DEFAULT).map(str::to_string))
                .filter(|_| default.is_some());
            table.columns.push(Column {
                name,
                // Six digits is the most a time keeps: `timestamp(6)` is `timestamp`.
                ty: row
                    .get::<_, String>(3)
                    .replace("timestamp(6)", "timestamp")
                    .replace("time(6)", "time"),
                nullable: !row.get::<_, bool>(4),
                noted: written.is_some(),
                default: written.or(default),
                was: None,
                sequence: None,
                generated: row.get(8),
            });
        }
    }
    let names = |relation: &str, keys: &str| {
        format!(
            "ARRAY(SELECT a.attname::text FROM unnest({keys}) WITH ORDINALITY k(num, ord) \
             JOIN pg_attribute a ON a.attrelid = {relation} AND a.attnum = k.num ORDER BY k.ord)"
        )
    };
    let constraints = format!(
        "SELECT n.nspname::text, c.relname::text, con.conname::text, con.contype::text, {}, \
           fn.nspname::text, fc.relname::text, {}, con.confdeltype::text \
         FROM pg_constraint con JOIN pg_class c ON c.oid = con.conrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_class fc ON fc.oid = con.confrelid \
         LEFT JOIN pg_namespace fn ON fn.oid = fc.relnamespace \
         WHERE con.contype IN ('p', 'f', 'c') AND con.conparentid = 0 AND {USER_TABLE} ORDER BY 1, 2, 3",
        names("con.conrelid", "con.conkey"),
        names("con.confrelid", "con.confkey"),
    );
    for row in sql(client.query(&constraints, &[]))? {
        let Some(table) = state.tables.get_mut(&(row.get(0), row.get(1))) else {
            continue;
        };
        let (name, kind): (String, String) = (row.get(2), row.get(3));
        match kind.as_str() {
            "p" => (table.primary_key, table.pk_name) = (row.get(4), Some(name)),
            "c" => table.checks.push(Check {
                name,
                expr: String::new(),
            }),
            _ => table.foreign_keys.push(ForeignKey {
                name,
                columns: row.get(4),
                parent: (row.get(5), row.get(6)),
                parent_columns: row.get(7),
                on_delete: row.get::<_, String>(8).chars().next().unwrap_or('a'),
            }),
        }
    }
    let indexes = format!(
        "SELECT n.nspname::text, c.relname::text, ic.relname::text, i.indisunique, {}, \
           0 = ANY(i.indkey::int2[]) OR i.indpred IS NOT NULL OR am.amname <> 'btree' \
             OR EXISTS (SELECT 1 FROM unnest(i.indclass::oid[]) k JOIN pg_opclass o ON o.oid = k WHERE NOT o.opcdefault), \
           obj_description(ic.oid, 'pg_class'), pg_get_indexdef(ic.oid), \
           EXISTS (SELECT 1 FROM pg_constraint x WHERE x.conindid = ic.oid AND x.contype IN ('u', 'x')) \
         FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid JOIN pg_am am ON am.oid = ic.relam \
         JOIN pg_class c ON c.oid = i.indrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE NOT i.indisprimary AND {USER_TABLE}",
        names("i.indrelid", "i.indkey::int2[]"),
    );
    for row in sql(client.query(&indexes, &[]))? {
        let Some(table) = state.tables.get_mut(&(row.get(0), row.get(1))) else {
            continue;
        };
        let def = if row.get(5) {
            // Without this crate's comment the index is foreign and never matches a schema file.
            row.get::<_, Option<String>>(6)
                .unwrap_or_else(|| row.get(7))
        } else {
            idents(&row.get::<_, Vec<String>>(4))
        };
        table.indexes.insert(
            row.get(2),
            Index {
                unique: row.get(3),
                def,
                constraint: row.get(8),
            },
        );
    }
    // How each partitioned table is split, as `diff` writes it, and its partitions. A foreign
    // key that references a partitioned table gets one hidden constraint per partition; those
    // have a parent constraint and were skipped above.
    let partitioned = format!(
        "SELECT n.nspname::text, c.relname::text, p.partstrat::text, {} \
         FROM pg_partitioned_table p JOIN pg_class c ON c.oid = p.partrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace WHERE {USER_TABLE}",
        names("p.partrelid", "p.partattrs::int2[]"),
    );
    for row in sql(client.query(&partitioned, &[]))? {
        let Some(table) = state.tables.get_mut(&(row.get(0), row.get(1))) else {
            continue;
        };
        let strategy = match row.get::<_, String>(2).as_str() {
            "r" => "RANGE",
            "l" => "LIST",
            _ => "HASH",
        };
        table.partition = Some(Partitioning {
            by: format!("{strategy} {}", idents(&row.get::<_, Vec<String>>(3))),
            children: Default::default(),
            range: None,
        });
    }
    let pieces = format!(
        "SELECT n.nspname::text, c.relname::text, pc.relname::text, pg_get_expr(pc.relpartbound, pc.oid) \
         FROM pg_inherits i JOIN pg_class pc ON pc.oid = i.inhrelid AND pc.relispartition \
         JOIN pg_class c ON c.oid = i.inhparent JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE {USER_TABLE}"
    );
    for row in sql(client.query(&pieces, &[]))? {
        let table = state.tables.get_mut(&(row.get(0), row.get(1)));
        if let Some(partition) = table.and_then(|t| t.partition.as_mut()) {
            partition.children.insert(row.get(2), row.get(3));
        }
    }
    let today = sql(client.query_one("SELECT ((now() AT TIME ZONE 'UTC')::date)::text", &[]))?;
    state.today = Some(today.get(0));
    // Only functions and triggers this tool made: extensions own many functions in `public`.
    let functions = "SELECT p.proname::text, p.prokind::text, p.prorettype = 'trigger'::regtype, \
           pg_get_function_identity_arguments(p.oid), d.description \
         FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
         JOIN pg_description d ON d.objoid = p.oid AND d.classoid = 'pg_proc'::regclass AND d.objsubid = 0 \
         WHERE n.nspname = 'public' AND d.description LIKE 'udb:%'";
    for row in sql(client.query(functions, &[]))? {
        let comment: String = row.get(4);
        let mut parts = comment.splitn(3, ':').skip(1);
        let (signature, definition) = (
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
        );
        let kind = match (row.get::<_, String>(1).as_str(), row.get::<_, bool>(2)) {
            ("p", _) => 'p',
            (_, true) => 't',
            _ => 'f',
        };
        let function = Function {
            kind,
            args: row.get(3),
            signature: signature.into(),
            definition: definition.into(),
            create: String::new(),
            ..Function::default()
        };
        state.functions.insert(row.get(0), function);
    }
    let triggers = format!(
        "SELECT n.nspname::text, c.relname::text, t.tgname::text, d.description \
         FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN pg_description d ON d.objoid = t.oid AND d.classoid = 'pg_trigger'::regclass \
         WHERE NOT t.tgisinternal AND d.description LIKE 'udb:%' AND {USER_TABLE}"
    );
    for row in sql(client.query(&triggers, &[]))? {
        let Some(table) = state.tables.get_mut(&(row.get(0), row.get(1))) else {
            continue;
        };
        let comment: String = row.get(3);
        let definition = comment.trim_start_matches("udb:").to_string();
        table
            .triggers
            .insert(row.get(2), (definition, String::new()));
    }
    let shards = match shards {
        Some(query) => sql(client.query(query, &[]))?,
        None => Vec::new(),
    };
    for row in shards {
        if let Some(table) = state.tables.get_mut(&(row.get(0), row.get(1))) {
            table.shard = Some(match row.get::<_, Option<String>>(3) {
                Some(column) if row.get::<_, String>(2) == "h" => udb_schema::Shard::Key(column),
                _ => udb_schema::Shard::Reference,
            });
        }
    }
    state.access = crate::access::live(client)?;
    Ok(state)
}

/// Runs a plan's statements one at a time inside `transaction`. Each goes through the
/// extended protocol, which refuses a string holding more than one command, so text from
/// a schema file (a `@@check` expression) cannot carry a second statement past the plan's
/// data-loss report.
pub fn apply(
    transaction: &mut postgres::Transaction<'_>,
    plan: &crate::diff::Plan,
) -> std::result::Result<(), postgres::Error> {
    for statement in &plan.statements {
        transaction.execute(statement.as_str(), &[])?;
    }
    Ok(())
}

/// Refuses a server whose major version the schema's datasource does not list.
pub fn check_version(schema: &udb_schema::Schema, caps: &Caps) -> Result<()> {
    let Some(source) = schema.datasource() else {
        return Ok(());
    };
    let major = (caps.version / 10_000) as u32;
    if source.versions.is_empty() || source.versions.contains(&major) {
        return Ok(());
    }
    let listed: Vec<String> = source.versions.iter().map(u32::to_string).collect();
    Err(format!(
        "the server is PostgreSQL {major}; the schema's datasource `{}` is for version {} only",
        source.name,
        listed.join(", ")
    ))
}

/// The columns of a plain index definition, `("a", "b")`.
pub fn plain_columns(def: &str) -> Vec<String> {
    let inner = def.trim().trim_start_matches('(').trim_end_matches(')');
    inner
        .split("\", \"")
        .map(|c| c.trim_matches('"').replace("\"\"", "\""))
        .filter(|c| !c.is_empty())
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;

    /// A datasource's version list admits exactly those major versions; without a list, or
    /// without a datasource, any supported server is accepted.
    #[test]
    fn a_datasource_version_list_refuses_other_servers() {
        let schema = |version: &str| {
            udb_schema::parse(&format!(
                "datasource db {{\n  provider \"postgresql\"\n  {version}\n}}\nmodel A {{\n  id Int @id\n}}\n"
            ))
            .unwrap()
        };
        let server = |major: i32| Caps {
            version: major * 10_000 + 4,
            vector: false,
        };
        let listed = schema("version \"17, 19\"");
        assert!(check_version(&listed, &server(17)).is_ok());
        assert!(check_version(&listed, &server(19)).is_ok());
        let refused = check_version(&listed, &server(18)).unwrap_err().to_string();
        assert_eq!(
            refused,
            "the server is PostgreSQL 18; the schema's datasource `db` is for version 17, 19 only"
        );
        assert!(check_version(&schema(""), &server(18)).is_ok());
        let plain = udb_schema::parse("model A {\n  id Int @id\n}\n").unwrap();
        assert!(check_version(&plain, &server(18)).is_ok());
    }
}
