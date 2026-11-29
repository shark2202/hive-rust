#!/usr/bin/env bash
# Run the pinned Python original with the arguments rust-anything appends.
# HIVE_UPSTREAM_DIR defaults to the local checkout used for the port.
set -euo pipefail
cd "${HIVE_UPSTREAM_DIR:-/Users/mac/hive}"
exec ./hive "$@"
