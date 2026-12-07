# Staged scorecards

100k records; eight clients; three repeats; 60 seconds per timing cell; authenticated TLS. Ranges are per-run minima–maxima, never averaged percentiles. See findings for semantic and failure exclusions.

| Profile / engine / operation | Runs | Status | Successful ops/s | p50 ms | p95 ms | p99 ms | Max ms | Non-success attempts |
|---|---:|---|---:|---:|---:|---:|---:|---:|
| constrained/elasticsearch/facet | 3 | measured | 2838.95–2864.95 | 1.73–1.76 | 4.12–4.25 | 36.36–37.25 | 53.67–68.38 | 0 |
| constrained/elasticsearch/phrase | 3 | measured | 2771.39–2786.21 | 1.54–1.55 | 6.07–6.48 | 39.05–39.68 | 66.49–69.96 | 0 |
| constrained/meilisearch/facet | 3 | engine-specific | 3174.91–3182.13 | 1.85–1.92 | 3.38–3.63 | 23.98–26.77 | 37.21–39.76 | 0 |
| constrained/meilisearch/phrase | 3 | engine-specific | 11514.94–11715.00 | 0.64–0.65 | 1.09–1.12 | 1.55–1.63 | 10.53–48.79 | 0 |
| constrained/postgres/durable_put | 3 | ineligible | 18340.65–18609.91 | 0.40–0.41 | 0.57–0.60 | 0.93–0.99 | 24.93–126.47 | 25 |
| constrained/postgres/get | 3 | measured | 28480.70–28675.91 | 0.26–0.26 | 0.40–0.41 | 0.59–0.60 | 6.55–8.04 | 0 |
| constrained/redis/get | 3 | measured | 31688.44–31967.47 | 0.24–0.24 | 0.35–0.35 | 0.49–0.51 | 4.18–7.94 | 0 |
| constrained/unified/durable_put | 3 | measured | 7524.15–7598.80 | 0.91–0.92 | 1.74–1.78 | 2.82–2.89 | 82.38–93.61 | 0 |
| constrained/unified/get | 3 | measured | 27218.94–27395.14 | 0.28–0.28 | 0.42–0.42 | 0.59–0.60 | 5.07–7.67 | 0 |
| constrained/unified/search | 3 | failed | N/A | N/A | N/A | N/A | N/A | 0 |
| service/elasticsearch/facet | 3 | measured | 3397.55–3446.90 | 1.59–1.60 | 2.98–3.07 | 29.75–30.68 | 54.62–80.21 | 0 |
| service/elasticsearch/phrase | 3 | measured | 3033.37–3195.91 | 1.43–1.52 | 4.95–5.50 | 33.29–34.10 | 60.81–74.73 | 0 |
| service/meilisearch/facet | 3 | engine-specific | 2779.56–3147.08 | 1.95–2.18 | 3.85–5.06 | 22.55–24.16 | 36.80–49.94 | 0 |
| service/meilisearch/phrase | 3 | engine-specific | 9894.54–10791.59 | 0.67–0.72 | 1.23–1.48 | 1.82–2.34 | 14.34–18.69 | 0 |
| service/postgres/durable_put | 3 | ineligible | 17874.13–18898.95 | 0.40–0.42 | 0.56–0.61 | 0.81–1.11 | 17.00–38.97 | 18 |
| service/postgres/get | 3 | measured | 22775.14–28744.55 | 0.26–0.32 | 0.40–0.58 | 0.59–1.17 | 6.63–25.60 | 0 |
| service/redis/get | 3 | measured | 27260.64–32429.79 | 0.23–0.25 | 0.34–0.52 | 0.48–0.88 | 6.45–12.64 | 0 |
| service/unified/durable_put | 3 | measured | 6966.46–7640.63 | 0.91–0.99 | 1.74–1.94 | 2.74–3.03 | 76.43–113.97 | 0 |
| service/unified/facet | 3 | measured | 742.90–810.22 | 5.55–5.97 | 48.14–50.24 | 55.68–56.38 | 65.44–75.27 | 0 |
| service/unified/get | 3 | measured | 25006.09–27313.51 | 0.28–0.30 | 0.42–0.48 | 0.60–0.67 | 4.05–12.44 | 0 |
| service/unified/phrase | 3 | measured | 182.09–211.07 | 5.87–6.56 | 187.19–211.14 | 397.14–439.06 | 695.01–878.36 | 0 |
