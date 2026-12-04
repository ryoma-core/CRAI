#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BACKEND_MANIFEST="$ROOT_DIR/backend/Cargo.toml"

if ! command -v cargo >/dev/null 2>&1; then
    echo "[ERROR] cargo was not found in PATH." >&2
    exit 127
fi

echo "== CRAI Backend: dependency resolution and compile check =="
echo "Manifest: $BACKEND_MANIFEST"
echo "The first check uses Cargo's normal online mode so missing crates can be"
echo "downloaded and backend/Cargo.lock can be reconciled with backend/Cargo.toml."
cargo check --manifest-path "$BACKEND_MANIFEST"

echo
echo "== CRAI Backend: locked test suite =="
cargo test --locked --manifest-path "$BACKEND_MANIFEST"

echo
echo "[SUCCESS] CRAI Backend check and tests completed."
echo "Review backend/Cargo.lock with: git diff -- backend/Cargo.lock"
