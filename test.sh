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

run_step "Backend Cargo Check" cargo check --locked --manifest-path backend/Cargo.toml
run_step "Backend Cargo Test" cargo test --locked --manifest-path backend/Cargo.toml
run_step "OCI Docker Compose Configuration" docker compose -f compose.oci.yaml config --quiet
run_step "OCI Frontend Docker Image Build" docker compose -f compose.oci.yaml build crai-ui

log ""
log "=================================================="
log "CRAI PIPELINE SUMMARY"
log "=================================================="
log "Total : $TOTAL"
log "Passed: $PASSED"
log "Failed: $FAILED"
log "Logs  : $LOG_DIR"

if [ "$FAILED" -eq 0 ]; then
    log "[SUCCESS] CRAI CHECK, TEST AND OCI FRONTEND DOCKER BUILD"
    exit 0
fi

log "[FAILED] CRAI PIPELINE"
exit 1
