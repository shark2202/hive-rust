#!/usr/bin/env bash
# Move the pending CI workflow into place. Requires a token with `workflow` scope.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
if [ ! -f docs/ci/ci.yml.pending ]; then
  echo "docs/ci/ci.yml.pending is missing (already activated?)" >&2
  exit 1
fi
mkdir -p .github/workflows
git mv docs/ci/ci.yml.pending .github/workflows/ci.yml
echo "Activated .github/workflows/ci.yml"
echo "Next: git add .github/workflows/ci.yml && git commit -m 'ci: activate workflow' && git push"
