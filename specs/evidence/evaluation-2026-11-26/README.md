# Evaluation evidence index

The user selected a representative several-hour stage; the full matrix remains
pending. Read [findings](../../evaluation-findings.md) and
[methodology](../../evaluation.md) before using these numbers.

- [Aggregated scorecards](staged/scorecards.md): three-repeat ranges, not averaged percentiles. Failed search rows have no timed attempts; zero unsuccessful attempts there does **not** mean a passed load.
- [Per-repeat report](staged/report.md), [JSON](staged/results.json), [chart](staged/throughput.svg) and [resource summaries](staged/resources-summary.json).
- [Manifest](staged/manifest.json), [image pins](staged/image-pins.json), [source hashes](staged/source-files.json), [driver hash](staged/driver-binary.json), [explicit admission setting](staged/tuning.json), and [capability matrix](staged/capabilities.csv).
- Run directories preserve load/version/authorization, phase boundaries, post-write state verification, recovery and native restore evidence. Credentials and private keys are excluded.
- [Validation](validation.json), workspace/driver/format/Clippy logs, before/after vulnerability reports and nine workspace SBOMs in each security inventory.
- `unique-conflict-before.log` and `unique-conflict-after.log` prove the regression. `unique-conflict-baseline.json` is **one** baseline repeat; `unique-default-after.json` contains three post-fix repeats at default settings. The TLS smoke is not a full-length result.
- `mixed-core-summary.json` and CSV contain the separate embedded cross-model exercise, with different transport/hardware context and no competitor comparison.

The original sealed stage is **2.8 GiB** at
`target/evaluation-final-stage-2026-11-26/` in this checkout. It includes every
worker CSV, per-second resource trace, snapshot/log, exact-result check and
failure. `staged/RAW-SHA256SUMS` verifies that original directory, **not** this
compact copy. The original seal was rechecked successfully after measurement.
`SHA256SUMS` here verifies this compact evidence tree, excluding itself.
Private credentials under the raw artifact's `private/` are not part of either
seal or the shareable evidence. Do not publish that directory.

Reproduce from the repository root with the pinned image build described in
the methodology, then:

```sh
cargo build --release -p db-eval
target/release/db-eval --output target/evaluation-reproduction \
  --seconds 60 --repeats 3 --rows 100000 --clients 8 \
  --profiles service,constrained --cases get,durable_put,phrase,facet \
  --warmup 100 --rate 0 --unified-service-admission-bytes 1073741824
cargo run -p db-eval --example scorecard -- \
  target/evaluation-reproduction target/evaluation-reproduction-scorecards
```

Use a new output directory. Exit 1 is expected when failed or ineligible cells
remain; inspect results rather than treating it as an absent run. Images were
resolved to immutable local IDs/digests before order randomization. These are
reference versions (PostgreSQL 17.10, Elasticsearch 8.17.0, Meilisearch 1.12,
Redis 7.x), not a latest-release survey; per-run runtime versions are retained.
The Apple M5 Max host shared its four-CPU/~7.75 GiB Docker VM and storage with
existing services, which were left intact. Dedicated Linux confirmation is
pending.

The report generator is separate post-processing and was added after the
measured driver binary was frozen. Its invariant test checks missing values,
range preservation and exact resource-field parsing; it does not rewrite raw
measurements. Rebuilding it does not change the measured native database image.

Open work includes 1M/10M fixtures, all concurrency levels, other full-length
workloads, transport overhead, overload/visibility/ranking studies, process-tree
RSS, disk-full and certificate-rotation campaigns, stronger Linux validation,
and the two denied dependency-audit warnings. No production readiness,
independent security approval, physical power-loss guarantee, replication or
HA result is implied.
