#!/bin/sh
# Pushes the schema, generates both clients from its generator blocks, runs the TypeScript
# program (on Node with node-postgres, and on Bun with its built-in driver when bun is
# installed) and the Go program, and checks that each prints expected.txt.
set -eu
cd "$(dirname "$0")"
: "${DATABASE_URL:?set DATABASE_URL to a PostgreSQL 17+ database with the pgvector extension}"
UDB=${UDB:-../../target/debug/udb}
[ -x "$UDB" ] || (cd ../.. && cargo build -q -p udb-pg)

"$UDB" push schema.udb --url "$DATABASE_URL"
"$UDB" generate schema.udb
[ -d typescript/node_modules ] || (cd typescript && npm install --silent)

runs="typescript go"
if command -v bun > /dev/null; then runs="typescript bun go"; else echo "== bun not installed: skipping the Bun run"; fi
status=0
for run in $runs; do
  echo "== $run"
  case $run in
    typescript) node typescript/main.ts > "$run.out" ;;
    bun) UDB_ADAPTER=bun bun typescript/main.ts > "$run.out" ;;
    go) (cd go && go run .) > "$run.out" ;;
  esac
  cat "$run.out"
  if diff -u expected.txt "$run.out" > /dev/null; then
    echo "== $run matches expected.txt"
  else
    echo "== $run differs from expected.txt:"
    diff -u expected.txt "$run.out" || true
    status=1
  fi
  rm -f "$run.out"
done
exit $status
