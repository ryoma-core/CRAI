#!/usr/bin/env bash
set -uo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT_DIR"

STAMP="$(date +%Y%m%d_%H%M%S)"
LOG_DIR="$ROOT_DIR/test-logs/$STAMP"
mkdir -p "$LOG_DIR"

PIPELINE_LOG="$LOG_DIR/pipeline.log"
RESULTS="$LOG_DIR/results.txt"

TOTAL=0
PASSED=0
FAILED=0
SKIPPED=0

LOCKFILE="$ROOT_DIR/backend/Cargo.lock"
LOCKFILE_SHA_BEFORE=""
if command -v sha256sum >/dev/null 2>&1 && [ -f "$LOCKFILE" ]; then
    LOCKFILE_SHA_BEFORE="$(sha256sum "$LOCKFILE" | awk '{print $1}')"
fi

log() {
    printf '%s\n' "$*" | tee -a "$PIPELINE_LOG"
}

run_step() {
    local name="$1"
    shift

    TOTAL=$((TOTAL + 1))
    local output="$LOG_DIR/step_$(printf '%02d' "$TOTAL").log"

    log ""
    log "========== $name =========="

    "$@" 2>&1 | tee "$output"
    local status=${PIPESTATUS[0]}

    if [ "$status" -eq 0 ]; then
        PASSED=$((PASSED + 1))
        log "[PASS] $name"
        printf '[PASS] %s\n' "$name" >> "$RESULTS"
    else
        FAILED=$((FAILED + 1))
        log "[FAIL] $name (exit=$status)"
        printf '[FAIL] %s (exit=%s)\n' "$name" "$status" >> "$RESULTS"
    fi
}

record_skip() {
    local name="$1"
    local reason="$2"

    SKIPPED=$((SKIPPED + 1))
    log "[SKIP] $name: $reason"
    printf '[SKIP] %s: %s\n' "$name" "$reason" >> "$RESULTS"
}

log "=================================================="
log "CRAI CHECK, TEST AND OCI FRONTEND DOCKER BUILD"
log "Date: $STAMP"
log "Project: $ROOT_DIR"
log "=================================================="

missing=0
for command_name in cargo rustc docker; do
    if command -v "$command_name" >/dev/null 2>&1; then
        log "[OK] $command_name: $(command -v "$command_name")"
    else
        log "[MISSING] $command_name"
        missing=1
    fi
done

if [ "$missing" -ne 0 ]; then
    log "[ABORT] Required host tools are missing."
    exit 2
fi

# Keep Rust compilation within the memory budget of the small OCI instance.
# Test-profile debug symbols and incremental state are unnecessary for CI validation.
export CARGO_BUILD_JOBS="${CRAI_CARGO_BUILD_JOBS:-1}"
export CARGO_INCREMENTAL="${CRAI_CARGO_INCREMENTAL:-0}"

log "[INFO] Cargo build jobs: $CARGO_BUILD_JOBS"
log "[INFO] Cargo incremental: $CARGO_INCREMENTAL"

# Resolve dependencies online. This allows Cargo to download missing crates and
# update backend/Cargo.lock when the manifest and committed lockfile are out of sync.
# The resulting lockfile change is reported below and must be reviewed/committed.
run_step "Backend Cargo Check (online dependency resolution)" cargo check --manifest-path backend/Cargo.toml

# Test binaries are substantially more expensive to compile than cargo check.
# Disable test debug info and limit codegen parallelism to reduce peak RAM usage.
export CARGO_PROFILE_TEST_DEBUG="${CRAI_TEST_DEBUG_INFO:-0}"
export CARGO_PROFILE_TEST_CODEGEN_UNITS="${CRAI_TEST_CODEGEN_UNITS:-16}"
export CARGO_TEST_THREADS="${CRAI_TEST_THREADS:-1}"

log "[INFO] Cargo test debug info: $CARGO_PROFILE_TEST_DEBUG"
log "[INFO] Cargo test codegen units: $CARGO_PROFILE_TEST_CODEGEN_UNITS"
log "[INFO] Rust test threads: $CARGO_TEST_THREADS"

# Run the complete test suite against the exact lockfile produced/validated above.
# Keep network access enabled so uncached crates can be downloaded.
run_step "Backend Cargo Test (locked, memory constrained)" cargo test --locked --manifest-path backend/Cargo.toml -- --test-threads="$CARGO_TEST_THREADS"

if command -v sha256sum >/dev/null 2>&1 && [ -f "$LOCKFILE" ]; then
    LOCKFILE_SHA_AFTER="$(sha256sum "$LOCKFILE" | awk '{print $1}')"
    if [ -n "$LOCKFILE_SHA_BEFORE" ] && [ "$LOCKFILE_SHA_BEFORE" != "$LOCKFILE_SHA_AFTER" ]; then
        log "[WARN] backend/Cargo.lock changed during online dependency resolution."
        log "[WARN] Review the lockfile diff and commit the intended dependency resolution."
        printf '[WARN] backend/Cargo.lock changed during online dependency resolution; review and commit it.\n' >> "$RESULTS"
    elif [ -z "$LOCKFILE_SHA_BEFORE" ]; then
        log "[WARN] backend/Cargo.lock was created during online dependency resolution."
        log "[WARN] Review the generated lockfile and commit it if intentional."
        printf '[WARN] backend/Cargo.lock was created during online dependency resolution; review and commit it.\n' >> "$RESULTS"
    else
        log "[OK] backend/Cargo.lock unchanged."
    fi
fi

run_step "OCI Docker Compose Configuration" docker compose -f compose.oci.yaml config --quiet
run_step "OCI Frontend Docker Image Build" docker compose -f compose.oci.yaml build crai-ui

log ""
log "=================================================="
log "CRAI PIPELINE SUMMARY"
log "=================================================="
log "Total steps : $TOTAL"
log "Passed      : $PASSED"
log "Failed      : $FAILED"
log "Skipped tests: $SKIPPED"
log "Logs        : $LOG_DIR"

if [ "$FAILED" -eq 0 ]; then
    log "[SUCCESS] CRAI CHECK, TEST AND OCI FRONTEND DOCKER BUILD"
    exit 0
fi

log "[FAILED] CRAI PIPELINE"
exit 1
