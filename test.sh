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

# This server runs the validation pipeline without network access.
# Do not use --locked here: Cargo must be allowed to reconcile Cargo.lock
# from the locally cached registry when Cargo.toml has changed.
run_step "Backend Cargo Check (offline)" cargo check --offline --manifest-path backend/Cargo.toml

# The HTTP lifecycle contract test requires a provisioned database
# (including project_execution_audit), which is not available on this server.
# Keep the test in the source tree and skip only this test in this environment.
DB_DEPENDENT_TEST="workspace_patch_batch_http_tests::patch_batch_http_contract_preserves_frontend_field_names_through_lifecycle"
record_skip "Backend DB-dependent test: $DB_DEPENDENT_TEST" "database table project_execution_audit is not provisioned on this server"

run_step "Backend Cargo Test (offline; DB-dependent test excluded)" cargo test --offline --manifest-path backend/Cargo.toml -- --skip "$DB_DEPENDENT_TEST"

if command -v sha256sum >/dev/null 2>&1 && [ -f "$LOCKFILE" ]; then
    LOCKFILE_SHA_AFTER="$(sha256sum "$LOCKFILE" | awk '{print $1}')"
    if [ -n "$LOCKFILE_SHA_BEFORE" ] && [ "$LOCKFILE_SHA_BEFORE" != "$LOCKFILE_SHA_AFTER" ]; then
        log "[WARN] backend/Cargo.lock changed during offline dependency resolution."
        log "[WARN] Review the lockfile diff and commit the intended dependency resolution."
        printf '[WARN] backend/Cargo.lock changed during offline dependency resolution; review and commit it.\n' >> "$RESULTS"
    elif [ -z "$LOCKFILE_SHA_BEFORE" ]; then
        log "[WARN] backend/Cargo.lock was created during offline dependency resolution."
        log "[WARN] Review the generated lockfile and commit it if intentional."
        printf '[WARN] backend/Cargo.lock was created during offline dependency resolution; review and commit it.\n' >> "$RESULTS"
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
