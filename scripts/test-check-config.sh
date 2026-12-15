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
  ln -s "$ROOT/tests" "$TREE/tests"
  # Cargo manifests are copied (cases edit them), Rust sources linked.
  cp "$ROOT/Cargo.toml" "$TREE/"
  local crate
  for crate in "$ROOT"/crates/*/; do
    crate=$(basename "$crate")
    mkdir -p "$TREE/crates/$crate"
    cp "$ROOT/crates/$crate/Cargo.toml" "$TREE/crates/$crate/"
    ln -s "$ROOT/crates/$crate/src" "$TREE/crates/$crate/src"
    if [[ -d $ROOT/crates/$crate/tests ]]; then
      ln -s "$ROOT/crates/$crate/tests" "$TREE/crates/$crate/tests"
    fi
  done
}

# edit <file> <old> <new>: replace the first <old> in a fixture file; the
# old text must be there.
edit() {
  python3 - "$TREE/$1" "$2" "$3" <<'PY'
import sys
path, old, new = sys.argv[1:]
text = open(path).read()
assert old in text, f"{old!r} not in {path}"
open(path, "w").write(text.replace(old, new, 1))
PY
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

lint_suppression_in_rust_source_fails() {
  # The attribute names are assembled here so this file never holds them
  # verbatim.
  local allow=allow expect=expect attr status
  for attr in "#[$allow(dead_code)]" "#![$allow(clippy::unwrap_used)]" \
    "#[$expect(unused)]" "#![$expect(dead_code)]" \
    "#[cfg_attr(test, $allow(dead_code))]" "#[ $allow (dead_code)]"; do
    setup
    mkdir -p "$TREE/crates/extra/src"
    printf '//! Planted.\n\n%s\nfn planted() {}\n' "$attr" >"$TREE/crates/extra/src/lib.rs"
    status=0
    run || status=$?
    expect_status 1 "$status" "for $attr"
    expect_contains "$(output)" "no lint suppression attributes in Rust sources: crates/extra/src/lib.rs:3"
  done
}

lint_names_in_comments_and_strings_pass() {
  mkdir -p "$TREE/crates/extra/src"
  printf '//! Clippy may %s unwrap in tests.\npub const S: &str = "allowed";\n' "allow" \
    >"$TREE/crates/extra/src/lib.rs"
  local status=0
  run || status=$?
  expect_status 0 "$status"
}

build_output_is_not_scanned() {
  mkdir -p "$TREE/target/debug/build"
  printf '#[%s(dead_code)]\nfn generated() {}\n' "allow" >"$TREE/target/debug/build/out.rs"
  local status=0
  run || status=$?
  expect_status 0 "$status"
}

workspace_lint_weakened_fails() {
  edit Cargo.toml 'unwrap_used = "deny"' 'unwrap_used = "warn"'
  local status=0
  run || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" 'Cargo.toml [workspace.lints.clippy] sets unwrap_used = "deny"'
}

workspace_lints_table_removed_fails() {
  edit Cargo.toml '[workspace.lints.rust]
unsafe_code = "forbid"' ''
  local status=0
  run || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" 'Cargo.toml [workspace.lints.rust] sets unsafe_code = "forbid"'
}

member_without_workspace_lints_fails() {
  local member status
  for member in Cargo.toml crates/mc/Cargo.toml crates/test-support/Cargo.toml; do
    setup
    edit "$member" '[lints]
workspace = true' ''
    status=0
    run || status=$?
    expect_status 1 "$status" "for $member"
    expect_contains "$(output)" "workspace member ${member%Cargo.toml} has [lints] workspace = true"
  done
}

new_member_without_workspace_lints_fails() {
  edit Cargo.toml 'members = [".", "crates/mc", "crates/test-support"]' \
    'members = [".", "crates/mc", "crates/test-support", "crates/extra"]'
  mkdir -p "$TREE/crates/extra"
  printf '[package]\nname = "extra"\n' >"$TREE/crates/extra/Cargo.toml"
  local status=0
  run || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "workspace member crates/extra/ has [lints] workspace = true"
}

for t in \
  the_repository_config_passes \
  event_data_in_a_run_block_fails \
  event_data_through_env_passes \
  lint_suppression_in_rust_source_fails \
  lint_names_in_comments_and_strings_pass \
  build_output_is_not_scanned \
  workspace_lint_weakened_fails \
  workspace_lints_table_removed_fails \
  member_without_workspace_lints_fails \
  new_member_without_workspace_lints_fails; do
  test_case "$t"
done

echo "check_config.py tests: $passed passed, $failed failed"
((failed == 0))
