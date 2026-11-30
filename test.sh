#!/usr/bin/env bash
set -uo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT_DIR"

STAMP="$(date -u +%Y%m%d_%H%M%S_UTC)"
LOG_DIR="$ROOT_DIR/test-logs/$STAMP"
mkdir -p "$LOG_DIR"
PIPELINE_LOG="$LOG_DIR/pipeline.log"
RESULTS="$LOG_DIR/results.txt"
: > "$PIPELINE_LOG"
: > "$RESULTS"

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

upload_latest_log() {
    local token="${CRAI_GITLAB_TOKEN:-}"
    local project="${CRAI_GITLAB_PROJECT:-jim186918/CRAI}"
    local branch="${CRAI_GITLAB_BRANCH:-master}"
    local api_base="${CRAI_GITLAB_API_URL:-https://gitlab.com/api/v4}"
    local file_path="OCI-TEST-LATEST.log"
    local encoded_project="${project//\//%2F}"
    local encoded_file_path=""
    local endpoint=""
    local upload_file="$PIPELINE_LOG"
    local temp_upload=""
    local payload_file=""
    local response_file=""
    local response_headers_file=""
    local http_code=""
    local curl_status=0
    local max_bytes=4000000
    local commit_message="chore(test): refresh OCI validation log [skip ci]"

    api_base="${api_base%/}"

    if [ -z "$token" ]; then
        log "[UPLOAD-SKIP] CRAI_GITLAB_TOKEN is not configured; local log: $PIPELINE_LOG"
        return 0
    fi
    if ! command -v curl >/dev/null 2>&1; then
        log "[UPLOAD-FAIL] curl is not installed; local log: $PIPELINE_LOG"
        return 0
    fi
    if ! command -v python3 >/dev/null 2>&1; then
        log "[UPLOAD-FAIL] python3 is required to build and validate the GitLab JSON request; local log: $PIPELINE_LOG"
        return 0
    fi
    if [ ! -r "$PIPELINE_LOG" ]; then
        log "[UPLOAD-FAIL] Pipeline log is missing or unreadable: $PIPELINE_LOG"
        return 0
    fi

    encoded_file_path="$(python3 - "$file_path" <<'PY'
import sys
from urllib.parse import quote
print(quote(sys.argv[1], safe=""))
PY
)" || {
        log "[UPLOAD-FAIL] Could not URL-encode the repository file path."
        return 0
    }
    endpoint="$api_base/projects/$encoded_project/repository/files/$encoded_file_path"

    # Normalize the log to valid UTF-8 before embedding it in JSON. Keep the
    # upload bounded so an unusually large test log cannot create a huge API body.
    temp_upload="$(mktemp)" || {
        log "[UPLOAD-FAIL] Could not create a temporary upload file."
        return 0
    }
    if ! python3 - "$PIPELINE_LOG" "$temp_upload" "$max_bytes" <<'PY'
import sys
source, destination, limit = sys.argv[1], sys.argv[2], int(sys.argv[3])
with open(source, "rb") as stream:
    content = stream.read().decode("utf-8", errors="replace").encode("utf-8")
if len(content) > limit:
    notice = (
        f"[NOTICE] Original log was {len(content)} bytes; "
        f"only the latest {limit} bytes follow.\n"
    ).encode("utf-8")
    content = notice + content[-limit:].decode("utf-8", errors="replace").encode("utf-8")
with open(destination, "wb") as stream:
    stream.write(content)
PY
    then
        log "[UPLOAD-FAIL] Could not prepare a UTF-8 upload copy."
        rm -f "$temp_upload"
        return 0
    fi
    upload_file="$temp_upload"

    payload_file="$(mktemp)" || {
        log "[UPLOAD-FAIL] Could not create a temporary JSON payload."
        rm -f "$temp_upload"
        return 0
    }
    response_file="$(mktemp)" || {
        log "[UPLOAD-FAIL] Could not create a temporary API response file."
        rm -f "$temp_upload" "$payload_file"
        return 0
    }
    response_headers_file="$(mktemp)" || {
        log "[UPLOAD-FAIL] Could not create a temporary API response-header file."
        rm -f "$temp_upload" "$payload_file" "$response_file"
        return 0
    }

    # Verify token acceptance separately from the repository write request.
    local auth_code=""
    : > "$response_file"
    if auth_code="$(curl --silent --show-error --connect-timeout 15 --max-time 30 \
        --output "$response_file" --write-out '%{http_code}' \
        --header "PRIVATE-TOKEN: $token" \
        --header "Accept: application/json" \
        "$api_base/user")"; then
        if [ "$auth_code" != "200" ]; then
            log "[UPLOAD-AUTH-FAIL] GitLab token preflight returned HTTP $auth_code."
            if [ -s "$response_file" ]; then
                sed -n '1,10p' "$response_file" | tee -a "$PIPELINE_LOG"
            fi
            rm -f "$temp_upload" "$payload_file" "$response_file" "$response_headers_file"
            return 0
        fi
        log "[UPLOAD-AUTH-OK] GitLab accepted the configured token (GET /user: HTTP 200)."
    else
        local auth_curl_status=$?
        log "[UPLOAD-AUTH-FAIL] GitLab token preflight transport failed (curl=$auth_curl_status)."
        rm -f "$temp_upload" "$payload_file" "$response_file" "$response_headers_file"
        return 0
    fi

    # GitLab Repository Files API requires a JSON request body. Serialize with
    # Python (never shell-escape log text), then parse the exact bytes again
    # before curl sends them. This catches malformed/truncated JSON locally.
    build_json_payload() {
        python3 - "$upload_file" "$branch" "$commit_message" "$payload_file" <<'PY'
import json
import sys
source, branch, message, destination = sys.argv[1:5]
with open(source, "r", encoding="utf-8", errors="replace") as stream:
    content = stream.read()
payload = {
    "branch": branch,
    "commit_message": message,
    "content": content,
}
with open(destination, "w", encoding="utf-8", newline="") as stream:
    json.dump(payload, stream, ensure_ascii=True, separators=(",", ":"))
    stream.write("\n")
with open(destination, "r", encoding="utf-8") as stream:
    verified = json.load(stream)
if verified != payload:
    raise SystemExit("JSON round-trip validation mismatch")
for key in ("branch", "commit_message", "content"):
    if key not in verified:
        raise SystemExit(f"JSON payload is missing required field: {key}")
PY
    }

    if ! build_json_payload; then
        log "[UPLOAD-FAIL] JSON payload construction or round-trip validation failed."
        rm -f "$temp_upload" "$payload_file" "$response_file"
        return 0
    fi

    local payload_bytes
    payload_bytes="$(wc -c < "$payload_file")"
    log "[UPLOAD] Publishing GitLab file $file_path on branch $branch (JSON payload: $payload_bytes bytes)."

    if http_code="$(curl --silent --show-error --retry 2 --retry-delay 2 \
        --connect-timeout 15 --max-time 120 \
        --output "$response_file" --dump-header "$response_headers_file" --write-out '%{http_code}' \
        --request PUT \
        --header "PRIVATE-TOKEN: $token" \
        --header "Accept: application/json" \
        --header "Content-Type: application/json" \
        --data "@$payload_file" \
        "$endpoint")"; then
        curl_status=0
    else
        curl_status=$?
    fi

    # If the file does not exist, rebuild the JSON with the create commit
    # message and retry once with POST.
    if [ "$curl_status" -eq 0 ] && [ "$http_code" = "404" ]; then
        commit_message="chore(test): add OCI validation log [skip ci]"
        if build_json_payload; then
            : > "$response_file"
            if http_code="$(curl --silent --show-error --connect-timeout 15 --max-time 120 \
                --output "$response_file" --dump-header "$response_headers_file" --write-out '%{http_code}' \
                --request POST \
                --header "PRIVATE-TOKEN: $token" \
                --header "Accept: application/json" \
                --header "Content-Type: application/json" \
                --data "@$payload_file" \
                "$endpoint")"; then
                curl_status=0
            else
                curl_status=$?
            fi
        else
            curl_status=1
            http_code="payload-build-failed"
        fi
    fi

    if [ "$curl_status" -eq 0 ] && [[ "$http_code" =~ ^20[01]$ ]]; then
        log "[UPLOAD-SUCCESS] GitLab published $file_path (HTTP $http_code)."
    else
        log "[UPLOAD-FAIL] GitLab upload failed (curl=$curl_status, HTTP=${http_code:-unknown})."
        if [ -s "$response_headers_file" ]; then
            log "[UPLOAD-RESPONSE-HEADERS] GitLab response headers:"
            sed -n '1,20p' "$response_headers_file" | tee -a "$PIPELINE_LOG"
        fi
        if [ -s "$response_file" ]; then
            log "[UPLOAD-RESPONSE] GitLab API response:"
            sed -n '1,30p' "$response_file" | tee -a "$PIPELINE_LOG"
        fi
        log "[UPLOAD-INFO] Local log retained at $PIPELINE_LOG"
    fi

    rm -f "$temp_upload" "$payload_file" "$response_file" "$response_headers_file"
    return 0
}

finish() {
    local exit_code=$?
    trap - EXIT
    log ""
    log "[EXIT] test.sh exit code: $exit_code"
    upload_latest_log
    exit "$exit_code"
}
trap finish EXIT

run_step() {
    local name="$1"
    shift
    TOTAL=$((TOTAL + 1))
    log ""
    log "========== $name =========="
    "$@" 2>&1 | tee -a "$PIPELINE_LOG"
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
log "Started (UTC): $STAMP"
log "Project: $ROOT_DIR"
log "=================================================="

log ""
log "========== ENVIRONMENT =========="
log "[INFO] Host: $(hostname 2>/dev/null || printf 'unknown')"
log "[INFO] OS: $(uname -a 2>/dev/null || printf 'unknown')"
log "[INFO] Git branch: $(git branch --show-current 2>/dev/null || printf 'unknown')"
log "[INFO] Git commit: $(git rev-parse HEAD 2>/dev/null || printf 'unknown')"
log "[INFO] Git status:"
git status --short 2>&1 | tee -a "$PIPELINE_LOG" || true
if [ -r /etc/os-release ]; then
    sed -n '1,8p' /etc/os-release | tee -a "$PIPELINE_LOG"
fi
if command -v nproc >/dev/null 2>&1; then
    log "[INFO] CPU cores: $(nproc)"
fi
if command -v free >/dev/null 2>&1; then
    free -h 2>&1 | tee -a "$PIPELINE_LOG"
fi
if command -v df >/dev/null 2>&1; then
    df -h "$ROOT_DIR" 2>&1 | tee -a "$PIPELINE_LOG"
fi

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
    log "[ABORT] Required host tools are missing; EXIT handler will attempt upload."
    exit 2
fi

log "[INFO] Cargo: $(cargo --version 2>&1)"
log "[INFO] Rustc: $(rustc --version 2>&1)"
log "[INFO] Docker: $(docker --version 2>&1)"

# Keep Rust compilation within the memory budget of the OCI instance.
export CARGO_BUILD_JOBS="${CRAI_CARGO_BUILD_JOBS:-1}"
export CARGO_INCREMENTAL="${CRAI_CARGO_INCREMENTAL:-0}"
log "[INFO] Cargo build jobs: $CARGO_BUILD_JOBS"
log "[INFO] Cargo incremental: $CARGO_INCREMENTAL"

run_step "Backend Cargo Check (locked, reproducible dependency resolution)" cargo check --locked --manifest-path backend/Cargo.toml

# Keep test compilation and execution memory constrained on OCI.
export CARGO_PROFILE_TEST_DEBUG="${CRAI_TEST_DEBUG_INFO:-0}"
export CARGO_PROFILE_TEST_CODEGEN_UNITS="${CRAI_TEST_CODEGEN_UNITS:-16}"
export CARGO_TEST_THREADS="${CRAI_TEST_THREADS:-1}"
log "[INFO] Cargo test debug info: $CARGO_PROFILE_TEST_DEBUG"
log "[INFO] Cargo test codegen units: $CARGO_PROFILE_TEST_CODEGEN_UNITS"
log "[INFO] Rust test threads: $CARGO_TEST_THREADS"

run_step "Backend Cargo Test (locked, memory constrained)" cargo test --locked --manifest-path backend/Cargo.toml -- --test-threads="$CARGO_TEST_THREADS"

if command -v sha256sum >/dev/null 2>&1 && [ -f "$LOCKFILE" ]; then
    LOCKFILE_SHA_AFTER="$(sha256sum "$LOCKFILE" | awk '{print $1}')"
    if [ -n "$LOCKFILE_SHA_BEFORE" ] && [ "$LOCKFILE_SHA_BEFORE" != "$LOCKFILE_SHA_AFTER" ]; then
        log "[WARN] backend/Cargo.lock changed during online dependency resolution; review and commit the intended change."
    elif [ -z "$LOCKFILE_SHA_BEFORE" ]; then
        log "[WARN] backend/Cargo.lock was created during online dependency resolution; review it before committing."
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
log "Skipped     : $SKIPPED"
log "Local logs  : $LOG_DIR"

if [ "$FAILED" -eq 0 ]; then
    log "[SUCCESS] CRAI CHECK, TEST AND OCI FRONTEND DOCKER BUILD"
    exit 0
fi
log "[FAILED] CRAI PIPELINE"
exit 1
