#!/bin/sh
# Brings the Zed dev extension up to date with this checkout:
#   1. installs the current `udb` (the language server) into ~/.cargo/bin
#   2. builds the launcher (src/lib.rs, the code that starts `udb lsp`) into extension.wasm
#   3. builds the tree-sitter grammar from the working tree into grammars/udb.wasm, which
#      is what Zed loads, so uncommitted grammar changes show up too
#   4. pins extension.toml to the last commit that changed the grammar and checks that
#      commit out in grammars/udb, so a later Rebuild inside Zed builds the same grammar
#   5. with --restart, quits and reopens Zed so it loads all of it
#
# Run from anywhere:  editors/zed/dev-install.sh [--restart]
# Needs: Rust through rustup (cargo), the tree-sitter CLI (`cargo install tree-sitter-cli`).
# The first time only, link the extension in Zed: `zed: install dev extension`, editors/zed.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
grammar="$root/editors/tree-sitter-udb"

echo "== language server"
cargo install -q --locked --force --path "$root/crates/udb" --bin udb
command -v udb >/dev/null || echo "warning: ~/.cargo/bin is not on PATH; Zed will not find udb"

echo "== launcher"
# Zed compiles src/lib.rs only on its own Rebuild. Without this step it keeps the launcher
# it built last, which starts whatever command that build named (once `unified-db`).
rustup target add wasm32-wasip2 >/dev/null 2>&1 || true
(cd "$here" && cargo build -q --release --locked --target wasm32-wasip2)
cp -f "$here/target/wasm32-wasip2/release/unified_db_schema_zed.wasm" "$here/extension.wasm"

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

echo "== icon themes"
# Zed draws file icons only from the active icon theme, so the .udb icon is merged into a
# copy of each installed one: "Catppuccin Mocha" becomes "Catppuccin Mocha + UDB". The copies
# are generated (not committed); rerun this script after an icon theme updates.
installed=
for dir in "$HOME/Library/Application Support/Zed/extensions/installed" "$HOME/.local/share/zed/extensions/installed"; do
  [ -d "$dir" ] && installed=$dir
done
rm -rf "$here/icons/merged" "$here"/icon_themes/merged-*.json
if command -v jq >/dev/null; then
  for theme in "$installed"/*/icon_themes/*.json; do
    [ -f "$theme" ] || continue
    ext=$(basename "$(dirname "$(dirname "$theme")")")
    [ "$ext" = unified-db-schema ] && continue
    mkdir -p "$here/icons/merged/$ext"
    cp -R "$installed/$ext/icons/." "$here/icons/merged/$ext/"
    jq --arg to "./icons/merged/$ext/" '
      walk(if type == "string" and startswith("./icons/") then $to + ltrimstr("./icons/") else . end)
      | .name += " + UDB"
      | .themes |= map(.name += " + UDB" | .file_suffixes.udb = "udb" | .file_icons.udb = {path: "./icons/udb.svg"})
    ' "$theme" > "$here/icon_themes/merged-$ext-$(basename "$theme")" &&
      echo "$ext: pick the theme with \" + UDB\" after its name in the icon theme selector"
  done
else
  echo "note: jq is not installed; pick \"Unified DB Icons\" or install jq and rerun"
fi

if [ "${1:-}" = "--restart" ]; then
  echo "== restarting Zed"
  osascript -e 'quit app "Zed"' 2>/dev/null || true
  while pgrep -xq zed || pgrep -fq "Zed.app/Contents/MacOS"; do sleep 0.5; done
  open -a Zed "$root"
else
  echo "== done: quit Zed (cmd-Q) and open it again, or rerun with --restart"
fi
