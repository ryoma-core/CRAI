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
SUMMARY_WRITTEN=0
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

    if [ -z "$token" ]; then
        log "[UPLOAD-SKIP] CRAI_GITLAB_TOKEN is not configured; local log: $PIPELINE_LOG"
        return 0
    fi
    if ! command -v python3 >/dev/null 2>&1; then
        log "[UPLOAD-FAIL] python3 is required for the GitLab API request; local log: $PIPELINE_LOG"
        return 0
    fi
    if [ ! -r "$PIPELINE_LOG" ]; then
        log "[UPLOAD-FAIL] Pipeline log is missing or unreadable: $PIPELINE_LOG"
        return 0
    fi

    # Send serialized JSON bytes directly with Python's HTTP client.
    CRAI_GITLAB_TOKEN="$token" \
    CRAI_GITLAB_PROJECT="$project" \
    CRAI_GITLAB_BRANCH="$branch" \
    CRAI_GITLAB_API_URL="$api_base" \
    python3 - "$PIPELINE_LOG" <<'PY' | tee -a "$PIPELINE_LOG"
import json
import os
import sys
import urllib.error
import urllib.parse
import urllib.request

log_path = sys.argv[1]
token = os.environ["CRAI_GITLAB_TOKEN"].strip()
project = os.environ["CRAI_GITLAB_PROJECT"]
branch = os.environ["CRAI_GITLAB_BRANCH"]
api_base = os.environ["CRAI_GITLAB_API_URL"].rstrip("/")
file_path = "OCI-TEST-LATEST.log"
max_bytes = 4_000_000

with open(log_path, "rb") as stream:
    content = stream.read().decode("utf-8", errors="replace")
encoded_content = content.encode("utf-8")
if len(encoded_content) > max_bytes:
    tail = encoded_content[-max_bytes:].decode("utf-8", errors="replace")
    content = (
        f"[NOTICE] Original log exceeded {max_bytes} bytes; latest bytes follow.\n"
        + tail
    )

project_path = urllib.parse.quote(project, safe="")
file_name = urllib.parse.quote(file_path, safe="")
url = f"{api_base}/projects/{project_path}/repository/files/{file_name}"
headers = {
    "PRIVATE-TOKEN": token,
    "Accept": "application/json",
    "Content-Type": "application/json",
    "User-Agent": "CRAI-OCI-Test-Uploader/1.0",
}

def send(method, commit_message):
    payload = {
        "branch": branch,
        "commit_message": commit_message,
        "content": content,
    }
    body = json.dumps(
        payload, ensure_ascii=False, separators=(",", ":")
    ).encode("utf-8")
    if json.loads(body.decode("utf-8")) != payload:
        raise RuntimeError("JSON round-trip validation failed")
    request = urllib.request.Request(
        url, data=body, headers=headers, method=method
    )
    print(
        f"[UPLOAD-REQUEST] method={method} content_type=application/json "
        f"body_bytes={len(body)} endpoint={url}",
        flush=True,
    )
    try:
        with urllib.request.urlopen(request, timeout=120) as response:
            status = response.status
            response_headers = response.headers
            response_body = response.read().decode("utf-8", errors="replace")
    except urllib.error.HTTPError as error:
        status = error.code
        response_headers = error.headers
        response_body = error.read().decode("utf-8", errors="replace")
    except Exception as error:
        print(f"[UPLOAD-TRANSPORT-FAIL] {type(error).__name__}: {error}")
        return None, "", None

    print(f"[UPLOAD-HTTP] {status}")
    for name in ("content-type", "x-request-id", "x-gitlab-meta", "ratelimit-remaining"):
        value = response_headers.get(name)
        if value:
            print(f"[UPLOAD-HEADER] {name}: {value}")
    if response_body:
        print(f"[UPLOAD-RESPONSE] {response_body[:4000]}")
    return status, response_body, response_headers

try:
    status, response_body, _ = send(
        "PUT", "chore(test): refresh OCI validation log [skip ci]"
    )
    # GitLab may report a missing file on PUT as HTTP 400, not HTTP 404.
    missing_file = (status == 404)
    if status == 400:
        try:
            error_payload = json.loads(response_body)
            missing_file = error_payload.get("message") == "A file with this name doesn't exist"
        except (TypeError, ValueError):
            missing_file = False

    if missing_file:
        print("[UPLOAD-INFO] Target file does not exist; retrying with POST create.")
        status, response_body, _ = send(
            "POST", "chore(test): add OCI validation log [skip ci]"
        )
    if status in (200, 201):
        print(f"[UPLOAD-SUCCESS] GitLab published {file_path} (HTTP {status}).")
    elif status is not None:
        print(f"[UPLOAD-FAIL] GitLab rejected upload (HTTP {status}).")
    else:
        print("[UPLOAD-FAIL] GitLab request did not receive an HTTP response.")
except Exception as error:
    print(f"[UPLOAD-FAIL] {type(error).__name__}: {error}")
PY
    return 0
}

finish() {
    local exit_code=$?
    trap - EXIT
    if [ "$SUMMARY_WRITTEN" -ne 1 ]; then
        log "[INCOMPLETE] test.sh exited before writing the final pipeline summary."
        if [ "$exit_code" -eq 0 ]; then
            exit_code=1
        fi
    fi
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
    local metric_file="$LOG_DIR/step-${TOTAL}.time"
    local status=0
    if declare -F "$1" >/dev/null 2>&1; then
        # Run shell functions in the current shell so their PIPESTATUS and
        # lockfile mutations remain observable. Bash's SECONDS provides a
        # low-overhead elapsed-time metric without a subshell/duplicate tee.
        local function_started=$SECONDS
        if "$@"; then
            status=0
        else
            status=$?
        fi
        local function_elapsed=$((SECONDS - function_started))
        log "[METRIC] elapsed_seconds=${function_elapsed} user_seconds=unavailable system_seconds=unavailable peak_rss_kb=unavailable exit_code=${status} (shell function)"
    elif [ -x /usr/bin/time ]; then
        /usr/bin/time -f '[METRIC] elapsed_seconds=%e user_seconds=%U system_seconds=%S peak_rss_kb=%M exit_code=%x' \
            -o "$metric_file" "$@" 2>&1 | tee -a "$PIPELINE_LOG"
        status=${PIPESTATUS[0]}
        if [ -s "$metric_file" ]; then
            cat "$metric_file" | tee -a "$PIPELINE_LOG"
        fi
    elif command -v python3 >/dev/null 2>&1; then
        # OCI images may omit /usr/bin/time. Python's resource module provides
        # child CPU time and peak RSS without changing executable commands.
        python3 -c '
import resource, subprocess, sys, time
started = time.monotonic()
completed = subprocess.run(sys.argv[1:])
usage = resource.getrusage(resource.RUSAGE_CHILDREN)
elapsed = time.monotonic() - started
print(
    "[METRIC] elapsed_seconds={:.3f} user_seconds={:.3f} "
    "system_seconds={:.3f} peak_rss_kb={} exit_code={}".format(
        elapsed, usage.ru_utime, usage.ru_stime, int(usage.ru_maxrss),
        completed.returncode
    ),
    flush=True,
)
sys.exit(completed.returncode)
' "$@" 2>&1 | tee -a "$PIPELINE_LOG"
        status=${PIPESTATUS[0]}
    else
        "$@" 2>&1 | tee -a "$PIPELINE_LOG"
        status=${PIPESTATUS[0]}
        log "[METRIC] per-step resource metrics unavailable (/usr/bin/time and python3 not found)"
    fi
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

# 환경변수가 없고 터미널에서 직접 실행한 경우 한국어 선택 메뉴를 표시한다.
# 기본값을 대입하기 전에 환경변수의 명시적 설정 여부를 확인한다.
SHOW_TEST_MENU=0
# Interactive selection is opt-in only. A plain ./test.sh always runs the full suite.
if [ "${CRAI_TEST_INTERACTIVE:-0}" = "1" ] && [ -t 0 ] && [ -z "${CRAI_TEST_GROUP+x}" ] && [ -z "${CRAI_TEST_MODE+x}" ]; then
    SHOW_TEST_MENU=1
fi

# 기본 실행은 전체 검증이다. 빠른 개발 검증은 CRAI_TEST_MODE=fast ./test.sh로 명시한다.
CRAI_TEST_MODE="${CRAI_TEST_MODE:-full}"
CRAI_TEST_FILTER="${CRAI_TEST_FILTER:-}"
CRAI_TEST_GROUP="${CRAI_TEST_GROUP:-all}"

if [ "$SHOW_TEST_MENU" -eq 1 ]; then
    while true; do
        printf '\n'
        printf '%s\n' '========== CRAI 테스트 메뉴 =========='
        printf '%s\n' '  1) 전체 검증 (Backend/Agent/SDK/Python/Frontend/Docker)'
        printf '%s\n' '  2) Backend Cargo Check'
        printf '%s\n' '  3) Backend Unit Tests'
        printf '%s\n' '  4) Backend Integration Tests'
        printf '%s\n' '  5) Asset Agent Python QA'
        printf '%s\n' '  6) Docker Compose 설정 검사'
        printf '%s\n' '  7) Frontend Docker Build'
        printf '%s\n' '  8) 전체 회귀 검증 (Rust 전체 테스트 포함)'
        printf '%s\n' '  0) 종료'
        printf '%s' '실행할 항목을 선택하세요 [0-8]: '

        if ! IFS= read -r choice; then
            printf '\n%s\n' '[INFO] 입력이 종료되어 테스트를 시작하지 않습니다.'
            exit 0
        fi

        case "$choice" in
            1) CRAI_TEST_GROUP="all"; CRAI_TEST_MODE="full"; break ;;
            2) CRAI_TEST_GROUP="backend-check"; CRAI_TEST_MODE="fast"; break ;;
            3) CRAI_TEST_GROUP="backend-unit"; CRAI_TEST_MODE="fast"; break ;;
            4) CRAI_TEST_GROUP="backend-integration"; CRAI_TEST_MODE="fast"; break ;;
            5) CRAI_TEST_GROUP="asset-python"; CRAI_TEST_MODE="fast"; break ;;
            6) CRAI_TEST_GROUP="docker-config"; CRAI_TEST_MODE="fast"; break ;;
            7) CRAI_TEST_GROUP="frontend-docker"; CRAI_TEST_MODE="fast"; break ;;
            8) CRAI_TEST_GROUP="all"; CRAI_TEST_MODE="full"; break ;;
            0) printf '%s\n' '[INFO] 테스트를 종료합니다.'; exit 0 ;;
            *) printf '%s\n' '[WARN] 올바른 번호를 입력하세요.' ;;
        esac
    done
fi

missing=0
required_commands=()
if [ "$CRAI_TEST_GROUP" = "all" ] || [[ "$CRAI_TEST_GROUP" == backend-* ]]; then required_commands+=(cargo rustc); fi
for command_name in "${required_commands[@]}"; do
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
if command -v docker >/dev/null 2>&1; then
    log "[INFO] Docker: $(docker --version 2>&1)"
else
    log "[INFO] Docker unavailable; container validation steps will be recorded as skipped."
fi

# Keep Rust compilation within the memory budget of the OCI instance.
# Full validation is the default. Use fast only for an explicitly shortened development pass.
case "$CRAI_TEST_MODE" in
    fast|targeted|full) ;;
    *)
        log "[ERROR] Invalid CRAI_TEST_MODE='$CRAI_TEST_MODE' (expected fast, targeted, or full)."
        exit 2
        ;;
esac
case "$CRAI_TEST_GROUP" in
    all|backend-check|backend-unit|backend-integration|backend-release|asset-python|docker-config|frontend-docker) ;;
    *) log "[ERROR] Invalid CRAI_TEST_GROUP=$CRAI_TEST_GROUP"; exit 2 ;;
esac
run_group() { [ "$CRAI_TEST_GROUP" = "all" ] || [ "$CRAI_TEST_GROUP" = "$1" ]; }

# Keep one compiler job on the 1 GiB OCI host; incremental builds reuse artifacts.
export CARGO_BUILD_JOBS="${CRAI_CARGO_BUILD_JOBS:-1}"
export CARGO_INCREMENTAL="${CRAI_CARGO_INCREMENTAL:-1}"
log "[INFO] Test mode: $CRAI_TEST_MODE"
log "[INFO] Test group: $CRAI_TEST_GROUP"
log "[INFO] Cargo build jobs: $CARGO_BUILD_JOBS"
log "[INFO] Cargo incremental: $CARGO_INCREMENTAL"
if [ "$CRAI_TEST_MODE" = "targeted" ] && [ -z "$CRAI_TEST_FILTER" ]; then
    log "[ERROR] CRAI_TEST_MODE=targeted requires CRAI_TEST_FILTER (a Rust test-name substring)."
    exit 2
fi

backend_cargo_check_with_lock_recovery() {
    local manifest="$ROOT_DIR/backend/Cargo.toml"
    local lockfile="$ROOT_DIR/backend/Cargo.lock"
    local backup="$LOG_DIR/Cargo.lock.before-resolution"

    log "[INFO] First, verify the committed dependency lockfile."
    cargo check --locked --manifest-path "$manifest" 2>&1 | tee -a "$PIPELINE_LOG"
    local locked_status=${PIPESTATUS[0]}
    if [ "$locked_status" -eq 0 ]; then
        log "[OK] Cargo.lock is consistent with Cargo.toml."
        return 0
    fi
    if ! grep -Fq "because --locked was passed to prevent this" "$PIPELINE_LOG"; then
        log "[ERROR] cargo check --locked failed for a reason other than a lockfile update."
        return "$locked_status"
    fi
    log "[WARN] Cargo.lock is stale. Starting automatic lockfile diagnosis and resolution."

    if [ -f "$lockfile" ]; then
        cp "$lockfile" "$backup" || {
            log "[ERROR] Could not back up backend/Cargo.lock to $backup"
            return 1
        }
        log "[INFO] Lockfile backup: $backup"
    else
        log "[WARN] backend/Cargo.lock does not exist; Cargo will generate it."
    fi

    log "[INFO] Running cargo check without --locked to resolve dependencies and update Cargo.lock."
    cargo check --manifest-path "$manifest" 2>&1 | tee -a "$PIPELINE_LOG"
    local resolve_status=${PIPESTATUS[0]}
    if [ "$resolve_status" -ne 0 ]; then
        log "[ERROR] Cargo dependency resolution/check failed (exit=$resolve_status)."
        return "$resolve_status"
    fi

    log "[INFO] Cargo.lock diff after dependency resolution:"
    if [ -f "$lockfile" ]; then
        if [ -f "$backup" ]; then
            diff -u "$backup" "$lockfile" 2>&1 | tee -a "$PIPELINE_LOG" || true
        else
            sed -n '1,240p' "$lockfile" | tee -a "$PIPELINE_LOG"
        fi
    else
        log "[ERROR] Cargo completed without producing backend/Cargo.lock."
        return 1
    fi

    log "[INFO] Git status after lockfile resolution:"
    git status --short 2>&1 | tee -a "$PIPELINE_LOG" || true
    log "[INFO] Git diff -- backend/Cargo.lock:"
    git diff -- backend/Cargo.lock 2>&1 | tee -a "$PIPELINE_LOG" || true

    log "[INFO] Rechecking reproducibility with --locked."
    cargo check --locked --manifest-path "$manifest" 2>&1 | tee -a "$PIPELINE_LOG"
    local verify_status=${PIPESTATUS[0]}
    if [ "$verify_status" -ne 0 ]; then
        log "[ERROR] Cargo.lock resolution did not produce a reproducible locked check."
        return "$verify_status"
    fi

    log "[OK] Dependency lockfile resolved and cargo check --locked passed."
    return 0
}

publish_rust_formatting_and_lockfiles() {
    if [ "$CRAI_TEST_GROUP" != "all" ] || [ "$CRAI_TEST_MODE" != "full" ]; then
        log "[INFO] Rust format normalization is limited to full all-domain runs."
        return 0
    fi
    if ! command -v cargo >/dev/null 2>&1 || ! command -v python3 >/dev/null 2>&1; then
        log "[ERROR] cargo and python3 are required for Rust format normalization."
        return 1
    fi
    if [ -z "${CRAI_GITLAB_TOKEN:-}" ]; then
        log "[ERROR] CRAI_GITLAB_TOKEN is required to publish formatter and lockfile changes."
        return 1
    fi
    if ! git diff --quiet || ! git diff --cached --quiet; then
        log "[ERROR] Tracked working-tree changes exist before formatting; refusing to mix user edits with formatter output."
        return 1
    fi

    log "[INFO] Generate package lockfiles for standalone Rust packages."
    cargo generate-lockfile --manifest-path "$ROOT_DIR/asset-agent/Cargo.toml" 2>&1 | tee -a "$PIPELINE_LOG" || return "${PIPESTATUS[0]}"
    cargo generate-lockfile --manifest-path "$ROOT_DIR/game-e2e-sdk/Cargo.toml" 2>&1 | tee -a "$PIPELINE_LOG" || return "${PIPESTATUS[0]}"

    log "[INFO] Apply rustfmt to Backend, Asset Agent, and Game E2E SDK."
    cargo fmt --manifest-path "$ROOT_DIR/backend/Cargo.toml" --all 2>&1 | tee -a "$PIPELINE_LOG" || return "${PIPESTATUS[0]}"
    cargo fmt --manifest-path "$ROOT_DIR/asset-agent/Cargo.toml" --all 2>&1 | tee -a "$PIPELINE_LOG" || return "${PIPESTATUS[0]}"
    cargo fmt --manifest-path "$ROOT_DIR/game-e2e-sdk/Cargo.toml" --all 2>&1 | tee -a "$PIPELINE_LOG" || return "${PIPESTATUS[0]}"

    local changed_files
    changed_files="$(git diff --name-only)"
    local lock_files=()
    for lockfile in asset-agent/Cargo.lock game-e2e-sdk/Cargo.lock; do
        if [ -f "$ROOT_DIR/$lockfile" ] && ! git ls-files --error-unmatch "$lockfile" >/dev/null 2>&1; then
            lock_files+=("$lockfile")
        fi
    done

    if [ -z "$changed_files" ] && [ "${#lock_files[@]}" -eq 0 ]; then
        log "[OK] Rust sources are already formatted and standalone package lockfiles are committed."
        return 0
    fi

    local format_manifest="$LOG_DIR/rust-format-files.txt"
    : > "$format_manifest"
    if [ -n "$changed_files" ]; then
        printf '%s\n' "$changed_files" >> "$format_manifest"
    fi
    if [ "${#lock_files[@]}" -gt 0 ]; then
        printf '%s\n' "${lock_files[@]}" >> "$format_manifest"
    fi

    log "[INFO] Publish formatter-only source changes and package lockfiles to GitLab master."
    CRAI_GITLAB_TOKEN="$CRAI_GITLAB_TOKEN" \
    CRAI_GITLAB_PROJECT="${CRAI_GITLAB_PROJECT:-jim186918/CRAI}" \
    CRAI_GITLAB_BRANCH="${CRAI_GITLAB_BRANCH:-master}" \
    CRAI_GITLAB_API_URL="${CRAI_GITLAB_API_URL:-https://gitlab.com/api/v4}" \
    python3 - "$ROOT_DIR" "$format_manifest" <<'PY' | tee -a "$PIPELINE_LOG"
import json
import os
import pathlib
import sys
import urllib.error
import urllib.parse
import urllib.request

root = pathlib.Path(sys.argv[1])
manifest = pathlib.Path(sys.argv[2])
token = os.environ["CRAI_GITLAB_TOKEN"].strip()
project = urllib.parse.quote(os.environ["CRAI_GITLAB_PROJECT"], safe="")
branch = os.environ["CRAI_GITLAB_BRANCH"]
api_base = os.environ["CRAI_GITLAB_API_URL"].rstrip("/")
actions = []
for raw in manifest.read_text(encoding="utf-8").splitlines():
    path = raw.strip()
    if not path:
        continue
    if not path.endswith(".rs") and path not in ("asset-agent/Cargo.lock", "game-e2e-sdk/Cargo.lock"):
        raise SystemExit(f"Refusing unexpected formatter action: {path}")
    file_path = root / path
    if not file_path.is_file():
        raise SystemExit(f"Formatter output is missing: {path}")
    tracked = path not in ("asset-agent/Cargo.lock", "game-e2e-sdk/Cargo.lock")
    actions.append({
        "action": "update" if tracked else "create",
        "file_path": path,
        "content": file_path.read_text(encoding="utf-8"),
    })
if not actions:
    raise SystemExit("No formatter or lockfile actions to publish")
payload = {
    "branch": branch,
    "commit_message": "style: normalize Rust formatting and lock package dependencies [skip ci]",
    "actions": actions,
}
body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
request = urllib.request.Request(
    f"{api_base}/projects/{project}/repository/commits",
    data=body,
    headers={
        "PRIVATE-TOKEN": token,
        "Accept": "application/json",
        "Content-Type": "application/json",
        "User-Agent": "CRAI-Rust-Format-Publisher/1.0",
    },
    method="POST",
)
try:
    with urllib.request.urlopen(request, timeout=180) as response:
        result = json.loads(response.read().decode("utf-8"))
except urllib.error.HTTPError as error:
    details = error.read().decode("utf-8", errors="replace")
    print(f"[FORMAT-PUBLISH-FAIL] HTTP {error.code}: {details}")
    raise SystemExit(1)
print(f"[FORMAT-PUBLISH-SUCCESS] commit={result.get('id')} actions={len(actions)}")
PY
    local publish_status=${PIPESTATUS[0]}
    if [ "$publish_status" -ne 0 ]; then
        log "[ERROR] Could not publish formatter changes. Local formatting changes are preserved for inspection."
        return "$publish_status"
    fi

    if [ -n "$changed_files" ]; then
        # The API commit now owns these exact formatting changes.
        while IFS= read -r file; do
            [ -n "$file" ] && git restore --worktree -- "$file"
        done <<< "$changed_files"
    fi
    for lockfile in "${lock_files[@]}"; do
        rm -f "$ROOT_DIR/$lockfile"
    done
    git pull --ff-only origin master 2>&1 | tee -a "$PIPELINE_LOG" || return "${PIPESTATUS[0]}"
    log "[INFO] Source checkout refreshed to GitLab master: $(git rev-parse --short HEAD)"
}

if [ "$CRAI_TEST_GROUP" = "all" ] && [ "$CRAI_TEST_MODE" = "full" ]; then
    run_step "Rust Formatting Normalization and Lockfile Publication" publish_rust_formatting_and_lockfiles
fi

if [ "$CRAI_TEST_GROUP" = "backend-release" ]; then
    # Exercise the optimized production profile explicitly without forcing every
    # memory-constrained full-suite run to compile a second artifact profile.
    export CARGO_PROFILE_RELEASE_DEBUG="${CRAI_CARGO_RELEASE_DEBUG:-0}"
    export CARGO_PROFILE_RELEASE_CODEGEN_UNITS="${CRAI_CARGO_RELEASE_CODEGEN_UNITS:-16}"
    log "[INFO] Cargo release debug info: $CARGO_PROFILE_RELEASE_DEBUG"
    log "[INFO] Cargo release codegen units: $CARGO_PROFILE_RELEASE_CODEGEN_UNITS"
    run_step "Backend Cargo Release Build (locked production profile)" cargo build --release --locked --manifest-path "$ROOT_DIR/backend/Cargo.toml"
fi

if run_group backend-check; then
    # Check the production binary in every mode; cargo test compiles a test
    # harness and is not a substitute for checking the non-test target.
    run_step "Backend Cargo Check (automatic lockfile diagnosis and reproducible check)" backend_cargo_check_with_lock_recovery
    run_step "Backend Rust Formatting" cargo fmt --manifest-path "$ROOT_DIR/backend/Cargo.toml" --all -- --check
else
    record_skip "Backend Cargo Check and Formatting" "group $CRAI_TEST_GROUP selected"
fi

# Keep test compilation and execution memory constrained on OCI.
export CARGO_PROFILE_TEST_DEBUG="${CRAI_TEST_DEBUG_INFO:-0}"
export CARGO_PROFILE_TEST_CODEGEN_UNITS="${CRAI_TEST_CODEGEN_UNITS:-16}"
export CARGO_TEST_THREADS="${CRAI_TEST_THREADS:-1}"
log "[INFO] Cargo test debug info: $CARGO_PROFILE_TEST_DEBUG"
log "[INFO] Cargo test codegen units: $CARGO_PROFILE_TEST_CODEGEN_UNITS"
log "[INFO] Rust test threads: $CARGO_TEST_THREADS"

if [ "$CRAI_TEST_GROUP" = "all" ]; then
    if [ "$CRAI_TEST_MODE" = "full" ]; then
        run_step "Backend Cargo Test (all targets, full suite, locked)" cargo test --locked --manifest-path "$ROOT_DIR/backend/Cargo.toml" --all-targets -- --test-threads="$CARGO_TEST_THREADS"
    elif [ "$CRAI_TEST_MODE" = "targeted" ]; then
        log "[INFO] Running Rust tests matching filter: $CRAI_TEST_FILTER"
        run_step "Backend Cargo Test (targeted: $CRAI_TEST_FILTER)" cargo test --locked --manifest-path backend/Cargo.toml "$CRAI_TEST_FILTER" -- --test-threads="$CARGO_TEST_THREADS"
    else
        record_skip "Backend Cargo Test (full Rust suite)" "fast mode; use CRAI_TEST_MODE=full ./test.sh before release"
    fi
elif [ "$CRAI_TEST_GROUP" = "backend-unit" ]; then
    run_step "Backend Rust Unit Tests" cargo test --locked --manifest-path backend/Cargo.toml --bin crai-backend -- --test-threads="$CARGO_TEST_THREADS"
elif [ "$CRAI_TEST_GROUP" = "backend-integration" ]; then
    run_step "Backend Rust Integration Tests" cargo test --locked --manifest-path "$ROOT_DIR/backend/Cargo.toml" --test fault_recovery -- --test-threads="$CARGO_TEST_THREADS"
else
    record_skip "Backend Cargo Test" "group $CRAI_TEST_GROUP selected"
fi

# These are separate Rust packages, not members of the Backend manifest.
if [ "$CRAI_TEST_GROUP" = "all" ] && [ "$CRAI_TEST_MODE" = "full" ]; then
    run_step "Asset Agent Rust Formatting" cargo fmt --manifest-path "$ROOT_DIR/asset-agent/Cargo.toml" --all -- --check
    if [ -f "$ROOT_DIR/asset-agent/Cargo.lock" ]; then
        run_step "Asset Agent Cargo Test (all targets, locked)" cargo test --locked --manifest-path "$ROOT_DIR/asset-agent/Cargo.toml" --all-targets -- --test-threads="$CARGO_TEST_THREADS"
    else
        log "[WARN] asset-agent/Cargo.lock is not committed; Cargo will resolve dependencies for this run."
        run_step "Asset Agent Cargo Test (all targets, unlocked manifest)" cargo test --manifest-path "$ROOT_DIR/asset-agent/Cargo.toml" --all-targets -- --test-threads="$CARGO_TEST_THREADS"
    fi
    run_step "Game E2E SDK Rust Formatting" cargo fmt --manifest-path "$ROOT_DIR/game-e2e-sdk/Cargo.toml" --all -- --check
    if [ -f "$ROOT_DIR/game-e2e-sdk/Cargo.lock" ]; then
        run_step "Game E2E SDK Cargo Test (all targets, locked)" cargo test --locked --manifest-path "$ROOT_DIR/game-e2e-sdk/Cargo.toml" --all-targets -- --test-threads="$CARGO_TEST_THREADS"
    else
        log "[WARN] game-e2e-sdk/Cargo.lock is not committed; Cargo will resolve dependencies for this run."
        run_step "Game E2E SDK Cargo Test (all targets, unlocked manifest)" cargo test --manifest-path "$ROOT_DIR/game-e2e-sdk/Cargo.toml" --all-targets -- --test-threads="$CARGO_TEST_THREADS"
    fi
else
    record_skip "Asset Agent Rust suite" "full all-domain mode not selected"
    record_skip "Game E2E SDK Rust suite" "full all-domain mode not selected"
fi

if run_group asset-python && command -v python3 >/dev/null 2>&1 && [ -d "$ROOT_DIR/asset-agent/tests" ]; then
    run_step "Asset Agent Python QA Unit Tests" python3 -m unittest discover -s asset-agent/tests -p 'test_*.py'
else
    record_skip "Asset Agent Python QA Unit Tests" "group not selected, python3 or asset-agent/tests unavailable"
fi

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

if run_group docker-config; then
    if command -v docker >/dev/null 2>&1; then
        run_step "OCI Docker Compose Configuration" docker compose -f compose.oci.yaml config --quiet
    else
        record_skip "OCI Docker Compose Configuration" "docker is not installed on this host"
    fi
else
    record_skip "OCI Docker Compose Configuration" "group $CRAI_TEST_GROUP selected"
fi
if run_group frontend-docker; then
    if command -v docker >/dev/null 2>&1; then
        run_step "OCI Frontend Docker Image Build" docker compose -f compose.oci.yaml build crai-ui
    else
        record_skip "OCI Frontend Docker Image Build" "docker is not installed on this host"
    fi
else
    record_skip "OCI Frontend Docker Image Build" "group $CRAI_TEST_GROUP selected"
fi

log ""
shell_syntax_check() {
    local failed=0
    local file
    while IFS= read -r -d '' file; do
        if ! bash -n "$file" 2>&1 | tee -a "$PIPELINE_LOG"; then
            log "[ERROR] Bash syntax validation failed: $file"
            failed=1
        fi
    done < <(find "$ROOT_DIR" -type f -name '*.sh' \
        -not -path "$ROOT_DIR/.git/*" \
        -not -path "*/target/*" \
        -not -path "*/node_modules/*" \
        -not -path "*/.venv/*" -print0)
    return "$failed"
}

run_step "Bash Script Syntax Validation" shell_syntax_check

if command -v pwsh >/dev/null 2>&1; then
    run_step "PowerShell Script Syntax Validation" pwsh -NoLogo -NoProfile -File "$ROOT_DIR/scripts/Test-CraiPowerShellSyntax.ps1" -RepositoryRoot "$ROOT_DIR"
else
    record_skip "PowerShell Script Syntax Validation" "pwsh is unavailable on this OCI host; run the Windows acceptance runner on Windows"
fi

run_step "Git Diff Whitespace Validation" git diff --check HEAD

log "=================================================="
log "CRAI PIPELINE SUMMARY"
log "=================================================="
log "Total steps : $TOTAL"
log "Passed      : $PASSED"
log "Failed      : $FAILED"
log "Skipped     : $SKIPPED"
log "Local logs  : $LOG_DIR"
SUMMARY_WRITTEN=1

if [ "$FAILED" -eq 0 ]; then
    if [ "$SKIPPED" -gt 0 ]; then
        log "[PASS-WITH-SKIPS] All selected checks passed; skipped=$SKIPPED. This is not a full-suite validation."
    else
        log "[SUCCESS] CRAI CHECK, TEST AND OCI FRONTEND DOCKER BUILD"
    fi
    exit 0
fi
log "[FAILED] CRAI PIPELINE"
exit 1
