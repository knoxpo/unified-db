#!/usr/bin/env bash
# Builds, checks and publishes the release artifacts. Everything lands in dist/release/.
#
#   scripts/release.sh check             every manifest agrees on one version; prints it
#   scripts/release.sh native            this host's udb archive and npm platform package
#                                        (UDB_TARGET picks another installed Rust target)
#   scripts/release.sh npm               the @knoxpo/udb launcher tarball
#   scripts/release.sh sums              install.sh and SHA256SUMS beside the archives
#   scripts/release.sh smoke             install the host archive with install.sh and run it
#   scripts/release.sh publish [--yes]   the npm packages; a dry run without --yes
#   scripts/release.sh crates [--yes]    udb-schema, then udb, to crates.io; a dry run without --yes
#   scripts/release.sh editors            the VS Code extension as a .vsix
#   scripts/release.sh extensions [--yes] the .vsix to the VS Code Marketplace and Open VSX
#
# Needs: cargo, node with npm, tar; on Windows, Git Bash with 7z.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
out="$root/dist/release"
scope="@knoxpo"

version() {
  sed -n '/^\[workspace\.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$root/Cargo.toml"
}

# target triple -> npm platform name, os, cpu, libc
platform() {
  case "$1" in
    aarch64-apple-darwin) echo "darwin-arm64 darwin arm64 -" ;;
    x86_64-apple-darwin) echo "darwin-x64 darwin x64 -" ;;
    aarch64-unknown-linux-gnu) echo "linux-arm64-gnu linux arm64 glibc" ;;
    x86_64-unknown-linux-gnu) echo "linux-x64-gnu linux x64 glibc" ;;
    x86_64-pc-windows-msvc) echo "win32-x64 win32 x64 -" ;;
    *) echo "release: no release platform for target $1" >&2; exit 1 ;;
  esac
}

check() {
  local v; v=$(version)
  [ -n "$v" ] || { echo "release: no [workspace.package] version in Cargo.toml" >&2; exit 1; }
  # The launcher and each platform package it names carry the workspace version.
  node -e '
    const m = require(process.argv[1]), v = process.argv[2];
    const all = { "npm/cli version": m.version, ...m.optionalDependencies };
    const bad = Object.entries(all).filter(([, x]) => x !== v);
    if (bad.length) { console.error("release: versions disagree with Cargo.toml " + v + ":\n" + bad.map(([k, x]) => "  " + x + "  " + k).join("\n")); process.exit(1); }
  ' "$root/npm/cli/package.json" "$v"
  local e; for e in "$(sed -n 's/^  "version": "\(.*\)",$/\1/p' "$root/editors/vscode/package.json")" "$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/editors/zed/extension.toml")"; do
    [ "$e" = "$v" ] || { echo "release: an editor extension is at $e, not $v" >&2; exit 1; }
  done
  echo "$v"
}

native() {
  local v target exe="" name os cpu libc
  v=$(check)
  target=${UDB_TARGET:-$(rustc -vV | sed -n 's/^host: //p')}
  read -r name os cpu libc <<<"$(platform "$target")"
  [ "$os" = win32 ] && exe=".exe"
  cargo build --release --locked -p udb --bin udb --target "$target"
  local bin="$root/target/$target/release/udb$exe"
  mkdir -p "$out/github" "$out/npm"
  if [ "$os" = win32 ]; then
    rm -f "$out/github/udb-$v-$target.zip"
    (cd "$(dirname "$bin")" && 7z a -bso0 "$out/github/udb-$v-$target.zip" "udb$exe")
    (cd "$root" && 7z a -bso0 "$out/github/udb-$v-$target.zip" LICENSE-MIT LICENSE-APACHE)
  else
    tar -czf "$out/github/udb-$v-$target.tar.gz" -C "$(dirname "$bin")" udb -C "$root" LICENSE-MIT LICENSE-APACHE
  fi
  local pkg="$out/npm/udb-$name"
  rm -rf "$pkg" && mkdir -p "$pkg"
  cp "$bin" "$root/LICENSE-MIT" "$root/LICENSE-APACHE" "$pkg/"
  echo "The udb binary for $name. Install $scope/udb instead: it picks this package for your platform." >"$pkg/README.md"
  node -e '
    const [file, name, v, os, cpu, libc, exe] = process.argv.slice(1);
    require("fs").writeFileSync(file, JSON.stringify({
      name, version: v,
      description: "The udb binary for " + os + " " + cpu + ".",
      license: "MIT OR Apache-2.0",
      repository: { type: "git", url: "git+https://github.com/knoxpo/unified-db.git" },
      os: [os], cpu: [cpu], ...(libc === "-" ? {} : { libc: [libc] }),
      files: ["udb" + exe, "README.md", "LICENSE-MIT", "LICENSE-APACHE"],
      publishConfig: { access: "public" },
    }, null, 2) + "\n");
  ' "$pkg/package.json" "$scope/udb-$name" "$v" "$os" "$cpu" "$libc" "$exe"
  (cd "$pkg" && npm pack --silent --pack-destination "$out/npm" >/dev/null)
  rm -rf "$pkg"
  echo "built $target: $(ls "$out/github" | grep -- "-$target\.")"
}

launcher() {
  check >/dev/null
  mkdir -p "$out/npm"
  # The launcher carries the licence texts; they live at the repository root.
  cp "$root/LICENSE-MIT" "$root/LICENSE-APACHE" "$root/npm/cli/"
  (cd "$root/npm/cli" && npm pack --silent --pack-destination "$out/npm" >/dev/null)
  rm -f "$root/npm/cli/LICENSE-MIT" "$root/npm/cli/LICENSE-APACHE"
  echo "packed $(ls "$out/npm" | grep -v -- '-\(darwin\|linux\|win32\)-')"
}


# The VS Code extension as a .vsix, for the GitHub release, the Marketplace and Open VSX.
editors() {
  check >/dev/null
  rm -rf "$out/vscode" && mkdir -p "$out/vscode"
  (cd "$root/editors/vscode" && npm ci --no-audit --no-fund --ignore-scripts >/dev/null &&
    node_modules/.bin/vsce package -o "$out/vscode/" >/dev/null)
  echo "packaged $(ls "$out/vscode")"
}

# Publishes the .vsix to the VS Code Marketplace and Open VSX (OVSX_PAT). In GitHub Actions the
# Marketplace takes the job's OIDC identity through the publisher's trusted publishing policy,
# so no token is stored; elsewhere it takes VSCE_PAT. Neither registry has a dry run: without
# --yes this only shows what the package holds.
extensions() {
  local vsix bin="$root/editors/vscode/node_modules/.bin"; vsix=$(ls "$out"/vscode/*.vsix)
  # vsce and ovsx are the exact versions in editors/vscode/package-lock.json, never fetched here.
  [ -x "$bin/vsce" ] && [ -x "$bin/ovsx" ] || (cd "$root/editors/vscode" && npm ci --no-audit --no-fund --ignore-scripts >/dev/null)
  if [ "${1:-}" != "--yes" ]; then
    "$root/editors/vscode/node_modules/.bin/vsce" ls --packagePath "$vsix" 2>/dev/null | grep -v '^node_modules/' || true
    echo "would publish $(basename "$vsix") to the VS Code Marketplace and Open VSX"
    return
  fi
  local auth=()
  if [ "${GITHUB_ACTIONS:-}" = true ]; then auth=(--oidc)
  else [ -n "${VSCE_PAT:-}" ] || { echo "release: set VSCE_PAT to publish to the VS Code Marketplace from this machine" >&2; exit 1; }
  fi
  [ -n "${OVSX_PAT:-}" ] || { echo "release: set OVSX_PAT to publish to Open VSX" >&2; exit 1; }
  "$bin/vsce" publish ${auth[@]+"${auth[@]}"} --skip-duplicate --packagePath "$vsix"
  "$bin/ovsx" publish --skip-duplicate "$vsix"
}

sums() {
  cp -f "$root/scripts/install.sh" "$out/github/install.sh"
  if ls "$out"/vscode/*.vsix >/dev/null 2>&1; then cp -f "$out"/vscode/*.vsix "$out/github/"; fi
  (cd "$out/github" && rm -f SHA256SUMS && for f in *; do
    if command -v sha256sum >/dev/null 2>&1; then sha256sum "$f"; else shasum -a 256 "$f"; fi
  done >"$out/SHA256SUMS.tmp" && mv "$out/SHA256SUMS.tmp" SHA256SUMS)
  cat "$out/github/SHA256SUMS"
}

smoke() {
  local v prefix; v=$(check); prefix=$(mktemp -d)
  UDB_BASE_URL="file://$out/github" UDB_VERSION="$v" UDB_INSTALL="$prefix" sh "$out/github/install.sh"
  [ "$("$prefix/bin/udb" --version)" = "udb $v" ] || { echo "release: installed udb is not $v" >&2; exit 1; }
  rm -rf "$prefix"
}

publish() {
  local dry="--dry-run" v; v=$(check)
  [ "${1:-}" = "--yes" ] && dry=""
  # A pre-release version goes to the `next` tag.
  local tag=latest; case "$v" in *-*) tag=next ;; esac
  # In the release workflow a real publish is signed with the run's identity.
  local provenance=""
  if [ -z "$dry" ] && [ -n "${GITHUB_ACTIONS:-}" ]; then provenance="--provenance"; fi
  # Platform packages first, so the launcher's optional dependencies resolve once it is out.
  for tarball in "$out"/npm/knoxpo-udb-*-"$v".tgz "$out/npm/knoxpo-udb-$v.tgz"; do
    [ -f "$tarball" ] || { echo "release: missing $tarball" >&2; exit 1; }
    npm publish "$tarball" --access public --tag "$tag" $dry $provenance
  done
}

# Not part of the release workflow yet: docs/releasing.md lists what stands in the way.
crates() {
  local dry="--dry-run"
  [ "${1:-}" = "--yes" ] && dry=""
  # udb depends on udb-schema: cargo publishes the workspace in dependency order.
  (cd "$root" && cargo publish --workspace --locked $dry)
}

case "${1:-}" in
  check) check ;;
  native) native ;;
  npm) launcher ;;
  sums) sums ;;
  smoke) smoke ;;
  publish) publish "${2:-}" ;;
  crates) crates "${2:-}" ;;
  editors) editors ;;
  extensions) extensions "${2:-}" ;;
  *) sed -n '2,15p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
