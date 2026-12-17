# Access rules

On PostgreSQL a `role` is a database role, an `@@allow` rule or `policy` block is table privileges plus row-level security policies, `@deny` is a column privilege, and `auth` values are transaction settings the policies read. The database enforces all of it, for every statement a request sends.

The syntax of roles, rules and `auth` is in [Access](/docs/language/access). This page is what `udb push` does with them.

## The model

Three things have to be true for a statement to touch a row:

1. The transaction is running as a role. The clients' `as` switches to it with `SET LOCAL ROLE`.
2. That role holds the table privilege for the command (`SELECT`, `INSERT`, `UPDATE`, `DELETE`), on the columns it names.
3. A row-level security policy for that role and command lets the row through.

The login your program connects with is not one of the schema's roles. It owns the tables, so row-level security does not apply to it: outside `as`, the program sees and changes everything. Rules restrict a request only once it has switched to a role.

## The store's rules

```udb
role customer
role staff
role admin inherits staff

auth from Customer {
  userId = id
  role   = role
}

model Customer in store {
  id    Int          @id
  role  CustomerRole @default(customer) @deny(update, staff)
  // …
  @@map("customers")
  @@allow(read, customer, where: id == auth.userId)
  @@allow(all, staff)
}

model Order in store {
  id         Int         @id
  customerId Int         @map("customer_id")
  status     OrderStatus @default(pending)
  // …
  @@map("orders")
  @@allow(read, customer, where: customerId == auth.userId)
  @@allow(create, customer, check: customerId == auth.userId && status == "pending")
  @@allow(all, staff)
}
```

## Roles

Each `role` becomes a PostgreSQL role that cannot log in:

```sql
CREATE ROLE "customer" NOLOGIN;
COMMENT ON ROLE "customer" IS 'udb:';
GRANT "customer" TO CURRENT_USER WITH INHERIT FALSE, SET TRUE;
```

- The comment `udb:` marks the role as made by `udb`. Only marked roles are ever changed.
- The grant lets the pushing login switch to the role (`SET TRUE`) without taking on its privileges or policies itself (`INHERIT FALSE`).
- `role admin inherits staff` is `GRANT "staff" TO "admin"`. Admin then holds staff's table privileges, and policies written for `staff` apply to it.

**Roles belong to the whole server, not to one database.** Three consequences:

- A role of the same name that exists without the marker is refused, not taken over: ``role staff already exists and was not made by udb push: rename the role in the schema file, or let this schema manage it with COMMENT ON ROLE "staff" IS 'udb:'``.
- A role taken out of the schema is never dropped. Its privileges in this database are revoked, its memberships in roles the schema declares are revoked, and a note names it: drop it by hand when no database uses it.
- Two schemas pushed to two databases of one server share the roles they both name. Two copies of the store example on one server share `customer`, `staff` and `admin`.

The login that pushes must be allowed to create roles.

## Rules become privileges and policies

A rule gives its roles the table privilege for each operation it allows, and one policy per operation:

| Operation | Privilege and policy command | `where` | `check` |
| --- | --- | --- | --- |
| `read` | `SELECT` | `USING` | not used |
| `create` | `INSERT` | not used | `WITH CHECK` |
| `update` | `UPDATE` | `USING` | `WITH CHECK` |
| `delete` | `DELETE` | `USING` | not used |
| `all` | all four; one policy `FOR ALL` | `USING` | `WITH CHECK` |

A rule without `where` uses `USING (TRUE)`; a `create` rule without `check` uses `WITH CHECK (TRUE)`. An `update` rule with `where` and no `check` has no `WITH CHECK`, and PostgreSQL then holds the updated row to the `USING` condition.

For the store's `Order`, a push plans these statements:

```sql
GRANT SELECT ON "public"."orders" TO "customer";
GRANT INSERT ON "public"."orders" TO "customer";
GRANT SELECT ON "public"."orders" TO "staff";
GRANT INSERT ON "public"."orders" TO "staff";
GRANT UPDATE ON "public"."orders" TO "staff";
GRANT DELETE ON "public"."orders" TO "staff";

ALTER TABLE "public"."orders" ENABLE ROW LEVEL SECURITY;

CREATE POLICY "allow_read_customer" ON "public"."orders" AS PERMISSIVE FOR SELECT TO "customer"
  USING (("orders"."customer_id" = (SELECT NULLIF(pg_catalog.current_setting('udb.userid', TRUE), '')::bigint)));

CREATE POLICY "allow_create_customer" ON "public"."orders" AS PERMISSIVE FOR INSERT TO "customer"
  WITH CHECK ((("orders"."customer_id" = (SELECT NULLIF(pg_catalog.current_setting('udb.userid', TRUE), '')::bigint)) AND ("orders"."status" = 'pending')));

CREATE POLICY "allow_all_staff" ON "public"."orders" AS PERMISSIVE FOR ALL TO "staff"
  USING (TRUE);
```

The statements are shown here wrapped and in reading order; `udb diff` prints each on one line, and each policy is followed by a `COMMENT ON POLICY … IS 'udb:<hash>'` that marks it as managed and records what it was made from.

### Policy names

- An unnamed `@@allow` rule is named after what it allows and to whom: `allow_read_customer`, `allow_all_staff`. A second unnamed rule with the same operations and roles gets `_2`.
- A named rule or a `policy` block uses its name. With one operation, or with all four, that is the policy's name; otherwise each policy adds the operation.

The store's `ownReviews` block allows `create, update, delete`, so it becomes three policies: `ownReviews_create` (`FOR INSERT … WITH CHECK`), `ownReviews_update` (`FOR UPDATE … USING … WITH CHECK`) and `ownReviews_delete` (`FOR DELETE … USING`). `readReviews` allows only `read`, to two roles, and is one policy: `FOR SELECT TO "customer", "staff" USING (TRUE)`.

A name past PostgreSQL's 63 bytes is shortened to a prefix and a hash.

### How rules combine

Every policy is `PERMISSIVE`, so PostgreSQL combines them with OR: a row is visible to a role when any of its rules, or of the roles it inherits, lets it through. There are no restrictive policies. A rule cannot take away what another rule gives; only `@deny` narrows.

### A model without rules

Row-level security is enabled only on tables with at least one rule. That does not make the other tables open to roles: a role holds only the privileges rules gave it, and a table with no rules gave none. In the store, `Category` has no rules, so a request running as `customer` cannot read it at all, while the program's own login can.

Give a model a rule for every role that should reach it, such as the store's `@@allow(read, customer)` on `Product`.

## `auth` values

`auth.userId` in a condition is not a parameter of the query. It compiles to

```sql
(SELECT NULLIF(pg_catalog.current_setting('udb.userid', TRUE), '')::bigint)
```

- The setting's name is `udb.` and the value's name in lower case.
- Unset, or set to the empty string, the value is `NULL`. A comparison with `NULL` is not true, so a request with no `userId` sees no rows through that rule.
- It is a scalar subquery, which PostgreSQL evaluates once per statement, not once per row. A rule such as `customerId == auth.userId` is one comparison per row and can use an index on the column; the store has `orders_customer` on it.

Columns in a condition are qualified by the table's name. A query inside a condition, such as an `exists(…)` over another model, runs as the same role and is subject to that role's rules on the other model.

## `@deny`

`@deny(read, customer)` on `Product.cost` changes the role's table privilege into a column list without that column:

```sql
GRANT SELECT ("id") ON "public"."products" TO "customer";
GRANT SELECT ("category_id") ON "public"."products" TO "customer";
-- … one per column, and none for "cost"
```

The same holds for `@deny(update, staff)` on `Customer.role`: staff get `UPDATE` on every column of `customers` but `role`. Only `read` and `update` can be denied.

PostgreSQL does not hide a denied column; it refuses the statement that names it. In the store, a customer who reads whole products is refused, because the client selects every column:

```text
cost hidden from ann: true
```

Select the columns the role may read instead. An admin trying to change a customer's `role` is refused the same way, since admin has only staff's privileges:

```text
admin makes ann an admin refused: true
```

A role holds its parents' privileges too, so a deny that an inherited role would undo is refused when the schema is lowered. Denying a column to `admin` alone while `staff` may read it gives: ``model Product: `cost` is denied to admin for read, but admin inherits staff, which may read it: deny it to staff too, or stop admin inheriting staff``.

## What a client does in `as`

::tabs client

::tab TypeScript

```ts
const orders = await db.as({ userId: 1 }, (tx) => tx.order.findMany({ orderBy: { id: "asc" } }));
```

::tab Go

```go
err := db.As(ctx, store.Auth{UserId: 1}, func(tx *store.DB) error {
	orders, err := tx.Order.FindMany(ctx, store.Query{})
	// …
	return err
})
```

::end-tabs

With `auth from Customer`, the statements are:

```sql
BEGIN ISOLATION LEVEL REPEATABLE READ;
-- read the customer with id 1, as the program's own login, to learn its role
SET LOCAL ROLE "customer";
SELECT set_config($1, $2, true);          -- 'udb.userid', '1'
-- the work
COMMIT;
```

- The role and every value are local to the transaction (`SET LOCAL`, `set_config(…, true)`), so nothing outlives it on a pooled connection.
- The customer row is read before the role switch, so its own rules do not filter it. One read by primary key per `as`.
- A missing row, a role the schema does not declare, and a value that is not part of `auth` are refused by the client before any role is set. The store prints `unknown customer refused: true` for `userId: 99`.
- With plain `auth { userId Int }` instead of `auth from`, the caller passes the role and the values, and no row is read.
- `as` is called on the client, not inside another transaction.

The clients read back the rows they write, so a role that creates or updates rows needs `read` on those rows too. In the store a customer may create an order and may read their own orders; both are needed for `tx.order.create` to succeed.

### What the store shows

```text
ann sees orders: 100
order for bob as ann refused: true
ann sees customers: Ann
cost hidden from ann: true
admin sees orders: 100, 101
admin makes ann an admin refused: true
ann reviews claw hammer: accepted
ann reviews as bob refused: true
unknown customer refused: true
```

Ann, a customer, sees only her order and her own customer row. She cannot create an order for Bob: the row fails `allow_create_customer`'s `WITH CHECK`, and PostgreSQL refuses it with its row-level security error. Dee, whose `role` column is `admin`, sees every order through `allow_all_staff`.

## Routines and triggers under a role

Functions, procedures and triggers are not `SECURITY DEFINER`. They run as whoever calls them or fires them, so inside `as` every statement of a routine is held to the role's privileges and policies. A trigger that writes a table the role may not write makes the statement that fired it fail.

## Changing rules

- **A changed rule** is a dropped policy and a new one, in the push's transaction. When nothing else in the push changes, only the changed policy is replaced.
- **When anything else changes** (a column, a function, an index), every managed policy is dropped at the start of the push and created again at the end. PostgreSQL will not alter a column or replace a function a policy uses; this trades a few statements for not tracking which policy uses what. Row-level security stays enabled throughout, and it is all one transaction.
- **The last rule of a model removed**: row-level security is disabled on its table, unless the table has a policy `udb` did not make.
- **A model taken out of the file** while its table stays (no `--prune`) loses its managed policies and privileges and keeps row-level security on. It fails closed: no role can reach it.
- **A renamed table** (`@@was`) keeps its policies and privileges under the new name.
- **Privileges** are compared one by one: a push grants what is missing and revokes what the schema no longer gives. `USAGE` on a schema other than `public`, a tenant's schema included, is granted to the roles with rules on a table in it.

## Where rules are enforced

The datasource's `rules` setting chooses:

| `rules` | Database | Client |
| --- | --- | --- |
| `"database"` (default) | roles, privileges and policies, as on this page | switches role |
| `"client"` | none; a push removes the ones it made before | applies each role's rules itself, in the SQL it writes |
| `"both"` | roles, privileges and policies | switches role and checks too |

With `"client"`, `as` sets no database role, and the rules bind only programs that use the generated client: SQL from anywhere else is not restricted. A rule whose condition reads another model is refused under `"client"`, because a client cannot check it as the database would.

## Limits

- Policies are permissive only. Restrictive policies are not built.
- Row-level security is enabled, not forced: the table's owner, which is the login that pushes, is never restricted. If your program connects with the same login, everything outside `as` is unrestricted.
- There are no logins per end user. Requests share the program's login and switch role per transaction.
- Roles are server-wide, as described above.
- A superuser, or a role with `BYPASSRLS`, that runs SQL directly is not restricted by policies. That is PostgreSQL's behaviour, not something a schema can change.
