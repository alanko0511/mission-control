#!/usr/bin/env bash
# Tests for deploy/deploy.sh, the example host-side forced command.
# A real git origin (so the "is this commit on main" check runs for real)
# and a fake `docker` that records its calls and reports container health
# per image tag. Run directly or through scripts/check-config.sh.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
DEPLOY="$ROOT/deploy/deploy.sh"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

passed=0
failed=0

# --- fixture -----------------------------------------------------------------

git_quiet() { git -c init.defaultBranch=main -c user.name=test -c user.email=test@example.com "$@" >/dev/null 2>&1; }

setup() {
  rm -rf "$WORK/case"
  mkdir -p "$WORK/case/bin" "$WORK/case/fake" "$WORK/case/state"
  local c=$WORK/case
  git_quiet init --bare "$c/origin.git"
  git_quiet clone "$c/origin.git" "$c/src"
  for n in 1 2 3; do
    echo "services: {} # v$n" >"$c/src/compose.yaml"
    git_quiet -C "$c/src" add compose.yaml
    git_quiet -C "$c/src" commit -m "v$n"
  done
  git_quiet -C "$c/src" push origin main
  git_quiet -C "$c/src" checkout -b side
  echo "services: {} # side" >"$c/src/compose.yaml"
  git_quiet -C "$c/src" commit -am side
  git_quiet -C "$c/src" push origin side
  SHA1=$(git -C "$c/src" rev-parse main~2)
  SHA2=$(git -C "$c/src" rev-parse main~1)
  SHA3=$(git -C "$c/src" rev-parse main)
  SIDE=$(git -C "$c/src" rev-parse side)
  # The host's checkout of the repository (compose.yaml lives in it).
  git_quiet clone "$c/origin.git" "$c/checkout"
  echo "MC_SMB_PASS=placeholder" >"$c/host.env"

  cat >"$c/bin/docker" <<'EOF'
#!/usr/bin/env bash
fake=$FAKE_DIR
echo "MC_IMAGE_TAG=${MC_IMAGE_TAG:-} $*" >>"$fake/calls"
case "$*" in
  *" pull app") exit "$(cat "$fake/pull_status" 2>/dev/null || echo 0)" ;;
  *" up -d"*) echo "${MC_IMAGE_TAG:-}" >"$fake/running" ;;
  *" ps -q app") echo "container-$(cat "$fake/running")" ;;
  *" ps") echo "app   running (healthy)" ;;
  *" logs "*) echo "fake app log line" ;;
  "inspect "*)
    last=${!#}; tag=${last#container-}
    cat "$fake/health.$tag" 2>/dev/null || echo healthy ;;
  *) echo "fake docker: unexpected call: $*" >&2; exit 99 ;;
esac
EOF
  chmod +x "$c/bin/docker"
}

# Run deploy.sh with the fixture's settings; extra env as leading VAR=value.
run() {
  env PATH="$WORK/case/bin:$PATH" FAKE_DIR="$WORK/case/fake" \
    MC_DIR="$WORK/case/checkout" MC_ENV_FILE="$WORK/case/host.env" \
    MC_STATE_DIR="$WORK/case/state" MC_HEALTH_TIMEOUT=5 MC_HEALTH_INTERVAL=0.1 \
    "$@" >"$WORK/case/out" 2>&1
}

calls() { cat "$WORK/case/fake/calls" 2>/dev/null || true; }
output() { cat "$WORK/case/out"; }
deployed() { cat "$WORK/case/state/current" 2>/dev/null || true; }
checked_out() { git -C "$WORK/case/checkout" rev-parse HEAD; }

# --- assertions ----------------------------------------------------------------

# Each test runs in its own subshell (test_case), so a failed assertion ends
# the test there: a later passing assertion cannot hide it.
fail() {
  echo "  FAIL: $*"
  echo "  --- output:"; sed 's/^/  | /' "$WORK/case/out" 2>/dev/null || true
  echo "  --- docker calls:"; calls | sed 's/^/  | /'
  exit 1
}
expect_status() { # expected actual [context]
  [[ $2 == "$1" ]] || fail "exit status $2, expected $1${3:+ $3}"
}
expect_contains() { # haystack needle
  [[ $1 == *"$2"* ]] || fail "expected to find: $2"
}
expect_not_contains() {
  [[ $1 != *"$2"* ]] || fail "did not expect: $2"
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

rejects_anything_but_the_three_commands() {
  local bad=(
    "" "deploy" "deploy abc1234" "deploy ${SHA1^^}" "deploy ${SHA1:0:39}"
    "deploy ${SHA1}0" "deploy $SHA1 extra" "deploy $SHA1;id" "deploy \$(id)"
    "deploy ../../etc/passwd" "status now" "logs -f" "logs --tail 9999" "rollback"
    " deploy $SHA1" "deploy  $SHA1" "deploy $SHA1"$'\n'"status"
  )
  local cmd status
  for cmd in "${bad[@]}"; do
    status=0; run SSH_ORIGINAL_COMMAND="$cmd" "$DEPLOY" || status=$?
    expect_status 2 "$status" "for: ${cmd@Q}"
  done
  [[ -z $(calls) ]] || fail "docker must not run for a rejected command"
}

refuses_a_commit_that_is_not_on_main() {
  local status=0
  run "$DEPLOY" deploy "$SIDE" || status=$?
  expect_status 3 "$status" && expect_contains "$(output)" "not on origin/main" &&
    [[ -z $(calls) ]] || fail "nothing is pulled for a refused commit"
}

refuses_an_unknown_commit() {
  local status=0
  run "$DEPLOY" deploy "$(printf 'ab%.0s' {1..20})" || status=$?
  expect_status 3 "$status" && [[ -z $(calls) ]] || fail "unknown commit"
}

deploys_a_commit_on_main() {
  local status=0
  run SSH_ORIGINAL_COMMAND="deploy $SHA2" "$DEPLOY" || status=$?
  expect_status 0 "$status" || return 1
  local compose="compose -f $WORK/case/checkout/compose.yaml --env-file $WORK/case/host.env"
  expect_contains "$(calls)" "MC_IMAGE_TAG=$SHA2 $compose pull app" &&
    expect_contains "$(calls)" "MC_IMAGE_TAG=$SHA2 $compose up -d" &&
    expect_not_contains "$(calls)" "compose.override.yaml" || return 1
  [[ $(deployed) == "$SHA2" ]] || fail "state file records $SHA2"
  [[ $(checked_out) == "$SHA2" ]] || fail "checkout is at $SHA2"
  expect_contains "$(output)" "deployed $SHA2"
}

accepts_the_command_as_arguments_too() {
  local status=0
  run "$DEPLOY" deploy "$SHA3" || status=$?
  expect_status 0 "$status" && [[ $(deployed) == "$SHA3" ]] || fail "deployed via argv"
}

does_not_restart_when_the_pull_fails() {
  run "$DEPLOY" deploy "$SHA1"
  : >"$WORK/case/fake/calls"
  echo 1 >"$WORK/case/fake/pull_status"
  local status=0
  run "$DEPLOY" deploy "$SHA2" || status=$?
  [[ $status != 0 ]] || fail "a failed pull fails the deploy"
  expect_not_contains "$(calls)" "up -d" || return 1
  [[ $(deployed) == "$SHA1" && $(checked_out) == "$SHA1" ]] || fail "still on $SHA1"
}

rolls_back_when_the_new_version_is_unhealthy() {
  run "$DEPLOY" deploy "$SHA1"
  : >"$WORK/case/fake/calls"
  echo unhealthy >"$WORK/case/fake/health.$SHA2"
  local status=0
  run "$DEPLOY" deploy "$SHA2" || status=$?
  expect_status 1 "$status" || return 1
  expect_contains "$(output)" "fake app log line" &&
    expect_contains "$(output)" "rolling back to $SHA1" &&
    expect_contains "$(calls)" "MC_IMAGE_TAG=$SHA1 compose -f $WORK/case/checkout/compose.yaml --env-file $WORK/case/host.env up -d" ||
    return 1
  [[ $(deployed) == "$SHA1" ]] || fail "state still records $SHA1"
  [[ $(checked_out) == "$SHA1" ]] || fail "checkout back at $SHA1"
}

rolls_back_when_the_health_check_times_out() {
  run "$DEPLOY" deploy "$SHA1"
  echo starting >"$WORK/case/fake/health.$SHA2"
  local status=0
  run MC_HEALTH_TIMEOUT=1 "$DEPLOY" deploy "$SHA2" || status=$?
  expect_status 1 "$status" && expect_contains "$(output)" "rolling back to $SHA1" &&
    [[ $(deployed) == "$SHA1" ]] || fail "timed out deploy rolled back"
}

fails_without_rollback_on_the_first_deploy() {
  echo unhealthy >"$WORK/case/fake/health.$SHA1"
  local status=0
  run "$DEPLOY" deploy "$SHA1" || status=$?
  expect_status 1 "$status" && expect_contains "$(output)" "no previous version" &&
    [[ -z $(deployed) ]] || fail "first deploy failure"
}

status_shows_the_deployed_commit() {
  run "$DEPLOY" deploy "$SHA2"
  local status=0
  run SSH_ORIGINAL_COMMAND=status "$DEPLOY" || status=$?
  expect_status 0 "$status" && expect_contains "$(output)" "deployed: $SHA2" &&
    expect_contains "$(output)" "app   running (healthy)"
}

logs_shows_recent_app_logs() {
  local status=0
  run SSH_ORIGINAL_COMMAND=logs "$DEPLOY" || status=$?
  expect_status 0 "$status" && expect_contains "$(output)" "fake app log line" &&
    expect_contains "$(calls)" "logs --no-color --tail 200 app"
}

for t in \
  rejects_anything_but_the_three_commands \
  refuses_a_commit_that_is_not_on_main \
  refuses_an_unknown_commit \
  deploys_a_commit_on_main \
  accepts_the_command_as_arguments_too \
  does_not_restart_when_the_pull_fails \
  rolls_back_when_the_new_version_is_unhealthy \
  rolls_back_when_the_health_check_times_out \
  fails_without_rollback_on_the_first_deploy \
  status_shows_the_deployed_commit \
  logs_shows_recent_app_logs; do
  test_case "$t"
done

echo "deploy.sh tests: $passed passed, $failed failed"
((failed == 0))
