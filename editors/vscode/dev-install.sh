#!/bin/sh
# Packages the VS Code extension from this checkout and installs it over the installed one.
#
# Run from anywhere:  editors/vscode/dev-install.sh [EDITOR ...]
# EDITOR is the command of a VS Code family editor; the default is `code`. For Cursor too:
#   editors/vscode/dev-install.sh code cursor
# Needs: Node with npm. The language server is `udb`; ./install.sh at the root installs it.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
cd "$here"
[ $# -gt 0 ] || set -- code

echo "== package"
[ -d node_modules ] || npm install --no-audit --no-fund
rm -f ./*.vsix
npx --yes @vscode/vsce package --allow-missing-repository >/dev/null
vsix=$(ls ./*.vsix)

for editor in "$@"; do
  echo "== $editor"
  if command -v "$editor" >/dev/null; then
    "$editor" --install-extension "$vsix" --force
  else
    echo "$editor is not on PATH; skipped (in VS Code: Shell Command: Install 'code' command in PATH)"
  fi
done
command -v udb >/dev/null || echo "warning: udb is not on PATH; run ./install.sh, or set unifiedDb.serverPath"
echo "== done: run \"Developer: Reload Window\" in each open window"
