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
extractors in `tests/common`); tests needing a real Meilisearch or real
OCR models are `#[ignore]`d, see the README. `scripts/check-config.sh`
uses Python 3 with PyYAML, bash and git, and also runs `docker compose
config`, actionlint and shellcheck when they are installed (CI requires
all of them, at the versions pinned in the `config` job of
`.github/workflows/pipeline.yml`; use
the same versions locally so findings match).

## Conventions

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

## Commits and pull requests

Small, focused commits with a clear message (`feat: ...`, `fix: ...`,
`test: ...`, `docs: ...`). Pull requests run CI; deploys happen only from
`main`.

## License

By contributing you agree that your contributions are licensed under the
MIT license in [LICENSE](LICENSE).
