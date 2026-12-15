#!/usr/bin/env bash
# Tests for rules in scripts/check_config.py: each case copies the
# deployment files into a temp tree, changes one thing and runs the policy
# checks against it (CHECK_CONFIG_ROOT). Run directly or through
# scripts/check-config.sh.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

passed=0
failed=0

# --- fixture -----------------------------------------------------------------

TREE=$WORK/case/tree
WORKFLOW=$TREE/.github/workflows/pipeline.yml

setup() {
  rm -rf "$WORK/case"
  mkdir -p "$TREE/.github/workflows"
  cp "$ROOT/compose.yaml" "$ROOT/compose.override.yaml" "$ROOT/Dockerfile" \
    "$ROOT/.dockerignore" "$ROOT/.env.example" "$TREE/"
  cp "$ROOT/.github/workflows/pipeline.yml" "$WORKFLOW"
  ln -s "$ROOT/src" "$TREE/src"
}

run() { CHECK_CONFIG_ROOT=$TREE python3 "$ROOT/scripts/check_config.py" >"$WORK/case/out" 2>&1; }
output() { cat "$WORK/case/out"; }

# add_step <yaml>: append a step (indented as in the config job) to the
# config job's steps.
add_step() {
  python3 - "$WORKFLOW" "$1" <<'EOF'
import sys
path, step = sys.argv[1], sys.argv[2]
text = open(path).read()
anchor = "        run: scripts/check-config.sh\n"
assert anchor in text, "config job step not found"
open(path, "w").write(text.replace(anchor, anchor + step + "\n", 1))
EOF
}

# --- assertions ----------------------------------------------------------------

fail() {
  echo "  FAIL: $*"
  echo "  --- output:"; sed 's/^/  | /' "$WORK/case/out" 2>/dev/null || true
  exit 1
}
expect_status() { # expected actual [context]
  [[ $2 == "$1" ]] || fail "exit status $2, expected $1${3:+ $3}"
}
expect_contains() { # haystack needle
  [[ $1 == *"$2"* ]] || fail "expected to find: $2"
}

test_case() {
  local name=$1
  setup
  if ("$name"); then
    passed=$((passed + 1)); echo "ok   $name"
  else
    failed=$((failed + 1)); echo "FAIL $name"
  fi
}

# --- tests ---------------------------------------------------------------------

the_repository_config_passes() {
  local status=0
  run || status=$?
  expect_status 0 "$status"
}

event_data_in_a_run_block_fails() {
  local expr status
  for expr in 'github.event.pull_request.title' 'github.event.head_commit.message' \
    'github.head_ref' 'github.event.issue.body'; do
    setup
    add_step "      - name: injected
        run: echo \"\${{ $expr }}\""
    status=0
    run || status=$?
    expect_status 1 "$status" "for $expr"
    expect_contains "$(output)" "job config passes untrusted github.event / github.head_ref values through env:, never in run:"
  done
}

event_data_through_env_passes() {
  add_step "      - name: through env
        env:
          TITLE: \${{ github.event.pull_request.title }}
          REF: \${{ github.head_ref }}
        run: echo \"\$TITLE \$REF\""
  local status=0
  run || status=$?
  expect_status 0 "$status"
}

for t in \
  the_repository_config_passes \
  event_data_in_a_run_block_fails \
  event_data_through_env_passes; do
  test_case "$t"
done

echo "check_config.py tests: $passed passed, $failed failed"
((failed == 0))
