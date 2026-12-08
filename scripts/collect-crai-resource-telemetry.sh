#!/usr/bin/env bash
set -euo pipefail

PROJECT_ID=""
API_BASE_URL="${CRAI_API_BASE_URL:-http://127.0.0.1:8080}"
INTERVAL_SECONDS="${CRAI_RESOURCE_INTERVAL_SECONDS:-15}"
ONCE=0

usage() {
  echo "Usage: $0 --project-id ID [--api-base-url URL] [--interval-seconds N] [--once]" >&2
}

while (($#)); do
  case "$1" in
    --project-id) PROJECT_ID="${2:?Missing project ID}"; shift 2 ;;
    --api-base-url) API_BASE_URL="${2:?Missing API URL}"; shift 2 ;;
    --interval-seconds) INTERVAL_SECONDS="${2:?Missing interval}"; shift 2 ;;
    --once) ONCE=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) usage; exit 2 ;;
  esac
done

[[ -n "$PROJECT_ID" ]] || { usage; exit 2; }
[[ "$INTERVAL_SECONDS" =~ ^[0-9]+$ ]] && ((INTERVAL_SECONDS >= 5 && INTERVAL_SECONDS <= 3600)) || {
  echo "Interval must be between 5 and 3600 seconds" >&2
  exit 2
}
: "${CRAI_CONTROL_TOKEN:?Set CRAI_CONTROL_TOKEN to a 32-256 character token}"

SCRIPT_DIR="$(cd -- "$(dirname -- "$0")" && pwd)"
PYTHON="${PYTHON:-python3}"
command -v "$PYTHON" >/dev/null 2>&1 || { echo "Python 3.10+ is required" >&2; exit 127; }
"$PYTHON" -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 10) else 1)' || {
  echo "Python 3.10+ is required" >&2
  exit 2
}

if (( ONCE == 1 )); then
  exec "$PYTHON" "$SCRIPT_DIR/Collect-CRAIResourceTelemetry-Linux.py" --project-id "$PROJECT_ID" --api-base-url "$API_BASE_URL" --interval-seconds "$INTERVAL_SECONDS" --once
else
  exec "$PYTHON" "$SCRIPT_DIR/Collect-CRAIResourceTelemetry-Linux.py" --project-id "$PROJECT_ID" --api-base-url "$API_BASE_URL" --interval-seconds "$INTERVAL_SECONDS"
fi
