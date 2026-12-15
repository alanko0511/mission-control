#!/usr/bin/env bash
# Validate the deployment files and the Rust lint policy: policy checks
# (scripts/check_config.py), then `docker compose config`, actionlint, the
# shell linter, the deploy.sh tests, the repo hygiene check
# (scripts/check_hygiene.py) and the tests-touched check
# (scripts/check_tests_touched.py). Tools that
# are not installed are reported as SKIPPED; set CHECK_CONFIG_STRICT=1 (as
# CI does) to fail instead.
set -euo pipefail

cd "$(dirname "$0")/.."
strict=${CHECK_CONFIG_STRICT:-0}
skipped=()

skip() {
  skipped+=("$1")
  echo "SKIPPED: $1"
}

echo "== policy checks"
python3 scripts/check_config.py
scripts/test-check-config.sh

echo "== docker compose config"
if docker compose version >/dev/null 2>&1; then
  compose=(docker compose)
elif command -v docker-compose >/dev/null 2>&1; then
  compose=(docker-compose)
else
  compose=()
fi
if ((${#compose[@]})); then
  # Production: compose.yaml alone with the example env file.
  "${compose[@]}" -f compose.yaml --env-file .env.example config --quiet
  "${compose[@]}" -f compose.yaml --env-file .env.example --profile dump config --quiet
  # Local development: compose.yaml plus the auto-loaded override.
  "${compose[@]}" -f compose.yaml -f compose.override.yaml --env-file .env.example config --quiet
  # The e2e job's stack: standalone, it needs no env file at all (example
  # defaults, no SMB share).
  "${compose[@]}" -f compose.ci.yaml --env-file /dev/null config --quiet
  # A missing secret must stop compose.
  if "${compose[@]}" -f compose.yaml --env-file /dev/null config --quiet 2>/dev/null; then
    echo "FAIL: compose.yaml must refuse to start without the required secrets"
    exit 1
  fi
  echo "compose files are valid"
else
  skip "docker compose (not installed)"
fi

echo "== actionlint"
if command -v actionlint >/dev/null 2>&1; then
  actionlint
  echo "workflows are valid"
else
  skip "actionlint (not installed)"
fi

echo "== shellcheck"
if command -v shellcheck >/dev/null 2>&1; then
  shellcheck scripts/*.sh deploy/*.sh
  echo "shell scripts are clean"
else
  skip "shellcheck (not installed)"
fi

echo "== deploy.sh tests"
scripts/test-deploy.sh

echo "== repo hygiene"
# The checker's tests (synthetic fixtures only), then the check itself over
# this repository; CI passes the private denylist and the PR through env.
scripts/test-hygiene.sh
python3 scripts/check_hygiene.py

echo "== tests touched"
# The checker's tests (synthetic repositories), then the check over the
# change: HYGIENE_BASE_SHA...HYGIENE_HEAD_SHA in CI, locally the branch
# since origin/main plus uncommitted work. No bypass (CONTRIBUTING.md).
scripts/test-tests-touched.sh
python3 scripts/check_tests_touched.py

if ((${#skipped[@]})); then
  echo "Skipped: ${skipped[*]}"
  if [[ $strict == 1 ]]; then
    echo "CHECK_CONFIG_STRICT=1: every tool is required"
    exit 1
  fi
fi
echo "all config checks passed"
