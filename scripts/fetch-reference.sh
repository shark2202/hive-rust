#!/usr/bin/env bash
# Rebuild the read-only Python reference snapshot at the pinned commit.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
COMMIT="530c47564a624af8c4731dc978a65b9820cbc6e5"
URL="${HIVE_UPSTREAM_URL:-https://github.com/aden-hive/hive.git}"
DEST="$ROOT/reference"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

git clone --filter=blob:none --no-checkout "$URL" "$tmp/hive"
git -C "$tmp/hive" checkout --detach "$COMMIT"

mkdir -p "$DEST"
rsync -a --delete \
  --exclude '__pycache__' --exclude '.venv' --exclude '.pytest_cache' \
  "$tmp/hive/core/framework/" "$DEST/framework/"
rsync -a --delete --exclude '__pycache__' "$tmp/hive/core/hive/" "$DEST/hive/"
rsync -a --delete --exclude '__pycache__' "$tmp/hive/core/tests/" "$DEST/tests/"
cp "$tmp/hive/core/pyproject.toml" "$DEST/pyproject.toml"
cp "$tmp/hive/core/conftest.py" "$DEST/conftest.py"

cd "$DEST"
shasum -a 256 -c MANIFEST.sha256 >/dev/null
echo "reference snapshot rebuilt and verified: $COMMIT"
