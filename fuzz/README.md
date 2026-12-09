# Coverage-guided local fuzzing

One cargo-fuzz/libFuzzer target, in its own workspace and lockfile so tooling
dependencies stay out of the main one.

- `schema`: schema language source; an accepted schema must print to text that
  parses back to the same model, and the TypeScript generator must not panic on it.
  **No coverage-guided campaign has run on this target yet**; only the deterministic
  mutation smoke test in `udb-schema` has.

Inputs are capped at 16 KiB. A clean run does not prove semantic completeness.

```sh
cargo +nightly fuzz run schema -- -max_total_time=1800
```
