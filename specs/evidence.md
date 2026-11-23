# Verification evidence

Results below describe executed checks, not release certification.

## Precision types in the schema language, phrase slop: 23 November 2026

On branch `merge-main-schema`, after a second merge that brought in
`b1b181a` and `af5970e` from `schema-and-typed-client` (clean; the same gate
as the first merge passed on it: 529 Rust tests, 155 Studio tests, five
TypeScript client tests with one skipped).

The schema language accepts `Timestamp(p)` and `Time(p)` with p from 0 to 5.
They lower to the domain SQL's `TIMESTAMP(p)` and `TIME(p)` make, read back as
written, take `@default(now())`, and generate the base Rust and TypeScript
types; the TypeScript client sends such a field as its base type and the
database rounds. Tests: the fixture schema that touches every construct
gained both, with assertions on the parsed type, the stored domain and the
type read back; three more refused spellings; two encode cases in the
TypeScript client test.

Search phrases take a slop, `"a b"~N` with N up to 16: the significant words
in phrase order, spread over at most N more positions than the phrase has.
Words are never reordered, unlike Lucene's slop. Tests: five cases and three
malformed spellings in
`query_language_has_precedence_grouping_fuzzy_wildcards_and_boosts`, and two
slop queries added to the set every path-agreement test runs through both
the postings path and the reference scan.

Not built: per-field analyzers (a query word is analyzed once, with the
index's analyzer), index-time synonyms (they would change stored postings and
the statistics BM25 reads), nested aggregations, vector search. No push of a
precision change through the schema planner was exercised; the core path it
uses is tested from SQL. Studio's search help does not mention slop.

Executed on that tree plus only this change: `cargo fmt
--all -- --check`, strict all-target workspace Clippy, `cargo test --workspace
--locked` (**529 passed, zero failed, four ignored**, no test binary aborted),
the `db-sql` catalog example, all offline; Studio `tsc --noEmit` and `bun
test` (155 passed); the TypeScript client `node --test` (five passed, one
skipped). Not run: editor package checks, Prettier, a fuzz campaign.

## Merge of `main` into `schema-and-typed-client`: 23 November 2026

Branch `merge-main-schema` merges `main` (`b184ded`) into
`schema-and-typed-client` (`1f82976`). Two files conflicted and both sides
were kept whole: `crates/db-sql/src/tests.rs` (two tests appended at the same
place) and this file (sections of both branches). One compile fix: the
`VARCHAR(n)` domain built in `db-schema` gained `round: None`. The schema
language has no `TIME(p)` or `TIMESTAMP(p)`: a table with such a column is
read back as an unsupported type, not approximated. Uncommitted work in the
branch's working folder at the time is not part of the merge.

Executed on the merged tree: `cargo fmt --all -- --check`, strict
all-target workspace Clippy, `cargo test --workspace --locked` (**529 passed,
zero failed, four ignored**, no test binary aborted) and the `db-sql` catalog
example, all offline; Studio `tsc --noEmit` and `bun test` (155 passed); the
TypeScript client `node --test` (five passed, one skipped, reason not
looked into). Not run: the tree-sitter and editor package checks, Prettier,
any fuzz campaign on the merged tree, a browser check.

## Studio shows and takes times as text: 23 November 2026

Studio's result and data grids show a timestamp, date, time of day and
interval as `CAST(value AS TEXT)` does, through one new public core function
(`cast_text`); the cell's raw value still carries the exact integers and a
value with no text form falls back to them. The record form takes and shows a
timestamp as `YYYY-MM-DDTHH:MM:SS[.ffffff]Z` (a space for `T` and a missing
`Z` are accepted; whole microseconds still are), converted exactly with
integer arithmetic over years 0001 to 9999; outside them it shows the integer.
Tests: one more block in `exact_values_are_displayed_without_javascript_rounding`
(`db-admin`) and `timestamps round-trip exactly between UTC text and
microseconds` (Studio).

Checked in a browser against a throwaway profile built from this tree, dark
theme: the grid listed `2026-11-23T10:00:01Z`, `10:15:30.300000`,
`2026-11-23` and `1 month`; editing an existing record showed the timestamp
as text, and saving `2026-11-24 08:30:15.7` into a `TIMESTAMP(0)` column
listed `2026-11-24T08:30:16Z`. A tab left open from before the rebuild kept
showing integers until reloaded. Not checked: light theme, the interval input
with a changed value, the SQL console grid. Time zones are not offered: text
is UTC only.

Search extras (phrase slop, per-field analyzers, index-time synonyms,
aggregations, vector search) were not built here: newer search work (stored
search settings, a Studio search tab) is in progress on the
`schema-and-typed-client` branch, which another writer owns, and search
changes on this branch would collide with it.

Executed on a clean checkout of `60abaed` plus only this change: `cargo fmt
--all -- --check`, strict all-target workspace Clippy, `cargo test --workspace
--locked` (**436 passed, zero failed, three ignored** opt-in gates, no test
binary aborted), the `db-sql` catalog example, all offline; Studio `tsc
--noEmit`, `bun test` (145 passed) and Prettier on the two changed files.
Not fuzzed.

## `sql` fuzz campaign: 23 November 2026 (seventh)

On a clean checkout of `8c84bf1`, so the two sections below (precision change
of a stored column, USING and NATURAL onto UNNEST and LATERAL, backfill
rounding) are included, with four seeds added to the local corpus for them
and for `TIME(p)`/`TIMESTAMP(p)` casts (`seed-lateral-using`,
`seed-unnest-natural`, `seed-time-precision`, `seed-alter-precision`):
1,801 s, seed 20261126, 3,424,496 inputs, no crash, timeout or out-of-memory;
peak memory 1374 MB. Whether the harness lets the ALTER seed reach the
migration path was not checked. The "Not fuzzed" notes below describe the
state when each was written.

## Backfill rounding and Studio forms for precision columns: 23 November 2026

The value an `ADD COLUMN` backfills into a `TIME(p)` or `TIMESTAMP(p)` column
is rounded like any assignment (one more case in
`fractional_second_precision_rounds_on_every_assignment_and_cast`). Studio's
record form edits such a column as its base type (microseconds for a
timestamp, `HH:MM:SS` for a time) instead of a tagged JSON value; the server
does the rounding. One Studio unit test covers encode, decode and that other
domains keep the tagged input.

Checked in a browser against a throwaway profile built from this tree: the
insert form for a table with `TIMESTAMP(0)`, `TIME(1)`, `DATE` and `INTERVAL`
columns showed the timestamp, time, date and interval inputs; a record saved
with `...00.4` seconds and `08:00:00.26` was listed as the rounded
`1795428000000000` and `28800300000`. Not checked in the browser: editing an
existing record, the interval input with a value, light theme. The grid still
shows these types as raw integers.

Executed on a clean checkout of `d4795d5` plus only this change: `cargo fmt
--all -- --check`, strict all-target workspace Clippy, `cargo test --workspace
--locked` (**436 passed, zero failed, three ignored** opt-in gates, no test
binary aborted), the `db-sql` catalog example, all offline; Studio `tsc
--noEmit`, `bun test` (144 passed) and Prettier on the two changed files.
Not fuzzed.

## Precision change of a stored column, USING onto UNNEST and LATERAL: 23 November 2026

A column may change between `TIME`/`TIMESTAMP` precisions of one base type
without a conversion expression, from SQL (`ALTER COLUMN ... SET DATA TYPE`)
or a native AlterColumn: the migration rounds the stored values, and the
existing rebuild of keys and indexes fails the whole change when two rows
round onto one key. Any other type change still needs a conversion. `USING`
and `NATURAL` are accepted on joins onto UNNEST and LATERAL (INNER and LEFT),
with the same merged column as other joins. RIGHT and FULL joins onto them
stay refused: the kept side cannot depend on the other, as in PostgreSQL.

Tests: `fractional_second_precision_rounds_on_every_assignment_and_cast`
(narrowing rounds stored values, a key collision is a constraint error that
leaves the rows as they were, another base type is refused, widening keeps
values and stops rounding) and
`lateral_derived_tables_run_once_per_row_to_their_left` (USING onto LATERAL
inner and left, NATURAL and LEFT ... USING onto UNNEST, a USING name the
subquery does not return).

Executed on a clean checkout of `5aee3c9` plus only this change: `cargo fmt
--all -- --check`, strict all-target workspace Clippy, `cargo test --workspace
--locked` (**436 passed, zero failed, three ignored** opt-in gates, no test
binary aborted) and the `db-sql` catalog example, all offline.

Not done: an `ADD COLUMN` backfill value is not rounded; no test covers a
native AlterColumn precision change apart from the SQL path that issues one;
Studio was not checked; not fuzzed.

## `sql` fuzz campaign: 23 November 2026 (sixth)

On a clean checkout of `50dd3c7`, so the two sections below (enclosing rows at
any depth, LIKE ANY over a subquery, interval EPOCH, TIME(p) and TIMESTAMP(p))
are included, with the local corpus including `seed-correlated-deep` and
`seed-like-any-subquery`: 1,801 s, seed 20261125, 2,538,857 inputs, no crash,
timeout or out-of-memory; peak memory 1496 MB. No seed uses `TIME(p)` or
`TIMESTAMP(p)`, so that syntax was reached only by mutation. Their "Not
fuzzed" notes describe the state when each was written.

## Fractional-second precision rounded on assignment: 23 November 2026

`TIME(p)` and `TIMESTAMP(p)` with p from 0 to 5 are accepted. A domain type
gained an optional `round` field (absent from the stored form when unset, so
existing schemas serialize as before); the core rounds a value, halves away
from zero, in the one write path all row writes share, before the primary key
is taken and again after BEFORE triggers, and when casting to the type. A
value that is not rounded fails validation, so schema changes and any other
path cannot store one. A time of day that would round up to 24:00:00 is an
error. Capabilities list `time_precision`. Tests: a `db-core` cast test
(rounding table, negative values, validation of an unrounded value, the
24:00:00 and overflow refusals) and
`fractional_second_precision_rounds_on_every_assignment_and_cast` in `db-sql`
(INSERT, a key that rounds onto an existing row, UPDATE, INSERT ... SELECT
with `NOW()`, reopen, casts).

Also: a subquery inside a `LIKE ANY` list or ARRAY is one scalar pattern (a
subquery standing alone is still the patterns), and the bind-only pass now
checks that a nested IN, LIKE ANY or scalar subquery returns one column, so
that error no longer waits for a row.

Executed on a clean checkout of `bf272cd` plus only this change: `cargo fmt
--all -- --check`, strict all-target workspace Clippy, `cargo test --workspace
--locked` (**436 passed, zero failed, three ignored** opt-in gates, no test
binary aborted) and the `db-sql` catalog example, all offline.

Not built: `CHAR(n)` stays refused, because SQL compares its values ignoring
trailing blanks and text comparison here does not; padding alone would be an
approximation. Window `EXCLUDE` is not parsed by the pinned sqlparser. Studio
shows a precision column as a domain; its record form was not checked for
these types. Not fuzzed.

## Enclosing rows at any depth, LIKE ANY over a subquery, interval EPOCH: 23 November 2026

A correlated subquery or LATERAL subquery may now name a column of any query
around it, not only the directly enclosing one: a name resolves in its own
query, then outward to the nearest query that has it. The bind-only pass that
classifies a subquery now also binds the subqueries nested in it, so a query
that only passes a reference inward is still run once per row of the query
referenced, and unknown names are reported before any row is read. `LIKE ANY`
and `ILIKE ANY` accept a one-column subquery whose rows are the patterns (at
most 64 per evaluation; none is false for both forms). `EXTRACT(EPOCH FROM
interval)` returns whole seconds with a year as 365.25 days and a further
month as 30.

New cases in `correlated_subqueries_run_per_outer_row_under_scoping_and_authorization`
(two-level reference alone, with the middle row, from a LATERAL subquery,
nearest-name shadowing, unknown name three levels down, denied field two
levels up), `like_any_and_fixed_offset_time_zones_follow_their_rules`
(uncorrelated, correlated, negated, empty, 65 rows refused, two columns
refused) and `time_arithmetic_interval_fields_regex_replace_and_names_are_exact`.

Executed on a clean checkout of `2f902a0` plus only this change: `cargo fmt
--all -- --check`, strict all-target workspace Clippy, `cargo test --workspace
--locked` (**435 passed, zero failed, three ignored** opt-in gates, no test
binary aborted) and the `db-sql` catalog example, all offline. A first gate
run failed Clippy (`large_enum_variant`); the escape expression was boxed and
the whole gate run again. Not fuzzed.

`sql` fuzz campaign (fifth) on a clean checkout of `2f902a0`, so LATERAL,
LIKE ANY over a list, REGEXP_REPLACE, AT TIME ZONE and time arithmetic
included and this change not: 1,801 s, seed 20261124, 3,072,638 inputs, no
crash, timeout or out-of-memory; peak memory 1319 MB. Builds and the gate
shared the machine for most of the run.

At the time of this change `CHAR(n)`, fractional-second precisions below 6
and the bind-time column count of nested subqueries were not built; see the
section above for what followed.

## Search fields read through one foreign key: 23 November 2026

A search index may name `alias.column` fields over rows one declared foreign
key away: the row an indexed row references, or the rows that reference it.
`SearchIndex.related` maps each alias to the related collection, the
foreign-key columns and the direction. The postings live in the indexed row's
derived state; a write to a related row re-derives the indexed rows it reaches
in the same commit. No new wire operation; `wire::VERSION` stays 3 (a server
without this change rejects the dotted field as not a text column). Studio's
Search tab gained a Related data section listing the collection's relationships
with the text columns each reaches.

Core tests added in `engine/related_tests.rs` (12): an index without relations
serializes exactly as before; seven malformed relations (field without
relation, relation without field, unknown collection, no such foreign key, self
reference, non-text column, wrong direction) are each rejected and the ordered
index a to-many relation stands on cannot be dropped; related text is indexed
when the index is created over existing rows and, after a parent rename and a
reopen, the integrity check passes and searches follow; after a parent text
update, a child insert, move to another parent, rewording, delete, a savepoint
rollback and a parent delete that sets references to NULL, every stored derived
state equals a fresh derivation and postings and statistics equal a full
rebuild; a phrase inside one referencing row matches and one spanning two does
not, and the 257th referencing row is refused whole; six grant shapes show
search and suggest need read of the related collection without a row condition,
of the related column and of the joining column, and are otherwise denied
whole, own fields included; a caller with a row condition on the indexed
collection gets the same keys and score bits as the administrator for four
queries including a scoped and a phrase query; a writer with no grant on the
indexed collection can update a parent and the index follows; a concurrent
writer of an indexed row conflicts with a parent rename; two tenants with equal
keys share no related text; a related field is highlighted, excerpted and
ranked by the attribute rule, to-many offsets index into one value per line,
and sorting by it is rejected; two migrations that rebuild both collections'
rows leave postings exact, and renaming the related column, the joining column
or the related collection, or removing the foreign key, is refused.

Studio tests added: a relation round-trips through the draft, saves as a
rebuild, and leaves with its last field; one foreign key yields a to-one
choice from its owner and a to-many choice from its target (153 passed).

Gates run on this tree: `cargo fmt --all -- --check`; `cargo clippy --workspace
--all-targets --locked -- -D warnings`; `cargo test --workspace --locked`
(every suite passed, none failed; `db-core` lib 149). After that run one test
type alias was added for Clippy and the migration test was moved to a durable
database; fmt, Clippy and the 12 related tests were rerun, the full workspace
suite was not. Studio `tsc --noEmit`, `bun test`, `bun run build`.

Browser check against a throwaway profile: an index on `posts` with
`author.name` through `posts.author_id` finds posts by the author's name and by
`author.name:stone`; after `UPDATE person SET name` the old name finds nothing
and the new one finds the same posts without a rebuild; an index on `person`
with `posts.title` and `posts.body` finds the person by a post's word.

Not done or limited: the search fuzz target has no related index; graph edges
and more than one hop are not followed; renames of what a relation names are
refused rather than followed; an update of referenced text scans the indexed
collection, and every write walks the catalog for indexes that read its
collection; the 256-row limit refuses writes; hits and the Studio preview do
not return related text, the preview only says a related field matched;
`specs/wire-protocol.md` has no row for `UpdateSearchSettings` or `related`.
A foreign key onto an alternate unique key cannot carry a relation: updates of
such a key are not checked against referencing rows today, a separate defect
this change does not fix.

## Search indices workspace and per-index default sort: 23 November 2026

`SearchSettings` gained `default_sort` (a column and a direction).
`SearchRequest.sort` became optional: a request that names no order follows the
stored default, else the score; one that names the score gets the score. The
JSON shape of existing requests is unchanged, so `wire::VERSION` stays 3; an
older server ignores the new setting rather than rejecting it. Studio's Search
tab now fills the viewport with a list of the collection's indices (create,
duplicate, delete behind a dialog), the selected index's settings as a tab
strip, and a preview of that index, each scrolling on its own; the generic
result card is not shown on this tab.

Core test added: `default_sort_applies_and_request_overrides` (a stored default
orders a request that names none exactly as the same explicit field sort; an
explicit score order still wins; a default naming a missing column is refused).
Four existing request literals moved to the optional field. Studio tests added:
a duplicate keeps every setting under a free name and saves as a create, a
default-sort change saves as a settings update, a new index starts over the
text columns under a valid name, and leaving the order to the index sends no
sort.

Gates run on this tree: `cargo fmt --all -- --check`; `cargo clippy --workspace
--all-targets --locked -- -D warnings`; `cargo test --workspace --locked`
(every suite passed, none failed); `cargo check` of the fuzz crate (compiled,
not run); Studio `tsc --noEmit`, `bun test` (152 passed) and `bun run build`.
After the workspace run, one unused test import and one formatting difference
were fixed; fmt, Clippy and the `search_request` server test were rerun, the
full workspace suite was not.

Browser check against a throwaway profile at 1440, 1000 and 600 pixels wide:
empty state, create, duplicate with `stars` ascending as default sort (the
preview order changed from 3, 1, 2 to 2, 1, 3 for the same query), settings
save without rebuild, delete through the dialog, no page scroll at any width.

Limits: switching index is blocked while a draft is unsaved rather than
offering to keep it; the preview still runs against saved settings only.

## Migration history, check constraints and TypeScript member filters: 24 November 2026

- **History.** `schema push` records itself in the `_schema_migrations`
  collection in the same transaction (time, changes, whether data was
  discarded, the schema text). `schema history` lists the entries and `schema
  rollback` pushes the schema recorded before the latest one, pruning what was
  added since. The planner, `pull` and `--prune` ignore the collection, and a
  schema file cannot map a model to it.
- **Checks.** `@@check("…")` compiles SQL over the column names with
  `db_sql::compile_expression` (`db-schema` now depends on `db-sql`) and sets
  the collection's checks. A file that declares none leaves existing checks
  alone.
- **Core fix.** A migration that replaced a collection's checks did not test
  the rows already stored, so a tightened check was accepted over rows that
  break it. `apply_migration` now evaluates the new checks for every row of a
  collection whose checks changed (`crates/db-core/src/engine/migrations.rs`).
  No SQL statement reaches this path; it was found by the new test.
- **TypeScript member filters.** `where: { field: { member: { … } } }` on a
  field of a declared type, with generated `…Where` types; the path is checked
  against the schema model before it is written into the statement.

Tests added:

- `db-admin` lifecycle (1): through the built binary and a real server, a dry
  run records nothing, two pushes give two entries, a no-op push adds none,
  pull does not show the record and a prune keeps it, a rollback is refused
  without consent, then drops what the later push added and keeps the
  surviving rows, and a schema that claims the record is refused.
- `db-schema` (1): checks printed and parsed back, two bad expressions refused
  with a position; against the real engine, rows refused by each check, a
  loosened check planned as one constraint change, a tightened check refused
  while a stored row breaks it (this failed before the core fix), and a file
  without checks leaving them in force.
- TypeScript (1 unit, plus the end-to-end case): the exact statement and
  parameters for four member conditions including a nested float and a null
  test, five refused member requests, and three member filters against a real
  server.

Executed on a clean checkout of `main` (82a50b1) holding only this change:
`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked
-- -D warnings`, and `cargo test --workspace --locked --no-fail-fast` (**535
passed, zero failed, four ignored**, before the TypeScript filter was added).
After it, on the shared working tree: `db-schema`, `db-orm` and the `db-admin`
lifecycle suite with `--include-ignored` (13 passed, including the TypeScript
end-to-end test on Node 24.17), and `node --test` (6 passed, 1 skipped).

A final `cargo test --workspace --locked --no-fail-fast` and strict Clippy on
the shared working tree, after every change here and with other sessions'
uncommitted work present: **536 passed, zero failed, four ignored**.

Not executed: `tsc`.
The opt-in container image, hosted HTTP and 10 GiB fixture tests need Docker,
installed Studio dependencies and a Linux reference host and were not run.

Limits: a rollback restores structure, not dropped values; pushes made before
this change are not in the record; checks are not printed by `pull`; list and
free `Json` members have no member filter.

## Type bounds, pulled type blocks and JSON member filters: 23 November 2026

Three additions on `main`, in `db-schema` and `db-orm` only; no core, SQL or
server code changed.

- Members of a `type` take `@min`, `@max`, `@minItems` and `@maxItems`, lowered
  to the JSON schema keywords the core already checks. The `required` list of a
  lowered schema is now sorted, so a database pushed before this plans one
  column alter on its next push.
- `schema pull` turns a bound JSON schema back into `type` blocks. A reading is
  accepted only when lowering it again gives the stored schema exactly;
  otherwise the field stays `Unsupported`.
- The Rust client filters on members of a declared type through
  `JSON_VALUE(... RETURNING ...)`, with the path checked against the schema
  before it is written into the statement. Float members are cast to DOUBLE,
  because the core reads a JSON number as an integer or an exact decimal.

Tests added or extended:

- `db-schema`: bounds printed, parsed and lowered to an exact schema; five
  refused bound declarations; against the real engine, values inside and
  outside list and number bounds; the catalog introspected to `type` blocks
  that plan nothing against the same database; editor completion of the bound
  attributes.
- `db-orm` (1): through the generated client against the real engine, eight
  member filters over Text, enum, Int, Bool and a nested Float member,
  including absent members and a conjunction; a path the schema does not
  declare refused before any statement is built.

Executed on a clean checkout of `main` (aab806d) holding only this change:
`cargo test --workspace --locked --no-fail-fast` (**533 passed, zero failed,
four ignored**). On the shared working tree: `cargo fmt --all -- --check` and
strict workspace Clippy (clean), `node --test` in `clients/typescript` (5
passed, 1 skipped) and the opt-in TypeScript end-to-end test (passed). The
shared tree also holds another session's uncommitted `db-core` changes; with
those present `db-server`'s
`ingestion_honors_exact_row_budget_and_splits_before_combined_buffer_overflow`
failed twice with a transport timeout and then passed in a later full run
(533 passed, zero failed), after that session's files had changed. It passes on
`main` and on `main` plus this change.

Not done: member filters in the TypeScript client and on list members; `tsc`
was not run.

## Generated structs for declared JSON types: 23 November 2026

Generated Rust clients emit a struct per `type` block and TypeScript clients an
interface; a model field of that type is `JsonOf<T>` in Rust. `db-orm` gained
`typed::JsonMember`, `JsonOf` and three helpers for generated code, and
re-exports `serde_json`. The TypeScript wire encoder now sends a declared type,
or a list of one, as one JSON value; before this it rejected such a field as
"expected a string". No core, SQL or server code changed. The test schema
`shop.udb` gained two types and two nullable `Profile` fields.

Tests added:

- `db-orm` (1): through the generated client against the real engine, a struct
  with nested lists, an enum, an integer beyond 2^53 and free JSON written and
  read back equal; update and clear; a value missing a required member written
  by other means refused by the database; wrong member type and non-object
  refused on decode; absent and `null` both read as `None`.
- TypeScript client: two wire-encoding cases, and in the end-to-end test a
  declared type and a list of one written and read back, and a value of the
  wrong shape rejected by the server.
- The checked-in generated clients are compiled and compared by the existing
  freshness test.

Executed on the shared working tree: `cargo fmt --all -- --check`, `cargo clippy
--workspace --all-targets --locked -- -D warnings`, `cargo test --workspace
--locked` (**523 passed, zero failed, four ignored**; one formatting-only change to `generate.rs` was made after this run), `node --test` in
`clients/typescript` (5 passed, 1 skipped), and the opt-in
`the_typescript_client_works_over_the_native_protocol` against a started server
with Node 24.17 (passed).

Not executed: `tsc --noEmit` on the TypeScript client (its dev dependencies are
not installed here), so the generated interfaces are not type-checked.

Limits: no typed filter on a member of a declared type; the client does not
validate shape before sending.

## JSON types and search settings in the schema language: 23 November 2026

`type` blocks and query-time `@@search` arguments in `db-schema`
([schema-language.md](schema-language.md), "JSON types" and "Search settings").
No core, SQL or server code changed: a field of a declared type lowers to the
existing `DataType::Json { schema }`, and settings travel as the existing
`UpdateSearchSettings` operation. `@@storage(MemoryOnly)` already existed and is
now in the spec example.

Tests added:

- `db-schema` (4): printing and parsing back, the exact JSON schema a nested type
  lowers to, a schema model without `types` still loading, and 14 refused sources
  (recursive type, a type the JSON subset cannot check, attributes in a type,
  bad facet, sort, highlight, ranking and prefix arguments); against the real
  engine, two accepted and nine rejected JSON values for one shape, a new
  required member refused while rows exist and an optional one accepted and then
  enforced; a settings change planned as one in-place update with no index drop,
  facet size and typo word length set outside the file surviving the push, and
  the catalog introspecting to the same search declaration; a `type` block
  formatted, hovered and outlined by the language server.
- `db-schema` (changed): the attribute table test and completion test cover the
  new arguments and completion inside a `type` block.
- `db-admin` lifecycle (1): through the built binary and a real server, a
  declared shape enforced on SQL inserts, a settings change applied without
  touching the index, and a pulled schema that plans nothing.
- tree-sitter grammar: one corpus case (a `type` declaration, and `type` as a
  field name) and highlight assertions.

Executed on the shared working tree, which also holds other sessions'
uncommitted core, SQL and TypeScript client changes: `cargo fmt --all --
--check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and
`cargo test --workspace --locked` (**520 passed, zero failed, four ignored**).
Also `tree-sitter test` (9 corpus cases, 37 highlight assertions) and the spec
example validated with `unified-db schema validate` and parsed by the grammar
with no `ERROR` or `MISSING` node.

Not executed: the TypeScript client's own tests (its checked-in generated file
was refreshed because the embedded schema model gained `types`), and the Zed
and VS Code packages in a running editor.

Limits: a pull shows a bound schema as `Unsupported("…")`, not as a `type`
block; a type holds only
Bool, Int, Float, Text, Json, enums and other types; facet size and order and
typo word lengths have no syntax.

## Schema language server, formatter and editor packages: 23 November 2026

`unified-db schema lsp` (`crates/db-schema/src/lsp.rs`), a comment-preserving
`db_schema::format` now used by `schema format`, a tree-sitter grammar, and Zed
and VS Code packages ([editors/README.md](../editors/README.md)). No core, SQL
or server code changed. The code is in commit 4e93edc, where a concurrent
session's commit of unrelated search-settings work picked it up from the shared
index; this entry was committed after it. `schema format` previously went through the canonical
printer and silently dropped comments; it no longer does.

Tests added:

- `db-schema` (6): formatting to an exact expected text, then for five real
  schemas the formatted text parses to the same model, is a fixed point and
  keeps every comment; completion at each documented position, including in a
  file with a broken declaration and an unclosed model; a scripted protocol
  session (diagnostic range and message equal to the parser's, formatting edit,
  completion snippet, hover, definition, outline, refused unknown request,
  nothing answered after `exit`); UTF-16 positions and out-of-range positions;
  framing failures ending the session with an error; 600 deterministically
  mutated sources through every feature without a panic; the attribute table
  checked against a schema the real parser accepts.
- `db-admin` lifecycle (1): the built `unified-db schema lsp` exchanging real
  frames over standard streams, and `schema format` keeping comments.

Executed on a clean checkout holding only this change on top of 83c04e1: `cargo fmt --all --
--check`, strict all-target workspace Clippy with `--locked`, and `cargo test
--locked -p db-schema -p db-admin` (**72 passed, zero failed, two ignored**).
Also executed: `tree-sitter test` (8 corpus cases) and `tree-sitter parse` of
`shop.udb` and both schema fuzz seeds with no `ERROR` or `MISSING` node; every
Zed query file compiled against the grammar with `tree-sitter query`; the Zed
launcher built for `wasm32-wasip2` against `zed_extension_api` 0.7.0; the VS
Code package built with `vsce package`.

Not done: the full `cargo test --workspace` was run only on the shared working
tree, which held unrelated uncommitted `db-core` storage changes and concurrent
builds, and stopped at a `db-sim` failure
(`storage_crash_matrix_1000_seeded_cycles`, `Store::open` returned an error)
with 390 passed before it; the cause was not investigated and later crates were
not reached. The Zed extension was never loaded in Zed (its grammar must be
committed first) and no editor feature was checked by hand in either editor
from this change. The release-download path in both launchers is disabled and
untested; it has no checksum. No fuzz campaign on the server or formatter.
Diagnostics report one error per file.

## Stored search settings and the Studio Search tab: 23 November 2026

Search indexes gained query-time settings (stored facets, typo tolerance, prefix
mode, ordered ranking rules with custom ranking, distinct, snippets, default
page size and highlight fields), an `UpdateSearchSettings` operation that
rewrites no record or posting, and request fields that override the stored
defaults. `SearchRequest.limit` and `highlight` became optional, so the native
protocol version is 3. Studio's Full-text tab became a Search tab that edits
all of it beside a live preview, and no longer drops synonyms on save.

Core tests added in `search_tests.rs` (13): default settings decode from an old
definition and answer all 22 fixture queries with the same keys and score bits
as the plain search; a settings update leaves the record root, postings and text
statistics untouched, stages no write, stores exempt words analyzed, is refused
for a non-administrator, leaves the catalog unchanged when rejected, and
survives a reopen; 25 out-of-bound settings are each rejected on update and on
create; with settings applied, 13 queries under typo on/off, three prefix modes
and a typo-disabled field return identical keys and score bits from postings
and from the reference scan, while the plain search still agrees on both paths;
tolerance spares phrases, `~0`, `*`, negations, exempt and short words; a
per-field split with every field exact is score-neutral; rules that read only a
hit's own terms order a row-condition caller's hits exactly as the
administrator's order restricted to the visible rows; each rule, custom
ranking in both directions with NULLs last, the primary-key tie and the field
sort override decide a hand-built corpus; distinct keeps the best-ranked hit per
value, keeps NULL rows, totals the kept hits, pages by offset and continuation
without repeating, and leaves facet counts on rows; configured facets follow
stored size and order, a named unreadable facet is denied and an unnamed one is
left out; an unreadable custom ranking or distinct column denies the request;
snippet windows are checked against the text for four lengths with a multi-byte
prefix and equal the highlights inside them; request fields override each
stored default. A dependency test checks that a column named only by a setting
is a dependency of the index and that renames reach every setting. A server
test sends the update, its denial, a rejected update and a request naming only
the query across mutual TLS. The `search` fuzz target now builds its indexes
with every setting on; it was compiled, not run.

Studio: `bun run check`, `bun test` (150 passed), `bun run build`, Prettier on
the changed files, and a browser check on a throwaway profile: a settings-only
change saved with no rebuild, `coton shi` then found the cotton shirt with the
stored brand facet counted, and adding a two-way synonym announced and performed
a rebuild after which synonyms and settings were both still present.

Not done: no timing, memory or work-count measurement; typo-tolerant words read
the whole term dictionary of each field; proximity is the sum of pairwise
minima, not a joint alignment; no optional-words rule, multi-word synonyms or
spelling suggestions; the Studio preview does not render engine snippets; no
fuzz run; the dependencies were not re-audited. Executed beside another
contributor's uncommitted changes on `83c04e1`, not on a clean checkout:
`cargo fmt --all -- --check`, strict all-target workspace Clippy, and
`cargo test --locked` for every workspace crate (**494 passed, zero failed,
four ignored** opt-in gates), run as two invocations.

## TypeScript client runtime and generator: 23 November 2026

`clients/typescript` (runtime, no dependencies) and `generate --lang typescript`
in `db-schema`/`db-admin` ([schema-language.md](schema-language.md)). No core,
SQL or server code changed by this work.

- `node --test test/client.test.ts` (Node 24.17), five offline cases: integers
  beyond 2^53 exact through the JSON layer; every value type round-tripping its
  wire form and mismatched inputs rejected; a nested condition producing one
  exact parameterized statement with hostile text only in parameters; 16
  malformed requests (unknown model, field, operator, option, inherited property
  name as operator, non-integer `take`, non-unique key, missing required field)
  rejected before anything is sent; rollback on a failed transaction, concurrent
  calls not interleaving, and a lost commit response reported as `CommitUnknown`
  with its request ID and not retried. The last three use a fake executor.
- `the_typescript_client_works_over_the_native_protocol` (`db-admin` lifecycle,
  opt-in with `--ignored` because it needs Node): a started local server over
  mutual TLS, schema pushed, then the checked-in generated client doing nested
  creates with client-side defaults, relation conditions, includes, cursor
  paging, bulk writes through a relation condition, aggregates, grouping,
  nested disconnect and delete, upsert, composite keys, graph traversal in both
  directions, text search, JSON path patch, a rolled-back transaction that
  reports `Constraint`, a 2^53+1 integer read back exactly, and a cascade.
  Rows then read through `unified-db sql`. **Run and passed.**
- The golden test now also requires `clients/typescript/test/unified_db.ts` to
  equal generator output; the mutation smoke test also runs the TypeScript
  generator.
- Type check: `tsc --noEmit` passed using Studio's installed TypeScript 5.9.3
  and Node types, because the package's own dev dependencies were not installed.

The first end-to-end run failed: [wire-protocol.md](wire-protocol.md) said
version 2 while `wire::VERSION` in the working tree was 3. The document and the
client now say 3.

Executed on the shared working tree while other uncommitted work (search
settings, a schema language server) was in progress in it: strict all-target
workspace Clippy with `--locked` passed; `cargo test --workspace --locked`
**494 passed, zero failed, four ignored** (three existing opt-in gates and the
one above, which was run separately). `cargo fmt --all -- --check` **did not
pass**: it reports `crates/db-schema/src/lib.rs`, `lsp.rs` and `lsp/tests.rs`,
which belong to the other work; the files of this change are clean.

Not done: no run under Bun, Deno or a Node older than 24.17; no test of a frame
split across reads, a request timeout or a dropped connection against a real
socket; `CommitUnknown` only against a fake executor; no connection pool or
reconnect; the package is not published and has no lockfile; no Go client; no
security review; no benchmark.

## Schema language, migration planner, client runtime and Rust generator: 23 November 2026

New crates `db-schema` and `db-orm`, and `schema`/`generate` commands in
`db-admin` ([schema-language.md](schema-language.md)). No core, SQL or server
code changed. Tests added, all against the real engine or a real local server:

- `db-schema` (9): print/parse identity and JSON identity of the schema model;
  17 rejected constructs each with a source position; lowered tables accepted
  by the engine and introspection inverting lowering; a pushed schema plans
  nothing; a populated schema evolved through collection and column renames,
  added and dropped fields, a widened enum and a new unique set keeps its rows;
  refused changes (required field without backfill, storage change, an
  unconvertible type); a plan made against an older catalog conflicts; 4,000
  deterministically mutated sources never panic and accepted ones round-trip.
- `db-orm` (10), through an in-process executor that uses the engine and
  `db-sql` as the server does: nested creates and nested includes over single
  and composite keys; every condition form including nested relation
  quantifiers; values never appearing in statement text; nested connect,
  disconnect and delete; bulk changes through a relation condition; a failed
  nested write or caller transaction leaving nothing; paging and aggregates; a
  default-deny session refused exactly as raw SQL is; graph traversal, text
  search and JSON path patch; the checked-in generated client equal to current
  generator output and exercised through its typed API.
- `db-admin` lifecycle (2), over mutual TLS against a started local server:
  `schema diff` as a dry run, `push`, convergence, `pull` round trip, refusal
  of data loss without the flag, a rename preserving rows; then `generate
  --emit-ir` and the runtime built from the emitted schema model doing nested
  writes, a relation condition with an include, search and a rolled-back
  transaction.

Executed on the working tree, which also held unrelated uncommitted `db-core`
and `db-sql` changes: `cargo fmt --all -- --check`, strict all-target workspace
Clippy with `--locked`, and `cargo test --workspace --locked` (**472 passed,
zero failed, three ignored** opt-in gates).

Not done: no coverage-guided campaign on the new `schema` fuzz target
(cargo-fuzz was not installed on this machine; the target was only type
checked); no run on Linux; no timing or benchmark of the runtime; no test of
`CommitUnknown` handling against an injected lost commit response; no client in
a language other than Rust, so the wire protocol description has not been
validated by an independent implementation; no security review of the new
commands.

## Review fix for REGEXP_REPLACE result size: 23 November 2026

A review of `00e6d99` found that `REGEXP_REPLACE` checked its result against
the text bound only after a whole replacement had been built, so a
replacement repeating `\&` over a large match could allocate far beyond the
bound first. The bound is now checked after every piece appended.
`out_of_range_dates_and_oversized_bytes_are_errors_not_panics` gained a case
with an 8 MiB match referenced 65,536 times, which must return a resource
limit error. Executed on a clean checkout of `00e6d99` plus only this change:
`cargo fmt --all -- --check`, strict all-target workspace Clippy, `cargo test
--workspace --locked` (**435 passed, zero failed, three ignored** opt-in gates,
no test binary aborted) and the `db-sql` catalog example, all offline. No fuzz
campaign since `a2e1eea`.

## `sql` fuzz campaign: 23 November 2026 (fourth)

On a clean checkout of `a2e1eea` (the regular expression compile cache, DATE,
TIME, TO_CHAR, bytes casts and VARCHAR(n) included; LATERAL, LIKE ANY, time
arithmetic, REGEXP_REPLACE and AT TIME ZONE of `00e6d99` not): 1,801 s, seed
20261123, 3,909,720 inputs, no crash, timeout or out-of-memory; peak memory
1276 MB. The workspace gate ran on the same machine for part of the run, so
the input count is lower than earlier campaigns. Three seeds for the
`00e6d99` features were added to the local corpus during the run.

## LATERAL, LIKE ANY, time arithmetic, REGEXP_REPLACE, fixed-offset zones, Studio date and time forms: 23 November 2026

`LATERAL (subquery) alias` joins each row of the sources to its left with the
rows the subquery returns for it (comma, INNER, CROSS or LEFT), using the
correlated-subquery machinery: one execution per left row, unreadable fields
passed as NULL. `LIKE`/`ILIKE ANY` over a written list is one `LIKE_ANY` call.
A correlated subquery outside WHERE now also runs with ROLLUP, CUBE and
GROUPING SETS, once per output row, reading a key the row's set leaves out as
NULL. New scalars: time plus or minus an interval and time minus time, EXTRACT
from an interval, `REGEXP_REPLACE` (through the per-transaction pattern
cache, result bounded while it is built), `ROUND(double, digits)`, month and
weekday names in `TO_CHAR`, and `AT TIME ZONE` for UTC and fixed offsets.
`TIME(6)` and `TIMESTAMP(6)` are accepted as the stored precision. Studio
record forms take DATE from a date input and TIME as `HH:MM:SS[.ffffff]`,
validate INTERVAL tagged values, show dates and times as text in result
cells, and offer the three types when creating a collection.

Three review findings were fixed in this change. On the previous commit:
`EXTRACT` from a date outside its type's range (possible as a parameter)
multiplied without a check and could panic in a debug build, and bytes cast
to hex text were neither size-bounded nor charged. Both now return errors
(`out_of_range_dates_and_oversized_bytes_are_errors_not_panics`), and byte
arguments count toward scalar work. On the first version of `LIKE ANY`: the
operand was bound once per pattern, so nested uses grew the expression
exponentially before any budget applied; it is now bound once, and the test
nests sixteen levels of eight patterns.

Tests: `time_arithmetic_interval_fields_regex_replace_and_names_are_exact`,
`like_any_and_fixed_offset_time_zones_follow_their_rules` (including seven
refused zone texts and refused `TIME(3)`, `TIME WITH TIME ZONE`, `CHAR(3)`
and `LIKE ANY (subquery)`), `lateral_derived_tables_run_once_per_row_to_their_left`
(top-N per row, LEFT with ON, an aggregate with a parameter, a second lateral
reading the first, agreement with the equivalent correlated scalar subquery,
five refused forms), and a ROLLUP case added to the grouped correlated
subquery test. Five earlier rejection assertions these changes make valid
were replaced with cases that are still refused or with the new result.
Studio: three unit tests for date, time and interval fields; `tsc --noEmit`
and `bun test` (143 passed) ran with the main checkout's `node_modules`.

Decided, not built: named time zones (no time-zone database; refused with an
error), TIME WITH TIME ZONE (refused). Still refused by design: `CHAR(n)` and
`TIME(p)` below 6, which need values rewritten on write, and RIGHT or FULL
joins onto UNNEST or LATERAL, which PostgreSQL also refuses. Not done: a
LATERAL subquery reading an enclosing query's row, `LIKE ANY (subquery)`,
window EXCLUDE (the parser does not accept it). Not checked: the Studio
forms in a browser; `prettier --check` reports `studio/src/AccessPanel.tsx`,
which this change does not touch. No timing; no fuzz campaign since these
changes. Executed on a clean checkout of `a2e1eea` plus only these changes:
`cargo fmt --all -- --check`, strict all-target workspace Clippy, `cargo test
--workspace --locked` (**435 passed, zero failed, three ignored** opt-in gates,
no test binary aborted) and the `db-sql` catalog example, all offline.

## DATE, TIME, hex bytes, VARCHAR(n), TO_CHAR, capability flags: 23 November 2026

DATE and TIME are new core value and column types with key encodings, text
forms, casts to and from timestamps, date arithmetic, EXTRACT, `CURRENT_DATE`
and `TO_CHAR`. Bytes cast to and from `\x` hex text. `VARCHAR(n)` is text with
a character limit, represented as a domain whose check calls `LENGTH`; domain
checks may now call `LENGTH`, `CHAR_LENGTH`, `ABS` and `SIGN`, and casts
accept domain targets. A review before commit found that the first version let
a check call any scalar function, including pattern matching, outside the work
budget; the list was narrowed to those four. The server lists `interval` and `date_time` among its capabilities.
Like INTERVAL, the two new types add value and type variants earlier builds
cannot read; no format version was bumped.

`dates_times_and_hex_bytes_convert_through_their_exact_text` (core) checks six
dates and four times through text both ways including both ends of the date
range and a leap day, twelve malformed texts, splitting a timestamp before and
after 1970, range errors, six refused pairs, hex text with seven malformed
forms, and a domain cast inside and beyond its limit.
`dates_times_bytes_text_and_limited_text_work_as_column_types_and_casts` checks
a table keyed by date and time (ordering, key lookup, a range filter, a
secondary index on the time), date arithmetic, EXTRACT, TO_CHAR, CURRENT_DATE
against NOW(), bytes through hex text, the VARCHAR limit on INSERT, UPDATE and
CAST, twelve failing expressions, four refused declarations, and the two
capability names. While writing it, `DATE '9999-12-31' + 1` returned a date
outside the type's range; date arithmetic now fails there. Making intervals
unorderable for the index check also refuses them as primary keys at CREATE
TABLE, where before the table was created and no row could be written; that
assertion was updated. Three earlier rejection cases these changes make valid
were replaced with cases that are still refused.

Not done: TIME WITH TIME ZONE, TIME(p), CHAR(n), time arithmetic, month and
day names in TO_CHAR, Studio forms and rendering for the three new types
(not checked), a format version bump. No timing; no fuzz campaign since these
changes. Executed on a clean checkout of `1f583f1` plus only these changes:
`cargo fmt --all -- --check`, strict all-target workspace Clippy, `cargo test
--workspace --locked` (**431 passed, zero failed, three ignored** opt-in gates,
no test binary aborted) and the `db-sql` catalog example, all offline.

## `sql` fuzz campaign: 23 November 2026 (third)

On a clean checkout of `a22eb32` (regular expressions on the new `regex`
dependency, NOW(), INTERVAL, grouped correlated subqueries and the earlier
review fixes included; the regular expression compile cache, DATE, TIME,
TO_CHAR, bytes casts and VARCHAR(n) not): 1,801 s, seed 20261126, 4,609,796
inputs, no crash, timeout or out-of-memory; peak memory 1760 MB. Three seeds
for those features were added to the local corpus.

## Review fix for regular expression compilation: 23 November 2026

A review of `a22eb32` found that a regular expression was compiled on every
evaluation and charged only text times pattern, so over empty text it cost
nothing. Compilation is now charged at the bound of the compiled program, once
per distinct pattern, and compiled patterns are kept for the transaction
(sixteen at a time). `text_function_work_is_charged_before_it_is_done` checks
one pattern over 700 rows, 100 distinct patterns, and 700 distinct patterns
refused with `ResourceLimit`.

Not done: no timing; no fuzz campaign since `b1c2223` has finished. Executed on
a clean checkout of `a22eb32` plus only this fix: `cargo fmt --all -- --check`,
strict all-target workspace Clippy, `cargo test --workspace --locked` (**429
passed, zero failed, three ignored** opt-in gates, no test binary aborted) and
the `db-sql` catalog example, all offline.

## INTERVAL type and timestamp arithmetic: 23 November 2026

A new core value and column type, INTERVAL: whole months plus microseconds.
It adds a `Value` variant and a `DataType` variant, so data and wire messages
that contain one are not readable by earlier builds; nothing else in the
formats changed and no format version was bumped. Timestamps move by intervals
on the UTC calendar; intervals add, subtract and scale; two intervals are equal
when both parts are and order only when one part decides.

`intervals_round_trip_through_text_and_months_follow_the_calendar` (core)
checks nine values through text both ways, four other spellings, fourteen
malformed or overflowing texts, month arithmetic with clamping and a leap
year, and overflow at both ends. `intervals_store_compare_and_move_timestamps_
on_the_calendar` checks storing and reading intervals written three ways,
timestamp plus and minus interval, the difference of timestamps, scaling,
comparisons, nine failing expressions including the two orderings that have no
answer, three refused declarations, and that a table keyed by an interval
accepts no row.

Not done: fractional and `HH:MM:SS` interval text, `YEAR TO MONTH`, EXTRACT
from an interval, DATE and TIME types, key encoding for intervals, a capability
flag for older clients, Studio forms for the type (how Studio renders an
interval value was not checked). No timing; no fuzz campaign since this change.
The gate is the one recorded in the next section, run on both changes as one
tree: on a clean checkout of `1fb6c96` plus both changes, the format check,
strict all-target workspace Clippy (a first run failed on a function placed
after a test module, moved before the run recorded here), `cargo test
--workspace --locked` (**429 passed, zero failed, three ignored** opt-in gates,
no test binary aborted) and the `db-sql` catalog example, all offline.

## Regular expressions, the clock, NULL text: 23 November 2026

`text ~ pattern` with `~*`, `!~`, `!~*`, `REGEXP_LIKE` and `SIMILAR TO` use the
`regex` crate, added as a dependency with three transitive packages; the
lockfile note is in `specs/security-audit.md`. Patterns are limited to 1,024
bytes and a bounded compiled size, and each call charges text times pattern.
`NOW()` and `CURRENT_TIMESTAMP` return the wall clock, read once per
transaction, and are accepted in CHECK constraints. `LOWER`, `UPPER` and
`LENGTH` of NULL are now NULL instead of an error, so a CHECK on them accepts
NULL.

`regular_expressions_match_and_stay_bounded` (core) checks matching, case
flags, SIMILAR TO including bracket classes whose members would be operators
in the crate's own syntax, malformed and oversized patterns, and two patterns
that are exponential for a backtracking matcher over 100,000 characters.
`regular_expressions_the_clock_and_null_text_follow_sql` checks the operators
through SQL, the NULL results and the CHECK that now accepts NULL, that NOW()
is one instant within a transaction and later in the next, the clock inside a
CHECK constraint, and five refused forms. Two earlier rejection cases were
replaced with malformed patterns.

Not done: `REGEXP_REPLACE`, backreferences and lookaround (the crate has
none), a per-statement cache of compiled patterns; the new packages were not
audited. Executed on a clean checkout of `1fb6c96` plus only this change:
`cargo fmt --all -- --check`, strict all-target workspace Clippy, `cargo test
--workspace --locked` (**427 passed, zero failed, three ignored** opt-in gates,
no test binary aborted) and the `db-sql` catalog example, all offline.

## `sql` fuzz campaign: 23 November 2026 (second)

On a clean checkout of `b1c2223` (casts, CASE, LIKE and the scalar functions,
timestamps, grouping sets and GROUPING, named windows, RANGE offsets and IGNORE
NULLS included; the later review fixes, grouped correlated subqueries, regular
expressions, the clock and INTERVAL not): 1,801 s, seed 20261125, 5,250,383
inputs, no crash, timeout or out-of-memory. Peak memory was 2,030 MB against
the 2,048 MB limit of the run, higher than earlier campaigns (1.3 to 1.8 GB)
and steady rather than growing through the second half; the cause was not
investigated. Six seeds for those features were added to the local corpus.

## Correlated subqueries in grouped queries: 23 November 2026

Outside WHERE, a correlated subquery of a grouped query (select list, HAVING,
ORDER BY) now runs once per group, after aggregation. It may read only plain
GROUP BY columns of the enclosing query, the values every row of a group
shares; the operand of `x IN (subquery)` may also be an aggregate. The outer
fields a subquery reads are recorded when it is first bound.

`correlated_subqueries_of_grouped_queries_run_once_per_group_on_group_keys`
checks scalar, EXISTS and IN forms against hand-computed values, the scalar
form against grouping in a derived table first, HAVING and ORDER BY uses, that
a WHERE subquery still runs per row, five queries refused because they read a
column that is not a GROUP BY key (in the subquery, in the IN operand, with no
GROUP BY, or with an expression key), and ROLLUP as unsupported. One earlier
rejection case this makes valid was replaced with the ROLLUP form.

Not done: with grouping sets; expression keys as outer references; `LIKE
ANY`, window EXCLUDE (the parser does not read it), regular expressions,
`ROUND(double, digits)`, RIGHT/FULL onto UNNEST, LATERAL, named time zones. No
timing. Executed on a clean checkout of `a3b8ec7` plus only this change:
`cargo fmt --all -- --check`, strict all-target workspace Clippy, `cargo test
--workspace --locked` (**425 passed, zero failed, three ignored** opt-in gates,
no test binary aborted) and the `db-sql` catalog example.

## Review fixes for padding, RANGE offsets and IGNORE NULLS: 23 November 2026

A review of `b1c2223` found three defects, all fixed. `LPAD` and `RPAD` capped
their width in characters, so a multi-byte fill could build four times the
byte cap, and padding and `REPLACE` were charged for their input rather than
the result they build; both are now bounded in bytes before building, and
charged by width and by text times replacement. A failing key subtraction in a
RANGE offset frame did not record the partition's label as a control input
first; it now does. With IGNORE NULLS, which rows count was not part of the
label of the results; the argument labels now join the partition's.

The core scalar test checks multi-byte padding at and beyond the cap, and
`text_function_work_is_charged_before_it_is_done` checks a REPLACE whose
possible result exceeds the work budget. No test covers the two label fixes:
a failed statement fails its transaction, and no case was constructed in which
an argument's label differs from its row's.

Not done: no timing; no fuzz campaign since `57380d4` has finished. Executed
on a clean checkout of `b1c2223` plus only these fixes: `cargo fmt --all --
--check`, strict all-target workspace Clippy, `cargo test --workspace --locked`
(**424 passed, zero failed, three ignored** opt-in gates, no test binary
aborted) and the `db-sql` catalog example.

## More scalars, GROUPING, window IGNORE NULLS and RANGE offsets: 23 November 2026

Scalars: `LEFT`, `RIGHT`, `LPAD`, `RPAD`, `REVERSE`, `SPLIT_PART`, `GREATEST`,
`LEAST`, and `POWER`, `SQRT`, `LN`, `EXP` returning DOUBLE. `COALESCE` now
stops at its first argument that is not NULL, so later arguments are neither
evaluated nor able to fail. `GROUPING(key)` reports whether a grouping set
leaves a key out. Windows: `IGNORE NULLS` on LAG, LEAD and the value
functions, `RANGE` frames with value offsets over one ordering key, and
`OVER (name ...)` extending a named window.

A review of `5bfb906` found that `DATE_TRUNC` near the earliest representable
instant overflowed (a panic in debug builds, a wrapped value otherwise). It now
fails with a validation error; the calendar test checks every field and unit at
both ends of the integer range.

`more_text_and_math_functions_match_hand_computed_values` (core) checks each
new scalar, character counting, limits and domain errors.
`ignore_nulls_range_offsets_and_extended_windows_match_hand_computed_values`
checks IGNORE NULLS against hand-computed values for all five functions and
RESPECT NULLS against the default, four RANGE offset frames (ascending,
descending, FOLLOWING only, a NULL key) and their equality with ROWS over
consecutive keys, two extended windows against the inline form, ten refused
forms, and lazy COALESCE including the case where the failing argument is
reached. The rollup test checks GROUPING where a key is both NULL in the data
and rolled up, in HAVING and ORDER BY, without grouping sets, and three refused
forms. Seven earlier rejection cases these changes make valid were replaced
with cases that are still refused.

Not done: `NOW()`, INTERVAL, DATE and TIME types, bytes casts, VARCHAR(n),
EXCLUDE, regular expressions, `LIKE ANY`, correlated subqueries outside WHERE
in a grouped query, RIGHT/FULL onto UNNEST, LATERAL, `ROUND(double, digits)`.
`LOWER`, `UPPER` and `LENGTH` still fail on NULL. No timing; no fuzz campaign
since `57380d4`. Executed on a clean checkout of `5bfb906` plus only these
changes: `cargo fmt --all -- --check`, strict all-target workspace Clippy,
`cargo test --workspace --locked` (**424 passed, zero failed, three ignored**
opt-in gates, no test binary aborted) and the `db-sql` catalog example.

## Timestamps in microseconds, RFC 3339 text, EXTRACT, DATE_TRUNC: 23 November 2026

A timestamp is now defined as microseconds since 1970-01-01T00:00:00Z. Text
casts to and from it in RFC 3339 form for years 0001 to 9999, `TIMESTAMP '...'`
is that cast, `EXTRACT` returns integer calendar fields and `DATE_TRUNC`
truncates to a calendar unit, all in UTC. Studio's record form states the unit.

`timestamps_are_microseconds_since_1970_and_round_trip_through_rfc3339` (core)
checks the day-count conversion in both directions for every day of years 1 to
9999 against an independent month-length walk, seven instants in both
directions including both ends of the range and one before 1970, five other
spellings of one instant (space separator, no zone, short fraction, positive
and negative offsets), twenty-two malformed texts, and values with no text
form. `extract_and_date_trunc_follow_the_utc_calendar` checks eleven fields and
eight units for one instant and the pre-1970 cases. The SQL cast test checks
fifteen expressions, storing and filtering by timestamp literals, and five
refused forms. Two earlier assertions that text to and from a timestamp is
refused were removed with the restriction.

Not done: `NOW()` and `CURRENT_TIMESTAMP`, INTERVAL and timestamp arithmetic,
DATE and TIME types, named time zones, leap seconds; the Studio text change
was not exercised in a browser. The gate is the one recorded in the next
section.

## Review fixes for SQL scalars: 23 November 2026

A review of `5add4f6` found two defects, both fixed. Text functions did work
in proportion to their input, and LIKE in proportion to text times pattern,
for one unit of the transaction's work budget; each scalar call now charges
its text bytes (LIKE: text times pattern) divided by 64 before running.
`text_function_work_is_charged_before_it_is_done` checks that a 501-token
pattern over two million characters is refused with `ResourceLimit` and the
same pattern over two thousand is answered. An error raised inside CASE, in a
later condition or the chosen result, did not record the earlier conditions as
control inputs the way other failing operators do; it now does. No test covers
that second fix: a failed statement fails its transaction, and no path was
found on which the control label is observable afterwards.

Not done: no timing; no fuzz campaign since `57380d4`. Executed on a clean checkout of `5add4f6` plus only the
review fixes and the timestamp change above, as one tree: `cargo fmt --all --
--check`, strict all-target workspace Clippy, `cargo test --workspace --locked`
(**422 passed, zero failed, three ignored** opt-in gates, no test binary
aborted) and the `db-sql` catalog example. A run of the review fixes alone
failed the format check on one blank line and is not the run recorded here.

## SQL scalars, TRY_CAST, window and grouping extensions, NATURAL: 23 November 2026

Five changes, developed together and gated once as one tree.

Scalars. `CASE` (searched and simple) is evaluated lazily by the core: conditions
in order, then only the chosen result. `LIKE`/`ILIKE` with optional `ESCAPE`,
`||`, `CONCAT`, `SUBSTRING`, `TRIM`/`LTRIM`/`RTRIM`, `REPLACE`,
`POSITION`/`STRPOS`, `ABS`, `SIGN`, `ROUND`, `FLOOR`, `CEIL` and `NULLIF` are
new core scalars. Core tests check LIKE against a recursive reference matcher
over every pattern and text of up to four characters from a four-letter
alphabet, escapes, character (not byte) positions, NULL propagation, exact
rounding half away from zero and overflow. `case_like_and_scalar_functions_
follow_sql_semantics` checks through SQL that an untaken CASE branch that would
divide by zero does not fail and a taken one does, simple CASE with a NULL
operand, CASE in WHERE, GROUP BY and inside an aggregate, the SQL spellings of
each function, ten refused forms, and that a denied field stays denied inside
an untaken CASE branch, LIKE and a function.

Casts. `TRY_CAST`/`SAFE_CAST` return NULL where the value does not convert; an
operand error or unsupported target still fails. `DECIMAL`/`NUMERIC` without
precision keeps the value's digits. Checked by a core test and thirteen SQL
conversions plus agreement of TRY_CAST with CAST on stored values.

Windows. `OVER name` with a `WINDOW` clause, `PERCENT_RANK`, `CUME_DIST`,
`GROUPS` frames, and `RANGE` frames bounded by UNBOUNDED and CURRENT ROW.
`named_windows_distribution_ranks_and_peer_frames_match_hand_computed_values`
checks named windows against the inline form, hand-computed distribution
values with ties and one-row partitions, RANGE against the default frame,
RANGE and GROUPS against ROWS where peers make them differ, GROUPS frames that
run off both ends, and eleven refused forms.

Grouping. `ROLLUP`, `CUBE` and `GROUPING SETS`. `rollup_cube_and_grouping_sets_
equal_the_union_of_their_groupings` checks each against the UNION ALL of the
plain GROUP BY queries it stands for, with a NULL key in the data, a plain key
beside ROLLUP, HAVING, a window over the rollup rows, the empty set on empty
input, and five refused forms.

Joins. `NATURAL` joins, checked in the join test against USING over the shared
names for INNER, LEFT and FULL, the `*` column list, no shared name, and an
ambiguous shared name.

Four earlier rejection cases these changes make valid were replaced with cases
that are still refused. While developing, the depth-guard test
`deep_operator_chains_are_rejected_before_they_exhaust_the_stack` overflowed
its 2 MiB stack because binder arms had moved so that each nesting level took
three stack frames; the arms were moved back and the test passes unchanged.

Not done: text to or from timestamps and date functions (no unit is defined),
bytes casts, VARCHAR(n), `GROUPING()`, RANGE frames with offsets, IGNORE NULLS,
EXCLUDE, regular expressions, correlated subqueries outside WHERE in a grouped
query, RIGHT/FULL onto UNNEST, recursion with more than one self-reference.
`LOWER`, `UPPER` and `LENGTH` still fail on NULL. No timing; no fuzz campaign
since these changes. Executed on a clean checkout of `46b77eb` plus only these
changes: `cargo fmt --all -- --check`, strict all-target workspace Clippy
(a first run failed on one type-complexity lint, fixed before the run recorded
here), `cargo test --workspace --locked` (**419 passed, zero failed, three
ignored** opt-in gates, no test binary aborted) and the `db-sql` catalog
example.

`sql` fuzz target before these changes, on a clean checkout of `57380d4`
(modulo, outer joins onto derived tables, NTILE and the value window functions
included; UUID and timestamp casts and the changes above not): 1,801 s, seed
20261124, 5,530,072 inputs, no crash, timeout or out-of-memory.

## SQL casts for UUID and timestamp: 23 November 2026

A UUID casts to and from its canonical text (8-4-4-4-12 hexadecimal digits,
written in lower case, read in either case). A timestamp casts to and from the
integer it stores. Text to or from a timestamp stays refused: the core defines
no unit and no text form for timestamps.

`uuids_and_timestamps_convert_only_through_their_exact_forms` (core) checks
round trips for three UUIDs in both cases, eleven malformed texts, timestamps
at both integer extremes, NULL, and eleven refused pairs.
`casts_convert_exactly_round_half_away_or_fail` now also checks UUID casts of
a parameter in both directions, timestamp casts of stored integers, cast
values stored into UUID and TIMESTAMP columns and found again by key and by
range, and a malformed UUID. The earlier assertions that UUID to text and
integer to timestamp are refused were replaced by pairs that still are.

Not done: text to or from a timestamp, date functions, bytes casts; no timing;
no fuzz campaign since this change. Executed on a clean checkout of `57380d4`
plus only this change: `cargo fmt --all -- --check`, strict all-target
workspace Clippy, `cargo test --workspace --locked` (**412 passed, zero
failed, three ignored** opt-in gates) and the `db-sql` catalog example.

## Window value functions and NTILE: 23 November 2026

`FIRST_VALUE`, `LAST_VALUE` and `NTH_VALUE(value, n)` read a row of the frame
(the default frame or a ROWS frame) and are NULL when the frame lacks that row.
`NTILE(buckets)` deals the sorted partition into buckets whose sizes differ by
at most one, larger first, and refuses a frame like the other ranking
functions.

`value_and_ntile_window_functions_match_hand_computed_frames_and_buckets`
checks hand-computed values under the default frame with unique and tied
ordering keys and a NULL value, three ROWS frames including one that runs off
the partition and one cut short at both ends, FIRST_VALUE against NTH_VALUE 1
and LAST_VALUE against MAX over a whole-partition frame, NTILE with uneven
buckets, more buckets than rows, one bucket, and as many buckets as rows
against ROW_NUMBER, both kinds over a grouped query, and twelve refused forms
(zero, column and parameter counts, wrong arity, a frame on NTILE, IGNORE
NULLS, an unknown column). The earlier rejection case for NTILE was replaced by
PERCENT_RANK, which is still refused.

Not done: PERCENT_RANK, CUME_DIST, `FROM LAST`, IGNORE NULLS, RANGE and GROUPS
frames; no timing; no fuzz campaign since this change or since `a1e17aa`.
Executed on a clean checkout of `b3c372f` plus only this change: `cargo fmt
--all -- --check`, strict all-target workspace Clippy, `cargo test --workspace
--locked` (**411 passed, zero failed, three ignored** opt-in gates) and the
`db-sql` catalog example.

## `sql` fuzz campaign: 23 November 2026

On a clean checkout of `e84cdb0` (windows over grouped queries, USING and FULL
OUTER JOIN included; modulo and outer joins onto derived tables not): 1,800 s,
seed 20261123, 4,352,195 inputs, no crash, timeout or out-of-memory. Five seeds
for those features were added to the local corpus; the harness schema
(`records(id, n, text, payload)`) matches them.

## SQL modulo and outer joins onto derived tables: 23 November 2026

`a % b` and `MOD(a, b)` return the exact remainder of truncated division on
INTEGER and DECIMAL operands through a new core scalar: the sign follows the
dividend, a decimal result keeps the larger scale, NULL operands give NULL,
a zero divisor fails, DOUBLE is refused. RIGHT and FULL joins now accept a
derived table or CTE on the right; only UNNEST stays refused there.

`modulo_is_the_exact_remainder_of_truncated_division` (core) checks signs
against the division identity, the minimum integer over -1, mixed integer and
decimal scales, NULL, and five failing pairs. The join test
`full_joins_keep_both_sides_and_using_merges_the_join_column` now also checks a
FULL join onto a derived table and onto a CTE against the table form, a RIGHT
join with USING onto a filtered derived table, `%` and `MOD` in the select list
and WHERE with precedence and NULL, a decimal remainder, three failing `%`
forms, and RIGHT and FULL onto UNNEST as unsupported (the error kind is
asserted, not its reason). The earlier case asserting that FULL onto a derived
table is refused was replaced by those UNNEST cases.

Not done: `%` on DOUBLE; no timing; no fuzz campaign since this change.
Executed on a clean checkout of `e84cdb0` plus only this change: `cargo fmt
--all -- --check`, strict all-target workspace Clippy, `cargo test --workspace
--locked` (**410 passed, zero failed, three ignored** opt-in gates) and the
`db-sql` catalog example.

## SQL USING and FULL OUTER JOIN: 23 November 2026

`FULL [OUTER] JOIN` keeps the unmatched rows of both sides, padded with NULL.
`USING (columns)` binds to the equality on those columns, after resolving and
authorizing one column per name on each side, and adds one merged column per
name: the value from the side whose rows are all kept, else the other side's.
The unqualified name and `*` refer to the merged column; the qualified columns
stay reachable.

`full_joins_keep_both_sides_and_using_merges_the_join_column` checks a FULL
join with duplicate, one-sided and NULL keys against hand-computed rows and
against the LEFT join plus the RIGHT join's unmatched rows, a non-equality
FULL join, USING against the ON form, a two-column USING, the merged and
qualified columns under FULL and RIGHT, a chained USING that matches on a key
present only on the right of the first join, the `*` column list, nine refused
forms (unknown, one-sided, duplicate, qualified or ambiguous USING names,
NATURAL, FULL without a condition, FULL onto a derived table), and that a
denied USING column refuses the join while a readable one does not. The join
unit test comparing the hash path with the nested loop now covers FULL.

Not done: NATURAL; RIGHT or FULL joins onto derived tables or CTEs; USING on
UNNEST; no index probe for FULL; no timing; no fuzz campaign since this
change. Executed on a clean checkout of `90f6824` plus only this change:
`cargo fmt --all -- --check`, strict all-target workspace Clippy, `cargo test
--workspace --locked` (**409 passed, zero failed, three ignored** opt-in gates)
and the `db-sql` catalog example.

## Window functions over grouped queries: 22 November 2026

A query with GROUP BY, HAVING or aggregates may now use window functions in its
select list and ORDER BY. They run over the groups after HAVING and may read
only group keys and aggregates; an aggregate inside a window makes the query
grouped. Windows stay refused in HAVING, inside an aggregate and inside another
window.

`windows_over_grouped_queries_run_on_the_groups_after_having` checks
hand-computed ranks and totals over three groups, equality with the same query
written as a derived table plus an outer window, HAVING removing a group before
the windows number the rest, an expression group key as partition key with a
NULL sum ordered last, LAG over aggregates, a single group with and without
matching rows, a window in ORDER BY, and three windows that read an ungrouped
column, which fail validation. Two rejection cases in the earlier window test
that this change makes valid were replaced with cases that are still refused.

Not done: a correlated subquery inside a window of a grouped query; no timing;
no fuzz campaign since this change. Executed on a clean checkout of `a08cbb3`
plus only this change: `cargo fmt --all -- --check`, strict all-target
workspace Clippy, `cargo test --workspace --locked` (**408 passed, zero failed,
three ignored** opt-in gates) and the `db-sql` catalog example.

`sql` fuzz target before this change, on a clean checkout of `a08cbb3` (LAG,
LEAD, ROWS frames, recursive CTEs and CAST included; windows over grouped
queries not): 1,801 s, seed 20261122, 5,683,517 inputs, no crash, timeout or
out-of-memory. Five seeds for those features were added to the local corpus;
whether the harness schema accepts them was not checked.

## SQL CAST: 23 November 2026

`CAST(value AS type)` and `value::type` convert between INTEGER, TEXT, BOOLEAN,
DOUBLE and DECIMAL(p, s) through a new core scalar; the JSON cast is unchanged.

Core tests (`cast::tests`) check decimal text against the strict parser both
ways including the largest coefficients, rounding half away from zero with
no wrap at the extremes, and every supported source and target pair with its
failures (malformed text, out-of-range integers and doubles, decimal precision,
undefined pairs, unsupported targets). `casts_convert_exactly_round_half_away_or_fail`
checks 26 conversions through SQL from stored columns, literals and a parameter,
casts in WHERE and ORDER BY, values stored through a cast having the column's
exact type, eleven failing conversions, eight rejected forms (timestamp, UUID
and bytes targets, bare DECIMAL, VARCHAR(n), TRY_CAST, SAFE_CAST, FORMAT) and
the volatile label on a cast value.

Not done: TRY_CAST; timestamp, UUID, bytes and array casts; no timing; no fuzz
campaign since this change. Executed on a clean checkout of `dc597aa` plus only
this change and the recursive-CTE budget fix below: `cargo fmt --all --
--check`, strict all-target workspace Clippy, `cargo test --workspace --locked`
(**407 passed, zero failed, three ignored** opt-in gates) and the `db-sql`
catalog example.

A review of the recursive-CTE commit found that kept rows were counted against
the byte budget only after the recursion ended; during it only the row count
and each round's working table were bounded. Kept rows are now charged as they
are kept, on top of what enclosing scopes hold, and each round runs with the
kept rows and its working copy both held. The recursion test gained a case
with 4 KiB rows under a 256 KiB budget, which must fail with `ResourceLimit`
while the same query for 20 rows succeeds under default limits. The test cannot
show how early the failure occurs; that follows from the code.

## SQL WITH RECURSIVE and CTE column lists: 22 November 2026

A CTE under `WITH RECURSIVE` written as `anchor UNION [ALL] step` is iterated to
a fixpoint when its step reads the CTE; CTEs may declare a column list.

`recursive_ctes_iterate_to_a_fixpoint_within_limits_and_authorization` checks
hand-computed results for a counter, a running total, a hierarchy walked down
with depth and up to the root, the result used under a join with grouping, a
cyclic graph under `UNION`, a non-recursive CTE and a dependent CTE under
`RECURSIVE`, column lists, an empty anchor, and a recursive query feeding an
INSERT. It checks that `UNION ALL` over a cycle and an unbounded counter fail
with `ResourceLimit` at a row limit of 200, eight rejected forms (self-reading
anchor, recursion without RECURSIVE, arity mismatches, duplicate column names,
INTERSECT, LIMIT in the body, EXPLAIN), that a caller under a row condition
recurses only through rows it may read, that a denied field is refused at
depth, and that rows reached through a memory-only table are labelled volatile.
Two earlier rejection cases became valid (a non-recursive CTE under RECURSIVE, a
column list) and were replaced by cases that are still rejected.

Not done: SEARCH and CYCLE clauses; no enforcement of the step restrictions some
databases apply; `UNION` de-duplication is pairwise; no timing; no fuzz campaign
since this change. Executed on a clean checkout of `c1e8f50` plus only this
change: `cargo fmt --all -- --check`, strict all-target workspace Clippy, `cargo
test --workspace --locked` (**403 passed, zero failed, three ignored** opt-in
gates) and the `db-sql` catalog example.

## SQL LAG, LEAD and ROWS frames: 22 November 2026

`LAG` and `LEAD` (value, optional literal row offset, optional default) and
`ROWS` frames on windowed aggregates were added to the window executor.

`lag_lead_and_rows_frames_match_hand_computed_values` checks hand-computed
columns over two partitions with a NULL value: LAG and LEAD with offsets 0 to 3,
a default used only where no row exists (a row holding NULL stays NULL), a
default evaluated on the current row, and thirteen frames including the
`ROWS n PRECEDING` shorthand, both unbounded sides, frames clamped at partition
edges and frames lying wholly outside the partition (NULL sum, zero count). It
checks that tied rows share the default frame but not a ROWS frame, that both
agree under a unique ordering key, nineteen rejected forms (RANGE, GROUPS,
impossible or inverted bounds, parameter, fractional, negative and oversized
row counts, a frame on a ranking or navigation function, wrong arity, IGNORE
NULLS, an aggregate inside LEAD) and the volatile label on a LAG value. Three
earlier rejection cases became valid (`LAG`, two ROWS frames) and were replaced
by cases that are still rejected (`NTILE`, RANGE frames).

Not done: RANGE and GROUPS frames, EXCLUDE, NTILE and the value functions, named
windows; no timing; a framed aggregate is recomputed for every row.
Executed on a clean checkout of `bbb49ed` plus only this change: `cargo fmt --all
-- --check`, strict all-target workspace Clippy, `cargo test --workspace
--locked` (**402 passed, zero failed, three ignored** opt-in gates) and the
`db-sql` catalog example.

## SQL window functions: 22 November 2026

ROW_NUMBER, RANK, DENSE_RANK and COUNT, SUM, AVG, MIN, MAX accept
`OVER (PARTITION BY ... ORDER BY ...)` with the default frame, in the select list
and ORDER BY of a query without grouping. Each is computed after WHERE, in
memory, and stored on the row before projection.

`window_functions_match_hand_computed_partitions_ranks_and_running_totals`
checks hand-computed answers for the three ranking functions over ties, running
totals that include peers, COUNT(*) against COUNT(column) with a NULL, whole
partition and whole-result frames, a NULL partition key, an all-NULL sum, use in
an expression and in ORDER BY with LIMIT, row order kept without ORDER BY, NULLS
LAST, agreement with the equivalent correlated subquery, and filtering by rank
through a derived table. It checks eighteen rejected forms (wrong clauses, DML,
grouping, nesting, frames, named windows, DISTINCT, FILTER, LAG, wrong arity,
unknown column), denial of a field used as argument, partition or ordering key,
and the volatile label on a window value over a memory-only table. One earlier
rejection case (`SUM(price) OVER ()`) became valid and was replaced by an
explicit-frame case, which is still rejected.

Not done: explicit frames, LAG/LEAD and other navigation functions, named
windows, windows over grouped queries; no timing; partitions are found by
pairwise comparison and running aggregates are recomputed per peer group. A
`sql` fuzz campaign afterwards, built from a clean checkout of `bbb49ed` with
three window-function seeds added (seed 20261124), ran 4,359,983 inputs in
1,801 s with no crash, hang or memory-limit stop; peak RSS 1,547 MB. It predates
LAG, LEAD, ROWS frames, recursive CTEs and CAST. Executed on a clean checkout of `66990a8`
plus only this change: `cargo fmt --all -- --check`, strict all-target
workspace Clippy, `cargo test --workspace --locked` (**401 passed, zero failed,
three ignored** opt-in gates) and the `db-sql` catalog example.

## Studio histogram and summary controls: 22 November 2026

The Studio search screen gained a Summarize column list, a Histogram column and
bucket-width control, and rendering of both; choosing a histogram bucket applies
its half-open range as a filter. No engine change. `bun run check`, `bun test`
(140 passed) and Prettier on the changed files passed. Checked in a browser on a
throwaway profile with five rows: summary of `id` (5 values, 1 to 5, sum 15),
histogram of `id` by 2 (1, 2 and 2 rows), choosing `2 to 4` left ids 2 and 3
with the summary recomputed, light and dark themes, no console errors. Not
checked: a timestamp column, large bucket counts, narrow viewports.

## Search term suggestions: 22 November 2026

`search_suggest` returns the indexed terms that complete a typed word, with the
number of authorized rows holding each; the protocol carries it as
`SearchSuggest`, the client as `suggest`, and Studio offers the results as
completions of the last word typed in the search box.

`suggestions_count_authorized_rows_and_agree_with_the_scan` requires the
dictionary answer, the scan answer and a hand count over the stored text to be
identical for ten prefixes over each field and both fields, including the
transaction's own insert and delete, the stop word and upper-case input. It
checks that a caller under a row condition is not offered a term held only by a
hidden row, the refusals (denied index field, no grant with a known and an
unknown index, unknown index and field, empty and two-word prefixes, limits 0
and 101), and that a folding, stemming analyzer completes an unaccented prefix
with terms in indexed form. The server test checks the operation and its denial
across the protocol. Studio: `bun run check`, `bun test` (138 passed), Prettier
on the changed files, and a browser check on a throwaway profile (completions
for `wool OR co` and field-scoped `title:cot`, focus kept, no busy state, search
still runs).

Not done: no timing; suggestions are indexed terms, not corrected spellings or
phrases; Studio sends one request per keystroke with no debounce. Executed on a clean
checkout of `473211d` plus only this change: `cargo fmt --all -- --check`, strict
all-target workspace Clippy, `cargo test --workspace --locked` (**400 passed,
zero failed, three ignored** opt-in gates) and the `db-sql` catalog example.

The `search` fuzz target was then extended to send an id range filter through
the ordered index, a histogram, statistics and a suggest call for every input,
asserting that histogram buckets and statistics counts equal the total, that
every hit satisfies the filter and that suggestion counts stay within the
corpus. Built from a clean checkout of `fa62e2c` and run with seed 20261123:
7,083,765 inputs in 1,801 s, no crash, hang, failed assertion or memory-limit
stop; peak RSS 750 MB. The corpus is six short rows, so this exercises parsing
and bookkeeping, not large-data behaviour.

## Search filter narrowing, histograms and statistics: 22 November 2026

Structured search filters on a column with a ready single-column ordered index
now narrow the posting candidates before records are read. Requests gained a
fixed-width `Histogram` facet over integer and timestamp columns and per-column
statistics (count, minimum, maximum, exact sum), carried by the protocol.

`filter_index_sets_are_exactly_the_rows_the_filters_accept` compares the index
set of sixteen filter combinations (equality, IN, open, closed, exclusive, empty
and inverted ranges over text, integer, timestamp and decimal columns, with an
uncommitted insert and delete) with the rows the filter itself accepts, and
requires no narrowing for ten cases without an index or with a value not
exactly of the column's type. `narrowed_requests_answer_like_unnarrowed_ones`
runs four queries and eight filters against the indexed columns and against
unindexed twin columns, for an unrestricted caller and one under a row
condition, and requires identical keys, score bits, totals, facets, statistics,
labels and errors. `histograms_and_stats_summarize_exactly_the_filtered_matches`
checks buckets and statistics against hand counts over the unfiltered match set,
including negative values, NULLs, a filter, no match, a row-condition caller, a
denied field, rejected shapes, more than 1,000 buckets and an overflowing sum.
The server test checks statistics across the protocol.

Not done: no timing or work-count measurement of the narrowing; no Studio
controls for histograms or statistics; calendar intervals, averages and
percentiles are not provided. Executed on a clean checkout of `862a479` plus
only this change: `cargo fmt --all -- --check`, strict all-target workspace
Clippy, `cargo test --workspace --locked` (**399 passed, zero failed, three
ignored** opt-in gates) and the `db-sql` catalog example. That run is also the
first clean-checkout gate for the three SQL commits before it, which had been
run only beside another contributor's uncommitted changes.

## SQL ALTER TABLE and index-probe joins: 21 November 2026

`ALTER TABLE` (add, drop and rename column, rename table, set and drop NOT NULL)
maps onto the core migration path (commit `6f4dea7`); column type changes are
rejected. An INNER or LEFT join on one column equality now reads the inner table
through its single-column primary key or ordered index, one lookup per distinct
outer key, when there are 1 to 256 such keys of exactly the inner column's type.

`index_probe_joins_match_scan_joins_and_skip_the_inner_scan` compares each probed
join with the same join against an unindexed copy of the table: NULL, duplicate
and missing outer keys, LEFT padding, a three-table join, decimal keys of another
scale and 300 distinct keys (both fall back to the scan), RIGHT joins and extra ON
conjuncts (never probed), incomparable types (same error on both), and the
transaction's own uncommitted insert and delete. With the row limit set below the
inner table's size the scan join is refused and the probe join answers, which
shows the inner table is not scanned.

Executed on a working tree that also held another contributor's uncommitted
`db-core` and `db-sim` changes: rustfmt check on the changed SQL files, strict
all-target workspace Clippy, `cargo test --workspace --locked` (**399 passed,
zero failed, three ignored** opt-in gates) and the `db-sql` catalog example. The
committed tree alone was not re-run. No timing was measured; the 256-key cut-over
is a fixed number, not a cost estimate.

## Correlated subqueries: 22 November 2026

`EXISTS`, `IN` and scalar subqueries may reference the directly enclosing
query's row in SELECT, UPDATE and DELETE. Each is bound once and executed once
per enclosing row, with that row's readable values appended to the parameters.

`correlated_subqueries_run_per_outer_row_under_scoping_and_authorization`
checks hand-computed answers for EXISTS and NOT EXISTS, scalar counts and
maxima in the select list, WHERE and ORDER BY, IN and NOT IN with a NULL in the
inner result, inner-name shadowing, unqualified outer names, use over a join,
beside an uncorrelated subquery and under an aggregate, and an empty outer
table. It checks the failures: several rows for a scalar, unknown names with no
outer row, wrong IN arity, a reference two levels up, use outside WHERE in a
grouped query and inside JOIN ... ON. It checks that a denied outer field is
refused by name, that a memory-only inner table labels the answer volatile, and
that UPDATE and DELETE answer every subquery before the first row changes (a
self-referencing DELETE removes both of two rows that each see the other).

One defect in existing behaviour was found and closed while doing this: a
parameter number above the supplied count could address values execution
appends after the caller's parameters (subquery results, and now the outer
row). Such numbers are now rejected before execution, and the outer row never
carries a denied field's value. Two earlier test cases asserted that correlated
subqueries are rejected; they were replaced, not relaxed.

Not done: no join rewrite, no reuse across equal outer values, no timing.
A `sql` fuzz campaign afterwards (seed 20261122, three correlated-subquery
seeds added to the corpus) ran 4,367,823 inputs in 1,801 s with no crash, hang
or memory-limit stop; peak RSS 1,582 MB of a 2,048 MB limit. Its binary was
built from the working tree at `862a479`, which also held another
contributor's uncommitted `db-core` changes. Executed on a working tree that also held
another contributor's uncommitted changes: rustfmt check on the changed SQL
files, strict all-target workspace Clippy, `cargo test --workspace --locked`
(**406 passed, zero failed, three ignored** opt-in gates) and the `db-sql`
catalog example. The committed tree alone was not re-run.

## Full-text search: postings, facets, analyzers, highlighting: 21 November 2026

"Full-text search" now means the capability set below, not the earlier term match.
The work was developed on branch `search` (four commits ending at `e061a78`) and
fast-forwarded into `main` afterwards. That commit was checked out alone into a clean worktree and passed
`cargo fmt --all -- --check`, strict all-target workspace Clippy,
`cargo test --workspace --locked` (**393 passed, zero failed, three ignored**
opt-in gates) and the `db-sql` catalog example. Studio passed `bun run check`
and `bun test` (136 passed).

- **Postings and page selection.** A caller who sees every row unmodified is
  answered from stored postings with maintained document-count and field-length
  statistics; only the requested page is ordered. The exhaustive scan remains
  the reference and the path for row-policy callers, masked JSON paths, hidden
  key columns and unnarrowed negations. A differential test requires identical
  keys, bit-identical scores and equal labels across 22 queries and four limits,
  repeated after own writes, on a pinned snapshot, after rebuild, and after
  checkpoint plus reopen. Statistics always equal a full recount.
- **One search per SQL statement.** `SEARCH_MATCH`/`SEARCH_SCORE` cost a fixed
  amount per row after the first evaluation and follow a write inside the
  statement.
- **Structured request.** Filters, term and range facets, ordering, offset and
  continuation paging and totals match hand counts over the reference match set.
  Row-policy callers get totals and buckets for visible rows only; a denied
  column cannot be filtered, counted or sorted. One mutual-TLS test covers the
  wire operation for an admin and an ungranted reader.
- **Analyzers and query language.** Published Snowball vectors for four
  languages, accent folding, fuzzy matching against a full-table edit distance,
  wildcard matching against a definition table, precedence and grouping, boosts
  as exact multiples, synonyms, bounded nesting, and decoding of an index
  definition written before analyzers existed. Postings and reference paths
  agree for every new term kind.
- **Highlighting.** Scalar-offset ranges select exactly the matching words,
  including stemmed, folded, prefix, wildcard and fuzzy matches.
- **Studio.** Exercised against a throwaway profile in a browser: a query with
  stemming, folding and a fuzzy term marked the expected words; enabling a facet
  and clicking a bucket narrowed five hits to two with a removable chip; light
  and dark themes were legible.

Two defects were found and fixed before this entry. An automated review of the
structured-request commit showed index and field names were validated before
read authority, letting an unauthorized caller probe them; both search entry
points now check read authority first. A new test showed an unknown analyzer
name was accepted when an index had no stop words.

The new `search` fuzz target (query language plus four analyzers, with
highlighting) ran 8,864,057 inputs in 1,801 seconds with exit status 0, no
artifact and a 750 MB peak RSS. Its log is in
[search evidence](evidence/search-2026-11-21/).

Not executed or not provided: no latency or memory measurement of any search
path; the `sql`, `json` and `wire` fuzz targets were not rerun on this branch;
the one fuzz pass is 30 minutes on one host; Studio has no component render
tests and only one table was exercised by hand; facets, filters and highlights
are applied after the full scored match set is built, so broad queries still do
work proportional to all matches; phrase slop, per-field analyzers, index-time
synonyms, nested or date-histogram aggregations and Elasticsearch request
compatibility do not exist. `rust-stemmers` and `unicode-normalization` were
added and the lockfile remains unaudited. Linux, 10 GiB restore, security audit
and physical-durability gates were not rerun.

## Storage settings UI repair: 20 November 2026

Storage now has a separate administrator workspace with Connections, File fields,
and Cleanup tabs. The connection editor uses Studio inputs and selects, bounded
form widths, immutable location fields, explicit removal confirmation, and
specific success/error feedback. Namespace/database changes reset the editor.

Executed checks passed: Rust formatting, workspace Clippy with warnings denied,
workspace tests, Studio typecheck/build, and all 128 Studio tests. An isolated
Playwright browser verified the real Studio layout at 1440×1000 and 390×844.
Mocked provider responses exercised creation, duplicate-name rejection, a single
error banner, binding/unbinding, backup-confirmed cleanup, removal/cancellation,
and keyboard tab navigation. The narrow layout had equal client/scroll widths;
no horizontal overflow was observed. Provider mutations were intercepted, so
these UI checks did not create connections or delete real objects.

The temporary preview was separate from the user's running Studio host. Studio
bundles assets when its web host starts; restart that web host to load the new UI.

## Fuzz finding, expression-depth fix and further SQL: 20 November 2026 (night)

Executed and passed on the macOS development host after the changes below:
`cargo fmt --all -- --check`, strict all-target workspace Clippy,
`cargo test --workspace --locked` (**372 passed, zero failed, three ignored**
opt-in gates) and the `db-sql` catalog example.

A second 1,800-second `sql` campaign, with the harness extended to pass `WITH`
queries through, **found a defect**: AddressSanitizer reported a stack overflow
in `Binder::bind` after 4,804,796 runs. A left-deep infix chain of about 1,300
terms (`1 - 1 - 1 ...`) is built iteratively by the parser, outside its
recursion limit, and the binder recursed through it. The defect predates this
day's SQL additions and was reachable by any caller allowed to submit SQL. It
aborted the process; no data-integrity effect was observed or tested.

The fix refuses expressions nested deeper than 64 in the binder and bounds the
token stream before parsing to 512 tokens per run between commas, parentheses
and clause keywords, because cloning and dropping a deep tree recurse as well.
The crashing input is kept as `fuzz/regressions/sql-deep-operator-chain.sql`
and replays cleanly. An ordinary test runs chains of 100 to 200,000 terms
through SELECT, UPDATE, DELETE and subquery shapes on a 2 MiB stack.

A third 1,800-second `sql` campaign against the fixed source, which also
included subquery expressions, completed 5,735,837 runs with exit status 0, no
artifact and a 1,068 MB peak RSS. Compact logs for both campaigns are in
[fuzz evidence](evidence/fuzz-2026-11-20/).

Also added and covered by the run above:

- Statement-wide accounting of materialized CTE, derived-table and set-operand
  relations against `transaction_bytes`, with shared rather than copied CTE
  results. An automated review of the first version flagged that several such
  relations could be held at once without a shared limit.
- Uncorrelated `IN`, `EXISTS` and scalar subquery expressions in SELECT, UPDATE
  and DELETE. Tests cover three-valued `NOT IN`, empty results, denial of a
  denied field or ungranted table inside a subquery, and volatile provenance
  for populated and empty subqueries, including refused durable writes.
- `DROP TABLE name [CASCADE]` through the schema-migration path, and table-level
  `GRANT`/`REVOKE` that keep existing row conditions and field denials.

Not executed: the `sql` target generates SELECT and WITH statements only, so
DML, DDL and GRANT/REVOKE are not fuzzed; `json` and `wire` were not rerun;
the procedural-routine parser was not examined for the same recursion; the
depth bounds were chosen from debug-build behaviour on this host, not measured
against other stack sizes. Four 30-minute campaigns remain a first pass, and
one of them failing shows the earlier clean pass proved little. Linux, 10 GiB
restore, security audit and physical-durability gates were not rerun.

## SQL surface and index access selection: 20 November 2026 (late)

Executed and passed on the macOS development host after the changes below:
`cargo fmt --all -- --check`, strict all-target workspace Clippy,
`cargo test --workspace --locked` (**366 passed, zero failed, three ignored**
opt-in gates) and the `db-sql` catalog example. Studio `bun run check` and
`bun test` (128 passed) were rerun after its separate token/dark-theme change;
neither theme was inspected in a browser.

- Non-recursive CTEs, uncorrelated derived tables and `UNION [ALL]`,
  `INTERSECT`, `EXCEPT` are materialized once under the existing budgets. Tests
  compare hand-computed results, including NULL handling and chained operands,
  and show that a denied field, an ungranted table and volatile provenance are
  not weakened by wrapping a query in any of these constructs.
- `INSERT ... ON CONFLICT (primary key) DO NOTHING | DO UPDATE SET` decides the
  conflict through an authorized, tracked read and updates through the ordinary
  patch path.
- Single-table SELECT selects an exact ordered-index or composite primary-key
  lookup for error-free conjunctions. A differential test runs 19 predicates
  against an indexed table and an identical unindexed reference, asserts the
  EXPLAIN operator for each, and covers NULL keys, missing keys, contradictory
  equalities, fallible conjuncts that must keep the scan and its error, row
  policies, field denial and own uncommitted writes.

Not executed: these statements were not fuzzed (the `sql` campaign binary
predates them), no latency was measured for index selection, and Linux,
10 GiB restore, security audit and physical-durability gates were not rerun.

## Gate follow-up and first fuzz campaigns: 20 November 2026 (evening)

Executed and passed on the macOS development host, Rust 1.93 toolchain:

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets --locked -- -D warnings`
- `cargo test --workspace --locked`: **362 passed, zero failed, three ignored**
  (Linux 10 GiB restore, hosted HTTP and container-image gates stay opt-in)
- `cargo run -p db-sql --example catalog --locked`

New invariant tests in that run:

- `db-server/tests/lost_response.rs`: 25 autocommit batches reach the server
  over mutual TLS while the client never reads the reply. Each outcome is
  reconciled by receipt lookup, a replay under the same request ID returns the
  identical receipt and leaves one row, and all receipts survive a restart.
- `db-sim` `automatic_checkpoint_fault_keeps_every_acknowledged_commit`: a
  manifest fault before or after installation at the 64-commit automatic
  checkpoint stops the writer; every acknowledged commit and receipt recovers.
- `db-sim` `crash_while_publishing_index_build_recovers_absent_or_complete_never_partial`:
  four append/sync faults while committing ordered, JSON and search index
  builds recover to no index or complete index answers. Builds are blocking and
  run inside one transaction, so there is no online mid-scan state to interrupt.
- `db-sql`: `DROP INDEX name ON table`, `DROP FUNCTION|PROCEDURE`, `DROP TRIGGER`
  and column-only `RETURNING`, including denial of a denied field and of
  write-only principals.

Coverage-guided fuzzing ran for the first time, with cargo-fuzz 0.13.2,
`rustc 1.102.0-nightly (65ce8611f 2026-11-18)` (toolchain `nightly-2026-11-19`),
AddressSanitizer, and the flags in `fuzz/README.md` (`-max_total_time=1800
-max_len=16384 -timeout=5 -rss_limit_mb=2048 -seed=20261120`):

| Target | Runs | Seconds | Exit | Artifacts | Peak RSS |
| --- | --- | --- | --- | --- | --- |
| `json` | 7,704,066 | 1,801 | 0 | none | 946 MB |
| `wire` | 20,805,176 | 1,801 | 0 | none | 195 MB |
| `sql` | 4,927,081 | 1,801 | 0 | none | 677 MB |

The first `sql` attempt aborted on its first input. That was a harness defect,
not a product finding: the fixture committed a durable table on a storeless
`Database::memory()` and received `StorageUnavailable`, so the prepared target
could never have run. The fixture now opens a disk-backed temporary database;
the table above is the rerun. The `sql` binary was built before the DROP and
RETURNING changes landed and only generates SELECT statements, so those
statements are not fuzzed. Final statistics, the harness failure, and input
hashes are in [fuzz evidence](evidence/fuzz-2026-11-20/).

Three 30-minute single-host campaigns are a first pass, not a sustained
campaign, and prove no semantic completeness. Dedicated security checks remain
paused: the checked-out `Cargo.lock` is unaudited (see `security-audit.md`).
Linux validation, the 10 GiB restore and physical durability were not rerun.
Studio checks were not rerun in this pass.

## Transactional object-storage fields: 20 November 2026

Executed and passed on this checkout:

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace` (localhost socket permission enabled)
- Studio `bun run check`, `bun test` (128 passed), and `bun run build`

Fifteen core file invariants cover deferred publication, inline preservation,
rollback/savepoints, partial upload failure, receipt replay, reopen, trigger
writes, post-upload authorization/configuration changes, unknown outcomes,
volatile export, field denial, forged/retargeted handles, and snapshot-safe
cleanup. Two controlled HTTP endpoint tests verify the official S3 SDK's signed
conditional PUTs, listing/deletion, expiring URLs, and lost-response behavior.
SQL tests exercise the shared file model and reject file ordering even for empty
tenants. Bridge tests exercise maximum 2 MiB file input/output without relaxing
the separate 1 MiB JSON-document limit or duplicating file bytes in display cells.

The normal workspace run still skips its explicit Docker-image, hosted HTTP,
and Linux 10 GiB qualification gates. No live AWS, MinIO, or other provider was
certified. Studio's whole-tree `bun run format:check` reports formatting warnings
in untouched `AccessPanel.tsx` and `ModelPanels.tsx`; functional checks passed.
Cross-system atomicity, automatic orphan deletion, bucket backup, streaming,
native Azure/Firebase adapters, and a public plugin SDK are not claimed. See
[object-storage operations and retention](object-storage.md).

Historical entries and artifacts retain the `db-kernel` crate name and original
test names used when those checks ran. The current crate is `db-core`; see the
[database core architecture](architecture.md) for the naming change.

## Protocol AtomicBatch continuation: 20 November 2026

Real Rust SDK/server tests now cover mixed native/SQL/routine/JSON/CAS/delete
batches, atomic old/current snapshot visibility, receipt replay and mismatch,
server restart, late-failure rollback, explicit transaction/savepoint recovery,
operation-count bounds, and unsupported nested/control operations. The original
mTLS test bodies were preserved byte-for-byte when their fixture was extracted.
The existing transport is used normally; no dedicated authentication checks or
fuzzing campaign were added.

Three protocol history tests check 100 seeded schedules each over two real
clients with overlapping explicit server transactions. Native, SQL, and
JSON-plus-routine paths each produce 100 commits and 100 conflicts. Recorded
reads, own writes, outcomes, companion effects, and final state pass the strict
independent serial oracle. This adds 300 histories, bringing the total to 1,700
across 17 paths. A separate test passes 100 barrier-synchronized duplicate
autocommit request pairs; it is not counted as an oracle history or proof of
internal autocommit snapshot overlap.

The SDK previously classified a successful no-write batch response as a protocol
error. `Client::atomic_batch` now returns `Result<Option<CommitReceipt>>`: `Some`
for committed mutations and `None` for no writes/no receipt. False CAS is a
successful conditional no-op and does not abort other batch operations. Ingestion
still requires a receipt for each nonempty insert chunk. This is a preview SDK
source-API change; wire framing/version is unchanged. No-write requests have no
replay receipt and may be evaluated again later.

A deterministic dispatcher test reproduced a second issue: a peer could commit
after the initial receipt lookup, then duplicate execution could return a
constraint error or a no-write result instead of the committed receipt. Rechecking
the receipt after non-receipt execution results fixes that ordering and preserves
digest mismatch errors. The pre-fix ordering tests recorded two failures; all
three final tests pass, including real duplicate insert/delete operations.

Five ingestion cases check completed-chunk progress, failed-chunk atomicity,
reconnect/replay/resume, cancellation between chunks, offset overflow, exact
8 MiB row admission, oversized rejection, and buffer-driven splitting. Lost
post-commit response injection and wider batch/routine variants remain open.

Preserved inputs, pre/post-fix logs, final command results, and pinned source
hashes are in [protocol evidence](evidence/protocol-atomic-batch-2026-11-20/summary.json).
The final fixed-source run passed **204 tests**, zero failures, and one ignored
full-size restore fixture. Rust 1.93.1 formatting, strict all-target workspace
Clippy, and the release workspace build passed. Source hashes were unchanged
through the completed run.
Validation uses a fixed source copy because other CLI work is concurrent in this
checkout. Its Studio bridge parsing correction and two equivalent Clippy fixes
are included. Fuzzing and security-focused checks remain paused at user request.
Native Linux/SSD and full 10 GiB qualification are still unexecuted release gates.

## Local development continuation: 20 November 2026

Exact decimal comparisons now reuse the kernel's digit/exponent comparator
instead of multiplying coefficients to a common scale. Native coefficient
extremes, mixed scales, zero, signs, equivalent representations, and ordinary
checked-integer reference cases pass. The previous SQL numeric-sort reproduction
now returns correctly ordered rows. Incompatible sort types still return a
statement error without changing records.

Seven new simulator tests add 700 checked histories: 100 each for JSON patch,
routine calls, AFTER-row triggers, grouped statements, and graph edge insert,
update, and delete. Each path forces overlapping snapshots, records actual
reads/own writes/scans/outcomes, and checks the final state with the independent
strict serial oracle. Together with the earlier native/SQL histories, the
total is 1,400. Statement groups are not protocol AtomicBatch coverage; broader
routine, trigger, endpoint-race, and graph traversal variants remain open.

Four JSON Schema tests cover 53 value vectors (30 accepted, 23 rejected), eight
invalid definitions, four explicitly unsupported definitions, version pinning,
and native/SQL mutation rollback. Four outbox tests cover atomic publication,
old/current snapshots, rollback, ordinary key-ordered pagination, normalized-write
receipt replay/mismatch, expiry, and reopen. Replaying normalized writes is not
proof that an INSERT command can be blindly resent; clients reconcile outcomes
first. Application IDs are not commit-order cursors. See the polling runbook
in [operations](operations.md).

Three index lifecycle tests compare ordered/JSON/text answers with canonical
scans and independent BM25 at retained snapshots, through create/drop/recreate,
blocking rebuild, failed UNIQUE/JSON builds, cancellation before rebuild,
checkpoint, and reopen. Mid-build cancellation and asynchronous phases are not
exercised by these blocking APIs.

The full-kernel recovery fixture adds seven deterministic boundary cases and
1,000 seeded fault-selection/reopen cycles with per-seed payloads. These contain
139 no-fault controls, 588 append-failure cases, and 273 explicit post-commit
checkpoint-failure cases. Canonical rows, ordered/JSON/text indexes, adjacency,
receipts, and a subsequent durable append are checked after recovery. These
supplement the earlier opaque-store matrix. They do not inject a crash during
the automatic checkpoint threshold or establish physical power-loss behavior.

Final command logs, source hashes, and measured results are retained in
[local development evidence](evidence/local-development-2026-11-20/summary.json).
The complete workspace run passed 171 tests, zero failures, and one ignored
full-size fixture. A staged-source admin follow-up passed 19 tests, including
three tooling tests added during concurrent CLI work; 174 current tests are
covered across those runs. The staged snapshot passed Rust 1.93.1 formatting and
strict all-target workspace Clippy. Its core source hashes exactly match the
full workspace run. Release build and all 1,500 benchmark operations passed.
The refreshed host bundle is described in [Linux validation](linux-validation.md).
Fuzzing and security-focused checks remain paused at the user's request. The
current CLI dependency graph differs from the earlier audit's recorded lock;
that historical result is not a new audit of this checkout. G1 remains open.

## JSON and SQL correctness follow-up: 20 November 2026

Local JSON Schema references now validate their actual target definitions.
Scalar targets and unsupported keywords in referenced schemas are rejected.
Shared 100,000-step definition/instance budgets bound repeated reference
expansion. Native schema admission enforces the same 1 MiB byte bound as its
recovery decoder, so oversized schemas cannot commit and become unreadable.

JSON object decoding preserves literal `$serde_json::private::Number` keys
without changing objects into numbers. The fix covers SQL literals, typed
values, wire parameters/table schemas, registered schema versions, WAL replay,
and isolated backup recovery. The existing serde_json `raw_value` feature was
enabled; runtime dependency versions and Cargo.lock did not change.

SQL ORDER BY now uses a stable fallible index merge. Comparison errors return
through statement rollback instead of an infallible sorting callback panicking.
The existing exact-decimal comparison overflow still returns Validation; this
change does not extend numeric comparison range. Sort scratch memory and work
are charged to the existing query budgets.

Exact JSON reproductions are retained in
[evidence/json-validation-2026-11-20](evidence/json-validation-2026-11-20/).
The SQL reproduction, final command logs, source hashes, and result summary
are retained in [correctness evidence](evidence/correctness-2026-11-20/summary.json).
On macOS ARM64 with Rust/Cargo 1.93.1, final formatting, strict all-target
workspace Clippy, and the release workspace build passed. The final complete
workspace suite passed **135 tests**, zero failed, one ignored (the opt-in
Linux 10 GiB fixture). This includes the 1,000-cycle storage matrix, 700 seeded
histories, ordinary TLS integration tests, and the small restore companion.

Ordinary regression cases cover reference targets/expansion, schema byte limits,
reserved-key SQL/wire/typed round trips, WAL plus copied-backup recovery, and
numeric sort failure without record changes.

Three opt-in coverage-guided targets were prepared and built with an isolated
nightly compiler. No sustained campaign executed. The user subsequently
requested that fuzzing and security-focused checks be skipped so ordinary
development could proceed. Those gates remain open; this run makes no new
dependency-audit or independent-review claim. The earlier Linux results and
handoff archive identify older source hashes and must not be carried forward
to this updated runtime without fresh Linux checks.

## Linux follow-up: 20 November 2026

The unchanged source manifest passed `scripts/linux-validate.sh` on ARM64 Linux
and emulated x86_64 Linux using Rust 1.93.1: formatting, strict all-target Clippy,
126 tests, release workspace build, the executable catalog workflow, and source
hash comparison. Each suite ignored only the opt-in full-size restore fixture.
The tests include 700 seeded histories and 1,000 crash/reopen cycles.

Each architecture also passed the strengthened release restore companion with
256 MiB of independently hashed row-specific payloads. All 256 records and bytes
matched, four volatile canaries were excluded, and the unopened archive stayed
unchanged while an isolated copy was recovered. Both produced the same logical
digest. These executions cover checkpoint allocation, directory persistence,
and bounded verification-lease regressions added during this work.

The full 10 GiB reference preflight rejected the local environment before
loading payloads. A nominal 64 GiB Linux x86_64 host remains necessary; available
Docker capacity was 3 GiB per container in an 8 GiB ARM64 VM. Emulation and host
filesystem binds do not establish native SSD behavior. See
[Linux validation](linux-validation.md) for archived logs, exact contexts,
resource measurements, blockers, and the qualifying-host command. G1 remains
open; neither small restores nor successful software checks pass the full-size
or native-storage qualification gates.

## Historical: earlier workspace verification

Superseded by the dated sections above; test counts and the dependency lock
here describe the tree at that time, not the current checkout.

The full locked workspace suite passed with 111 tests, zero failures, and one
intentionally ignored Linux 10 GiB fixture. This includes the 1,000-cycle opaque
storage crash matrix and real mutual-TLS tests. After final statement-end
authorization and native schema validation fixes, the workspace suite excluding
that unchanged storage matrix passed with 112 tests and zero failures. Together
these runs cover 113 current tests; the large Linux fixture remains unexecuted.

Final `cargo fmt --all -- --check`, strict workspace/all-target Clippy, and
`cargo build --workspace --release --locked --offline` passed on the macOS
development host. The executable catalog example passed publication, unified
SQL/JSON/search/graph querying, a populated volatile session, and isolated
backup restoration. These local release binaries are development artifacts,
not signed Linux release packages.

The final benchmark rerun used 16 products, seed 19, ten measured operations per
profile/repeat, two warmup operations, and three repeats of all five profiles.
All 150 attempts succeeded. Raw CSV, summary, checksums, and source-file hashes
are in `evidence/benchmark-development/`. The exact final dependency lock has
zero known vulnerabilities and zero RustSec warnings; six generated SBOMs and
their limitations are described in `security-audit.md`.

Outstanding release gates remain Linux x86_64/SSD durability validation, the
10 GiB restore, coverage-guided fuzzing, independent runtime/security review,
license metadata review, signed packaging, and approval of the supported
operational envelope. No G0/G1 certification or production SLO is asserted.

## Development run 19 November 2026

Environment: macOS development host, Rust/Cargo 1.93.1. Linux durability and
physical device power-cut behavior were not tested in this run.

The full workspace was still being integrated when the verification worker ran
these tests. A temporary Cargo harness compiled the repository's actual
`db-sim/src/lib.rs` and `db-kernel/src/storage.rs`; no substitute storage
implementation was used.

| Check | Result | Boundary |
| --- | --- | --- |
| Exact serial-order checker unit tests | Passed | Own writes, aborted effects, write skew, absent-key cycles, empty-scan phantoms, CAS winners, strict real-time order, bounded search |
| Deterministic scheduler | Passed | Seeds 0–99 preserve actor order and reproduce schedules |
| Seeded opaque storage crash matrix | Passed | Seeds 1–1,000; before-append, torn-frame, before-sync, after-sync, and successful append |
| Interrupted checkpoints | Passed | 100 seeded before/after-manifest scenarios preserve logical batches |
| Backup restoration | Passed | 10 small fixtures restore exact normalized batches |
| Multi-chunk normalized payload | Passed | 2 MiB + 137 byte record round trip |
| Strict Clippy on isolated harness | Passed | Actual storage and simulator source, all targets, warnings denied |

The initial nine-test harness run completed in 77.18 seconds. This is test
runtime, not database latency or a performance benchmark.

For the crash matrix, every acknowledged batch must survive. A pre-append
failure must not appear; an after-sync unknown outcome must appear; a
before-sync unknown outcome may appear or be absent. No recovered batch may be
partial or duplicated. Unknown outcomes poison the writer until reopen. Every
cycle additionally appends a new transaction after recovery and checks a
checkpoint/reopen path.

These are injected process/storage failures. They do not establish host
power-loss semantics, complete production transaction/index correctness, a
10 GiB restore result, parser/decoder fuzz coverage, security review, or G0/G1
release readiness.

## Integrated kernel run

`cargo test --offline -p db-sim kernel_tests -- --nocapture` passed nine tests
in 10.22 seconds after the kernel compiled. This included 100 seeded histories
each for native put, insert, delete, and compare-and-set: 400 actual kernel
histories total. The seeded scheduler interleaved begin, reads, mutation,
read-your-writes, and commit across two actors. The independent checker verified
committed observations and final state with real-time order enabled. Overlap
must exercise conflicts; disjoint execution is not counted as sufficient
concurrency coverage.

Other passing integrated cases covered empty-scan phantoms, older snapshots,
savepoint rollback, volatile absence/empty-result labels, explicit control
provenance surviving rollback, mixed write rejection, volatile restart loss,
decrypted-WAL canary and volatile receipt exclusion, stable durable receipts
after reopen, tenant separation, field denial, and authorization revocation.

The subsequent integrated command
`cargo test --offline -p db-sim --lib -- --skip storage_tests --nocapture`
passed 30 tests in 17.40 seconds. It added 100 seeded histories each for SQL
INSERT, UPDATE and DELETE, bringing actual checked native/SQL histories to 700.
It also passed routine false-branch, empty-loop and nested-return provenance;
AFTER-trigger control; explicit copy grants/cancellation/completion/restart;
copy-trigger isolation; constraint-probe permissions; field-scoped search
scores; and collection-qualified graph identity regressions.

Deterministic fuzz smoke passed 4,096 generated SQL queries, 4,096 protocol
frames, and 4,096 schema definitions/instances. These tests check panic safety,
bounded framing, unsupported dangerous SQL, schema reference limits, and absence
of mutations from generated read-only queries. They do not establish
coverage-guided fuzz coverage or replace security review.

The storage matrix was deliberately skipped in that subsequent command because
it had already passed. Final workspace verification must run the complete
suite. These results do not establish the required 100 histories for graph,
JSON patch, trigger, routine, or batch-specific paths.

The cross-model index/snapshot/restore test subsequently passed in 0.13
seconds. It stages canonical product, ordered/JSON/text index, and graph changes
together; verifies own writes and older snapshots; checks index results against
canonical scans and a one-document BM25 formula; then verifies the updated
state after source reopen and isolated backup restore.

The benchmark binary ran all five profiles three times with 16 products, two
warmup operations, and 10 measured operations per run. All 150 measured
operations succeeded. Raw development artifacts and checksums are in
`evidence/benchmark-development/`. This was a debug macOS smoke run with an
unverified storage device, not production performance evidence. See
`benchmarks.md` for methodology and the unexecuted opt-in 10 GiB fixture.

## Focused regression completion

The final focused simulator command, excluding the previously passed opaque
storage matrix, passed 43 tests with zero failures in 17.10 seconds. One test
was ignored: the explicitly opted-in Linux 10 GiB restore fixture. Two storage
tests were filtered from this particular command.

New passing regressions covered delimiter-safe cross-tenant receipt scopes;
volatile index-rebuild receipt digests and decrypted-WAL payload exclusion;
invalid native foreign-key/edge descriptors; denied JSON array paths without
position shifts; final BEFORE-trigger path checks; routine grant revocation and
credential callback rejection of stale work; stable copy-chunk replay; original
UNIQUE preservation after dropping a redundant index; and explicit expired
receipt behavior after reopen. Duplicate JSON keys are rejected at text, typed
SQL literal/cast, and protocol boundaries. Arbitrary-precision number identity,
integer-schema normalization, ordered array equality for enum/membership, and
volatile error provenance across empty exception handlers also passed.

The benchmark percentile self-check passed. Simulator-owned all-target strict
Clippy was run with dependencies excluded; final workspace checks remain the
integrator's release verification responsibility.

## Reproduction after workspace integration

Run the workspace checks required by `AGENTS.md`. The storage matrix can be
selected with:

```sh
cargo test -p db-sim storage_crash_matrix_1000_seeded_cycles -- --nocapture
cargo test -p db-sim large_normalized_batch_round_trips_across_storage_chunks
cargo test -p db-sim
```

Preserve any failing seed as a regression. A reported `Inconclusive` history
check is not a serializability pass. Resolve unknown commit outcomes before
constructing a committed/aborted history for the checker.
