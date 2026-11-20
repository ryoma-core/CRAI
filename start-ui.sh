#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT_DIR"

IMAGE="crai-frontend-ui:local"
SERVICE="crai-ui"

if ! command -v docker >/dev/null 2>&1; then
    echo "[ERROR] Docker is not installed or not in PATH." >&2
    exit 2
fi

if ! docker info >/dev/null 2>&1; then
    echo "[ERROR] Docker daemon is not running or the current user cannot access it." >&2
    exit 2
fi

if ! docker image inspect "$IMAGE" >/dev/null 2>&1; then
    echo "[ERROR] Image not found: $IMAGE" >&2
    echo "Run ./test.sh first to build the frontend image." >&2
    exit 1
fi

docker compose -f compose.yaml up -d --no-build "$SERVICE"

echo ""
echo "[READY] CRAI frontend UI preview is running."
echo "URL: http://localhost:1869"
echo "LAN: http://<server-ip>:1869"
echo ""
echo "Backend is intentionally disabled. This container is for UI/design review only."
