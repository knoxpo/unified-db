# Implementation rules

This is an experimental schema language and toolchain over PostgreSQL and Redis, not a
production-ready release.

- Keep the schema language, the `udb` command line, tests and tooling logic in Rust. Do not
  introduce Python runtimes or helpers; shell scripts may orchestrate existing tools. The
  generated clients (`clients/`) and the Studio's web interface (`studio/`) are TypeScript,
  Go and Rust by nature; their database work stays in Rust behind `udb`.
- One schema model (`udb-schema`) is the source for every backend, generator and editor
  feature. A backend never reinterprets the text.
- Reject constructs a backend cannot honor exactly rather than approximating them, with an
  error at the schema position.
- A push runs in one transaction per datasource and is recorded. What PostgreSQL cannot run
  in a transaction (a `cluster` block's `ALTER SYSTEM`, its reload, its slots) runs before it,
  after everything is verified, as idempotent steps that are each recorded on their own. A
  push to Redis is such steps throughout: each is safe to run again, and its record is
  written last. A migration file runs in one transaction with its history row. Data loss
  needs an explicit flag. Statements built from schema text are sent one at a time.
- Connection URLs come from the environment and are never written to generated files,
  logs, or the Studio's browser.
- Text a server supplies is data: quote identifiers, bound replies, and escape control
  characters before printing.
- Every meaningful change needs an invariant-focused test. Do not weaken tests to match
  broken behavior. Tests that need a server skip when its `UDB_*_URL` variable is unset.
- Keep worker ownership disjoint. The lead owns public contracts.
- Run cargo fmt --all -- --check, cargo clippy --workspace --all-targets -- -D warnings,
  and cargo test --workspace before delivery; for the Studio and the TypeScript client,
  their `check` and `test` scripts too.
- Keep limitations honest. Unexecuted checks are not passed checks.

The engine this repository once held is kept at the git tag `engine-final`.
