# Contributing

Thanks for helping. mission-control is small on purpose: one binary,
Postgres as the source of truth, everything else derived or optional.

## Workflow: test-first

Every change in behaviour starts with a failing test:

1. Write one test through a public interface (the HTTP router, `/api/v1`,
   a service function, the CLI) and watch it fail for the right reason.
2. Make it pass with the smallest change.
3. Refactor with the tests green.

Work in small vertical slices: one test, then its implementation. A bug
fix starts with a test that reproduces the bug. Deployment files follow
the same rule: add or change a check in `scripts/check_config.py` (or a
case in `scripts/test-deploy.sh` for the deploy command) before changing
`compose.yaml`, a workflow, the Dockerfile or `deploy/deploy.sh`.

### Tests-touched check

`scripts/check_tests_touched.py` (run by `scripts/check-config.sh`, so in
the `config` CI job) fails a change that edits production code without
touching a test. It compares the pull request (or push) from its merge
base; locally, `python3 scripts/check_tests_touched.py` checks the branch
since `origin/main` plus uncommitted work.

- Production code: Rust under `src/` and `crates/*/src/` (not
  `crates/test-support`), `build.rs`, and `migrations/` (a new migration
  needs a test too, e.g. a schema test).
- A test change: anything under `tests/`, `crates/*/tests/`,
  `crates/test-support/`, `scripts/test-*.sh`, `scripts/e2e*.sh`, or lines
  inside a `#[cfg(test)]` item or a `#[test]` / `#[tokio::test]` /
  `#[sqlx::test]` function of a production file.
- Not counted as production: comment and whitespace changes (doc comments
  on clap derives are `--help` text and do count), deletions with no added
  code, renames with identical content.

A refactor that changes production lines needs a touched test too. There
is no bypass (label, trailer, pull request text or env switch); if the rule
is wrong for a case, change the checker and its tests
(`scripts/test-tests-touched.sh`) in a reviewed pull request.

## Running the checks

```sh
export DATABASE_URL=postgres://user:password@127.0.0.1:5432/postgres  # a role that can CREATE DATABASE
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
scripts/check-config.sh
```

Each integration test gets its own throwaway database (`#[sqlx::test]`).
Search and text extraction are faked in tests (`MemoryIndex`, fake
extractors in `crates/test-support`, the helpers both test suites share;
they return `Result` and tests use `?`); tests needing a real Meilisearch or real
OCR models are `#[ignore]`d, see the README. `scripts/check-config.sh`
uses Python 3 with PyYAML, bash and git, and also runs `docker compose
config`, actionlint and shellcheck when they are installed (CI requires
all of them, at the versions pinned in the `config` job of
`.github/workflows/pipeline.yml`; use
the same versions locally so findings match).

## Conventions

- Lints are set once in `[workspace.lints]` (root `Cargo.toml`) and every
  package inherits them (`[lints] workspace = true`): no
  `unwrap`/`expect`/`panic!`/`todo!` outside tests (`clippy.toml` allows
  them in test functions), no `unsafe`, and no `#[allow]`/`#[expect]`
  attributes; return an error or restructure instead. Shared test
  helpers return `Result`. `scripts/check_config.py` enforces the table
  and the absence of suppression attributes.
- Seams are traits (`Extractor`, `SearchIndex`); tests fake those, never
  Postgres.
- The rules for new documents and records (amount format and limits,
  currencies, required amounts, record kinds, description limits, the
  rule codes) live once in `crates/mc-rules` (std only, no
  dependencies), used by `src/validation.rs` and by `mc` before it sends
  anything: change a rule there, never copy it.
- Queries are runtime-checked (`sqlx::query*`), so building needs no
  database. Migrations in `migrations/` are append-only and should be
  additive, because deploys roll forward (see docs/deployment.md).
- Extraction and OCR stay local; no hosted extraction service.
- UI: askama templates (auto-escaped) and vendored htmx, no inline
  scripts or styles, no JavaScript build step.

## Keep it generic

The repository is public. Code, docs, tests, fixtures and commit messages
use placeholders (`example.com`, `nas.example.com`, `100.x.y.z`,
`change-me`) and generic words ("app host", "storage host / NAS",
"documents share", "the operator", "bots"). Never commit real hostnames,
addresses, user or bot names, tokens or `.env` files; only `.env.example`.

### Repo hygiene check

`scripts/check_hygiene.py` (run by `scripts/check-config.sh`, so in the
`config` CI job) enforces this. It scans:

- every tracked file (plus untracked, not ignored files on a local run),
  line by line; binary files are skipped;
- the commit messages of the change and the commits' author and
  committer addresses;
- the pull request title and body.

Public patterns, defined in the checker: private IPv4 addresses (RFC 1918
and the 100.64.0.0/10 shared range; documentation ranges and loopback are
fine), `*.ts.net` names, hostnames under `.local`, `.lan`, `.internal` and
`.home.arpa`, home directories (placeholders such as `/home/me` are
fine), email addresses other than `example.com`/`example.org` and noreply
addresses, `ssh:` URLs, and the shapes of GitHub tokens, Tailscale keys
and PEM private keys.

A private denylist adds patterns that would themselves reveal what they
protect. It is a repository secret, `HYGIENE_DENYLIST` (one Python regex
per line; blank lines and `#` comments allowed), that only the `config`
job and the `e2e` job's evidence scans read. On a hit the check prints only where
(`file:line`, `commit <sha>`, `pr-title`, `pr-body`, or "tracked file
path" for a file name) and which pattern (a public pattern's name, or
`private pattern #N`, N being the line number in the denylist), never the
matched text or the pattern.

In CI (`GITHUB_ACTIONS=true`) the denylist is mandatory: when it is
missing, empty or has no patterns (only blank lines and comments), the
check fails, saying "the repository secret HYGIENE_DENYLIST is not
available to this run". There is no switch to turn this off. Pull
requests from forks do not get secrets, so their `config` and `e2e` jobs
fail this check by design. Locally, without a denylist, the check prints a
notice and checks the public patterns only.

Run it locally:

```sh
python3 scripts/check_hygiene.py                    # public patterns only
MC_HYGIENE_DENYLIST_FILE=/path/to/denylist.txt python3 scripts/check_hygiene.py
scripts/test-hygiene.sh                             # the checker's own tests
python3 scripts/check_hygiene.py --extra-path DIR   # also scan the files under DIR
```

`--extra-path DIR` (repeatable) adds a directory outside the repository,
such as the e2e job's evidence: every file's contents (files with NUL
bytes, e.g. screenshots, are listed by name and not scanned) and every
file's path relative to `DIR`. Hits are reported as `extra:<path>:<line>`
or `extra file path`, with the same rules as above; the allow file never
exempts these files.

Inputs, all optional (CI sets them):

| variable | meaning |
|---|---|
| `HYGIENE_DENYLIST` | the denylist itself (wins over the file) |
| `MC_HYGIENE_DENYLIST_FILE` | a path to the denylist, for local runs |
| `HYGIENE_BASE_SHA`, `HYGIENE_HEAD_SHA` | the commits `base..head` to check; an all-zero base checks only `head`. Default: the branch since `origin/main`; without `origin/main`, commits are skipped with a notice |
| `HYGIENE_PR_TITLE`, `HYGIENE_PR_BODY` | the pull request text |

Exceptions live in `scripts/hygiene-allow.txt`, one per line:
`<path-glob> <selector> <reason>`. The selector is a public pattern name,
`private:N` or `private:*`; the reason is required, and must not say what
a private pattern matches. An exception covers only the files its glob
matches. A malformed line, a missing reason or a public-pattern entry
that no longer exempts anything fails the check. There is no inline
marker and no switch to turn the check off: fix the text, or add a
reviewed entry to the allow file.

## End-to-end test

`scripts/e2e.sh` runs real `mc` commands against a running server and
asserts every result: whoami, upload (fields, dedup), search, get,
download (SHA-256), describe, records, the spending, monthly and
balances reports with exact totals, the refusals (no description: exit
2; read-only token: exit 5, `HTTP 403 forbidden`; mc's own checks of
the server's rules, with mc pointed at a dead loopback port: a bill
without an amount, a malformed amount, a statement with only a total and
a transaction without an amount exit 2 with the code, not 4; the server's
rules over curl: the same kinds of requests get their codes in a 400,
while a duplicate without a description returns the stored document; an
unknown record kind through mc exits 7) and the web UI pages.
Its data is synthetic and generated by the script. It prints a
transcript with a PASS/FAIL line per assertion and exits 1 if any
failed; the transcript (tally first) and the fetched pages go to
`$EVIDENCE_DIR`. Tokens come from the environment and are never printed.
`scripts/e2e-screenshots.sh` then saves screenshots of `/documents` and
the search page to `$EVIDENCE_DIR/screenshots/` with headless Chrome,
Chromium or Firefox, and fails if one is missing.

CI runs both in the `e2e` job against `compose.ci.yaml` (see
docs/deployment.md, "The e2e job"). The evidence appears in the run's
step summary, in the `e2e-evidence` artifact and, for pull requests from
this repository, in one comment on the pull request.

Locally, against a **fresh** stack (empty database and index: the
totals are exact), for example with Docker:

```sh
docker build -t mission-control:ci .
docker compose -f compose.ci.yaml up -d --wait
token() { docker compose -f compose.ci.yaml exec -T app mission-control create-token "$@" 2>/dev/null; }
export E2E_RW_TOKEN=$(token --name e2e-bot --scope read --scope write)
export E2E_RO_TOKEN=$(token --name e2e-reader --scope read)
cargo build -p mc
MC_URL=http://127.0.0.1:8080 MC_BIN=target/debug/mc EVIDENCE_DIR=/tmp/e2e-evidence scripts/e2e.sh
MC_URL=http://127.0.0.1:8080 EVIDENCE_DIR=/tmp/e2e-evidence scripts/e2e-screenshots.sh
docker compose -f compose.ci.yaml down -v
```

Without Docker, run `mission-control serve` with a throwaway database,
Meilisearch and `ORIGINALS_DIR`, create the two tokens with
`mission-control create-token` and point `MC_URL` at it. The bot names
default to `e2e-bot` and `e2e-reader` (`E2E_BOT_NAME`,
`E2E_READER_NAME`).

## Commits and pull requests

Small, focused commits with a clear message (`feat: ...`, `fix: ...`,
`test: ...`, `docs: ...`). Pull requests run CI; deploys happen only from
`main`.

## License

By contributing you agree that your contributions are licensed under the
MIT license in [LICENSE](LICENSE).
