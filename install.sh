#!/bin/sh
# Installs the `udb` command from this checkout into ~/.cargo/bin, replacing the installed one.
#
#   ./install.sh             udb only
#   ./install.sh --editors   udb, then the Zed and VS Code extensions (their dev-install.sh)
#
# Run it again after pulling or changing crates/: an older `udb` rejects newer schema syntax,
# and the editors show that as errors because `udb lsp` is their language server.
# Needs: Rust (cargo).
set -eu
root=$(cd "$(dirname "$0")" && pwd)

echo "== udb"
cargo install -q --locked --force --path "$root/crates/udb" --bin udb
bin="${CARGO_HOME:-$HOME/.cargo}/bin"
case ":$PATH:" in
  *":$bin:"*) ;;
  *) echo "warning: $bin is not on PATH; add it, or call $bin/udb" ;;
esac
"$bin/udb" --version
found=$(command -v udb || true)
[ -z "$found" ] || [ "$found" = "$bin/udb" ] || echo "warning: \`udb\` on PATH is $found, not the one just installed"

if [ "${1:-}" = "--editors" ]; then
  "$root/editors/zed/dev-install.sh"
  "$root/editors/vscode/dev-install.sh"
fi
