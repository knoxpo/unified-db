#!/bin/sh
# Pushes the schema, generates both clients from its generator blocks, runs the TypeScript
# and Go programs, and checks that each prints expected.txt.
set -eu
cd "$(dirname "$0")"
: "${DATABASE_URL:?set DATABASE_URL to a PostgreSQL 17+ database with the pgvector extension}"
UDB=${UDB:-../../target/debug/udb}
[ -x "$UDB" ] || (cd ../.. && cargo build -q -p udb-pg)

"$UDB" push schema.udb --url "$DATABASE_URL"
"$UDB" generate schema.udb
[ -d typescript/node_modules ] || (cd typescript && npm install --silent)
[ -d ../../clients/typescript/node_modules ] || (cd ../../clients/typescript && npm install --silent)

status=0
for lang in typescript go; do
  echo "== $lang"
  if [ "$lang" = typescript ]; then
    node typescript/main.ts > "$lang.out"
  else
    (cd go && go run .) > "$lang.out"
  fi
  cat "$lang.out"
  if diff -u expected.txt "$lang.out" > /dev/null; then
    echo "== $lang matches expected.txt"
  else
    echo "== $lang differs from expected.txt:"
    diff -u expected.txt "$lang.out" || true
    status=1
  fi
  rm -f "$lang.out"
done
exit $status
