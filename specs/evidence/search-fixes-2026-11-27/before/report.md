# Unified DB evaluation

Experimental development evidence; see manifest.json for the exact environment. No overall winner or production certification.

Unified DB service admission is explicitly configured to **1073741824 bytes** for this single-database experiment. The service hard limit is 6 GiB; constrained-profile defaults are unchanged. See tuning.json and each native run's server-limits.json.

| Engine | Profile | Rows | Repeat | Clients | Transport | Workload | Status | Successful ops/s | p50 response µs | p95 response µs | p99 response µs |
|---|---|---:|---:|---:|---|---|---|---:|---:|---:|---:|---:|
| unified | service | 100000 | 0 | 8 | tls | phrase | measured | 205.0 | 5881.0 | 191140.0 | 409535.9 |
| unified | service | 100000 | 0 | 8 | tls | facet | measured | 805.5 | 5564.8 | 48560.6 | 54723.7 |
| unified | service | 100000 | 1 | 8 | tls | phrase | measured | 201.9 | 5961.8 | 196070.7 | 416234.1 |
| unified | service | 100000 | 1 | 8 | tls | facet | measured | 695.3 | 6331.9 | 51354.2 | 60628.1 |
| unified | service | 100000 | 2 | 8 | tls | phrase | measured | 202.0 | 5995.9 | 194034.2 | 405226.3 |
| unified | service | 100000 | 2 | 8 | tls | facet | measured | 728.6 | 6044.0 | 50521.9 | 59081.4 |
| unified | constrained | 100000 | 0 | null | ? | search | failed | N/A | N/A | N/A | N/A |
| unified | constrained | 100000 | 1 | null | ? | search | failed | N/A | N/A | N/A | N/A |
| unified | constrained | 100000 | 2 | null | ? | search | failed | N/A | N/A | N/A | N/A |

No physical-device write amplification or physical power-loss claim. First-open is not cold OS cache. Meilisearch estimates and ranking are not exact-search equivalence. Transport/security and durability settings differ: consult contracts in manifest.json. Smoke and failed cells are ineligible for comparisons.

See each run's recovery.json and backup-restore.json for executed operational checks. Missing files are unexecuted checks. The 10M storage probes, independent security review and complete release gates require separate evidence.
