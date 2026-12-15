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
job reads. Pull requests from forks do not get secrets, so for them the
check runs the public patterns only. On a hit the check prints only where
(`file:line`, `commit <sha>`, `pr-title`, `pr-body`, or "tracked file
path" for a file name) and which pattern (a public pattern's name, or
`private pattern #N`, N being the line number in the denylist), never the
matched text or the pattern. Without a denylist it prints a notice and
checks the public patterns only; making the denylist mandatory in CI is
planned.

Run it locally:

```sh
python3 scripts/check_hygiene.py                    # public patterns only
MC_HYGIENE_DENYLIST_FILE=/path/to/denylist.txt python3 scripts/check_hygiene.py
scripts/test-hygiene.sh                             # the checker's own tests
```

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

## Commits and pull requests

Small, focused commits with a clear message (`feat: ...`, `fix: ...`,
`test: ...`, `docs: ...`). Pull requests run CI; deploys happen only from
`main`.

## License

By contributing you agree that your contributions are licensed under the
MIT license in [LICENSE](LICENSE).
