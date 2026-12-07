# Search fix evidence — 27 November 2026

Read [the findings and reproduction commands](../../search-performance-fixes.md)
for the changes, exact settings, compatibility limits and costs. This is a
targeted Unified DB follow-up; competitor results were not refreshed.

## Completed measurements

- [Before scorecards](before/scorecards.md): six 60-second service cells;
  three constrained loads refused before timing.
- [After scorecards](after/scorecards.md): twelve 60-second cells, three repeats
  of phrase/facets in each profile, all eligible and zero operation errors.
- [Before chart](before/throughput.svg), [after chart](after/throughput.svg).
- Per-run `resources-summary.json` and `operations-summary.json` retain
  memory/CPU, load time and final directory allocation without averaging
  percentiles. Missing measurements remain missing.
- `manifest.json`, `image-pins.json`, `source-files.json`, `driver-binary.json`
  and per-run `image-source.json` identify the actual source, images, settings,
  host and driver. The final image source inventory was verified. The final
  scorecard postprocessor was tested after the benchmark source freeze.

Both stages used the identical verified fixture SHA-256
`2adbc7e9bb33db86f449105e46f02a45f4830d9334f8ad0969a4b4a6e6b12a2f`.
All six final runs' phrase and facet validation files are byte-identical to
baseline run `udbeval-81832-1` (300 queries per shape, exact IDs/totals/facets).
All successful stages used authenticated TLS and a non-admin workload principal.
No core authorization, provenance, constraints or durability checks were disabled.

## Raw samples and checksums

Complete worker CSVs, resource samples, query validation, failures, startup and
container configuration are in repository-local directories:

```
target/evaluation-search-before-2026-11-27/
target/evaluation-search-mask-after-2026-11-27/
target/evaluation-search-after-2026-11-27/  # rejected, interrupted first attempt
```

[Download the 11 MiB raw archive](../../../target/search-evaluation-evidence-2026-11-27.tar.gz).
Its SHA-256 is recorded in `raw-archive.sha256`. The archive includes the two
completed stages and the rejected partial attempt, whose distinct directory
names must be retained when interpreting results.

The first two raw directories' `SHA256SUMS` have been rechecked successfully.
Their copied `RAW-SHA256SUMS` files refer to the original raw directory contents,
not this smaller checked-in evidence copy. Root `SHA256SUMS` seals this compact
evidence directory. The raw archive excludes every `private/` directory;
generated private keys and workload credentials are not deliverables.

`rejected-attempt-status.json` records why the first attempted phrase fix was
rejected after two cells. Its interrupted setup errors are not engine findings.
The final after result is exclusively `evaluation-search-mask-after-2026-11-27`.
The `smoke/` and `fallback-shapes/` evidence establishes correctness only;
short smoke timings are not before/after performance results. Nine query shapes
were checked with acceleration forced off at 1,000 records. The host-side phase
logs explain candidate-processing costs and recovery behavior; their timing is
not service or constrained performance evidence.

## Validation

`workspace-tests.log` records **678 passed, zero failed, five ignored** using
`SSL_CERT_FILE=/etc/ssl/cert.pem cargo test --workspace`. The ignored 100k recovery
probe was explicitly executed separately and passed (`phase-after-recovery.log`);
four other ignored gates remain unexecuted. `driver-tests.log` records 15 passing
db-eval tests across its binary and examples after the last postprocessor edit.
`clippy.log` is the final strict workspace/all-target run. Formatting and
`git diff --check` also passed. See `validation.json` for exact gate scope.

`workspace-native-roots-failure.log` preserves the initial existing S3 test
failure: AWS TLS could not load valid native trust roots on this host.
`system-ca-tests.log` and the final workspace run use the system CA bundle with
verification enabled; application TLS defaults were not weakened. Bundle hash:
`9dae8d76e55cb08991f2b672d58999ea15560d910759c16b544f843bdffbb994`.

`row-retention-before.log` preserves the failing regression before the memory
fix. New invariants cover optional cache shedding, exact result preservation,
legacy snapshots, mask/slop correctness and durable exclusion of volatile text
from every inspected run. No new dependencies were introduced. The previous
two denied dependency-audit warnings remain open; this follow-up is not an
independent security certification.

1M/10M search, other concurrency levels, bounded legacy reindexing, all ignored
gates, process-wide cache ownership, dedicated Linux and physical power-loss
validation remain pending. Evaluation-owned containers and volumes were checked
absent after completion; other user resources were left intact.
