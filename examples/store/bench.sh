#!/bin/sh
# Times the generated Go and Rust clients on the store's tables: the same statements, the
# same pool of 16 connections, one task and then 32. It needs the schema pushed
# (./run.sh does that) and empties the store's tables.
set -eu
cd "$(dirname "$0")"
: "${STORE_DATABASE_URL:?set STORE_DATABASE_URL to the store database run.sh pushed to}"
(cd go && go build -o ../bench-go ./bench)
(cd rust && cargo build -q --release --bin bench)
echo "| operation | client | tasks | ops/s | p50 µs | p99 µs |"
echo "| --- | --- | --- | --- | --- | --- |"
./bench-go
rust/target/release/bench
rm -f bench-go
