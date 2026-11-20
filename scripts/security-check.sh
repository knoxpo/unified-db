#!/bin/sh
# Check the exact lockfile and generate release dependency inventories without
# installing tools globally or writing SBOM files beside tracked Cargo manifests.
set -eu

script_directory=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
repository=$(CDPATH= cd -- "$script_directory/.." && pwd)
audit_bin=${CARGO_AUDIT_BIN:-cargo-audit}
cyclonedx_bin=${CARGO_CYCLONEDX_BIN:-cargo-cyclonedx}
advisory_db=${RUSTSEC_DB:-${TMPDIR:-/tmp}/unified-db-rustsec-db}
output=${SECURITY_OUTPUT_DIR:-$repository/target/security}

command -v "$audit_bin" >/dev/null 2>&1 || {
    echo "cargo-audit is required; see specs/security-audit.md" >&2
    exit 2
}
command -v "$cyclonedx_bin" >/dev/null 2>&1 || {
    echo "cargo-cyclonedx is required; see specs/security-audit.md" >&2
    exit 2
}
mkdir -p "$output"
output=$(CDPATH= cd -- "$output" && pwd)

"$audit_bin" --version > "$output/audit-tool-version.txt"
"$cyclonedx_bin" cyclonedx --version > "$output/sbom-tool-version.txt"
audit_result=0
if [ "${AUDIT_NO_FETCH:-0}" = 1 ]; then
    "$audit_bin" audit --file "$repository/Cargo.lock" --db "$advisory_db" --no-fetch --deny warnings --format json > "$output/audit.json" || audit_result=$?
else
    "$audit_bin" audit --file "$repository/Cargo.lock" --db "$advisory_db" --deny warnings --format json > "$output/audit.json" || audit_result=$?
fi

scratch=$(mktemp -d "${TMPDIR:-/tmp}/unified-db-security.XXXXXX")
trap 'rm -rf "$scratch"' 0 HUP INT TERM
cp "$repository/Cargo.toml" "$repository/Cargo.lock" "$scratch/"
cp -R "$repository/crates" "$scratch/crates"
if [ -f "$repository/rust-toolchain.toml" ]; then cp "$repository/rust-toolchain.toml" "$scratch/"; fi
# The generator writes one BOM beside each manifest. A disposable source copy
# keeps generated files out of the checkout and preserves the locked graph.
if "$cyclonedx_bin" cyclonedx --manifest-path "$scratch/Cargo.toml" --format json --spec-version 1.6 --target all --all-features --license-strict --license-accept-named UNLICENSED 2> "$output/sbom.log"; then
    cat "$output/sbom.log" >&2
else
    cat "$output/sbom.log" >&2
    exit 2
fi
cmp -s "$repository/Cargo.lock" "$scratch/Cargo.lock" || {
    echo "SBOM metadata resolution changed Cargo.lock; refusing an unlocked inventory" >&2
    exit 2
}
for bom in "$scratch"/crates/*/*.cdx.json; do
    [ -f "$bom" ] || { echo "no SBOM files generated" >&2; exit 2; }
    cp "$bom" "$output/"
done

cargo run --manifest-path "$repository/Cargo.toml" --locked --quiet \
    -p db-admin --bin security-evidence -- \
    "$repository/Cargo.lock" "$output" "$advisory_db" "$audit_result"
exit "$audit_result"
