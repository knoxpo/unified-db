#!/usr/bin/env bash
# Run the same checks on native Linux and containers while retaining their actual context.
set -Eeuo pipefail
export LC_ALL=C

if [[ ${1:-} == --help ]]; then
    cat <<'HELP'
Usage: scripts/linux-validate.sh

Run from any directory in a Linux checkout. Evidence defaults to a fresh
target/linux-validation/<UTC timestamp>-<pid> directory.

Environment:
  UDB_VALIDATION_OUTPUT_DIR     Fresh evidence directory; never overwrite a prior run.
  UDB_CARGO_OFFLINE=1           Use the already-populated Cargo cache.
  UDB_EXECUTION_CONTEXT_LABEL   Optional operator description, recorded without verification.
  FULL10GIB=1                   Also request the opt-in release fixture.
  UDB_10GIB_ROOT                Existing work filesystem for that fixture.
  UDB_10GIB_STORAGE_LABEL       Operator description; it does not prove SSD/flush behavior.
  UDB_SMALL_FIXTURE_ROWS        Optional dedicated release restore-fixture row count.
  UDB_SMALL_FIXTURE_PAYLOAD_BYTES Optional payload size; report records actual logical bytes.
  UDB_SMALL_FIXTURE_ROOT        Optional existing work directory for that smaller fixture.

The fixture performs its own unchanged platform, memory, and disk preflight.
Neither a container run nor a fixture pass certifies a native SSD fault profile.
HELP
    exit 0
fi
if (($# != 0)); then
    printf '%s\n' 'Unexpected arguments; use --help.' >&2
    exit 2
fi

script_directory=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repository=$(CDPATH= cd -- "$script_directory/.." && pwd)
cd -- "$repository"

case ${FULL10GIB:-0} in
    0) full_requested=false ;;
    1) full_requested=true ;;
    *) printf '%s\n' 'FULL10GIB must be 0 or 1.' >&2; exit 2 ;;
esac
case ${UDB_CARGO_OFFLINE:-0} in
    0) offline=() ;;
    1) offline=(--offline) ;;
    *) printf '%s\n' 'UDB_CARGO_OFFLINE must be 0 or 1.' >&2; exit 2 ;;
esac

started=$(date -u '+%Y-%m-%dT%H:%M:%SZ')
run_name=$(date -u '+%Y%m%dT%H%M%SZ')-$$
output=${UDB_VALIDATION_OUTPUT_DIR:-$repository/target/linux-validation/$run_name}
mkdir -p -- "$output"
output=$(CDPATH= cd -- "$output" && pwd)
if [[ -n $(find "$output" -mindepth 1 -maxdepth 1 -print -quit) ]]; then
    printf '%s\n' 'Evidence directory is not empty; choose a fresh UDB_VALIDATION_OUTPUT_DIR.' >&2
    exit 2
fi

overall_exit=0
first_failure=none
current_stage=initialization
full_status=not_requested
source_hash=unavailable
kernel_architecture=unverified
execution_context=unverified
operating_system=unverified
if $full_requested; then full_status=not_run; fi
printf 'stage\texit_code\tstarted_utc\telapsed_seconds\tlog\n' > "$output/stages.tsv"
: > "$output/commands.log"

finish() {
    local exit_status=$?
    trap - EXIT HUP INT TERM
    set +e
    if ((exit_status != 0 && overall_exit == 0)); then
        overall_exit=$exit_status
        first_failure=$current_stage
    fi
    local status=passed
    if ((overall_exit != 0)); then status=failed; fi
    local finished
    finished=$(date -u '+%Y-%m-%dT%H:%M:%SZ')
    # Interpolated fields below are fixed enums, timestamps, hex digests, or integers.
    # Operator labels and paths live in the raw environment log, never unescaped JSON.
    cat > "$output/summary.json" <<JSON
{
  "schema_version": 1,
  "status": "$status",
  "exit_code": $overall_exit,
  "first_failure": "$first_failure",
  "started_utc": "$started",
  "finished_utc": "$finished",
  "operating_system": "$operating_system",
  "kernel_architecture": "$kernel_architecture",
  "execution_context": "$execution_context",
  "native_ssd_flush_profile_verified": false,
  "full10gib_requested": $full_requested,
  "full10gib_status": "$full_status",
  "full10gib_preflight_file": "full-preflight.json",
  "full10gib_result_file": "full10gib.json",
  "restore_fixture_result_file": "restore-fixture.json",
  "source_manifest_sha256": "$source_hash",
  "stage_results": "stages.tsv",
  "environment": "environment.log",
  "source_manifest": "source-sha256.txt",
  "commands": "commands.log",
  "limitations": "Executed software checks only; no bare-metal, SSD flush, or power-loss certification is inferred."
}
JSON
    printf '\nValidation %s; evidence: %s\n' "$status" "$output"
    exit "$overall_exit"
}
trap finish EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

run_stage() {
    local name=$1
    shift
    current_stage=$name
    printf '%s\n' "$name" > "$output/current-stage.txt"
    local step_started start_seconds code
    local -a statuses
    step_started=$(date -u '+%Y-%m-%dT%H:%M:%SZ')
    start_seconds=$SECONDS
    printf '\n[%s] %s\n' "$step_started" "$name"
    printf '%s\t' "$name" >> "$output/commands.log"
    printf '%q ' "$@" >> "$output/commands.log"
    printf '\n' >> "$output/commands.log"
    set +e
    # Functions such as source hashing must retain fail-fast behavior even while
    # the parent collects both pipeline exit codes without aborting the run.
    (set -e; "$@") 2>&1 | tee "$output/$name.log"
    statuses=("${PIPESTATUS[@]}")
    set -e
    code=${statuses[0]}
    if ((code == 0 && statuses[1] != 0)); then code=${statuses[1]}; fi
    printf '%s\t%d\t%s\t%d\t%s.log\n' "$name" "$code" "$step_started" "$((SECONDS - start_seconds))" "$name" >> "$output/stages.tsv"
    if ((code != 0 && overall_exit == 0)); then
        overall_exit=$code
        first_failure=$name
    fi
    last_stage_exit=$code
    return 0
}

check_platform() {
    local system architecture
    system=$(uname -s)
    architecture=$(uname -m)
    printf 'Kernel OS: %s\nKernel architecture: %s\n' "$system" "$architecture"
    [[ $system == Linux ]] || { printf '%s\n' 'Linux is required; no checks will be presented as Linux evidence.' >&2; return 2; }
    for program in cargo rustc sha256sum find sort tee uname date df awk cmp grep; do
        command -v "$program" >/dev/null 2>&1 || { printf 'Missing required Linux tool: %s\n' "$program" >&2; return 2; }
    done
    ulimit -c 0
}

record_environment() {
    printf 'Started UTC: %s\n' "$started"
    printf 'Execution classification: %s (detection is not attestation)\n' "$execution_context"
    printf 'Operator execution label: %s\n' "${UDB_EXECUTION_CONTEXT_LABEL:-unverified}"
    printf 'Operator storage label: %s\n' "${UDB_10GIB_STORAGE_LABEL:-unverified}"
    printf 'FULL10GIB: %s\n' "${FULL10GIB:-0}"
    printf 'Fixture work filesystem: %s\n' "${UDB_10GIB_ROOT:-not requested}"
    printf 'Evidence directory: %s\n' "$output"
    printf 'Cargo target directory: %s\n' "${CARGO_TARGET_DIR:-$repository/target}"
    printf 'Cargo build target: %s\n' "${CARGO_BUILD_TARGET:-native toolchain default}"
    printf 'Rust flags: %s\n' "${RUSTFLAGS:-unset}"
    printf 'Encoded Rust flags: %s\n' "${CARGO_ENCODED_RUSTFLAGS:-unset}"
    printf 'Rust compiler wrapper: %s\n' "${RUSTC_WRAPPER:-unset}"
    printf 'Workspace compiler wrapper: %s\n' "${RUSTC_WORKSPACE_WRAPPER:-unset}"
    printf 'Core size limit: %s\n' "$(ulimit -c)"
    uname -a
    rustc --version --verbose
    cargo --version
    if command -v git >/dev/null 2>&1 && git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
        printf '\nGit revision and status:\n'
        git rev-parse HEAD || true
        git status --short || true
    else
        printf '\nNo Git checkout metadata; source manifest identifies the inputs.\n'
    fi
    for file in /etc/os-release /proc/meminfo /proc/cpuinfo /proc/self/cgroup \
        /sys/fs/cgroup/memory.max /sys/fs/cgroup/memory.current /sys/fs/cgroup/memory.swap.max \
        /sys/fs/cgroup/memory/memory.limit_in_bytes /sys/fs/cgroup/memory/memory.usage_in_bytes \
        /sys/hypervisor/type /sys/class/dmi/id/product_name; do
        printf '\n%s\n' "$file"
        if [[ -r $file ]]; then cat -- "$file"; else printf '%s\n' 'unavailable'; fi
    done
    printf '\nFilesystem usage (KiB):\n'
    df -Pk "$repository" "$output"
    if [[ -n ${UDB_10GIB_ROOT:-} ]]; then df -Pk -- "$UDB_10GIB_ROOT" || true; fi
    if command -v findmnt >/dev/null 2>&1; then
        printf '\nRepository mount:\n'
        findmnt -T "$repository" || true
        if [[ -n ${UDB_10GIB_ROOT:-} ]]; then findmnt -T "$UDB_10GIB_ROOT" || true; fi
    fi
    if command -v lsblk >/dev/null 2>&1; then
        printf '\nVisible block devices (not proof of the underlying host or flush guarantees):\n'
        lsblk -o NAME,TYPE,SIZE,ROTA,FSTYPE,MOUNTPOINTS,MODEL || true
    fi
    if command -v systemd-detect-virt >/dev/null 2>&1; then
        printf '\nVirtualization detector:\n'
        systemd-detect-virt || true
    fi
    if command -v sysctl >/dev/null 2>&1; then
        printf '\nRead-only memory/writeback settings:\n'
        sysctl vm.swappiness vm.dirty_ratio vm.dirty_background_ratio || true
    fi
}

source_manifest() {
    local destination=$1
    local list=$output/source-list.nul
    find crates scripts .github -type f \
        \( -name '*.rs' -o -name 'Cargo.toml' -o -name '*.sh' -o -name '*.yml' -o -name '*.yaml' \) \
        -print0 > "$output/source-list-unsorted.nul"
    sort -z "$output/source-list-unsorted.nul" -o "$list"
    : > "$destination"
    local file
    for file in Cargo.toml Cargo.lock AGENTS.md rust-toolchain.toml rust-toolchain; do
        if [[ -f $file ]]; then sha256sum -- "$file" >> "$destination"; fi
    done
    while IFS= read -r -d '' file; do
        sha256sum -- "$file" >> "$destination"
    done < "$list"
}

check_fixture_result() {
    local file=$1 expected=$2
    [[ -s $file ]] || { printf '%s\n' 'Fixture did not write its required fresh result file.' >&2; return 1; }
    grep -Eq '^[[:space:]]*"status"[[:space:]]*:[[:space:]]*"'"$expected"'"[[:space:]]*,?[[:space:]]*$' "$file" || {
        printf 'Fixture result does not report %s.\n' "$expected" >&2
        return 1
    }
}

export RUST_BACKTRACE=${RUST_BACKTRACE:-1}
export CARGO_TERM_COLOR=never
# Disable database-controlled core payload dumps before any workload starts.
ulimit -c 0
run_stage platform check_platform
if ((last_stage_exit != 0)); then exit "$overall_exit"; fi
operating_system=linux
case $(uname -m) in
    x86_64) kernel_architecture=x86_64 ;;
    aarch64|arm64) kernel_architecture=aarch64 ;;
    *) kernel_architecture=other ;;
esac
if [[ -f /.dockerenv || -f /run/.containerenv ]] \
    || grep -Eq '(docker|kubepods|libpod|containerd)' /proc/self/cgroup 2>/dev/null; then
    execution_context=container_detected
elif command -v systemd-detect-virt >/dev/null 2>&1; then
    if systemd-detect-virt --container --quiet; then execution_context=container_detected
    elif systemd-detect-virt --vm --quiet; then execution_context=virtual_machine_detected
    fi
fi
run_stage environment record_environment
run_stage source_manifest source_manifest "$output/source-sha256.txt"
if ((last_stage_exit != 0)); then exit "$overall_exit"; fi
source_hash=$(sha256sum < "$output/source-sha256.txt")
source_hash=${source_hash%% *}
[[ $source_hash =~ ^[0-9a-f]{64}$ ]] || { printf '%s\n' 'Invalid source-manifest digest.' >&2; exit 2; }

preflight_passed=false
if $full_requested; then
    run_stage full_preflight env UDB_10GIB_PREFLIGHT_ONLY=1 \
        UDB_10GIB_RESULT_FILE="$output/full-preflight.json" \
        cargo test --release --locked "${offline[@]}" --lib -p db-sim \
        large_fixture::linux_reference_10gib_snapshot_restore -- --ignored --exact --nocapture --test-threads=1
    if ((last_stage_exit == 0)); then
        run_stage full_preflight_result check_fixture_result "$output/full-preflight.json" preflight_passed
        if ((last_stage_exit == 0)); then preflight_passed=true; fi
    fi
    if ! $preflight_passed; then full_status=preflight_failed; fi
fi

run_stage formatting cargo fmt --all -- --check
run_stage clippy cargo clippy --workspace --all-targets --locked "${offline[@]}" -- -D warnings
run_stage tests env -u UDB_SMALL_FIXTURE_ROWS -u UDB_SMALL_FIXTURE_PAYLOAD_BYTES \
    -u UDB_SMALL_FIXTURE_ROOT -u UDB_SMALL_FIXTURE_RESULT_FILE \
    cargo test --workspace --locked "${offline[@]}"
run_stage release cargo build --workspace --release --locked "${offline[@]}"
run_stage restore_fixture env UDB_SMALL_FIXTURE_RESULT_FILE="$output/restore-fixture.json" \
    cargo test --release --locked "${offline[@]}" --lib -p db-sim \
    large_fixture::restore_fixture_small -- --exact --nocapture --test-threads=1
if ((last_stage_exit == 0)); then
    run_stage restore_fixture_result check_fixture_result "$output/restore-fixture.json" passed
fi
run_stage catalog cargo run --release --locked "${offline[@]}" -p db-sql --example catalog

if $full_requested && $preflight_passed; then
    if ((overall_exit == 0)); then
        run_stage full10gib env UDB_10GIB_PREFLIGHT_ONLY=0 \
            UDB_10GIB_RESULT_FILE="$output/full10gib.json" \
            cargo test --release --locked "${offline[@]}" --lib -p db-sim \
            large_fixture::linux_reference_10gib_snapshot_restore -- --ignored --exact --nocapture --test-threads=1
        if ((last_stage_exit == 0)); then
            run_stage full10gib_result check_fixture_result "$output/full10gib.json" passed
        fi
        if ((last_stage_exit == 0)); then full_status=passed; else full_status=failed; fi
    else
        full_status=not_run_validation_failed
    fi
fi

run_stage source_unchanged source_manifest "$output/source-after-sha256.txt"
run_stage source_comparison cmp -- "$output/source-sha256.txt" "$output/source-after-sha256.txt"
exit "$overall_exit"
