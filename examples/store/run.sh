#!/bin/sh
# Pushes the schema to its two PostgreSQL datasources, generates the clients from its
# generator blocks, and runs:
#   - the store program in TypeScript (on Node with node-postgres, and on Bun with its
#     built-in driver when bun is installed), in Go and in Rust, each checked against
#     expected.txt;
#   - typescript/sources.ts, which uses all three datasources, against expected-sources.txt.
set -eu
cd "$(dirname "$0")"
: "${IDENTITY_DATABASE_URL:?set IDENTITY_DATABASE_URL to a PostgreSQL 17 database}"
: "${STORE_DATABASE_URL:?set STORE_DATABASE_URL to a PostgreSQL 19 database with the pgvector extension}"
: "${TASKS_REDIS_URL:?set TASKS_REDIS_URL to a Redis 8 server}"
UDB=${UDB:-../../target/debug/udb}
[ -x "$UDB" ] || (cd ../.. && cargo build -q -p udb)

# Each datasource reads its own URL variable; the redis one is given its function library.
"$UDB" push schema.udb
"$UDB" generate schema.udb
[ -d typescript/node_modules/redis ] || (cd typescript && npm install --silent)

runs="typescript go rust sources"
if command -v bun > /dev/null; then runs="typescript bun go rust sources"; else echo "== bun not installed: skipping the Bun run"; fi
status=0
for run in $runs; do
  echo "== $run"
  expected=expected.txt
  case $run in
    typescript) node typescript/main.ts > "$run.out" ;;
    bun) UDB_ADAPTER=bun bun typescript/main.ts > "$run.out" ;;
    go) (cd go && go run .) > "$run.out" ;;
    rust) (cd rust && cargo run -q) > "$run.out" ;;
    sources) expected=expected-sources.txt; node typescript/sources.ts > "$run.out" ;;
  esac
  cat "$run.out"
  if diff -u "$expected" "$run.out" > /dev/null; then
    echo "== $run matches $expected"
  else
    echo "== $run differs from $expected:"
    diff -u "$expected" "$run.out" || true
    status=1
  fi
  rm -f "$run.out"
done
exit $status
