# Unified DB evaluation

Experimental development evidence; see manifest.json for the exact environment. No overall winner or production certification.

Unified DB service admission is explicitly configured to **1073741824 bytes** for this single-database experiment. The service hard limit is 6 GiB; constrained-profile defaults are unchanged. See tuning.json and each native run's server-limits.json.

| Engine | Profile | Rows | Repeat | Clients | Transport | Workload | Status | Successful ops/s | p50 response µs | p95 response µs | p99 response µs |
|---|---|---:|---:|---:|---|---|---|---:|---:|---:|---:|---:|
| unified | service | 100000 | 0 | 8 | tls | phrase | measured | 812.8 | 3396.2 | 52803.0 | 78836.0 |
| unified | service | 100000 | 0 | 8 | tls | facet | measured | 727.5 | 6101.7 | 50013.6 | 55999.1 |
| unified | service | 100000 | 1 | 8 | tls | phrase | measured | 853.5 | 3251.5 | 52410.3 | 76318.9 |
| unified | service | 100000 | 1 | 8 | tls | facet | measured | 729.5 | 6051.2 | 50190.8 | 58491.2 |
| unified | service | 100000 | 2 | 8 | tls | phrase | measured | 801.9 | 3467.0 | 54268.7 | 79122.8 |
| unified | service | 100000 | 2 | 8 | tls | facet | measured | 660.5 | 6749.0 | 51942.3 | 60529.4 |
| unified | constrained | 100000 | 0 | 8 | tls | phrase | measured | 20.0 | 187591.4 | 1492060.0 | 2728209.2 |
| unified | constrained | 100000 | 0 | 8 | tls | facet | measured | 15.3 | 484173.0 | 893876.5 | 989091.3 |
| unified | constrained | 100000 | 1 | 8 | tls | phrase | measured | 19.9 | 176597.8 | 1581135.8 | 2707836.3 |
| unified | constrained | 100000 | 1 | 8 | tls | facet | measured | 15.2 | 485631.6 | 899927.1 | 1013872.2 |
| unified | constrained | 100000 | 2 | 8 | tls | phrase | measured | 20.2 | 187038.6 | 1500924.9 | 2666642.7 |
| unified | constrained | 100000 | 2 | 8 | tls | facet | measured | 14.8 | 495162.8 | 903966.2 | 1019889.0 |

No physical-device write amplification or physical power-loss claim. First-open is not cold OS cache. Meilisearch estimates and ranking are not exact-search equivalence. Transport/security and durability settings differ: consult contracts in manifest.json. Smoke and failed cells are ineligible for comparisons.

See each run's recovery.json and backup-restore.json for executed operational checks. Missing files are unexecuted checks. The 10M storage probes, independent security review and complete release gates require separate evidence.
