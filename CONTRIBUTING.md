# Contributing

Thanks for helping. mission-control is small on purpose: one binary,
Postgres as the source of truth, everything else derived or optional.

## Workflow: test-first

Every change in behaviour starts with one failing test through a public
interface (the HTTP router, `/api/v1`, a service function, the CLI), then
the smallest change that passes it, then refactoring with the tests green.
A bug fix starts with a test that reproduces the bug; a deployment change
with a check in `scripts/check_config.py` or a case in
`scripts/test-deploy.sh`.

### Tests-touched check

`scripts/check_tests_touched.py` (in `scripts/check-config.sh`) fails a
change that edits production code without touching a test. Locally,
`python3 scripts/check_tests_touched.py` checks the branch since
`origin/main` plus uncommitted work.

- Production code: Rust under `src/` and `crates/*/src/` (not
  `crates/test-support`), `build.rs`, `migrations/` (a new migration
  needs a test too, e.g. a schema test), and `templates/` (any
  non-whitespace change, template comments included).
- A test change: anything under `tests/`, `crates/*/tests/`,
  `crates/test-support/`, `scripts/test-*.sh`, `scripts/e2e*.sh`, or lines
  inside a `#[cfg(test)]` item or a `#[test]` / `#[tokio::test]` /
  `#[sqlx::test]` function of a production file.
- Not counted as production: comment and whitespace changes (doc comments
  on clap derives are `--help` text and do count), deletions with no added
  code, renames with identical content.

There is no bypass; if the rule is wrong for a case, change the checker
and its tests (`scripts/test-tests-touched.sh`).

## Running the checks

```sh
export DATABASE_URL=postgres://user:password@127.0.0.1:5432/postgres  # a role that can CREATE DATABASE
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
scripts/check-config.sh
```

Tests needing a real Meilisearch or real OCR models are `#[ignore]`d,
see the README. `scripts/check-config.sh` needs Python 3 with PyYAML, bash
and git, and runs `docker compose config`, actionlint and shellcheck when
installed (CI requires them at the versions pinned in the `config` job of
`.github/workflows/pipeline.yml`; use the same versions locally).

## Conventions

- Lints: `[workspace.lints]` in the root `Cargo.toml`, enforced by clippy
  and `scripts/check_config.py` (no suppression attributes: return an
  error or restructure instead).
- Seams are traits (`Extractor`, `SearchIndex`); tests fake those, never
  Postgres.
- The rules for new documents and records (amount format and limits,
  currencies, required amounts, record kinds, description limits, the
  rule codes) live once in `crates/mc-rules` (std only), used by
  `src/validation.rs` and by `mc` before it sends anything: change a rule
  there, never copy it.
- Queries are runtime-checked (`sqlx::query*`), so building needs no
  database. Migrations in `migrations/` are append-only and should be
  additive, because deploys roll forward (see docs/deployment.md).
- Extraction and OCR stay local; no hosted extraction service.
- UI: askama templates (auto-escaped) and vendored htmx, no inline
  scripts or styles, no JavaScript build step.

## Keep it generic

The repository is public: placeholders only (`example.com`, `100.x.y.z`,
`change-me`), enforced by the repo hygiene check below. Secrets stay out
of it (only `.env.example` is committed); the check's token patterns catch
common shapes and real-shape `mc_` tokens (`mc-token`).

### Repo hygiene check

`scripts/check_hygiene.py` (in `scripts/check-config.sh`) scans tracked
files, the change's commits and the pull request text against public
patterns (in the checker) and a private denylist: the repository secret
`HYGIENE_DENYLIST`, one Python regex per line (blank lines and `#`
comments allowed). The denylist is mandatory in CI, so pull requests from
forks, which get no secrets, fail this check. Locally, without a
denylist, it checks the public patterns only.

Run it locally:

```sh
python3 scripts/check_hygiene.py                    # public patterns only
MC_HYGIENE_DENYLIST_FILE=/path/to/denylist.txt python3 scripts/check_hygiene.py
scripts/test-hygiene.sh                             # the checker's own tests
python3 scripts/check_hygiene.py --extra-path DIR   # also scan the files under DIR
```

`--extra-path DIR` (repeatable) also scans a directory outside the
repository, such as the e2e job's evidence; the allow file never exempts
it.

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
marker or off switch: fix the text, or add an entry to the allow file.

## End-to-end test

`scripts/e2e.sh` runs real `mc` commands (and the server's rules over
curl) against a running server with synthetic data and asserts every
result; it exits 1 if any assertion failed and writes the transcript and
fetched pages to `$EVIDENCE_DIR`. `scripts/e2e-screenshots.sh` then saves
screenshots to `$EVIDENCE_DIR/screenshots/` with headless Chrome, Chromium
or Firefox. CI runs both in the `e2e` job against `compose.ci.yaml` (see
docs/deployment.md, "The e2e job").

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
`test: ...`, `docs: ...`). Squash merges only; all changes via pull
requests; required checks enforced by the repository ruleset.

## License

By contributing you agree that your contributions are licensed under the
MIT license in [LICENSE](LICENSE).
