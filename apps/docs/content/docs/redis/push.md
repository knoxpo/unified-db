# Push

What `udb push` and `udb diff` do for a redis datasource: check the server, load the function library, carry renames and new indexes to the rows, and record what was pushed.

A push to PostgreSQL is one transaction. A push to Redis cannot be: renaming keys or rebuilding an index walks the keyspace. It is a sequence of steps that are each safe to run again, and its record is written last. A push that stops early leaves the old record, so the next push plans the same steps.

## Running it

```sh
udb diff schema.udb
udb push schema.udb
```

`udb push FILE` covers every datasource of the schema: the PostgreSQL ones first, each in its own transaction, then each redis one. `--datasource NAME` picks one. Each reads its URL from the variable its `url env("NAME")` names.

With `--url` and no `--datasource`, the URL names the PostgreSQL database, so a redis datasource beside it is skipped with a note:

```text
note: datasource tasks (redis) is skipped: --url names the PostgreSQL database; add --datasource tasks
```

The flags are in the [CLI reference](/docs/cli).

## The server is checked first

Before anything is planned or written, the server must pass:

| Check | Refusal |
| --- | --- |
| Its major version is one the datasource's `version` lists | ``the server is Redis 8; the schema's datasource `cache13` is for version 7 only`` |
| It is Redis 7 or later | ``the server is Redis 6; datasource `cache` needs Redis 7 or later`` |
| It is not a Redis Cluster | ``the server is a Redis Cluster; datasource `cache` is one server, and a cluster is not supported`` |
| Its rows are in row format `1`, or it was never pushed to | `the server's rows are in format 2; this udb reads and writes format 1` |
| It has `FUNCTION` | `the server has no Redis Functions (…); a redis datasource needs Redis 7 or later, or Valkey, with FUNCTION` |
| What `udb:meta` records are key prefixes a model could have | ``Redis: udb:meta records a key prefix that is not a model's: an ASCII identifier other than `udb`; nothing was changed`` |

The version and the cluster flag are read from `INFO`. The last check matters because a recorded prefix becomes a `SCAN` pattern and decides which keys a prune removes: text the server supplies is treated as data, never as a pattern.

## What a push compares

Redis has no catalog, so what the last push recorded is the introspection. The plan is made from three things:

- the schema's models for this datasource, by key prefix;
- the hash `udb:meta`, which holds each model as it was last pushed;
- the text of the library `udb_<datasource>` the server holds (`FUNCTION LIST LIBRARYNAME … WITHCODE`).

## The steps

In this order. `udb diff` prints the same lines and writes nothing.

| Step, as printed | When | What runs |
| --- | --- | --- |
| `load the function library` | The library's text differs from the server's, or there is none. | `FUNCTION LOAD REPLACE`: one command, so the old library or the new one answers, never a mix. |
| `rename keys old:* to new:*` | A model has `@@was("old")`, the record has `old` and does not have the new prefix. | `SCAN` for `old:*` and `RENAME` each key; then `UNLINK` every `old@…` helper key. |
| `rename field Model.old to new` | A field has `@was("old")` and the recorded model has `old` and not the new name. | For every row, `HSET` the new field from the old and `HDEL` the old, by a function of the library. |
| `rebuild the unique values and indexes of Model` | The model's recorded shape differs from the file's and it has, or had, a unique set or an index. | `UNLINK` its `@unique:` and `@index:` keys, then write them again from every row, by a function of the library. |
| `remove keys prefix:*` | A recorded model is gone from the file, and only with `--prune`. | `SCAN` and `UNLINK` under `prefix:` and `prefix@`. |
| `record N models in udb:meta, format 1` | The record would change. | One `MULTI`, described below. |

Keys are found with `SCAN … MATCH <lead>* COUNT 500`, and only keys that begin with the lead itself are touched, whatever the pattern matched.

The first push of the store example plans two steps:

```text
$ udb diff examples/store/schema.udb --datasource tasks
-- datasource tasks (redis)
load the function library
record 4 models in udb:meta, format 1
```

and applies them:

```text
-- datasource tasks (redis)
applied 2 steps, removed 0 keys
```

These lines are what the code prints for this plan; they were not captured from a live server for this page.

### Why each step is safe to run again

- Loading the library replaces it with the same text.
- A rename moves the keys still under the old prefix; the ones already moved are no longer there to find.
- A field rename acts only on rows that still have the old field.
- A rebuild removes the unique and index keys and writes every entry again.
- A removal removes what is left.

## Removing a model's keys

A model the file no longer has keeps its keys and its place in the record. The push says so and goes on:

```text
note: model `Counter` is not in the schema; its keys `Counter:*` are kept (remove them with --prune)
```

`--prune` plans the removal. Since that loses data, the push is refused without `--accept-data-loss` too, and a refused push removes nothing:

```text
this push can lose data; pass --accept-data-loss to run it:
  model `Counter` is gone from the schema: its keys `Counter:*` are removed
```

With both flags the keys go. Here two rows of `Counter` were removed; the steps are the removal and the record:

```text
applied 2 steps, removed 2 keys
```

Nothing else is removed: not another model's keys, not a key outside every prefix, not what udb records. `udb diff` takes no `--prune`, so it never lists a removal.

## Rebuilding and `Busy`

A rename or a rebuild changes what the indexes hold while clients may be reading. So before the first such step the push sets the field `building` in `udb:meta`. While it is set, every function of the library except the two maintenance ones answers:

```text
UDB:Busy udb push is rebuilding the indexes of this datasource
```

Nothing reads an index that is half there. The final `MULTI` clears `building` together with writing the record.

A rebuild can fail. A new `@unique` on a model where two rows already share the value stops the push:

```text
UDB:Conflict Item: holder is taken
```

`building` stays set, the old record stays, and every call answers `Busy` until a push completes. A push that finds `building` set rebuilds the unique values and indexes of every model that has any, whether or not its shape changed. Fix the schema or the rows and push again.

One gap, read from the code and not exercised on a server: if a push stopped with `building` set and the file is then changed back so that nothing differs from the record and no model has a unique set or an index, the next push plans no step, prints `already up to date`, and does not clear `building`.

A push that only loads the library or only records models never sets `building`, and clients are not interrupted.

## What is recorded and where

Two keys, under the prefix `udb`, which no model may use:

| Key | Type | Holds |
| --- | --- | --- |
| `udb:meta` | hash | `format`: the row format, `1`. `models`: a JSON object from each key prefix to the model as it was pushed. `building`: present only while a push rebuilds. |
| `udb:history` | list | One JSON entry per push that changed something: `at` (the server's time in seconds, from `TIME`), `steps` (the lines above) and `schema` (the schema file's text). |

The record and the history entry are written last, in one transaction:

```text
MULTI
HSET udb:meta format 1 models <json>
HDEL udb:meta building
RPUSH udb:history <entry>
EXEC
```

The schema names its URL by variable, so no address is in the history.

The function library is not in `udb:meta`: it is the server's own `FUNCTION` store, and it belongs to the whole server, not to one numbered database. `udb:meta` and `udb:history` are in the database the URL selects.

## What a re-run does

Pushing the same file again plans nothing, writes nothing and adds no history entry:

```text
already up to date
```

After a push that stopped early, the record is still the old one, so the same steps are planned again and run again from the start.

## What a push does not do

- It does not convert rows. A changed column (another type, a new required column) is recorded and reported, and rows already written keep the values they were written with:

  ```text
  note: model `Session` changed: rows already written keep the shape they were written with
  ```

- It does not check the server's persistence setting.
- It does not lock out writers during a plain library load. A client call runs against the old library or the new one.
- It does not push to a Redis Cluster, or to a server without `FUNCTION`.
- `partitions` and `advise` have nothing to do for a redis datasource.
