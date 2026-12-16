#!/usr/bin/env bash
# Tests for scripts/check_tests_touched.py, the tests-touched check. Every
# case builds a throwaway git repository in a temp dir, commits a change on
# top of a base commit and runs the checker over base...head. Run directly
# or through scripts/check-config.sh.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
CHECKER="$ROOT/scripts/check_tests_touched.py"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

passed=0
failed=0

# --- fixture -----------------------------------------------------------------

REPO=$WORK/case/repo

git_quiet() { git -c init.defaultBranch=main -c user.name=test -c user.email=test@example.com "$@" >/dev/null 2>&1; }

# A small workspace: a library with a tests module, a test file, a
# migration, a template, a lockfile, docs and a workflow. BASE is its commit.
setup() {
  rm -rf "$WORK/case"
  mkdir -p "$REPO"
  git_quiet init "$REPO"
  put src/lib.rs '//! Library.

pub fn add(a: i32, b: i32) -> i32 {
    a + b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds() {
        assert_eq!(add(1, 2), 3);
    }
}'
  put src/util.rs 'pub fn twice(x: i32) -> i32 {
    x * 2
}

pub fn thrice(x: i32) -> i32 {
    x * 3
}'
  put tests/api.rs '#[test]
fn api() {}'
  put crates/test-support/src/lib.rs 'pub fn helper() {}'
  put crates/mc/src/main.rs 'fn main() {}'
  put migrations/0001_init.sql 'CREATE TABLE t (id int);'
  put templates/page.html '<h1>{{ title }}</h1>
<p>{{ body }}</p>
<footer>Footer</footer>'
  put Cargo.lock '# lock'
  put Cargo.toml '[workspace]'
  put docs/api.md '# API'
  put .github/workflows/pipeline.yml 'name: Pipeline'
  commit "initial"
  BASE=$(sha HEAD)
}

sha() { git -C "$REPO" rev-parse "$1"; }

# put <path> <content>: write a file and stage it.
put() {
  mkdir -p "$(dirname "$REPO/$1")"
  printf '%s\n' "$2" >"$REPO/$1"
  git_quiet -C "$REPO" add -- "$1"
}

# edit <path> <old> <new>: replace the first <old> in a file and stage it;
# the old text must be there.
edit() {
  python3 - "$REPO/$1" "$2" "$3" <<'PY'
import sys
path, old, new = sys.argv[1:]
text = open(path).read()
assert old in text, f"{old!r} not in {path}"
open(path, "w").write(text.replace(old, new, 1))
PY
  git_quiet -C "$REPO" add -- "$1"
}

commit() { git_quiet -C "$REPO" add -A; git_quiet -C "$REPO" commit --allow-empty -m "$1"; }

# Run the checker in the fixture repo, isolated from the caller's
# environment (CI runs these tests with its own range in env); extra env
# as leading VAR=value.
run() {
  (cd "$REPO" && env -u HYGIENE_BASE_SHA -u HYGIENE_HEAD_SHA -u GITHUB_ACTIONS \
    "$@" python3 "$CHECKER") >"$WORK/case/out" 2>&1
}

# check_change <message>: commit the staged change and run the checker over
# BASE...HEAD; sets status.
check_change() {
  commit "$1"
  status=0
  run HYGIENE_BASE_SHA="$BASE" HYGIENE_HEAD_SHA="$(sha HEAD)" || status=$?
}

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
expect_fails_for() { # production paths
  expect_status 1 "$status"
  local path
  for path in "$@"; do
    expect_contains "$(output)" "  $path"
  done
  expect_contains "$(output)" "add or change a test that fails without this change"
  expect_contains "$(output)" "FAILED"
}
expect_passes() {
  expect_status 0 "$status"
  expect_contains "$(output)" "; OK"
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

production_change_without_a_test_fails() {
  edit src/util.rs 'x * 2' 'x + x'
  check_change "refactor"
  expect_fails_for src/util.rs
  expect_contains "$(output)" "tests-touched: 1 production file(s) changed, 0 test file(s)/region(s) changed; FAILED"
}

production_change_with_a_test_file_passes() {
  edit src/util.rs 'x * 2' 'x + x'
  edit tests/api.rs 'fn api() {}' 'fn api() { assert_eq!(2, 2); }'
  check_change "feat"
  expect_passes
  expect_contains "$(output)" "tests-touched: 1 production file(s) changed, 1 test file(s)/region(s) changed; OK"
}

a_migration_alone_fails() {
  put migrations/0002_more.sql 'ALTER TABLE t ADD COLUMN name text;'
  check_change "migration"
  expect_fails_for migrations/0002_more.sql
}

a_migration_with_a_test_passes() {
  put migrations/0002_more.sql 'ALTER TABLE t ADD COLUMN name text;'
  put tests/schema.rs '#[test]
fn has_name() {}'
  check_change "migration"
  expect_passes
}

a_template_change_alone_fails() {
  edit templates/page.html '<h1>{{ title }}</h1>' '<h2>{{ title }}</h2>'
  check_change "template"
  expect_fails_for templates/page.html
}

a_template_change_with_a_test_passes() {
  edit templates/page.html '<h1>{{ title }}</h1>' '<h2>{{ title }}</h2>'
  edit tests/api.rs 'fn api() {}' 'fn api() { assert_eq!(2, 2); }'
  check_change "template"
  expect_passes
  expect_contains "$(output)" "tests-touched: 1 production file(s) changed, 1 test file(s)/region(s) changed; OK"
}

# A template comment is template text like any other: no comment exemption.
a_template_comment_change_is_production() {
  edit templates/page.html '<footer>' '{# The footer. #}
<!-- Shown on every page. -->
<footer>'
  check_change "template comment"
  expect_fails_for templates/page.html
}

a_template_whitespace_change_passes() {
  edit templates/page.html '<p>{{ body }}</p>' '
  <p>{{ body }}</p>  '
  check_change "template whitespace"
  expect_passes
  expect_contains "$(output)" "not counted (comments or whitespace only): templates/page.html"
}

a_template_rename_or_deletion_passes() {
  put templates/gone.html '<p>Gone</p>'
  put templates/list.html '<ul>
<li>{{ first }}</li>
<li>{{ second }}</li>
</ul>'
  commit "templates"
  BASE=$(sha HEAD)
  git_quiet -C "$REPO" mv templates/page.html templates/layout.html
  git_quiet -C "$REPO" rm -q templates/gone.html
  edit templates/list.html '<li>{{ second }}</li>
' ''
  check_change "template rename and removals"
  expect_passes
  expect_contains "$(output)" "0 production file(s) changed"
}

a_client_crate_change_is_production() {
  edit crates/mc/src/main.rs 'fn main() {}' 'fn main() { println!("hi"); }'
  check_change "mc"
  expect_fails_for crates/mc/src/main.rs
}

a_client_crate_test_counts() {
  edit crates/mc/src/main.rs 'fn main() {}' 'fn main() { println!("hi"); }'
  put crates/mc/tests/hi.rs '#[test]
fn hi() {}'
  check_change "mc"
  expect_passes
}

a_build_script_change_is_production() {
  put build.rs 'fn main() { println!("cargo:rerun-if-changed=migrations"); }'
  check_change "build"
  expect_fails_for build.rs
}

test_support_is_a_test_change_not_production() {
  edit crates/test-support/src/lib.rs 'pub fn helper() {}' 'pub fn helper() { let _ = 1; }'
  check_change "test-support"
  expect_passes
  expect_contains "$(output)" "tests-touched: 0 production file(s) changed, 1 test file(s)/region(s) changed; OK"
  # And it is evidence for a production change.
  edit src/util.rs 'x * 2' 'x + x'
  check_change "refactor"
  expect_passes
}

test_scripts_count_as_tests() {
  local script
  for script in scripts/test-deploy.sh scripts/e2e.sh scripts/e2e-screenshots.sh; do
    setup
    edit src/util.rs 'x * 2' 'x + x'
    put "$script" 'true'
    check_change "with $script"
    expect_passes
  done
  # Other scripts are neither.
  setup
  edit src/util.rs 'x * 2' 'x + x'
  put scripts/check-config.sh 'true'
  check_change "with a check script"
  expect_fails_for src/util.rs
}

lockfile_manifest_docs_and_workflow_changes_pass() {
  put Cargo.lock '# lock v2'
  put Cargo.toml '[workspace]
members = []'
  put docs/api.md '# API v2'
  put .github/workflows/pipeline.yml 'name: Pipeline v2'
  put Dockerfile 'FROM scratch'
  put compose.yaml 'services: {}'
  check_change "config"
  expect_passes
  expect_contains "$(output)" "tests-touched: 0 production file(s) changed, 0 test file(s)/region(s) changed; OK"
}

a_new_test_in_the_tests_module_passes() {
  edit src/lib.rs '    a + b' '    b + a'
  edit src/lib.rs '        assert_eq!(add(1, 2), 3);
    }' '        assert_eq!(add(1, 2), 3);
    }

    #[test]
    fn commutes() {
        assert_eq!(add(2, 1), 3);
    }'
  check_change "feat"
  expect_passes
  expect_contains "$(output)" "tests-touched: 1 production file(s) changed, 1 test file(s)/region(s) changed; OK"
}

a_change_only_inside_the_tests_module_is_not_production() {
  edit src/lib.rs 'assert_eq!(add(1, 2), 3);' 'assert_eq!(add(2, 2), 4);'
  check_change "test"
  expect_passes
  expect_contains "$(output)" "tests-touched: 0 production file(s) changed, 1 test file(s)/region(s) changed; OK"
}

a_change_outside_the_tests_module_fails() {
  edit src/lib.rs '    a + b' '    b + a'
  check_change "refactor"
  expect_fails_for src/lib.rs
}

# replace_lib <content>: the base has src/lib.rs = <content>.
replace_lib() {
  put src/lib.rs "$1"
  commit "lib"
  BASE=$(sha HEAD)
}

# Rust fixtures are written to files from heredocs (quotes and backslashes
# verbatim). lib_base: the base has src/lib.rs = stdin.
lib_base() {
  cat >"$REPO/src/lib.rs"
  commit "lib"
  BASE=$(sha HEAD)
}

# change_g: change only the body of g (a production function placed after
# the decoys) and check.
change_g() {
  edit src/lib.rs '    1 // g' '    2 // g'
  check_change "g"
}

# Each decoy holds an opening brace a careless lexer would count: the tests
# module would then run on over g, and the change to g would pass as test.
braces_in_literals_and_comments_do_not_extend_a_test_module() {
  lib_base <<'RS'
#[cfg(test)]
mod tests {
    fn chars<'a>(s: &'a str) -> &'a str {
        let _ = ('{', b'{', '\'', '\\', "\"{", "\\");
        let _ = ('\"', "{");
        let _ = (r"\", "{");
        let _ = r#"a " { "#;
        let _ = br##"b "# { "##;
        // {
        /* { /* nested { */ { */
        /** { */
        s
    }
}

pub fn g() -> u8 {
    1 // g
}
RS
  change_g
  expect_fails_for src/lib.rs
}

# Each decoy would open a test region that ran on over g.
cfg_test_in_strings_and_comments_does_not_start_a_test_region() {
  lib_base <<'RS'
pub fn f() -> [&'static str; 2] {
    // #[cfg(test)] mod a { {
    /* #[cfg(test)] mod b { { */
    ["#[cfg(test)] mod c { {", r#"#[test] fn d() { { "#]
}

pub fn g() -> u8 {
    1 // g
}
RS
  change_g
  expect_fails_for src/lib.rs
}

a_change_inside_a_test_module_after_decoys_is_a_test() {
  lib_base <<'RS'
pub fn f() -> &'static str {
    "} } }" // }
}

#[cfg(test)]
mod tests {
    #[test]
    fn t() {
        let _ = ('}', "}");
        let _ = 1; // t
    }
}
RS
  edit src/lib.rs 'let _ = 1; // t' 'let _ = 2; // t'
  check_change "t"
  expect_passes
  expect_contains "$(output)" "0 production file(s) changed, 1 test file(s)/region(s) changed"
}

several_test_modules_and_test_attribute_forms_count() {
  replace_lib 'pub fn f() -> u8 {
    1
}

#[cfg(test)]
mod first {
    #[test]
    fn a() {}
}

pub fn g() -> u8 {
    2
}

#[cfg(all(test, feature = "x"))]
mod second {
    fn b() {}
}

#[tokio::test]
async fn c() {}

#[sqlx::test(migrations = "./migrations")]
async fn d(pool: PgPool) {
    let _ = pool;
}

#[test]
#[ignore]
fn e() {}'
  local old new
  for old in 'fn b() {}' 'async fn c() {}' 'let _ = pool;' 'fn e() {}'; do
    new=${old/\{\}/\{ let _ = 1; \}}
    [[ $old == 'let _ = pool;' ]] && new='let _ = (pool, 1);'
    edit src/lib.rs '    2
}' '    3
}'
    edit src/lib.rs "$old" "$new"
    check_change "with $old"
    expect_passes
    expect_contains "$(output)" "1 production file(s) changed, 1 test file(s)/region(s) changed; OK"
    edit src/lib.rs '    3
}' '    2
}'
    commit "back"
    BASE=$(sha HEAD)
  done
}

cfg_not_test_is_production() {
  replace_lib '#[cfg(not(test))]
pub fn f() -> u8 {
    1
}

#[cfg(any(test, feature = "x"))]
pub fn g() -> u8 {
    1
}'
  edit src/lib.rs '    1' '    2'
  check_change "f"
  expect_fails_for src/lib.rs
  setup
  replace_lib '#[cfg(any(test, feature = "x"))]
pub fn g() -> u8 {
    1
}'
  edit src/lib.rs '    1' '    2'
  check_change "g"
  expect_fails_for src/lib.rs
}

comment_and_whitespace_only_changes_pass() {
  edit src/util.rs 'pub fn twice(x: i32) -> i32 {' '/// Doubles.
pub fn twice(x: i32) -> i32 {
    // Cheaper than a shift? /* no matter */

'
  edit src/lib.rs '//! Library.' '//! The library.'
  edit src/lib.rs '    a + b' '    a  +  b // sum'
  put migrations/0001_init.sql '-- The first table.
CREATE TABLE t (id int);'
  check_change "docs"
  expect_passes
  expect_contains "$(output)" "tests-touched: 0 production file(s) changed, 0 test file(s)/region(s) changed; OK"
  expect_contains "$(output)" "not counted (comments or whitespace only): migrations/0001_init.sql, src/lib.rs, src/util.rs"
}

reformatting_is_whitespace_only() {
  edit src/util.rs 'pub fn twice(x: i32) -> i32 {
    x * 2
}' 'pub fn twice(
    x: i32
) -> i32 { x * 2 }'
  check_change "fmt"
  expect_passes
  expect_contains "$(output)" "0 production file(s) changed"
}

a_code_change_beside_a_comment_change_fails() {
  edit src/util.rs '    x * 2' '    // Doubles.
    x + x'
  check_change "refactor"
  expect_fails_for src/util.rs
}

a_string_or_comment_marker_change_is_code() {
  put src/strings.rs 'pub const A: &str = "a // b";'
  commit "strings"
  BASE=$(sha HEAD)
  edit src/strings.rs 'a // b' 'a // c'
  check_change "string"
  expect_fails_for src/strings.rs
}

doc_comments_on_clap_definitions_are_behaviour() {
  put crates/mc/src/cli.rs '#[derive(Parser)]
pub struct Cli {
    /// Upload a file.
    pub upload: bool,
}'
  commit "cli"
  BASE=$(sha HEAD)
  edit crates/mc/src/cli.rs '/// Upload a file.' '/// Upload one file.'
  check_change "help"
  expect_fails_for crates/mc/src/cli.rs
}

deleting_production_code_passes() {
  edit src/util.rs '

pub fn thrice(x: i32) -> i32 {
    x * 3
}' ''
  git_quiet -C "$REPO" rm -q src/lib.rs
  check_change "remove"
  expect_passes
  expect_contains "$(output)" "0 production file(s) changed"
}

a_deletion_with_an_added_line_is_a_change() {
  edit src/util.rs 'pub fn thrice(x: i32) -> i32 {
    x * 3
}' 'pub fn thrice(x: i32) -> i32 { x * 4 }'
  check_change "change"
  expect_fails_for src/util.rs
}

a_pure_rename_passes() {
  git_quiet -C "$REPO" mv src/util.rs src/numbers.rs
  git_quiet -C "$REPO" mv crates/mc/src/main.rs crates/mc/src/bin.rs
  check_change "rename"
  expect_passes
  expect_contains "$(output)" "0 production file(s) changed"
}

a_rename_with_a_code_change_fails() {
  git_quiet -C "$REPO" mv src/util.rs src/numbers.rs
  edit src/numbers.rs 'x * 3' 'x + x + x'
  check_change "rename"
  expect_fails_for src/numbers.rs
}

an_inner_cfg_test_makes_the_whole_file_test_code() {
  put src/checks.rs '#![cfg(test)]

fn check() -> u8 {
    1
}'
  commit "checks"
  BASE=$(sha HEAD)
  edit src/checks.rs '    1' '    2'
  check_change "checks"
  expect_passes
  expect_contains "$(output)" "0 production file(s) changed, 1 test file(s)/region(s) changed"
}

there_is_no_bypass() {
  edit src/util.rs 'x * 2' 'x + x'
  commit "refactor

skip-tests: true
[skip ci]"
  status=0
  run HYGIENE_BASE_SHA="$BASE" HYGIENE_HEAD_SHA="$(sha HEAD)" HYGIENE_PR_TITLE="[skip tests]" \
    HYGIENE_PR_BODY="no-tests-needed" SKIP_TESTS_TOUCHED=1 TESTS_TOUCHED=skip GITHUB_ACTIONS=true || status=$?
  expect_fails_for src/util.rs
}

only_the_range_from_the_merge_base_counts() {
  # main moves on with a test after the branch point; the branch has none.
  git_quiet -C "$REPO" checkout -b topic
  edit src/util.rs 'x * 2' 'x + x'
  commit "topic"
  git_quiet -C "$REPO" checkout main
  put tests/other.rs '#[test]
fn other() {}'
  commit "main"
  local main_tip
  main_tip=$(sha HEAD)
  status=0
  run HYGIENE_BASE_SHA="$main_tip" HYGIENE_HEAD_SHA="$(sha topic)" || status=$?
  expect_fails_for src/util.rs
}

an_all_zero_base_checks_only_the_head_commit() {
  put tests/early.rs '#[test]
fn early() {}'
  commit "a test"
  edit src/util.rs 'x * 2' 'x + x'
  commit "refactor"
  local zero
  zero=$(printf '0%.0s' {1..40})
  status=0
  run HYGIENE_BASE_SHA="$zero" HYGIENE_HEAD_SHA="$(sha HEAD)" || status=$?
  expect_fails_for src/util.rs
  # A root commit has no parent: everything in it is new.
  status=0
  run HYGIENE_BASE_SHA="$zero" HYGIENE_HEAD_SHA="$BASE" || status=$?
  expect_passes
}

an_unknown_base_is_skipped_with_a_notice() {
  edit src/util.rs 'x * 2' 'x + x'
  commit "refactor"
  status=0
  run HYGIENE_BASE_SHA="$(printf 'ab%.0s' {1..20})" HYGIENE_HEAD_SHA="$(sha HEAD)" || status=$?
  expect_status 0 "$status"
  expect_contains "$(output)" "NOTICE: HYGIENE_BASE_SHA is not in this clone; tests-touched check skipped"
  status=0
  run HYGIENE_BASE_SHA="$(printf 'ab%.0s' {1..20})" HYGIENE_HEAD_SHA="$(sha HEAD)" GITHUB_ACTIONS=true || status=$?
  expect_contains "$(output)" "::notice::HYGIENE_BASE_SHA is not in this clone"
}

an_unknown_head_fails() {
  status=0
  run HYGIENE_BASE_SHA="$BASE" HYGIENE_HEAD_SHA="$(printf 'cd%.0s' {1..20})" || status=$?
  expect_status 1 "$status"
  expect_contains "$(output)" "tests-touched: FAIL: HYGIENE_HEAD_SHA is not a commit in this clone"
}

without_a_range_or_origin_main_it_is_skipped_with_a_notice() {
  edit src/util.rs 'x * 2' 'x + x'
  commit "refactor"
  status=0
  run || status=$?
  expect_status 0 "$status"
  expect_contains "$(output)" "NOTICE: no range (HYGIENE_BASE_SHA or origin/main); tests-touched check skipped"
}

# A local run: the branch since origin/main plus uncommitted work.
locally_it_checks_the_branch_and_the_working_tree() {
  git_quiet -C "$REPO" update-ref refs/remotes/origin/main "$BASE"
  git_quiet -C "$REPO" checkout -b topic
  edit src/util.rs 'x * 2' 'x + x'
  commit "committed"
  status=0
  run || status=$?
  expect_fails_for src/util.rs
  # Uncommitted, unstaged changes count.
  printf '\n// note\npub fn four() -> i32 { 4 }\n' >>"$REPO/src/lib.rs"
  status=0
  run || status=$?
  expect_fails_for src/util.rs src/lib.rs
  # So does a new, untracked test file.
  mkdir -p "$REPO/tests"
  printf '#[test]\nfn four() {}\n' >"$REPO/tests/four.rs"
  status=0
  run || status=$?
  expect_passes
  expect_contains "$(output)" "tests-touched: 2 production file(s) changed, 1 test file(s)/region(s) changed; OK"
  # An untracked production file counts too.
  rm "$REPO/tests/four.rs"
  printf 'pub fn five() {}\n' >"$REPO/src/five.rs"
  status=0
  run || status=$?
  expect_fails_for src/five.rs
}

for t in \
  production_change_without_a_test_fails \
  production_change_with_a_test_file_passes \
  a_migration_alone_fails \
  a_migration_with_a_test_passes \
  a_template_change_alone_fails \
  a_template_change_with_a_test_passes \
  a_template_comment_change_is_production \
  a_template_whitespace_change_passes \
  a_template_rename_or_deletion_passes \
  a_client_crate_change_is_production \
  a_client_crate_test_counts \
  a_build_script_change_is_production \
  test_support_is_a_test_change_not_production \
  test_scripts_count_as_tests \
  lockfile_manifest_docs_and_workflow_changes_pass \
  a_new_test_in_the_tests_module_passes \
  a_change_only_inside_the_tests_module_is_not_production \
  a_change_outside_the_tests_module_fails \
  braces_in_literals_and_comments_do_not_extend_a_test_module \
  cfg_test_in_strings_and_comments_does_not_start_a_test_region \
  a_change_inside_a_test_module_after_decoys_is_a_test \
  several_test_modules_and_test_attribute_forms_count \
  cfg_not_test_is_production \
  comment_and_whitespace_only_changes_pass \
  reformatting_is_whitespace_only \
  a_code_change_beside_a_comment_change_fails \
  a_string_or_comment_marker_change_is_code \
  doc_comments_on_clap_definitions_are_behaviour \
  deleting_production_code_passes \
  a_deletion_with_an_added_line_is_a_change \
  a_pure_rename_passes \
  a_rename_with_a_code_change_fails \
  an_inner_cfg_test_makes_the_whole_file_test_code \
  there_is_no_bypass \
  only_the_range_from_the_merge_base_counts \
  an_all_zero_base_checks_only_the_head_commit \
  an_unknown_base_is_skipped_with_a_notice \
  an_unknown_head_fails \
  without_a_range_or_origin_main_it_is_skipped_with_a_notice \
  locally_it_checks_the_branch_and_the_working_tree; do
  test_case "$t"
done

echo "tests-touched tests: $passed passed, $failed failed"
((failed == 0))
