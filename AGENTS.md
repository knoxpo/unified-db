# Implementation rules

This is an experimental Rust database, not a production-ready release.

- Keep application code, terminal interfaces, tests, and tooling logic in Rust. Do not introduce Python runtimes or helpers; shell scripts may orchestrate existing tools.

- Preserve a single database core, canonical record model, snapshot, and commit boundary.
- Never bypass database core authorization, provenance, constraints, or index maintenance from an adapter.
- Durable success follows stable storage. Ambiguous I/O stops writes and returns an unknown outcome.
- Memory-only contents never enter database persistence except through explicitly authorized copy.
- Use portable bounded formats. Reject unsupported constructs rather than silently approximating semantics.
- Every meaningful change needs an invariant-focused test. Do not weaken tests to match broken behavior.
- Keep worker ownership disjoint. The lead owns public contracts and transaction internals.
- Run cargo fmt --all -- --check, cargo clippy --workspace --all-targets -- -D warnings, and cargo test --workspace before delivery.
- Keep the release evidence and limitations honest. Unexecuted gates are not passed gates.
