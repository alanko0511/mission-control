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
  cp "$ROOT/compose.yaml" "$ROOT/compose.override.yaml" "$ROOT/compose.ci.yaml" "$ROOT/Dockerfile" \
    "$ROOT/.dockerignore" "$ROOT/.env.example" "$TREE/"
  cp "$ROOT/.github/workflows/pipeline.yml" "$WORKFLOW"
  mkdir -p "$TREE/scripts"
  cp "$ROOT/scripts/check-config.sh" "$TREE/scripts/"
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
  for member in Cargo.toml crates/mc/Cargo.toml crates/mc-rules/Cargo.toml \
    crates/test-support/Cargo.toml; do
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
  edit Cargo.toml 'members = [".", "crates/mc", "crates/mc-rules", "crates/test-support"]' \
    'members = [".", "crates/mc", "crates/mc-rules", "crates/test-support", "crates/extra"]'
  mkdir -p "$TREE/crates/extra"
  printf '[package]\nname = "extra"\n' >"$TREE/crates/extra/Cargo.toml"
  local status=0
  run || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "workspace member crates/extra/ has [lints] workspace = true"
}

# expect_rule_fails <rule text>: the checks fail with <rule text>.
expect_rule_fails() {
  local status=0
  run || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "$1"
}

ci_compose_port_off_loopback_fails() {
  local port
  for port in '"7700:7700"' '"0.0.0.0:7700:7700"' '"[::]:7700:7700"' '7700'; do
    setup
    edit compose.ci.yaml '"127.0.0.1:7700:7700"' "$port"
    expect_rule_fails "compose.ci.yaml: service meilisearch publishes ports only on 127.0.0.1"
  done
}

ci_compose_real_looking_secret_fails() {
  edit compose.ci.yaml "MEILI_MASTER_KEY: \${MEILI_MASTER_KEY:-ci-example-meili-master-key}" \
    'MEILI_MASTER_KEY: correct-horse-battery-staple'
  expect_rule_fails "compose.ci.yaml: service app sets MEILI_MASTER_KEY to an example value"
}

ci_compose_secret_without_example_default_fails() {
  local value
  for value in "\${POSTGRES_PASSWORD:?set POSTGRES_PASSWORD}" "\${POSTGRES_PASSWORD}" \
    "\${POSTGRES_PASSWORD:-change-me}"; do
    setup
    edit compose.ci.yaml "POSTGRES_PASSWORD: \${POSTGRES_PASSWORD:-ci-example-postgres-password}" \
      "POSTGRES_PASSWORD: $value"
    expect_rule_fails "compose.ci.yaml: service postgres sets POSTGRES_PASSWORD to an example value"
  done
}

ci_compose_secret_inside_another_value_fails() {
  edit compose.ci.yaml "postgres://mission_control:\${POSTGRES_PASSWORD:-ci-example-postgres-password}@" \
    "postgres://mission_control:\${POSTGRES_PASSWORD:?required}@"
  expect_rule_fails "compose.ci.yaml: \${POSTGRES_PASSWORD...} has a ci-example- default"
}

ci_compose_pulled_image_fails() {
  edit compose.ci.yaml 'pull_policy: never' 'pull_policy: missing'
  expect_rule_fails "compose.ci.yaml: app runs the locally built mission-control:ci (pull_policy: never)"
}

ci_compose_restarting_service_fails() {
  edit compose.ci.yaml 'restart: "no"' 'restart: unless-stopped'
  expect_rule_fails 'compose.ci.yaml: every service has restart: "no"'
}

ci_compose_smb_share_fails() {
  edit compose.ci.yaml 'type: tmpfs' 'type: cifs'
  expect_rule_fails "compose.ci.yaml: no CIFS / MC_SMB_* (originals is a local volume)"
}

ci_compose_drifting_from_production_fails() {
  edit compose.ci.yaml 'image: getmeili/meilisearch:v1.60.1' 'image: getmeili/meilisearch:latest'
  expect_rule_fails "compose.ci.yaml: meilisearch uses the image of compose.yaml"
  setup
  edit compose.ci.yaml 'read_only: true' 'read_only: false'
  expect_rule_fails "compose.ci.yaml: app keeps compose.yaml's read_only"
  setup
  edit compose.ci.yaml '      RUST_LOG: ' '      EXTRA_SETTING: x
      RUST_LOG: '
  expect_rule_fails "compose.ci.yaml: app gets the environment variables of compose.yaml"
}

# --- the e2e job ---------------------------------------------------------------

deploy_needing_e2e_fails() {
  edit .github/workflows/pipeline.yml '  deploy:
    needs: build' '  deploy:
    needs: [build, e2e]'
  expect_rule_fails "no job needs e2e (it never holds up build or deploy)"
}

e2e_needs_ci_first() {
  edit .github/workflows/pipeline.yml '  e2e:
    needs: [rust, config]' '  e2e:
    needs: [rust]'
  expect_rule_fails "e2e needs [rust, config]"
}

e2e_wider_permissions_fail() {
  edit .github/workflows/pipeline.yml '      pull-requests: write' '      pull-requests: write
      actions: write'
  expect_rule_fails "e2e has exactly contents: read and pull-requests: write"
}

pull_requests_write_elsewhere_fails() {
  edit .github/workflows/pipeline.yml '      packages: write' '      packages: write
      pull-requests: write'
  expect_rule_fails "job build has no pull-requests permission (only e2e comments)"
}

e2e_long_timeout_fails() {
  edit .github/workflows/pipeline.yml 'timeout-minutes: 30 # e2e' 'timeout-minutes: 45 # e2e'
  expect_rule_fails "e2e has timeout-minutes of at most 30"
}

e2e_writing_the_layer_cache_fails() {
  edit .github/workflows/pipeline.yml '          tags: mission-control:ci' '          tags: mission-control:ci
          cache-to: type=gha,scope=linux-arm64,mode=max'
  expect_rule_fails "e2e builds mission-control:ci locally (load: true, no push) and only reads the layer cache (no cache-to)"
  setup
  edit .github/workflows/pipeline.yml '          load: true' '          push: true'
  expect_rule_fails "e2e builds mission-control:ci locally (load: true, no push)"
}

e2e_without_teardown_fails() {
  edit .github/workflows/pipeline.yml "docker compose --env-file \"\$RUNNER_TEMP/ci.env\" down -v" 'echo no teardown'
  expect_rule_fails "e2e always tears the stack down (docker compose ... down -v, if: always())"
}

e2e_unmasked_token_fails() {
  edit .github/workflows/pipeline.yml "echo \"::add-mask::\$rw\"" 'true'
  expect_rule_fails "e2e masks each token (::add-mask::) right after creating it"
}

e2e_denylist_outside_the_evidence_scan_fails() {
  edit .github/workflows/pipeline.yml '          MC_BIN: ' "          HYGIENE_DENYLIST: \${{ secrets.HYGIENE_DENYLIST }}
          MC_BIN: "
  expect_rule_fails "e2e reads HYGIENE_DENYLIST only in steps that run check_hygiene.py --extra-path"
}

hygiene_scan_without_the_denylist_fails() {
  local rule="every step that runs the hygiene check gets HYGIENE_DENYLIST: \${{ secrets.HYGIENE_DENYLIST }}"
  # The evidence scan, the comment scan: CI fails a hygiene run without it.
  edit .github/workflows/pipeline.yml "          HYGIENE_DENYLIST: \${{ secrets.HYGIENE_DENYLIST }}
        run: python3 scripts/check_hygiene.py" "          OTHER: x
        run: python3 scripts/check_hygiene.py"
  expect_rule_fails "$rule"
  setup
  edit .github/workflows/pipeline.yml "          HYGIENE_DENYLIST: \${{ secrets.HYGIENE_DENYLIST }}
        run: |
          set -euo pipefail
          marker=" "          OTHER: x
        run: |
          set -euo pipefail
          marker="
  expect_rule_fails "$rule"
}

e2e_unscanned_evidence_fails() {
  edit .github/workflows/pipeline.yml "        if: always() && steps.evidence-scan.outcome == 'success' # artifact" \
    "        if: always() # artifact"
  expect_rule_fails "e2e uploads the evidence only after the evidence hygiene scan passed"
}

e2e_comment_on_fork_pull_requests_fails() {
  edit .github/workflows/pipeline.yml " && github.event.pull_request.head.repo.full_name == github.repository" ""
  expect_rule_fails "e2e comments only on same-repo pull requests, after the evidence scan and upload"
}

e2e_comment_without_scan_fails() {
  edit .github/workflows/pipeline.yml "python3 scripts/check_hygiene.py --extra-path \"\$RUNNER_TEMP/e2e-comment\"" 'true'
  expect_rule_fails "e2e scans the comment text (check_hygiene.py --extra-path) before posting it with gh and github.token"
}

e2e_third_party_action_fails() {
  edit .github/workflows/pipeline.yml '      - name: Evidence directory' '      - uses: some-org/post-comment@v1
      - name: Evidence directory'
  expect_rule_fails "e2e uses only actions/*, docker/* and Swatinem/rust-cache actions"
}

mc_depending_on_the_server_fails() {
  edit crates/mc/Cargo.toml '[dependencies]
' '[dependencies]
mission-control = { path = "../.." }
'
  expect_rule_fails "crates/mc [dependencies] name no workspace crate but mc-rules (mc stays light)"
}

MC_RULES_RULE="crates/mc-rules has no runtime dependencies: nothing in [dependencies], [build-dependencies] or [target.*.dependencies] (std only; mc and the server share it; [dev-dependencies] are fine)"

mc_rules_with_a_dependency_fails() {
  edit crates/mc-rules/Cargo.toml '[dependencies]
' '[dependencies]
serde = "1"
'
  expect_rule_fails "$MC_RULES_RULE"
}

mc_rules_with_a_target_dependency_fails() {
  printf '\n[target.%s.dependencies]\nlibc = "0.2"\n' "'cfg(unix)'" >>"$TREE/crates/mc-rules/Cargo.toml"
  expect_rule_fails "$MC_RULES_RULE"
}

mc_rules_with_a_dev_dependency_passes() {
  cat >"$TREE/crates/mc-rules/Cargo.toml" <<'EOF'
[package]
name = "mc-rules"
version = "0.1.0"
edition = "2024"

[lints]
workspace = true

[dependencies]

[dev-dependencies]
proptest = "1"
serde = "1"
EOF
  local status=0
  run || status=$?
  expect_status 0 "$status"
}

dockerignore_excluding_a_member_fails() {
  local member
  for member in crates crates/mc crates/mc-rules; do
    setup
    printf '%s\n' "$member" >>"$TREE/.dockerignore"
    expect_rule_fails ".dockerignore keeps crates/ (cargo resolves every workspace member)"
  done
}

config_checkout_without_full_history_fails() {
  edit .github/workflows/pipeline.yml '          fetch-depth: 0' '          fetch-depth: 1'
  expect_rule_fails "pipeline.yml: config job checks out the full history (fetch-depth: 0)"
}

config_step_without_the_commit_range_fails() {
  local key
  for key in HYGIENE_BASE_SHA HYGIENE_HEAD_SHA; do
    setup
    edit .github/workflows/pipeline.yml "          $key: " "          OTHER_$key: "
    expect_rule_fails "pipeline.yml: the check-config step gets $key: "
  done
}

check_config_without_the_tests_touched_check_fails() {
  local line
  for line in "python3 scripts/check_tests_touched.py" "scripts/test-tests-touched.sh"; do
    setup
    edit scripts/check-config.sh "$line
" "# $line
"
    expect_rule_fails "scripts/check-config.sh runs scripts/test-tests-touched.sh and python3 scripts/check_tests_touched.py"
    # Softened is not running it.
    setup
    edit scripts/check-config.sh "$line
" "$line || true
"
    expect_rule_fails "scripts/check-config.sh runs scripts/test-tests-touched.sh and python3 scripts/check_tests_touched.py"
  done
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
  new_member_without_workspace_lints_fails \
  mc_depending_on_the_server_fails \
  mc_rules_with_a_dependency_fails \
  mc_rules_with_a_target_dependency_fails \
  mc_rules_with_a_dev_dependency_passes \
  dockerignore_excluding_a_member_fails \
  ci_compose_port_off_loopback_fails \
  ci_compose_real_looking_secret_fails \
  ci_compose_secret_without_example_default_fails \
  ci_compose_secret_inside_another_value_fails \
  ci_compose_pulled_image_fails \
  ci_compose_restarting_service_fails \
  ci_compose_smb_share_fails \
  ci_compose_drifting_from_production_fails \
  deploy_needing_e2e_fails \
  e2e_needs_ci_first \
  e2e_wider_permissions_fail \
  pull_requests_write_elsewhere_fails \
  e2e_long_timeout_fails \
  e2e_writing_the_layer_cache_fails \
  e2e_without_teardown_fails \
  e2e_unmasked_token_fails \
  e2e_denylist_outside_the_evidence_scan_fails \
  hygiene_scan_without_the_denylist_fails \
  e2e_unscanned_evidence_fails \
  e2e_comment_on_fork_pull_requests_fails \
  e2e_comment_without_scan_fails \
  e2e_third_party_action_fails \
  config_checkout_without_full_history_fails \
  config_step_without_the_commit_range_fails \
  check_config_without_the_tests_touched_check_fails; do
  test_case "$t"
done

echo "check_config.py tests: $passed passed, $failed failed"
((failed == 0))
