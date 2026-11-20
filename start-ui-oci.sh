#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT_DIR"

IMAGE="crai-frontend-ui:local"
SERVICE="crai-ui"
COMPOSE_FILE="compose.oci.yaml"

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
    echo "Run ./test.sh first to build the OCI preview image." >&2
    exit 1
fi

echo "[INFO] Recreating the OCI frontend container..."
docker compose -f "$COMPOSE_FILE" up -d --no-build --force-recreate "$SERVICE"

echo ""
echo "[READY] CRAI OCI frontend UI preview is running."
echo "URL: http://localhost:1869"
echo "LAN: http://<server-ip>:1869"
echo ""
echo "This OCI-only preview serves frontend assets; backend API features are unavailable."
