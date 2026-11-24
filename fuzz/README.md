# Coverage-guided local fuzzing

Campaigns ran on 20 November 2026, 1,800 seconds each (see `../specs/evidence.md`).
The first `json`, `wire` and `sql` runs were clean. A second `sql` run found a
binder stack overflow on a deep infix chain; it is fixed, kept in
`regressions/sql-deep-operator-chain.sql`, and a third run was clean. These are
first passes, not a sustained campaign. On 21 November a `search` target
(query language and analyzers through the structured request) was added and ran
1,800 seconds clean. The `sql` target passes `SELECT` and
`WITH` input through and wraps anything else as a SELECT list. The `sql` fixture needs a disk-backed database;
`Database::memory()` cannot commit its durable table.

Three cargo-fuzz/libFuzzer targets run with AddressSanitizer, debug assertions,
and overflow checks. The separate workspace/lockfile keeps tooling dependencies
out of the server. Keep shared runtime package versions aligned with Cargo.lock.

- `sql`: SELECT expressions and queries over an initialized three-row fixture;
  read-only inputs must never stage writes. Includes JSON numeric ordering,
  joins, aggregates, parameter binding, and UNNEST seeds.
- `wire`: arbitrary framed bytes plus length-framed JSON bodies; accepted
  requests must serialize and decode identically within the frame bound.
- `json`: parse/encode/parse identity, containment reflexivity, JSON path errors,
  and schema/instance pairs encoded as a two-element JSON array. Includes local
  reference, exact-number, reserved-key, and expansion regressions.
- `write_path`: each 3-byte step is a put, delete, savepoint, rollback to it, commit or
  rollback, applied to the engine and to a `BTreeMap` with a savepoint stack; committed
  rows and every in-transaction read must match the model. Added 24 November 2026; it ran
  500 random 600-byte inputs uninstrumented. **No coverage-guided campaign yet.**
- `schema`: schema language source; an accepted schema must print to text that
  parses back to the same model, lower to catalog tables and plan against an
  empty catalog. Added 23 November 2026 with two seeds. **No campaign has run
  on this target yet**; only a deterministic 4,000-mutation smoke test in
  `db-schema` and a type check of the target have.

Inputs are capped at 16 KiB. This limit bounds campaign inputs, not all product
request sizes. Neither fuzzing nor a clean run proves semantic completeness,
constant-time execution, authorization parity, or native Linux durability.

Install pinned cargo-fuzz 0.13.2 and nightly-2026-11-19 with llvm-tools-preview.
The nightly compiler is used for sanitizer instrumentation; production toolchain
checks still use Rust 1.93.1. See the official Rust Fuzz Book for setup:
https://rust-fuzz.github.io/book/cargo-fuzz/setup.html

```sh
cargo +nightly-2026-11-19 fuzz build --codegen-units 16
cargo +nightly-2026-11-19 fuzz run --codegen-units 16 json -- \
  -max_total_time=1800 -max_len=16384 -timeout=5 -rss_limit_mb=2048 \
  -seed=20261120 -print_final_stats=1
```

Repeat for `sql` and `wire`. Save logs/exit status, source and toolchain hashes,
initial/final corpus inventory, final statistics, and all artifacts. A crash,
timeout, sanitizer report, or resource limit is a finding to investigate, not a
passed campaign. Reproduce/minimize artifacts, add ordinary invariant tests,
then restart the affected campaign against fixed source. Keep reviewed seeds
and exact failure inputs in this directory; generated corpus/coverage/artifacts
stay ignored unless deliberately archived as release evidence.
