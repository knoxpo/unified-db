# Cluster

A `cluster` block inside a `postgresql` datasource says what that server's replication should be: server parameters, physical standbys and their slots, read endpoints, and logical publications and subscriptions. `udb push` verifies the server against it and applies what a statement can apply.

The block is opt-in. A datasource without `cluster` parses, generates and pushes exactly as it would otherwise.

```udb
datasource main {
  provider "postgresql"
  url      env("DATABASE_URL")
  cluster {
    manage "auto"
    system   { wal_keep_size "1GB" }
    database { synchronous_commit "remote_apply" }
    synchronous "any 1 (eu, us)"
    standby eu {
      slot "eu"
      lag  "5s"
      url  env("DATABASE_EU_URL")
    }
    standby us { slot "us" }
    reader env("DATABASE_READER_URL")
    publication orders_feed { tables Order, OrderLine }
  }
}

datasource reports {
  provider "postgresql"
  url      env("REPORTS_URL")
  cluster {
    subscription orders_feed {
      from    main.orders_feed
      connect env("MAIN_REPLICATION_URL")
    }
  }
}

model Order in main {
  id Int @id
}

model OrderLine in main {
  id      Int @id
  orderId Int
}

model Report in reports {
  id Int @id
}
```

## Keys

A cluster takes eight keys. `standby`, `publication` and `subscription` repeat; each of the others is set at most once. Any other key is an error that lists these eight, and an empty block is refused.

| Key | Form | Meaning |
| --- | --- | --- |
| `manage` | `manage "auto"` or `manage "verify"` | `"auto"`, the default, applies what the connected role may. `"verify"` compares and reports, and changes nothing on the server |
| `system` | `system { name "value" … }` | server parameters, set with `ALTER SYSTEM SET` |
| `database` | `database { name "value" … }` | parameters of this database, set with `ALTER DATABASE … SET` |
| `synchronous` | `synchronous "any 1 (eu, us)"` or `"first 1 (eu, us)"` | which standbys a commit waits for. It becomes `synchronous_standby_names` |
| `standby` | `standby name { slot "…" lag "…" url env("…") }` | a physical standby |
| `reader` | `reader env("NAME")` | a read endpoint that clients may read through |
| `publication` | `publication name { tables A, B }` | models of this datasource, published for logical replication |
| `subscription` | `subscription name { from source.publication connect env("NAME") }` | this datasource receives the rows of a publication of another datasource |

### system and database

Each is a block of `name "value"` lines. The checker keeps no table of PostgreSQL parameters: whether a name exists and what it takes is asked of the server at push. What is refused offline is what is wrong whatever the server:

| Refused | Reason |
| --- | --- |
| an empty `system` or `database` | it sets nothing |
| a name set twice | |
| a name that is not lowercase letters, digits and `_`, or is longer than 63 bytes | not a parameter name |
| `synchronous_standby_names` | it comes from the `synchronous` line |
| a name that contains `conninfo`, or a value that contains `://`, `host=`, `hostaddr=` or `password=` | a connection string, which a schema file never holds |
| a name ending in `_command` | the server would run the value as a shell command |
| a name ending in `_library` or `_libraries`, `dynamic_library_path`, `jit_provider` | it decides what code the server loads |
| `hba_file`, `ident_file` | it decides who may connect |

### synchronous

`"any N (a, b)"` is a quorum; `"first N (a, b)"` is in priority order. `N` is 1 or more and at most the number of names, and every name is a standby declared in the same block.

### standby

A standby's name is its `application_name`, which is how the primary lists it: lowercase letters, digits and `_`. A standby is a second server that infrastructure makes; no statement creates one, so `udb` only ever verifies it.

| Key | Meaning |
| --- | --- |
| `slot "name"` | the physical replication slot on the primary it streams through. Lowercase letters, digits and `_`. Two standbys cannot share a slot |
| `lag "5s"` | how far behind it may be: a whole number and `ms`, `s`, `min` or `h` |
| `url env("NAME")` | the variable holding the standby's own URL. The standby is then asked as well, and generated clients may read from it |

All three are optional.

### reader

`reader env("NAME")` names a read endpoint whose servers the primary cannot list, such as a load balancer in front of several standbys. Generated clients may read through it.

### publication

`publication name { tables A, B }` lists models. Each must be a model of this datasource, with a primary key, not `@@storage(MemoryOnly)` and not `@@tenant`. A publication name is lowercase letters, digits and `_`, declared once, and a model is listed once.

### subscription

A `subscription` goes in the datasource that receives the rows. It needs both lines:

- `from source.publication`: a publication that another datasource of the same schema declares. A subscription from its own datasource is refused.
- `connect env("NAME")`: the variable holding the address at which this server reaches the publisher.

The models the publication lists become **mirrors** in the subscribing datasource: tables a push creates there, which replication fills.

- A mirror has the model's columns, primary key and indexes.
- It has none of the model's relations, defaults, access rules, `@deny`, search or vector indexes, edges or traversals. No routine or trigger of the publishing datasource runs there.
- The generated client of the subscribing datasource reads a mirror and has nothing that writes it.
- Refused: a published model that is `@@partition`, `@@shard` or in a `@@namespace`; a mirror whose table name a model of the subscribing datasource already has.

## What else is refused

- `cluster` on a `redis` datasource.
- A standby `url`, or a `reader`, beside a `@@shard` model of the same datasource: read routing is refused there until it is tested on a multi-node cluster.

The checks that need every model (publications, subscriptions, the shard rule) run on the file given to the command. A file that holds only datasources is valid on its own and is checked where it is imported.

## What a push does

`udb push` reads the server's replication with one read-only statement, compares it with the block, and then acts in a fixed order (`crates/udb/src/cluster.rs`, `crates/udb/src/push.rs`).

1. **Modes.** It prints, first, what it will apply and what it will only verify, and why:

   ```text
   cluster main
     system        verify   role "app_owner" is not superuser and holds no ALTER SYSTEM grant on every parameter
     database      apply
     slot eu, us   apply
     publication   apply
     standby eu, us   verify (always)
   ```

   The mode of each capability is read from the server's catalogs at each push. Nothing is tried.

   | Capability | Applied when the connected role |
   | --- | --- |
   | `system`, `synchronous` | is a superuser, or holds `ALTER SYSTEM` on that parameter, and the server has `allow_alter_system` on |
   | `database` | is a superuser or owns the database |
   | slots | is a superuser or has `REPLICATION`, and `max_replication_slots` has room |
   | publications | is a superuser, or has `CREATE` on the database and owns every published table |
   | subscriptions | is a superuser, or is a member of `pg_create_subscription` with `CREATE` on the database |
   | standbys | never: always verified |

   `manage "verify"` puts every capability in verify.

2. **Refusal before any change.** A difference the push may not change refuses it, and nothing is changed. Among them: a declared standby that is missing, not streaming, over its `lag` or not using its slot; a parameter the server does not have; anything that differs in verify mode; a publication of that name that `udb` did not make; a subscription that is disabled or on another publication.

3. **Steps outside the transaction.** What PostgreSQL cannot run in a transaction runs before the schema's transaction, after everything is verified:

   | Step | Statement |
   | --- | --- |
   | a changed `system` parameter | `ALTER SYSTEM SET name = 'value'`, one per parameter |
   | after any of those | one `SELECT pg_reload_conf()` |
   | a declared slot that does not exist | `SELECT pg_create_physical_replication_slot('name', TRUE)` |

   Each step is idempotent and is recorded on its own, as a row of `public._udb_migrations`. A value already written that waits for a restart is not written again.

4. **The schema's transaction.** It holds the tables and, after them, `ALTER DATABASE … SET` and the publication statements (`CREATE PUBLICATION … FOR TABLE`, or `ALTER PUBLICATION … SET TABLE` for one `udb` made). A publication `udb` makes carries a comment that marks it; only those are changed or dropped.

5. **Subscriptions, last.** A datasource that subscribes is pushed first, so its mirror tables exist before rows arrive. Subscriptions are created after every datasource's transaction has committed: `CREATE SUBSCRIPTION` cannot run in a transaction, and needs its tables here and its publication there. The connection string is read from the `connect` variable and sent in that one statement. It is recorded as `CONNECTION env(NAME)` and never printed.

6. **Restarts.** For a parameter that takes effect only at a restart the push prints `restart needed: NAME`. `udb` never restarts a server.

Pushing the same block again plans nothing and records nothing.

What is live and not in the schema, such as a slot or a publication `udb` made earlier, is reported as a note. With `--prune` the publication is dropped, and the slot only when nothing uses it. A subscription is never pruned. `--no-cluster` skips all of the above.

`udb diff` prints what a push would do about the block and changes nothing. `udb cluster check FILE` prints the reading and exits 1 on a difference. `udb stats` includes the reading. See the [CLI reference](/docs/cli) and [PostgreSQL](/docs/postgresql).

## Read routing

Nothing in PostgreSQL sends a query to a standby: a standby answers what connects to it. A `standby` with a `url`, or a `reader`, lets a generated client read there. The schema decides what may be routed; the application hands the client one connection per name; the client chooses per call.

What the schema contributes:

- which standbys clients may read from (those with `url`) and whether there is a `reader`;
- each standby's `lag` bound;
- which functions only read. A function is routable when its body has no write, calls no procedure, calls only functions that themselves only read, and names no `MemoryOnly` model. The proof is conservative: a function it cannot show to be read-only stays on the primary.

Writes, procedures, actions and everything inside a read-write transaction go to the primary. How a client picks a standby, waits for its own writes and falls back is in [Clients](/docs/clients) and [PostgreSQL](/docs/postgresql).

## What clients and tools see

The schema model a client embeds carries a standby as its name, slot, lag and whether it has a `url`; whether there is a `reader`; and a subscription as its name, datasource and publication. It never carries a variable name or an address. A subscribing datasource's model lists its mirrors.

The server reading never returns an address either: not `client_addr`, not a connection string.

## Limits

- A physical standby is never created by `udb`.
- Not built: `ALTER SYSTEM RESET` of a parameter the schema dropped; `system` inside a `standby`.
- Two schema files that set `system` on one server see each other's values as drift.
- A mirror accepts writes from SQL outside `udb`'s clients, and a conflicting row stops the subscription's apply worker.
- Failover is not handled by the generated clients.
- A logical subscriber is not routed to.
