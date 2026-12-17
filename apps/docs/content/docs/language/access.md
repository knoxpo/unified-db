# Access rules

Who may see and change which rows is declared in the schema file: roles, the values a request carries, and rules on the models they protect. PostgreSQL enforces the rules with row security; the generated clients can check them too.

```udb
role customer
role staff
role admin inherits staff

auth {
  userId Int
  orgId  Uuid?
}

model Order {
  id         Int  @id
  customerId Int
  total      Int
  note       Text @deny(read, customer)
  secret     Text? @deny([read, update], [customer, staff, admin])

  @@allow(read, customer, where: customerId == auth.userId)
  @@allow(create, customer, check: customerId == auth.userId && total > 0)
  @@allow([update, delete], customer, where: customerId == auth.userId, check: total >= 0)
  @@allow(all, staff)
}

policy bigOrders on Order {
  roles customer
  allow read
  where total >= 1000
}
```

Access rules are PostgreSQL only. A model in a Redis datasource takes no `@@allow` and no `@deny`, and a Redis datasource takes no `rules`.

## Default deny

A role reaches only what rules grant it. A model without rules grants nothing to any role. Rules add up: a row any rule allows is allowed.

Rules restrict a request only when a client runs it as a role, with `as` ([How rules are enforced](#how-rules-are-enforced)). A connection that does not switch role keeps its login's access, as migrations and back-office jobs need.

## Roles

```udb
role customer
role staff
role admin inherits staff
```

`role name inherits a, b` declares a role with the access of the roles it inherits.

- A rule or `@deny` that names an undeclared role is an error: `` unknown role `x`; declare it with `role x` ``.
- An inherited role must be declared, and `inherits` forms no cycle.
- Names PostgreSQL keeps are refused: `public`, `postgres`, `none`, `current_user`, `session_user`, `current_role`, and any name starting with `pg_`.

## Auth

The `auth` block declares the values a request carries. A condition reads one as `auth.name`. A schema has one `auth` block, in one of two forms.

### Values the client passes

```udb
auth {
  userId Int
  orgId  Uuid?
}
```

Each line is a name and a type. The client passes the role and every value itself.

- A value is a plain scalar or an enum. `Json`, `File`, `Vector`, a declared type and a list are refused.
- Names must differ ignoring case, because PostgreSQL folds setting names to lower case.
- `role` is not a value name: it names the role a request runs as.
- An unset value is null, so a condition that compares it is not true and the row is left out.

### Values read from a row

```udb
// Who a request runs as. A client passes only the customer's id, `db.as({ userId: 1 }, …)`;
// the role comes from that customer's row, read once when the transaction starts. Rules read
// the id as `auth.userId`. (Without `from`, `auth { userId Int }` has the client pass the role
// and every value itself.)
auth from Customer {
  userId = id
  role   = role
}
```

`auth from Model { name = field … }` reads the values, and the role, from one row of a model. The client passes only the key.

- The model has a one-field primary key. Exactly one value is read from it (`userId = id` above), and that value is the key the client passes.
- Each value takes its column's type and is read from a scalar field of the model.
- `role = field` names the column that holds the role: an enum whose values are all declared roles, or `Text`. Without it the client passes the role.
- A role that a rule lets update the model must be denied the role column, with `@deny(update, role)` on it. Otherwise it could change its own role, and the schema is refused:

  ```udb
  // Staff manage customers but may not change anyone's role, their own included: roles are
  // set by the program's own login.
  role      CustomerRole @default(customer) @deny(update, staff)
  ```

- A role allowed to create rows of the model can still choose the role of a row it creates. Grant `create` there only to roles trusted to make accounts.

The row is read once, when the transaction starts, as the program's own login and before the role switch. No such row, or a role the schema does not declare, is refused.

## @@allow

```text
@@allow(ops, roles, where: condition, check: condition)
```

| Argument | Meaning |
| --- | --- |
| `ops` | `read`, `create`, `update`, `delete`, `all`, or a list such as `[update, delete]` |
| `roles` | one role or a list such as `[customer, staff]` |
| `where:` | limits the existing rows the roles read, update or delete |
| `check:` | limits the rows they create, or leave behind after an update |

`ops` and `roles` are the first two arguments; `where` and `check` are optional and named. `@@allow` repeats.

- Without `where`, every row is reached. Without `check`, an updated row must still pass `where`.
- A `where` on `create` alone is refused: a new row has no existing row to limit. Use `check`.
- A `check` on rules that only read or delete is refused: `check` limits rows written.

```udb
  @@allow(read, customer, where: customerId == auth.userId)
  @@allow(create, customer, check: customerId == auth.userId && status == "pending")
  @@allow(all, staff)
```

## Policy blocks

A `policy` is the same rule written apart from its model, with a name.

```udb
// The same kind of rule, written apart from its model: anyone signed in reads reviews, and
// a customer writes only their own.
policy ownReviews on Review {
  roles customer
  allow create, update, delete
  where customerId == auth.userId
  check customerId == auth.userId && rating >= 1 && rating <= 5
}

policy readReviews on Review {
  roles customer, staff
  allow read
}
```

| Line | Meaning |
| --- | --- |
| `roles a, b` | required |
| `allow read, update` | required; the same operations as `@@allow`, `all` included |
| `where condition` | optional |
| `check condition` | optional |

Each line appears at most once. Two policies of one model cannot share a name. `udb format` keeps the form written.

## Conditions

A condition is an expression of the routine language ([Functions](/docs/language/functions#expressions)) that gives a `Bool`.

- A bare name is a field of the protected model: `customerId == auth.userId`.
- `auth.name` reads an auth value. It is an error when the schema declares no `auth`, or no such value.
- The file's functions and the built-in calls are in reach.
- `exists(…)`, `count(…)` and the other queries may read another model. Inside one, a bare name is the queried model's field and `Model.field` reaches the protected row:

```udb
model Document {
  id     Int @id
  teamId Int

  @@allow(read, customer, where: exists(Membership where Membership.teamId == Document.teamId && Membership.customerId == auth.userId))
}
```

A query inside a condition sees only what the role may see: rules apply to it as to any read. A condition cannot read a model of another datasource.

## Field deny

```text
@deny(ops, roles)
```

`@deny` on a field keeps those roles from reading or updating that column, even where a rule lets them at the row.

- `ops` is `read`, `update`, or a list of the two. `create` and `delete` are refused: rows are created and deleted whole, so limit those with `@@allow`.
- A primary key field cannot be denied: every role that sees a row reads its key.
- A deny is refused when the role inherits a role that may still read or update the column: deny it to that role too, or stop inheriting it. This check is made where the model is lowered for PostgreSQL (`udb validate`, `diff`, `push`), so its error carries no line and column.

```udb
  /// What the store paid: staff may read it, customers may not.
  cost        Int?        @deny(read, customer)
```

## How rules are enforced

### In the database

With `rules "database"` (the default) or `"both"`, `udb push` turns the declarations into PostgreSQL objects (`crates/udb/src/access.rs`):

| Declaration | Becomes |
| --- | --- |
| `role name` | `CREATE ROLE name NOLOGIN`, commented `udb:`, and granted to the pushing login `WITH INHERIT FALSE, SET TRUE`: the login may switch to it but does not take on its access |
| `inherits parent` | `GRANT parent TO role` |
| a rule | table privileges for its roles (`SELECT`, `INSERT`, `UPDATE`, `DELETE`) and one permissive policy per operation, or one `FOR ALL` policy when it allows everything |
| `where` | the policy's `USING` |
| `check` | the policy's `WITH CHECK` |
| `@deny` | the role's `SELECT` or `UPDATE` privilege is granted on every column but the denied ones |
| `auth.name` | read from the transaction setting `udb.name`, the name in lower case |

- Row security is enabled on a table with rules. It is not forced, so the table's owner, which is the login that pushes, is not restricted.
- Only roles and policies that carry the `udb:` marker are ever changed. A role of the same name that `udb` did not make is refused, not taken over.
- Roles are never dropped: a role removed from the file loses its privileges in this database and a note names it.
- A policy is named after its `policy` block. An `@@allow` is named after what it allows and to whom, such as `allow_read_customer`.
- The role that pushes needs to be able to create roles.

A client runs a request as a role inside one transaction: it switches with `SET LOCAL ROLE` and sets every auth value with `set_config('udb.name', value, true)`, so nothing outlives the transaction.

When the schema has a `@@shard` model, the clients set the auth values with `SET LOCAL udb.name = '…'` instead, while `citus.propagate_set_commands` is `local`. On a Citus cluster a statement runs in the workers' own sessions, which a `set_config` on the coordinator does not reach, and Citus carries `SET LOCAL` to them; without it a rule would read no auth value on a worker and match nothing. `SET` takes no arguments, so a value is written into the statement as an escaped string. The role switch is not carried to workers.

A policy on a `@@shard` model reads an auth value without the scalar subquery other models' policies read it through (`NULLIF(current_setting(…), '')` rather than `(SELECT NULLIF(…))`): Citus refuses a subquery in a policy on a distributed table.

With `rules "database"` or `"both"` on a Citus cluster with worker nodes, Citus connects to each worker as the role the transaction switched to, and a statement on a distributed table fails for a role that may not log in (`role "…" is not permitted to log in`). So when the schema has a `@@shard` model, `udb push` makes its roles with `LOGIN`, and gives it to one it made before without; Citus carries both to the workers, and row security then holds on their shards. A schema without a sharded model keeps roles that cannot log in.

Such a role has no password. Where it can log in is what each node's `pg_hba.conf` allows without one (`trust`, `peer`, a client certificate), or what `pg_dist_authinfo` gives the coordinator; a line that asks for a password lets it in nowhere. Check those lines before pushing a sharded schema with roles: a `trust` line open to more than the cluster's own nodes would let anyone on that network connect as the role, with the role's access. `udb push` says so when it gives a role `LOGIN`, and never takes it back, since roles belong to the whole server. With `rules "client"` no database role is made, and none of this applies.

With `rules "client"` or `"both"`, a client checks a row it writes in a `SELECT` around the write, in the same statement (`WITH t AS (INSERT … RETURNING *) SELECT check, … FROM t`), since Citus allows neither a subquery nor a volatile function in the `RETURNING` of a write to a distributed table. Rules applied by the client are tested on Citus with two workers, in the TypeScript, Go and Rust clients. `rules "database"` is tested on one node; on two workers it was run by hand, with a pushed schema and the TypeScript client.

```ts
await db.as({ role: "customer", userId: 1 }, async (tx) => {
  await tx.order.findMany();
});
```

With `auth from Model` the client passes only the key, `db.as({ userId: 1 }, …)`. The calls are in [TypeScript](/docs/clients/typescript) and [Go](/docs/clients/go).

Clients read back the rows they write, so a role that creates or updates needs `read` on those rows too.

### Where rules are enforced

The datasource's `rules` key picks the place:

| `rules` | The database | The generated clients |
| --- | --- | --- |
| `"database"` | enforces: roles, privileges, policies | switch role inside `as` |
| `"client"` | nothing: a push makes no roles, privileges or policies, and removes those it made | apply the rules themselves inside `as` |
| `"both"` | enforces | check first, then switch role |

For client checks, `udb generate` compiles each model's rules for each role with the same compiler the policies use, and embeds them in the client. They follow the database's meaning: a role has its own rules and those of the roles it inherits, rules combine with OR, a rule without a condition allows every row, an update's new row passes `check` or else `where`, and a denied column is hidden.

Limits of client checks:

- With `"client"`, any other connection to the database (psql, raw SQL, another program) is not restricted at all.
- With `"client"`, a rule whose condition queries another model (`exists`, `count`, …) is refused at `udb generate`: the client cannot filter that inner query as the database would.
- Inside a client-checked `as`, what the client cannot see into is refused: raw SQL and routine calls among them.

## Limits

- PostgreSQL only.
- Not built: restrictive policies, forced row security, a login per end user.
- An action or other routine called under database rules runs as its caller, so row rules apply to what it reads and writes.
