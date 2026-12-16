# mission-control: notes for coding agents

## We work test-first

Behaviour changes go red-green-refactor with the `tdd` skill; a bug fix
starts with a test that reproduces it, a deployment change with a rule in
`scripts/check_config.py` or a case in `scripts/test-deploy.sh`. A
backfilled test is checked by briefly breaking the code and watching it go
red. `scripts/check_tests_touched.py` fails production changes without a
test change (no bypass; CONTRIBUTING.md, "Tests-touched check").

## Public repo: keep it generic

Placeholders only (`example.com`, `100.x.y.z`, `mc_...` tokens):
`scripts/check_hygiene.py` enforces it, exceptions with a reason in
`scripts/hygiene-allow.txt`.
Secrets stay out of the repo (only `.env.example` is committed); the token
patterns (`TOKENS` in `scripts/check_hygiene.py`) catch common shapes and
real-shape `mc_` tokens (`mc-token`; placeholders like `mc_...` pass).

## Checks

```sh
export DATABASE_URL=postgres://user:password@127.0.0.1:5432/postgres  # role that can CREATE DATABASE
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
scripts/check-config.sh   # compose, workflows, Dockerfile, deploy.sh, lint policy, repo hygiene; CI runs it with CHECK_CONFIG_STRICT=1
```

Integration tests use `#[sqlx::test]` (a throwaway database per test),
`MemoryIndex` instead of Meilisearch and the fake extractors in
`crates/test-support`. Real-Meilisearch tests are `#[ignore]`d.

Lints: `[workspace.lints]` in the root `Cargo.toml`, enforced by clippy
and `scripts/check_config.py` (no suppression attributes: fix the code).

## Conventions

- Seams are traits: `Extractor` (text extraction), `SearchIndex`
  (Meilisearch); tests fake them, never Postgres.
- All ingestion (HTTP upload, `/api/v1` upload, web UI, inbox) goes
  through `ingest::Ingestor`. Document descriptions are validated only by
  `description::Description` (trim, non-blank, `MAX_DESCRIPTION_CHARS`);
  every entry point parses through it. Postgres is the source of truth;
  the search index is derived and rebuilt by `reindex`.
- Bots reach the server only through the REST API (`/api` and `/api/v1`)
  with per-bot bearer tokens and scopes (`http::auth`): no other bot
  protocol and no raw SQL access for bots.
- `/api/v1` (`src/http/v1/`) handlers are thin adapters: over
  `operations` (shared with `/api/documents`) and the read-only `records`, `documents`
  and `reports` services, all errors in the one `V1Error` shape. No SQL
  endpoint: lists and reports use fixed, parameterized SQL (sort via an
  enum mapped to constant `ORDER BY`s, paging via `listing::Page`).
  Contract in `docs/api.md`.
- The rules for new documents and records (amount format and limits,
  currencies, required amounts, record kinds, description limits, the
  rule codes) live once in `crates/mc-rules` (std only), used by
  `src/validation.rs` and by `mc` before it sends anything: change a rule
  there, never copy it.
- `crates/mc` is the `mc` client; its tests in `crates/mc/tests/` run the
  binary against the real router in-process. `--help` is the agent-facing
  documentation (pinned by `tests/help.rs`).
- Queries are runtime-checked (`sqlx::query*`, no `query!` macros) so the
  build needs no database. Migrations in `migrations/` are append-only.
- Extraction stays local: anydoc's hosted OCR is never enabled.
- The web UI (`src/ui/`) is askama templates (`templates/`, auto-escaped)
  plus htmx; assets in `static/` are embedded with `include_str!`, no JS
  build step. Never mark untrusted text `|safe`: only the output of
  `ui::markdown::to_html` is. No inline `<script>`, `<style>` or `on*=`
  attributes (the CSP forbids them). htmx requests get fragments
  (`HX-Request`), plain requests full pages. Test the UI through the
  router in `tests/ui.rs`.

## Deployment files

`Dockerfile`, `compose*.yaml`, `.github/workflows/pipeline.yml` and
`deploy/deploy.sh`: their contract is in `docs/deployment.md`, enforced by
`scripts/check_config.py`; change the check together with the contract.
