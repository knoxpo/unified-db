# Sensitive data: classification and graded disclosure

Status: design, not implemented. Nothing here is built or tested. Syntax and names are
proposals.

## Why

Field access today is all or nothing. `AccessPolicy.denied_fields` and `denied_paths`
(`crates/db-core/src/model.rs`) remove a field from a principal's view, and the effects
are coarse:

- A search over an index that covers a denied field is refused entirely
  (`engine/search_tests.rs`, "A denied indexed field still denies the whole search").
- A traversal whose endpoint column is denied fails with `Error::Denied`.
- There is no way to show part of a value (`***-**-6789`), or to let a principal match
  or join on a value without seeing it.

This design adds two things on top of the existing policy model:

1. **Classification.** The schema tags fields, JSON paths and edge types as sensitive.
   Tags say what the data is. They grant nothing.
2. **Treatment.** Policies map tags to a treatment for each principal: how much of a
   value that principal may see and use.

Enforcement stays in the core, at the point where `denied_fields` is applied today, so
every adapter (SQL, KV, JSON, graph, full-text, generated clients, Studio) gets the same
behavior.

## What must not change

1. **Default deny.** A tagged field with no treatment for a principal behaves exactly as
   a denied field does today.
2. **One core, one projection.** Adapters never apply treatments. Raw stored values
   never leave the core for a principal without `reveal`.
3. **Unsupported means refused.** An operator that cannot be evaluated over the treated
   value fails with `Error::Denied`. It never silently falls back to the raw value or to
   an approximation.
4. **Existing guarantees hold.** Row policies, `constraint_probe`, provenance, volatile
   export rules and "full replacement of restricted records fails" apply unchanged.

## The leak rule

> Every operator the caller controls sees only the treated value. Raw values are used
> only by core-internal work the caller cannot steer.

Caller-controlled operators: projection, filter, sort, group, aggregate, full-text
match, facets, suggestions, typo correction, snippets and highlights, traversal start
node, hop predicates, and returned counts.

Core-internal work: index maintenance, constraint and foreign-key checks, trigger
bookkeeping, and following a hop over an opaque key.

If this rule is broken, the shape of the result leaks the value even when every
returned field is masked. A search for `diabetes` that returns one hit reveals a masked
diagnosis. `WHERE ssn LIKE '1%'` reveals an SSN one digit at a time. That second case is
the known weakness of masking implemented only at projection.

## Classification

Proposed schema syntax:

```prisma
model Patient {
  id    Uuid @id
  email Text @sensitive("pii.contact")
  ssn   Text @sensitive("pii.gov_id")
  notes Json @sensitive("pii.free", paths: ["$.dob"])
}

model TreatedAt {
  patientId Uuid
  clinicId  Uuid
  diagnosis Text @sensitive("phi.dx")
  patient   Patient @edge(from, fields: [patientId], references: [id])
  clinic    Clinic  @edge(to, fields: [clinicId], references: [id])
  @@id([patientId, clinicId])
  @@sensitive("phi.relation")   // the existence of the link is itself sensitive
}
```

- Tags are dotted lowercase ASCII identifiers. Policy rules can match a prefix
  (`pii.*`).
- `@sensitive` applies to a column, or with `paths:` to JSON paths in a column.
- `@@sensitive` on an edge model classifies the link itself, not only its columns.
- Tags are stored in the catalog next to `hidden_fields` and returned by `schema pull`.
- A primary-key column may be tagged only when the policy gives it `token` or `deny`
  for every non-reveal principal (see Graph). Otherwise `schema push` refuses it.

## Treatments

| Treatment | Output | Matchable | Reversible by the caller |
|---|---|---|---|
| `reveal` | raw value | as today | n/a |
| `deny` | field absent (today's behavior) | no | no |
| `redact` | `null` | no | no |
| `mask(...)` | partial value, such as `a***@x.com` or `***-**-6789` | no | no |
| `token` | `tok_<hex>`: keyed HMAC-SHA-256 of the canonical value | equality only | no |

Mask forms are a small fixed set: `keep(prefix: n, suffix: m)`, `email` (first character
and domain), and `fixed("…")`. `mask` applies to `Text` only. On other types `schema push`
or the policy edit is refused.

Tokens:

- Keyed per tenant with a key derived from the database key and the tenant identity.
  The key is never written to the WAL, logs or receipts.
- Deterministic within a tenant and key epoch, so equal values give equal tokens. This
  is what lets a principal match and join without seeing the value.
- Low-entropy values (phone numbers, postal codes) can be brute-forced by anyone who
  holds the key. That is why the key stays inside the server.
- Rotating the key invalidates every issued token. Clients must not store tokens as
  durable identifiers.

Treated values carry `Provenance::Derived`. A write whose input contains a treated
value is refused, so a client that reads `a***@x.com` and saves the record cannot
overwrite the real email.

## Policy

Treatments are a new field next to the existing denials:

```rust
pub struct AccessPolicy {
    // ...existing fields...
    pub denied_fields: BTreeSet<String>,
    pub denied_paths: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub treatments: BTreeMap<String, Treatment>, // tag or tag prefix -> treatment
}
```

Resolution for one field and one principal: the most specific matching tag rule wins.
An explicit `denied_fields` entry still wins over any treatment. Without a matching rule
the result is `deny`. Combining roles takes the most permissive treatment per field,
the same way roles combine read grants in `engine/roles.rs` today, in the order
`deny < redact < mask < token < reveal`.

## Operators

### SQL, KV and JSON

| Operator | `mask` / `redact` | `token` | `deny` |
|---|---|---|---|
| projection | treated value | token | absent |
| `=`, `IN` | refuse | allowed against a token literal | refuse |
| range, `LIKE`, functions | refuse | refuse | refuse |
| `ORDER BY`, `GROUP BY`, `DISTINCT` | refuse | `GROUP BY` / `DISTINCT` allowed | refuse |
| aggregates (`MIN`, `MAX`, …) | refuse | `COUNT(DISTINCT)` only | refuse |
| join key | refuse | token = token allowed | refuse |
| `patch_json` on a treated path | refuse | refuse | refuse (as today) |

A comparison against a token literal is evaluated by tokenizing the stored value inside
the core. It never untokenizes the literal.

### Full-text search

```
query "ann"   principal: email → mask, notes.$.dob → deny, phone → token
  match ──────── postings of email and notes.$.dob skipped; phone matches a token literal only
  score ──────── BM25 statistics exclude skipped fields
  suggest/typo ─ the dictionary offers no terms from skipped fields
  facet/filter ─ refused on masked or denied fields; equality on tokens
  snippet ────── built from the treated value, or refused for deny
  output ─────── row through the normal projection
```

- A non-reveal field behaves, for that principal, as if the index did not contain it.
  This replaces today's "a denied indexed field denies the whole search". It does not
  apply to row policies (`using`), which keep their current path.
- Scores must not depend on the skipped fields. Document lengths and document frequency
  are taken from the remaining fields only.
- Suggestions and typo correction are a leak of their own (autocomplete over a masked
  column lists its values), so skipped fields contribute no terms.
- Related fields (search across a relation, `engine/related.rs`) apply the same
  treatment as the joined table's policy.
- Postings are per field, so skipping a field does not need a rebuild. Whether the
  sealed-block corpus in `search-index.md` can keep per-field statistics, and so keep
  these principals on the fast path, needs checking when that design is built. Until
  then they take the authorized-subset path.

### Graph

```
traverse from Patient via TreatedAt   principal: phi.relation → exists, phi.dx → deny
  start node ── by a non-reveal value → refused; by an opaque key → ok
  edge type ─── deny   : edge absent from paths, degrees and counts
                exists : hop returned, edge properties hidden, far endpoint key tokenized
  hop filter ── on a non-reveal property → refused
  hop ───────── follows the raw key inside the core
  __edge_id ─── endpoint key columns get the same treatment as the columns themselves
  output ────── nodes and edges through the normal projection
```

- Edge-type treatments are `reveal`, `exists` and `deny`. `exists` shows that a link is
  there without what is on its far side.
- A denied edge must be absent everywhere: paths, path counts, neighbor counts and
  depth. A count that includes it leaks it.
- `__edge_id` today carries the endpoint keys raw (`engine.rs`, `traverse_inner`). It
  must be built from treated key values.
- A sensitive natural key (email as primary key) would be exposed by every hop. That is
  why tagged key columns must be `token` or `deny` for non-reveal principals.

### Side paths

Each of these must apply treatments, or refuse, before this feature ships:

- error messages, including unique-violation and foreign-key messages
- `constraint_probe` results
- triggers and procedural routines (they see the treatment of the invoking principal,
  not the definer)
- volatile export and copy, which copy treated values only and mark them `Derived`
- audit events and request receipts, which record tags and treatments, never values
- Studio and the TUI, which display what the projection returns and add nothing

## Not in this design

- **Encrypting output to a recipient key**, so a middle service passes data along
  without reading it. mTLS already protects transport. Add this when a real consumer
  needs pass-through.
- **Field-level encryption at rest with per-subject keys (crypto-shredding).** Deleting
  a subject's key would erase their data in every backup. It is a storage change with
  its own WAL, backup and key-management design, so it gets its own spec.
- k-anonymity or differential privacy on aggregates over tokens.

## Build order and tests

Each step lands with an invariant test. The reference for steps 2 to 4 is the same
operation run with full privileges on a copy of the data with the non-reveal fields or
edges removed. This mirrors the `search_reference` pattern.

1. **Treatments and projection.** `Treatment` in `AccessPolicy`, applied where
   `denied_fields` is applied (`engine.rs`, `authorized`). Write-back of `Derived`
   treated values refused. Test: across SQL, KV, JSON, graph and search outputs, no
   principal without `reveal` receives the raw bytes of a tagged value, including in
   errors.
2. **Operator refusal.** Every caller-controlled operator on a non-reveal field is
   refused or evaluated over the treated value, per the tables above. Test: a generated
   operator matrix where each refused case returns `Error::Denied` whatever the stored
   value is, so the error itself cannot leak.
3. **Search.** Per-field skip, statistics and dictionary exclusion. Test: hits, scores
   (to the bit), totals and suggestions equal those of the reference index without the
   skipped fields.
4. **Graph.** Edge-type treatments, counts and `__edge_id`. Test: paths and counts equal
   those of the reference graph with the denied edges removed.
5. **Schema tags.** `@sensitive`, `@@sensitive`, catalog storage, `schema pull`, tag
   prefix rules. Test: push, then pull, gives back the same tags. A tagged key column
   with a treatment other than `token` or `deny` is refused.
6. **Tokens.** Key derivation, equality, `GROUP BY` and joins over tokens. Test: equal
   values give equal tokens within a tenant and epoch, and different tokens across
   tenants. The token key appears in no WAL, log or receipt bytes.

## Open questions

- Should tag rules live in `AccessPolicy` (per table) or in a database-wide tag policy
  shared by every table? This design uses per-table rules to reuse the existing grants.
  A shared policy is the more natural form for a governance team.
- Does `exists` on an edge also need to hide the near endpoint from a principal who can
  read the far table?
- Wire protocol: are treated values marked as treated in the response, so a client can
  tell `null` from `redact`? Doing so needs a protocol version bump.
