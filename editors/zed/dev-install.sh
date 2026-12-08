#!/bin/sh
# Brings the Zed dev extension up to date with this checkout:
#   1. installs the current `unified-db` (the language server) into ~/.cargo/bin
#   2. builds the tree-sitter grammar from the working tree into grammars/udb.wasm, which
#      is what Zed loads, so uncommitted grammar changes show up too
#   3. pins extension.toml to the last commit that changed the grammar and checks that
#      commit out in grammars/udb, so a later Rebuild inside Zed builds the same grammar
#   4. with --restart, quits and reopens Zed so it loads all of it
#
# Run from anywhere:  editors/zed/dev-install.sh [--restart]
# Needs: Rust (cargo), the tree-sitter CLI (`cargo install tree-sitter-cli`).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
grammar="$root/editors/tree-sitter-udb"

echo "== language server"
cargo install -q --locked --path "$root/crates/db-admin" --bin unified-db
command -v unified-db >/dev/null || echo "warning: ~/.cargo/bin is not on PATH; Zed will not find unified-db"

echo "== grammar"
(cd "$grammar" && tree-sitter generate >/dev/null && tree-sitter test -p . >/dev/null) ||
  { echo "the grammar does not generate or its tests fail; run: cd editors/tree-sitter-udb && tree-sitter test -p ."; exit 1; }
mkdir -p "$here/grammars"
(cd "$grammar" && tree-sitter build --wasm -o "$here/grammars/udb.wasm" .)
# The queries Zed loads must name only nodes the grammar has, or Zed drops the language.
for query in "$here"/languages/udb/*.scm; do
  case "$query" in */brackets.scm|*/overrides.scm) continue ;; esac
  (cd "$grammar" && tree-sitter query -p . "$query" "$root/examples/store/schema.udb" >/dev/null 2>&1) ||
    { echo "$(basename "$query") names a node the grammar does not have"; exit 1; }
done

echo "== pin"
rev=$(git -C "$root" log -1 --format=%H -- editors/tree-sitter-udb)
sed -i '' "s/^rev = \"[0-9a-f]*\"$/rev = \"$rev\"/" "$here/extension.toml"
if [ -d "$here/grammars/udb/.git" ]; then
  git -C "$here/grammars/udb" fetch -q origin 2>/dev/null || true
  git -C "$here/grammars/udb" checkout -q "$rev" 2>/dev/null || echo "note: grammars/udb could not check out $rev; Zed's Rebuild will clone it"
fi
if ! git -C "$root" diff --quiet -- editors/tree-sitter-udb; then
  echo "note: grammar changes are not committed; Zed loads them now, but its own Rebuild uses $rev"
fi

if [ "${1:-}" = "--restart" ]; then
  echo "== restarting Zed"
  osascript -e 'quit app "Zed"' 2>/dev/null || true
  while pgrep -xq zed || pgrep -fq "Zed.app/Contents/MacOS"; do sleep 0.5; done
  open -a Zed "$root"
else
  echo "== done: quit Zed (cmd-Q) and open it again, or rerun with --restart"
fi
