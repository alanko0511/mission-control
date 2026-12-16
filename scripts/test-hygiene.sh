#!/usr/bin/env bash
# Tests for scripts/check_hygiene.py, the repo hygiene check. Every case
# builds a throwaway git repository in a temp dir and runs the checker in
# it. Fixtures are synthetic only: the private denylist is a fake one, and
# token-shaped strings are assembled at runtime so this file holds none.
# Run directly or through scripts/check-config.sh.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
CHECKER="$ROOT/scripts/check_hygiene.py"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

passed=0
failed=0

# --- fixture -----------------------------------------------------------------

REPO=$WORK/case/repo

git_quiet() { git -c init.defaultBranch=main -c user.name=test -c user.email=test@example.com "$@" >/dev/null 2>&1; }

setup() {
  rm -rf "$WORK/case"
  mkdir -p "$REPO"
  git_quiet init "$REPO"
  echo "hello from example.com" >"$REPO/README.md"
  git_quiet -C "$REPO" add -A
  git_quiet -C "$REPO" commit -m "initial"
}

# put <path> <content>: write a file and stage it.
put() {
  mkdir -p "$(dirname "$REPO/$1")"
  printf '%s\n' "$2" >"$REPO/$1"
  git_quiet -C "$REPO" add -- "$1"
}

commit() { git_quiet -C "$REPO" add -A; git_quiet -C "$REPO" commit --allow-empty -m "$1"; }

# A fake private denylist, one regex per line (line 3 is pattern #3).
denylist() {
  printf '%s\n' "# fake private denylist" "" 'secret-host-zz9' 'hidden[-]word-qq7' >"$WORK/case/denylist"
}

# Run the checker in the fixture repo, isolated from the caller's
# environment (CI runs these tests with the real denylist in env); extra
# env as leading VAR=value, then the checker's arguments.
run() {
  local vars=()
  while (($#)) && [[ $1 == *=* && $1 != -* ]]; do
    vars+=("$1")
    shift
  done
  (cd "$REPO" && env -u HYGIENE_DENYLIST -u MC_HYGIENE_DENYLIST_FILE \
    -u HYGIENE_BASE_SHA -u HYGIENE_HEAD_SHA -u HYGIENE_PR_TITLE -u HYGIENE_PR_BODY \
    -u GITHUB_ACTIONS "${vars[@]}" python3 "$CHECKER" "$@") >"$WORK/case/out" 2>&1
}
CHECKER_ARGS_EXTRA=--extra-path

output() { cat "$WORK/case/out"; }

# --- assertions ----------------------------------------------------------------

# Each test runs in its own subshell (test_case), so a failed assertion ends
# the test there: a later passing assertion cannot hide it.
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

# expect_hit <pattern-name> <text>...: each <text>, on its own line (from
# line 2) of a tracked file, is reported as "<file>:<line>: <pattern-name>",
# and no <text> is echoed.
expect_hit() {
  local name=$1 text line=1 status=0
  shift
  put "docs/notes.md" "$(printf 'first line\n'; printf 'see %s here\n' "$@")"
  run || status=$?
  expect_status 1 "$status" "for ${name}"
  for text in "$@"; do
    line=$((line + 1))
    expect_contains "$(output)" "docs/notes.md:$line: $name"
    expect_not_contains "$(output)" "$text"
  done
}

# expect_clean <text>...: a tracked file with each <text> on a line passes.
expect_clean() {
  put "docs/notes.md" "$(printf 'see %s here\n' "$@")"
  local status=0
  run || status=$?
  expect_status 0 "$status"
}

a_clean_repo_passes() {
  local status=0
  run || status=$?
  expect_status 0 "$status"
  expect_contains "$(output)" "files scanned: 1"
}

flags_rfc1918_addresses() {
  expect_hit rfc1918-ip 10.1.2.3 172.16.0.9 172.31.255.1 192.168.1.20
}

flags_cgnat_addresses() {
  expect_hit cgnat-ip 100.64.0.7 100.101.102.103
}

allows_documentation_and_loopback_addresses() {
  expect_clean 192.0.2.10 198.51.100.7 203.0.113.250 127.0.0.1 0.0.0.0 100.x.y.z 100.x \
    100.63.0.1 "100.64.0.0/10" "10.0.0.0/8" 8.8.8.8 "version 1.2.3.4"
}

allows_version_numbers_in_lockfiles() {
  put Cargo.lock "$(printf '[[package]]\nname = "x"\nversion = "10.2.3.4"')"
  local status=0
  run || status=$?
  expect_status 0 "$status"
  # The same quad anywhere else in a lockfile is still an address.
  put Cargo.lock "$(printf '[[package]]\nsource = "http://10.2.3.4/x"')"
  status=0
  run || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "Cargo.lock:2: rfc1918-ip"
}

flags_tailnet_hostnames() {
  expect_hit tailnet-host "box.tail1234.ts.net" "https://app.tailabcd.ts.net/x"
}

flags_private_network_hostnames() {
  expect_hit private-hostname printer.local nas-1.lan db.corp.internal router.home.arpa \
    "ssh nas.local:22"
}

allows_code_that_looks_like_private_hostnames() {
  expect_clean "self.local" "self.local.clone()" "this.internal" "*.local" "<host>.local" \
    ".local suffix" "a ts.net name" "x.localhost" "y.lane" "config.internals"
}

flags_home_directories() {
  expect_hit home-path "/home/alice/notes" "/Users/alice/Documents"
}

allows_placeholder_home_directories() {
  expect_clean /home/me/x /home/user /Users/you /home/username/x "/home/<user>/x" \
    "/home/<name>" "/home/\${USER}/x" "/home/\$USER" /home/USER /home/example \
    /home/runner/work /home/ /Users/
}

flags_personal_email_addresses() {
  expect_hit email "alice@mail.test" "Name <first.last@corp.example.net.uk>"
}

allows_example_and_noreply_email_addresses() {
  expect_clean alice@example.com bob@example.org deploy@app-host.example.com x@host.example \
    "12+someone@users.noreply.github.com" noreply@github.com no-reply@mail.test \
    "user@password-less"
}

flags_ssh_urls() {
  expect_hit ssh-url "ssh""://git@host.example.com/repo"
}

flags_token_shapes() {
  local x36
  x36=$(printf 'x%.0s' {1..36})
  expect_hit github-token "ghp""_$x36" "github""_pat_11ABCDEF"
  expect_hit tailscale-key "tskey""-auth-abc123"
  expect_hit private-key "-----BEGIN OPENSSH ""PRIVATE KEY-----" "-----BEGIN ""PRIVATE KEY-----"
  expect_clean "ghp""_short" "my_ghp_" "tskey"
}

# The project's own API tokens: "mc_" and 64 lowercase hex digits (32
# random bytes, src/tokens.rs). The fake one is built here, never a literal.
flags_mc_api_tokens() {
  local hex64
  hex64=$(printf '0123456789abcdef%.0s' {1..4})
  expect_hit mc-token "mc""_$hex64" "token=mc""_$hex64."
  expect_clean "mc_..." "mc_<token>" "mc""_${hex64:0:8}" "mc""_${hex64}0" \
    "my""_mc_$hex64" "mc""_${hex64^^}"
}

# Neither the fixture text, the regexes nor the fixture's file name may
# appear in the output of a run that found private patterns.
expect_no_private_text() {
  local out
  out=$(output)
  expect_not_contains "$out" "secret-host-zz9"
  expect_not_contains "$out" "hidden-word-qq7"
  expect_not_contains "$out" "hidden[-]word"
}

private_pattern_in_a_file_fails_without_echoing_it() {
  denylist
  put src/app.rs "$(printf 'fn main() {}\n// talk to secret-host-zz9 later\nlet hidden-word-qq7 = 1;')"
  local status=0
  run MC_HYGIENE_DENYLIST_FILE="$WORK/case/denylist" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "src/app.rs:2: private pattern #3"
  expect_contains "$(output)" "src/app.rs:3: private pattern #4"
  expect_contains "$(output)" "private denylist: 2 patterns"
  expect_no_private_text
}

denylist_from_env_works_and_wins_over_the_file() {
  put notes.txt "secret-host-zz9"
  local status=0
  run HYGIENE_DENYLIST="$(printf '# env list\nsecret-host-zz9')" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "notes.txt:1: private pattern #2"
  expect_no_private_text
  # Both set: the env list is used, the file is ignored.
  printf 'nothing-matches-this\n' >"$WORK/case/other"
  status=0
  run HYGIENE_DENYLIST="$(printf '# env list\nsecret-host-zz9')" \
    MC_HYGIENE_DENYLIST_FILE="$WORK/case/other" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "notes.txt:1: private pattern #2"
}

# Locally (GITHUB_ACTIONS unset or not "true") a missing denylist is only
# a notice; set explicitly, since CI runs these tests with GITHUB_ACTIONS=true.
a_missing_denylist_is_a_notice_locally() {
  put notes.txt "secret-host-zz9"
  local status=0
  run GITHUB_ACTIONS=false || status=$?
  expect_status 0 "$status"
  expect_contains "$(output)" "NOTICE: no private denylist"
  expect_contains "$(output)" "private denylist: not applied"
}

# expect_ci_denylist_failure: the last run failed because CI had no usable
# denylist, naming the secret and nothing else.
expect_ci_denylist_failure() {
  expect_contains "$(output)" "hygiene: FAIL: no private denylist"
  expect_contains "$(output)" "the repository secret HYGIENE_DENYLIST is not available to this run"
  expect_not_contains "$(output)" "private denylist: not applied"
  expect_not_contains "$(output)" "Traceback"
}

in_ci_a_missing_denylist_fails() {
  local status=0
  run GITHUB_ACTIONS=true || status=$?
  expect_status 1 "$status"
  expect_ci_denylist_failure
}

in_ci_a_denylist_from_env_or_file_passes() {
  denylist
  local status=0
  run GITHUB_ACTIONS=true MC_HYGIENE_DENYLIST_FILE="$WORK/case/denylist" || status=$?
  expect_status 0 "$status" "with the file"
  expect_contains "$(output)" "private denylist: 2 patterns; OK"
  expect_no_private_text
  status=0
  run GITHUB_ACTIONS=true HYGIENE_DENYLIST="$(cat "$WORK/case/denylist")" || status=$?
  expect_status 0 "$status" "with the env list"
  expect_contains "$(output)" "private denylist: 2 patterns; OK"
  expect_no_private_text
}

in_ci_a_denylist_without_patterns_fails() {
  local list status
  for list in "" "$(printf '  \n\t\n')" "$(printf '# only a comment\n\n  # another\n')"; do
    status=0
    run GITHUB_ACTIONS=true HYGIENE_DENYLIST="$list" || status=$?
    expect_status 1 "$status" "for env ${list@Q}"
    expect_ci_denylist_failure
    printf '%s\n' "$list" >"$WORK/case/denylist"
    status=0
    run GITHUB_ACTIONS=true MC_HYGIENE_DENYLIST_FILE="$WORK/case/denylist" || status=$?
    expect_status 1 "$status" "for file ${list@Q}"
    expect_ci_denylist_failure
  done
}

an_invalid_regex_fails_without_echoing_it() {
  local status=0
  run HYGIENE_DENYLIST="$(printf 'fine\n\n(unclosed-zz9[')" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "private denylist line 3: invalid regex"
  expect_not_contains "$(output)" "unclosed-zz9"
  expect_not_contains "$(output)" "Traceback"
}

an_unexpected_error_prints_no_details() {
  denylist
  # Unreadable: the OS error would name the file, which holds the fixture.
  put "secret-host-zz9.txt" "x"
  chmod 000 "$REPO/secret-host-zz9.txt"
  local status=0
  run MC_HYGIENE_DENYLIST_FILE="$WORK/case/denylist" || status=$?
  chmod 600 "$REPO/secret-host-zz9.txt"
  expect_status 1 "$status"
  expect_contains "$(output)" "internal error"
  expect_not_contains "$(output)" "Traceback"
  expect_no_private_text
}

private_pattern_in_a_file_path_fails_without_naming_the_file() {
  denylist
  put "docs/secret-host-zz9.md" "$(printf 'line one\nhost 10.9.8.7')"
  local status=0
  run MC_HYGIENE_DENYLIST_FILE="$WORK/case/denylist" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "tracked file path: private pattern #3"
  # A hit inside that file must not name it either.
  expect_contains "$(output)" "rfc1918-ip"
  expect_not_contains "$(output)" "docs/"
  expect_no_private_text
}

private_pattern_in_the_pr_title_or_body_fails() {
  denylist
  local status=0
  run MC_HYGIENE_DENYLIST_FILE="$WORK/case/denylist" HYGIENE_PR_TITLE="fix secret-host-zz9" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "pr-title: private pattern #3"
  expect_no_private_text
  status=0
  run MC_HYGIENE_DENYLIST_FILE="$WORK/case/denylist" HYGIENE_PR_TITLE="fine" \
    HYGIENE_PR_BODY="$(printf 'Summary\n\nmoves hidden-word-qq7 around')" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "pr-body: private pattern #4"
  expect_not_contains "$(output)" "pr-title"
  expect_no_private_text
}

generic_patterns_apply_to_the_pr_too() {
  local status=0
  run HYGIENE_PR_BODY="deployed to 192.168.4.4" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "pr-body: rfc1918-ip"
  expect_not_contains "$(output)" "192.168.4.4"
}

sha() { git -C "$REPO" rev-parse "$1"; }

private_pattern_in_a_commit_message_fails() {
  denylist
  local base bad head status=0
  base=$(sha HEAD)
  commit "$(printf 'Add a feature\n\nworks with secret-host-zz9 now')"
  bad=$(sha HEAD)
  commit "tidy up"
  head=$(sha HEAD)
  run MC_HYGIENE_DENYLIST_FILE="$WORK/case/denylist" HYGIENE_BASE_SHA="$base" HYGIENE_HEAD_SHA="$head" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "commit $bad: private pattern #3"
  expect_contains "$(output)" "commits scanned: 2"
  expect_no_private_text
}

only_commits_in_base_to_head_are_scanned() {
  denylist
  local base status=0
  commit "old history mentions secret-host-zz9 and 10.1.1.1"
  base=$(sha HEAD)
  commit "new work"
  commit "more work"
  run MC_HYGIENE_DENYLIST_FILE="$WORK/case/denylist" HYGIENE_BASE_SHA="$base" HYGIENE_HEAD_SHA="$(sha HEAD)" || status=$?
  expect_status 0 "$status"
  expect_contains "$(output)" "commits scanned: 2"
}

an_all_zero_base_checks_only_the_head_commit() {
  local status=0
  commit "mentions 10.1.1.1"
  commit "head commit"
  run HYGIENE_BASE_SHA="$(printf '0%.0s' {1..40})" HYGIENE_HEAD_SHA="$(sha HEAD)" || status=$?
  expect_status 0 "$status"
  expect_contains "$(output)" "commits scanned: 1"
  commit "head mentions 10.1.1.1"
  status=0
  run HYGIENE_BASE_SHA="$(printf '0%.0s' {1..40})" HYGIENE_HEAD_SHA="$(sha HEAD)" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "commit $(sha HEAD): rfc1918-ip"
}

commits_default_to_the_branch_since_origin_main() {
  local status=0
  # No origin/main: commits are skipped with a notice.
  run || status=$?
  expect_status 0 "$status"
  expect_contains "$(output)" "NOTICE: no commit range"
  expect_contains "$(output)" "commits scanned: 0"
  commit "on main, mentions 10.1.1.1"
  git_quiet -C "$REPO" update-ref refs/remotes/origin/main HEAD
  git_quiet -C "$REPO" checkout -b topic
  commit "branch work"
  commit "more branch work"
  status=0
  run || status=$?
  expect_status 0 "$status"
  expect_contains "$(output)" "commits scanned: 2"
}

flags_personal_commit_identities() {
  local status=0 base
  base=$(sha HEAD)
  git -C "$REPO" -c user.name=someone -c user.email=someone@mail.test commit -q --allow-empty -m "x"
  run HYGIENE_BASE_SHA="$base" HYGIENE_HEAD_SHA="$(sha HEAD)" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "commit $(sha HEAD) author/committer: email"
  expect_not_contains "$(output)" "someone@mail.test"
}

allow() { put scripts/hygiene-allow.txt "$(printf '# exceptions\n%s' "$1")"; }

an_allow_entry_exempts_only_its_path() {
  denylist
  put migrations/0001_init.sql "-- secret-host-zz9"
  allow "migrations/0001_init.sql private:* applied migration, checksummed, cannot be edited"
  local status=0
  run MC_HYGIENE_DENYLIST_FILE="$WORK/case/denylist" || status=$?
  expect_status 0 "$status"
  # The same text anywhere else still fails.
  put migrations/0002_more.sql "-- secret-host-zz9"
  status=0
  run MC_HYGIENE_DENYLIST_FILE="$WORK/case/denylist" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "migrations/0002_more.sql:1: private pattern #3"
  expect_not_contains "$(output)" "0001_init"
  expect_no_private_text
}

a_private_number_exempts_only_that_pattern() {
  denylist
  put notes.txt "$(printf 'secret-host-zz9\nhidden-word-qq7')"
  allow "notes.txt private:4 a fixture that must stay as it is"
  local status=0
  run MC_HYGIENE_DENYLIST_FILE="$WORK/case/denylist" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "notes.txt:1: private pattern #3"
  expect_not_contains "$(output)" "#4"
}

a_generic_entry_exempts_its_pattern_on_matching_paths() {
  put docs/a.md "host 10.1.2.3 and a@mail.test"
  allow "docs/*.md rfc1918-ip documents an address range"
  local status=0
  run || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "docs/a.md:1: email"
  expect_not_contains "$(output)" "rfc1918-ip"
}

an_allow_entry_needs_a_reason() {
  put notes.txt "10.1.2.3"
  allow "notes.txt rfc1918-ip"
  local status=0
  run || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "scripts/hygiene-allow.txt:2: needs <path-glob> <selector> <reason>"
}

a_malformed_allow_entry_fails() {
  put notes.txt "10.1.2.3"
  local line
  for line in "notes.txt" "notes.txt no-such-pattern because" "notes.txt private:x because" \
    "notes.txt private:0 because"; do
    allow "$line"
    local status=0
    run || status=$?
    expect_status 1 "$status" "for ${line@Q}"
    expect_contains "$(output)" "scripts/hygiene-allow.txt:2:"
  done
}

a_stale_generic_entry_fails() {
  allow "docs/*.md rfc1918-ip nothing matches any more"
  local status=0
  run || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "scripts/hygiene-allow.txt:2: stale entry (nothing to exempt)"
}

untracked_files_are_scanned_too() {
  echo "host 10.1.2.3" >"$REPO/new.txt"
  local status=0
  run || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "new.txt:1: rfc1918-ip"
}

always_allowed_literals_pass() {
  # The copyright holder, read from the real LICENSE so this file names no one.
  local holder status=0
  holder=$(sed -n 's/^Copyright (c) [0-9]* //p' "$ROOT/LICENSE")
  [[ -n $holder ]] || fail "LICENSE has a copyright line"
  printf '%s\n' 'mission-control' '\bsee \S+\.md' "$holder" >"$WORK/case/denylist"
  put LICENSE "Copyright (c) 2026 $holder"
  put docs/x.md "$(printf '%s\n' "image ghcr.io/alanko0511/mission-control:main" \
    "https://github.com/alanko0511/mission-control/releases/tag/mc-latest" "see CLAUDE.md")"
  put CLAUDE.md "notes"
  run MC_HYGIENE_DENYLIST_FILE="$WORK/case/denylist" || status=$?
  expect_status 0 "$status"
  # Elsewhere the same patterns still hit.
  put docs/y.md "$(printf '%s\n' "mission-control" "see NOTES.md" "$holder")"
  status=0
  run MC_HYGIENE_DENYLIST_FILE="$WORK/case/denylist" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "docs/y.md:1: private pattern #1"
  expect_contains "$(output)" "docs/y.md:2: private pattern #2"
  expect_contains "$(output)" "docs/y.md:3: private pattern #3"
  expect_not_contains "$(output)" "docs/x.md"
  expect_not_contains "$(output)" "LICENSE"
  expect_not_contains "$(output)" "$holder"
}

runs_from_a_subdirectory_over_the_whole_repo() {
  put top.txt "host 10.1.2.3"
  put sub/inner.txt "fine"
  local status=0
  (cd "$REPO/sub" && env -u HYGIENE_DENYLIST -u MC_HYGIENE_DENYLIST_FILE -u HYGIENE_BASE_SHA \
    -u HYGIENE_HEAD_SHA -u HYGIENE_PR_TITLE -u HYGIENE_PR_BODY -u GITHUB_ACTIONS \
    python3 "$CHECKER") >"$WORK/case/out" 2>&1 || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "top.txt:1: rfc1918-ip"
}

# --- --extra-path: a directory outside the repository (CI evidence) ----------

EXTRA=$WORK/case/evidence

# extra <relative path> <content>: write a file into the extra directory.
extra() {
  mkdir -p "$(dirname "$EXTRA/$1")"
  printf '%s\n' "$2" >"$EXTRA/$1"
}

an_extra_directory_is_scanned_too() {
  extra transcript.txt "$(printf 'PASS: upload\nserver at 10.1.2.3\n')"
  extra pages/list.html "<p>Example Utilities Ltd</p>"
  local status=0
  run "$CHECKER_ARGS_EXTRA" "$EXTRA" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "extra:transcript.txt:2: rfc1918-ip"
  expect_contains "$(output)" "extra files scanned: 2"
  expect_not_contains "$(output)" "10.1.2.3"
}

a_clean_extra_directory_passes() {
  extra transcript.txt "PASS: upload at http://127.0.0.1:8080 for billing@example.com"
  extra screenshots/x.txt "fine"
  local status=0
  run "$CHECKER_ARGS_EXTRA" "$EXTRA" || status=$?
  expect_status 0 "$status"
  expect_contains "$(output)" "extra files scanned: 2"
}

private_patterns_apply_to_extra_files_and_names() {
  denylist
  extra transcript.txt "$(printf 'ok\nsaw secret-host-zz9\n')"
  extra "pages/hidden-word-qq7.html" "fine"
  local status=0
  run MC_HYGIENE_DENYLIST_FILE="$WORK/case/denylist" "$CHECKER_ARGS_EXTRA" "$EXTRA" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "extra:transcript.txt:2: private pattern #3"
  expect_contains "$(output)" "extra file path: private pattern #4"
  expect_no_private_text
}

binary_extra_files_are_listed_by_name_not_scanned() {
  mkdir -p "$EXTRA/screenshots"
  # NUL bytes make it binary; the text after them is not scanned.
  printf '\x89PNG\r\n\x1a\n\0\0 host 10.1.2.3' >"$EXTRA/screenshots/documents.png"
  local status=0
  run "$CHECKER_ARGS_EXTRA" "$EXTRA" || status=$?
  expect_status 0 "$status"
  expect_contains "$(output)" "extra file not scanned (binary): screenshots/documents.png"
  # Its name is still checked.
  denylist
  printf '\0' >"$EXTRA/screenshots/secret-host-zz9.png"
  status=0
  run MC_HYGIENE_DENYLIST_FILE="$WORK/case/denylist" "$CHECKER_ARGS_EXTRA" "$EXTRA" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "extra file path: private pattern #3"
  expect_no_private_text
}

allow_entries_do_not_exempt_extra_files() {
  extra docs/a.md "host 10.1.2.3"
  put docs/a.md "host 10.1.2.3"
  allow "docs/*.md rfc1918-ip documents an address range"
  local status=0
  run "$CHECKER_ARGS_EXTRA" "$EXTRA" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "extra:docs/a.md:1: rfc1918-ip"
  expect_not_contains "$(output)" "stale entry"
}

a_missing_extra_directory_fails() {
  local status=0
  run "$CHECKER_ARGS_EXTRA" "$WORK/case/no-such-dir" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "hygiene: FAIL: --extra-path is not a directory"
}

for t in \
  a_clean_repo_passes \
  flags_rfc1918_addresses \
  flags_cgnat_addresses \
  allows_documentation_and_loopback_addresses \
  allows_version_numbers_in_lockfiles \
  flags_tailnet_hostnames \
  flags_private_network_hostnames \
  allows_code_that_looks_like_private_hostnames \
  flags_home_directories \
  allows_placeholder_home_directories \
  flags_personal_email_addresses \
  allows_example_and_noreply_email_addresses \
  flags_ssh_urls \
  flags_token_shapes \
  flags_mc_api_tokens \
  private_pattern_in_a_file_fails_without_echoing_it \
  denylist_from_env_works_and_wins_over_the_file \
  a_missing_denylist_is_a_notice_locally \
  in_ci_a_missing_denylist_fails \
  in_ci_a_denylist_without_patterns_fails \
  in_ci_a_denylist_from_env_or_file_passes \
  an_invalid_regex_fails_without_echoing_it \
  an_unexpected_error_prints_no_details \
  private_pattern_in_a_file_path_fails_without_naming_the_file \
  private_pattern_in_the_pr_title_or_body_fails \
  generic_patterns_apply_to_the_pr_too \
  private_pattern_in_a_commit_message_fails \
  only_commits_in_base_to_head_are_scanned \
  an_all_zero_base_checks_only_the_head_commit \
  commits_default_to_the_branch_since_origin_main \
  flags_personal_commit_identities \
  an_allow_entry_exempts_only_its_path \
  a_private_number_exempts_only_that_pattern \
  a_generic_entry_exempts_its_pattern_on_matching_paths \
  an_allow_entry_needs_a_reason \
  a_malformed_allow_entry_fails \
  a_stale_generic_entry_fails \
  untracked_files_are_scanned_too \
  always_allowed_literals_pass \
  runs_from_a_subdirectory_over_the_whole_repo \
  an_extra_directory_is_scanned_too \
  a_clean_extra_directory_passes \
  private_patterns_apply_to_extra_files_and_names \
  binary_extra_files_are_listed_by_name_not_scanned \
  allow_entries_do_not_exempt_extra_files \
  a_missing_extra_directory_fails; do
  test_case "$t"
done

echo "hygiene tests: $passed passed, $failed failed"
((failed == 0))
