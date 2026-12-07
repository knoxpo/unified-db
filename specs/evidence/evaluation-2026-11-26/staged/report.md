# Unified DB evaluation

Experimental development evidence; see manifest.json for the exact environment. No overall winner or production certification.

Unified DB service admission is explicitly configured to **1073741824 bytes** for this single-database experiment. The service hard limit is 6 GiB; constrained-profile defaults are unchanged. See tuning.json and each native run's server-limits.json.

| Engine | Profile | Rows | Repeat | Clients | Transport | Workload | Status | Successful ops/s | p50 response µs | p95 response µs | p99 response µs |
|---|---|---:|---:|---:|---|---|---|---:|---:|---:|---:|---:|
| redis | service | 100000 | 0 | 8 | tls | get | measured | 32429.8 | 234.8 | 339.7 | 479.4 |
| meilisearch | service | 100000 | 0 | 8 | tls | phrase | engine-specific | 10791.6 | 673.7 | 1285.3 | 1950.8 |
| meilisearch | service | 100000 | 0 | 8 | tls | facet | engine-specific | 2779.6 | 2179.0 | 5061.9 | 22554.5 |
| unified | service | 100000 | 0 | 8 | tls | durable_put | measured | 7510.2 | 925.9 | 1768.8 | 2830.7 |
| unified | service | 100000 | 0 | 8 | tls | get | measured | 27298.9 | 277.1 | 417.8 | 598.6 |
| unified | service | 100000 | 0 | 8 | tls | phrase | measured | 203.1 | 5979.9 | 192582.2 | 411204.7 |
| unified | service | 100000 | 0 | 8 | tls | facet | measured | 742.9 | 5972.2 | 50238.8 | 56064.5 |
| postgres | service | 100000 | 0 | 8 | tls | durable_put | ineligible | 18898.9 | 402.1 | 557.0 | 813.1 |
| postgres | service | 100000 | 0 | 8 | tls | get | measured | 28744.5 | 261.0 | 403.8 | 589.3 |
| elasticsearch | service | 100000 | 0 | 8 | tls | phrase | measured | 3195.9 | 1429.7 | 4954.0 | 33616.8 |
| elasticsearch | service | 100000 | 0 | 8 | tls | facet | measured | 3397.5 | 1600.8 | 2981.8 | 30677.0 |
| elasticsearch | service | 100000 | 1 | 8 | tls | phrase | measured | 3033.4 | 1509.7 | 5299.4 | 34103.5 |
| elasticsearch | service | 100000 | 1 | 8 | tls | facet | measured | 3428.0 | 1597.4 | 3050.5 | 29911.3 |
| unified | service | 100000 | 1 | 8 | tls | durable_put | measured | 6966.5 | 988.4 | 1935.0 | 3031.8 |
| unified | service | 100000 | 1 | 8 | tls | get | measured | 25006.1 | 299.8 | 477.4 | 673.0 |
| unified | service | 100000 | 1 | 8 | tls | phrase | measured | 182.1 | 6558.2 | 211135.8 | 439060.0 |
| unified | service | 100000 | 1 | 8 | tls | facet | measured | 751.9 | 5946.0 | 49677.2 | 55684.5 |
| redis | service | 100000 | 1 | 8 | tls | get | measured | 30266.1 | 245.8 | 393.3 | 557.5 |
| postgres | service | 100000 | 1 | 8 | tls | durable_put | ineligible | 17906.6 | 417.7 | 614.1 | 953.7 |
| postgres | service | 100000 | 1 | 8 | tls | get | measured | 22775.1 | 317.7 | 576.9 | 868.4 |
| meilisearch | service | 100000 | 1 | 8 | tls | phrase | engine-specific | 9894.5 | 716.5 | 1478.8 | 2341.1 |
| meilisearch | service | 100000 | 1 | 8 | tls | facet | engine-specific | 3147.1 | 1947.0 | 3849.4 | 23071.0 |
| redis | service | 100000 | 2 | 8 | tls | get | measured | 27260.6 | 252.9 | 520.8 | 880.7 |
| postgres | service | 100000 | 2 | 8 | tls | durable_put | ineligible | 17874.1 | 411.8 | 613.1 | 1114.9 |
| postgres | service | 100000 | 2 | 8 | tls | get | measured | 23899.3 | 289.2 | 573.7 | 1166.6 |
| meilisearch | service | 100000 | 2 | 8 | tls | phrase | engine-specific | 10739.5 | 685.7 | 1230.0 | 1824.8 |
| meilisearch | service | 100000 | 2 | 8 | tls | facet | engine-specific | 3015.4 | 2008.4 | 3946.2 | 24155.8 |
| elasticsearch | service | 100000 | 2 | 8 | tls | phrase | measured | 3054.6 | 1523.9 | 5503.9 | 33294.5 |
| elasticsearch | service | 100000 | 2 | 8 | tls | facet | measured | 3446.9 | 1585.4 | 3072.0 | 29747.2 |
| unified | service | 100000 | 2 | 8 | tls | durable_put | measured | 7640.6 | 909.8 | 1742.5 | 2742.6 |
| unified | service | 100000 | 2 | 8 | tls | get | measured | 27313.5 | 276.0 | 420.4 | 609.0 |
| unified | service | 100000 | 2 | 8 | tls | phrase | measured | 211.1 | 5866.8 | 187189.7 | 397136.7 |
| unified | service | 100000 | 2 | 8 | tls | facet | measured | 810.2 | 5551.0 | 48140.0 | 56376.0 |
| elasticsearch | constrained | 100000 | 0 | 8 | tls | phrase | measured | 2786.2 | 1542.4 | 6479.3 | 39046.0 |
| elasticsearch | constrained | 100000 | 0 | 8 | tls | facet | measured | 2862.5 | 1742.9 | 4115.2 | 36361.8 |
| postgres | constrained | 100000 | 0 | 8 | tls | durable_put | ineligible | 18340.7 | 405.7 | 596.9 | 988.0 |
| postgres | constrained | 100000 | 0 | 8 | tls | get | measured | 28602.8 | 262.2 | 407.6 | 590.9 |
| unified | constrained | 100000 | 0 | 8 | tls | durable_put | measured | 7524.2 | 915.2 | 1758.9 | 2846.8 |
| unified | constrained | 100000 | 0 | 8 | tls | get | measured | 27349.5 | 276.4 | 418.4 | 597.2 |
| unified | constrained | 100000 | 0 | null | ? | search | failed | N/A | N/A | N/A | N/A |
| redis | constrained | 100000 | 0 | 8 | tls | get | measured | 31967.5 | 237.5 | 347.9 | 489.8 |
| meilisearch | constrained | 100000 | 0 | 8 | tls | phrase | engine-specific | 11609.2 | 645.4 | 1099.9 | 1562.0 |
| meilisearch | constrained | 100000 | 0 | 8 | tls | facet | engine-specific | 3180.5 | 1846.0 | 3378.3 | 26766.5 |
| redis | constrained | 100000 | 1 | 8 | tls | get | measured | 31688.4 | 238.7 | 354.9 | 513.3 |
| postgres | constrained | 100000 | 1 | 8 | tls | durable_put | ineligible | 18609.9 | 404.0 | 574.2 | 933.2 |
| postgres | constrained | 100000 | 1 | 8 | tls | get | measured | 28480.7 | 262.8 | 411.0 | 597.5 |
| unified | constrained | 100000 | 1 | 8 | tls | durable_put | measured | 7551.8 | 912.6 | 1775.9 | 2894.2 |
| unified | constrained | 100000 | 1 | 8 | tls | get | measured | 27218.9 | 277.7 | 421.1 | 599.5 |
| unified | constrained | 100000 | 1 | null | ? | search | failed | N/A | N/A | N/A | N/A |
| elasticsearch | constrained | 100000 | 1 | 8 | tls | phrase | measured | 2777.1 | 1551.0 | 6070.1 | 39677.3 |
| elasticsearch | constrained | 100000 | 1 | 8 | tls | facet | measured | 2839.0 | 1758.8 | 4247.2 | 37253.0 |
| meilisearch | constrained | 100000 | 1 | 8 | tls | phrase | engine-specific | 11715.0 | 639.1 | 1091.0 | 1548.2 |
| meilisearch | constrained | 100000 | 1 | 8 | tls | facet | engine-specific | 3182.1 | 1916.0 | 3634.4 | 23980.8 |
| unified | constrained | 100000 | 2 | 8 | tls | durable_put | measured | 7598.8 | 912.2 | 1742.7 | 2823.2 |
| unified | constrained | 100000 | 2 | 8 | tls | get | measured | 27395.1 | 276.5 | 415.3 | 586.3 |
| unified | constrained | 100000 | 2 | null | ? | search | failed | N/A | N/A | N/A | N/A |
| redis | constrained | 100000 | 2 | 8 | tls | get | measured | 31813.8 | 238.4 | 351.4 | 498.1 |
| elasticsearch | constrained | 100000 | 2 | 8 | tls | phrase | measured | 2771.4 | 1539.2 | 6464.8 | 39156.1 |
| elasticsearch | constrained | 100000 | 2 | 8 | tls | facet | measured | 2865.0 | 1730.5 | 4203.5 | 36491.7 |
| postgres | constrained | 100000 | 2 | 8 | tls | durable_put | ineligible | 18433.5 | 406.2 | 588.7 | 943.4 |
| postgres | constrained | 100000 | 2 | 8 | tls | get | measured | 28675.9 | 261.8 | 404.8 | 588.2 |
| meilisearch | constrained | 100000 | 2 | 8 | tls | phrase | engine-specific | 11514.9 | 646.9 | 1123.2 | 1629.0 |
| meilisearch | constrained | 100000 | 2 | 8 | tls | facet | engine-specific | 3174.9 | 1884.3 | 3513.8 | 25418.2 |

No physical-device write amplification or physical power-loss claim. First-open is not cold OS cache. Meilisearch estimates and ranking are not exact-search equivalence. Transport/security and durability settings differ: consult contracts in manifest.json. Smoke and failed cells are ineligible for comparisons.

See each run's recovery.json and backup-restore.json for executed operational checks. Missing files are unexecuted checks. The 10M storage probes, independent security review and complete release gates require separate evidence.
