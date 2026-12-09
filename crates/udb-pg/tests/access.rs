//! Roles, privileges and row-level security on a live PostgreSQL: `UDB_PG_URL` names a
//! server whose user may create databases and roles. Without it the tests print a notice.
use postgres::{Client, Config, NoTls, error::SqlState};
use udb_pg::{State, desired, diff, introspect};

fn state(source: &str) -> State {
    desired(&db_schema::parse(source).unwrap()).unwrap()
}

/// Roles are shared by every database on the server, so each test names its own and drops
/// them, with its database, however the test ends.
struct Scratch {
    admin: Client,
    database: String,
    roles: Vec<String>,
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = self.admin.batch_execute(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.database
        ));
        for role in &self.roles {
            let _ = self
                .admin
                .batch_execute(&format!("DROP ROLE IF EXISTS \"{role}\""));
        }
    }
}

fn scratch(name: &str, roles: &[&str]) -> Option<(Client, Scratch)> {
    let Ok(url) = std::env::var("UDB_PG_URL") else {
        eprintln!("UDB_PG_URL is not set: skipping the PostgreSQL test {name}");
        return None;
    };
    let config: Config = url.parse().unwrap();
    let database = format!("udb_access_{name}_{}", std::process::id());
    let mut admin = config.connect(NoTls).unwrap();
    admin
        .batch_execute(&format!("CREATE DATABASE {database}"))
        .unwrap();
    let client = config.clone().dbname(&database).connect(NoTls).unwrap();
    let roles = roles.iter().map(|r| r.to_string()).collect();
    Some((
        client,
        Scratch {
            admin,
            database,
            roles,
        },
    ))
}

fn push(client: &mut Client, desired: &State) -> diff::Plan {
    let plan = diff::plan(desired, &introspect::state(client).unwrap(), true).unwrap();
    let mut transaction = client.transaction().unwrap();
    if let Err(error) = introspect::apply(&mut transaction, &plan) {
        panic!("{error:?}\n{}", plan.statements.join(";\n"));
    }
    transaction.commit().unwrap();
    let again = diff::plan(desired, &introspect::state(client).unwrap(), true).unwrap();
    assert_eq!(
        again.statements,
        Vec::<String>::new(),
        "a pushed schema plans no further change"
    );
    plan
}

/// Runs `query` as `role` with `userId` set (or unset), as the clients' `as` does, and
/// returns the first column of each row, or the error's SQLSTATE.
fn as_role(
    client: &mut Client,
    role: &str,
    user: Option<i64>,
    query: &str,
) -> Result<Vec<i64>, SqlState> {
    let mut tx = client.transaction().unwrap();
    tx.batch_execute(&format!("SET LOCAL ROLE \"{role}\""))
        .unwrap();
    if let Some(user) = user {
        tx.execute(
            "SELECT set_config('udb.userid', $1, true)",
            &[&user.to_string()],
        )
        .unwrap();
    }
    let result = tx
        .query(query, &[])
        .map(|rows| rows.iter().map(|r| r.get::<_, i64>(0)).collect())
        .map_err(|e| e.code().cloned().unwrap_or(SqlState::INTERNAL_ERROR));
    drop(tx);
    result
}

/// The store's access rules; with `big` as None, `Order` has none.
fn schema(suffix: &str, big: Option<i64>) -> String {
    let order = match big {
        None => String::new(),
        Some(big) => format!(
            r#"  @@allow(read, cust_{suffix}, where: customerId == auth.userId)
  @@allow(create, cust_{suffix}, check: customerId == auth.userId && total > 0)
  @@allow(all, staff_{suffix})
}}

policy bigOrders on Order {{
  roles cust_{suffix}
  allow read
  where total >= {big} && exists(Customer where Customer.id == Order.customerId)
"#
        ),
    };
    format!(
        r#"
role cust_{suffix}
role staff_{suffix}
role admin_{suffix} inherits staff_{suffix}

auth {{
  userId Int
}}

model Customer {{
  id     Int    @id
  name   Text
  email  Text   @deny(read, cust_{suffix})
  orders Order[]
  @@allow(read, cust_{suffix}, where: id == auth.userId)
  @@allow(all, staff_{suffix})
}}

model Order {{
  id         Int      @id
  customerId Int
  total      Int
  customer   Customer @relation(fields: [customerId], references: [id])
{order}}}
"#
    )
}

#[test]
fn rules_become_roles_privileges_and_policies_that_postgresql_enforces() {
    let suffix = std::process::id().to_string();
    let (cust, staff, admin) = (
        format!("cust_{suffix}"),
        format!("staff_{suffix}"),
        format!("admin_{suffix}"),
    );
    let Some((mut client, _scratch)) = scratch("rules", &[&cust, &staff, &admin]) else {
        return;
    };
    let first = push(&mut client, &state(&schema(&suffix, Some(1000))));
    let text = first.statements.join(";\n");
    assert!(
        text.contains(&format!("CREATE ROLE \"{cust}\" NOLOGIN")),
        "{text}"
    );
    assert!(text.contains("ENABLE ROW LEVEL SECURITY"), "{text}");

    // Without switching role, the login that owns the tables is not restricted.
    client
        .batch_execute(
            "INSERT INTO \"Customer\" VALUES (1, 'Ann', 'ann@x'), (2, 'Bob', 'bob@x');
             INSERT INTO \"Order\" VALUES (1, 1, 10), (2, 2, 20), (3, 2, 5000)",
        )
        .unwrap();
    let orders = "SELECT id FROM \"Order\" ORDER BY id";
    // A customer sees their own orders, and big ones through the policy block, whose query
    // over Customer sees only what the customer may: Bob's big order is not Ann's to see.
    assert_eq!(as_role(&mut client, &cust, Some(1), orders), Ok(vec![1]));
    assert_eq!(as_role(&mut client, &cust, Some(2), orders), Ok(vec![2, 3]));
    // Unset, `auth.userId` is null and matches nothing.
    assert_eq!(as_role(&mut client, &cust, None, orders), Ok(vec![]));
    // Their own customer row, without the denied column.
    let customers = "SELECT id FROM \"Customer\" ORDER BY id";
    assert_eq!(as_role(&mut client, &cust, Some(1), customers), Ok(vec![1]));
    let email = "SELECT length(email)::bigint FROM \"Customer\"";
    assert_eq!(
        as_role(&mut client, &cust, Some(1), email),
        Err(SqlState::INSUFFICIENT_PRIVILEGE)
    );
    // Creating: only for themselves, and only what `check` allows; never updating.
    let insert = |customer: i64, total: i64| {
        format!(
            "INSERT INTO \"Order\" VALUES ({}, {customer}, {total}) RETURNING id::bigint",
            10 + customer + total
        )
    };
    assert_eq!(
        as_role(&mut client, &cust, Some(1), &insert(1, 5)),
        Ok(vec![16])
    );
    for refused in [insert(2, 5), insert(1, 0)] {
        assert_eq!(
            as_role(&mut client, &cust, Some(1), &refused),
            Err(SqlState::INSUFFICIENT_PRIVILEGE),
            "{refused}"
        );
    }
    let update = "UPDATE \"Order\" SET total = 1 RETURNING id::bigint";
    assert_eq!(
        as_role(&mut client, &cust, Some(1), update),
        Err(SqlState::INSUFFICIENT_PRIVILEGE)
    );
    // Staff, and admin through `inherits`, see and change everything.
    assert_eq!(
        as_role(&mut client, &staff, None, orders),
        Ok(vec![1, 2, 3])
    );
    assert_eq!(
        as_role(&mut client, &admin, None, email).map(|v| v.len()),
        Ok(2)
    );

    // Changing one rule replaces that policy alone.
    let changed = push(&mut client, &state(&schema(&suffix, Some(100))));
    let policies: Vec<&String> = changed
        .statements
        .iter()
        .filter(|s| s.contains("POLICY"))
        .collect();
    assert_eq!(policies.len(), 3, "{policies:#?}");
    assert!(
        policies.iter().all(|s| s.contains("\"bigOrders\"")),
        "{policies:#?}"
    );
    assert_eq!(changed.statements.len(), 3, "{:#?}", changed.statements);

    // Taking the rules off a model turns its row security off and revokes its privileges.
    let removed = push(&mut client, &state(&schema(&suffix, None)));
    let text = removed.statements.join(";\n");
    assert!(text.contains("DISABLE ROW LEVEL SECURITY"), "{text}");
    assert!(
        text.contains(&format!(
            "REVOKE SELECT ON \"public\".\"Order\" FROM \"{cust}\""
        )),
        "{text}"
    );
    assert_eq!(
        as_role(&mut client, &staff, None, orders),
        Err(SqlState::INSUFFICIENT_PRIVILEGE)
    );
    assert_eq!(
        as_role(&mut client, &staff, None, customers),
        Ok(vec![1, 2])
    );
}

#[test]
fn a_role_push_did_not_make_is_never_taken_over() {
    let role = format!("theirs_{}", std::process::id());
    let Some((mut client, scratch)) = scratch("foreign", &[&role]) else {
        return;
    };
    let mut admin = scratch;
    admin
        .admin
        .batch_execute(&format!("CREATE ROLE \"{role}\""))
        .unwrap();
    let source = format!("role {role}\nmodel A {{\n  id Int @id\n  @@allow(read, {role})\n}}\n");
    let error = diff::plan(
        &state(&source),
        &introspect::state(&mut client).unwrap(),
        true,
    )
    .unwrap_err();
    assert!(
        error.contains("already exists and was not made by udb push"),
        "{error}"
    );
    // Once marked as this schema's, it is managed like the others.
    admin
        .admin
        .batch_execute(&format!("COMMENT ON ROLE \"{role}\" IS 'udb:'"))
        .unwrap();
    let plan = push(&mut client, &state(&source));
    assert!(
        !plan.statements.iter().any(|s| s.starts_with("CREATE ROLE")),
        "{:#?}",
        plan.statements
    );
}

#[test]
fn policies_compile_conditions_with_qualified_columns_and_auth_settings() {
    let source = schema("x", Some(1000));
    let state = state(&source);
    let order = &state.access.tables[&("public".to_string(), "Order".to_string())];
    let (_, big) = &order.policies["bigOrders"];
    assert_eq!(
        big,
        "CREATE POLICY \"bigOrders\" ON \"public\".\"Order\" AS PERMISSIVE FOR SELECT TO \"cust_x\" \
         USING (((\"Order\".\"total\" >= 1000) AND (EXISTS (SELECT 1 FROM \"public\".\"Customer\" AS _t1 \
         WHERE (_t1.\"id\" = \"Order\".\"customerId\")))))"
    );
    let (_, own) = &order.policies["allow_create_cust_x"];
    assert!(own.contains(
        "WITH CHECK (((\"Order\".\"customerId\" = (SELECT NULLIF(pg_catalog.current_setting('udb.userid', TRUE), '')::bigint)) AND (\"Order\".\"total\" > 0)))"
    ), "{own}");
    let customer = &state.access.tables[&("public".to_string(), "Customer".to_string())];
    let grants: Vec<String> = customer
        .grants
        .iter()
        .filter(|g| g.0 == "cust_x")
        .map(|g| format!("{} {}", g.1, g.2))
        .collect();
    assert_eq!(grants, ["SELECT id", "SELECT name"]);
}

#[test]
fn tenant_tables_get_their_policies_and_schema_usage_in_the_tenant_schema() {
    let source = "role member\nauth {\n  userId Int\n}\nmodel Note {\n  id Int @id\n  owner Int\n  @@tenant\n  @@allow(all, member, where: owner == auth.userId)\n}\n";
    let schema = db_schema::parse(source).unwrap();
    let state = udb_pg::desired_for(&schema, Some("acme")).unwrap();
    let note = &state.access.tables[&("t_acme".to_string(), "Note".to_string())];
    assert!(
        note.policies["allow_all_member"]
            .1
            .contains("ON \"t_acme\".\"Note\"")
    );
    assert!(
        state
            .access
            .usage
            .contains(&("t_acme".to_string(), "member".to_string()))
    );
    // Without a tenant there is no tenant table, so nothing to protect but the role.
    let shared = udb_pg::desired_for(&schema, None).unwrap();
    assert!(shared.access.tables.is_empty() && shared.access.roles.contains_key("member"));
}

#[test]
fn a_deny_that_an_inherited_role_would_undo_is_refused() {
    let source = "role staff\nrole intern inherits staff\nmodel Pay {\n  id Int @id\n  amount Int @deny(read, intern)\n  @@allow(read, [staff, intern])\n}\n";
    let error = desired(&db_schema::parse(source).unwrap()).unwrap_err();
    assert!(error.contains("intern inherits staff"), "{error}");
    let fixed = source.replace("@deny(read, intern)", "@deny(read, [intern, staff])");
    desired(&db_schema::parse(&fixed).unwrap()).unwrap();
}

#[test]
fn removed_roles_and_models_lose_their_access_and_foreign_row_security_stays_on() {
    let suffix = format!("{}_gone", std::process::id());
    let (base, child) = (format!("base_{suffix}"), format!("child_{suffix}"));
    let Some((mut client, _scratch)) = scratch("gone", &[&base, &child]) else {
        return;
    };
    let full = format!(
        "role {base}\nrole {child} inherits {base}\nmodel Keep {{\n  id Int @id\n  @@allow(read, {base})\n}}\nmodel Drop {{\n  id Int @id\n  @@allow(read, {base})\n}}\n"
    );
    push(&mut client, &state(&full));
    // Someone else's policy on Keep: its row security is theirs too.
    client
        .batch_execute(&format!(
            "CREATE POLICY theirs ON \"Keep\" FOR SELECT TO \"{base}\" USING (true)"
        ))
        .unwrap();
    let less = format!("role {base}\nmodel Keep {{\n  id Int @id\n}}\n");
    // Without --prune the Drop table stays, but keeps no managed policy or privilege.
    let plan = diff::plan(
        &state(&less),
        &introspect::state(&mut client).unwrap(),
        false,
    )
    .unwrap();
    let text = plan.statements.join(";\n");
    assert!(
        text.contains("DROP POLICY \"allow_read_") && text.contains("ON \"public\".\"Drop\""),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "REVOKE SELECT ON \"public\".\"Drop\" FROM \"{base}\""
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!("REVOKE \"{base}\" FROM \"{child}\"")),
        "{text}"
    );
    assert!(!text.contains("DISABLE ROW LEVEL SECURITY"), "{text}");
    let mut tx = client.transaction().unwrap();
    introspect::apply(&mut tx, &plan).unwrap();
    tx.commit().unwrap();
    assert_eq!(
        as_role(&mut client, &base, None, "SELECT id::bigint FROM \"Drop\""),
        Err(SqlState::INSUFFICIENT_PRIVILEGE)
    );
}
