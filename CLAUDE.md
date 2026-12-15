# mission-control: notes for coding agents

## We work test-first

Every behaviour change follows red-green-refactor with the `tdd` skill
(mattpocock-skills): write one failing test through a public interface,
watch it go red, make it green with the minimal change, then refactor.
Work in vertical slices (one test, one implementation). A bug fix starts
with a test that reproduces it. Code without tests gets tests backfilled
before new work builds on it; a backfilled test is checked by briefly
breaking the code and watching it go red. For deployment files the test is
a rule in `scripts/check_config.py` or a case in `scripts/test-deploy.sh`,
written before the change.
CI enforces it: `scripts/check_tests_touched.py` fails production changes
without a test change; no bypass (CONTRIBUTING.md, "Tests-touched check").

## Public repo: keep it generic

This repo is public. Everything in it (code, comments, docs, tests,
fixtures, commit messages) describes a generic deployment: "storage host
/ NAS", "app host", "documents share", "bots", "the operator", with
placeholder values (`example.com`, `100.x.y.z`, `mc_...` tokens). The
only personal name is the copyright line in `LICENSE`. Real hostnames,
IPs, usernames, bot names and secrets live outside the repo; only
`.env.example` is committed. The one exception is the default image path
`ghcr.io/alanko0511/mission-control` in `compose.yaml` and the docs;
workflows use `ghcr.io/${{ github.repository }}`. `scripts/check_hygiene.py`
enforces this (public patterns plus a private denylist, mandatory in CI); exceptions
go in `scripts/hygiene-allow.txt` with a reason, see CONTRIBUTING.md.

## Checks

```sh
export DATABASE_URL=postgres://user:password@127.0.0.1:5432/postgres  # role that can CREATE DATABASE
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
scripts/check-config.sh   # compose, workflows, Dockerfile, deploy.sh, lint policy, repo hygiene; CI runs it with CHECK_CONFIG_STRICT=1
```

Integration tests use `#[sqlx::test]` (a throwaway database per test),
`MemoryIndex` instead of Meilisearch and fake extractors from
`crates/test-support` (a dev-only workspace crate shared by `tests/` and
`crates/mc/tests/`; its helpers return `anyhow::Result`, tests use `?`).
Real-Meilisearch tests are `#[ignore]`d.

Lints live in `[workspace.lints]` (root `Cargo.toml`), inherited by every
package: unwrap/expect/panic/todo are denied outside tests (`clippy.toml`
allows them in test functions only), `unsafe_code` is forbidden, and
there are no `#[allow]`/`#[expect]` attributes: fix the code instead
(return an error, make the invariant a type). `scripts/check_config.py`
fails on a suppression attribute or a package without
`[lints] workspace = true`.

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
  rule codes) live once in `crates/mc-rules` (std only, no
  dependencies), used by `src/validation.rs` and by `mc` before it sends
  anything: change a rule there, never copy it.
- `crates/mc` is the `mc` client, a light workspace member (clap, ureq
  with rustls/ring, no server deps outside dev-dependencies). Its tests
  in `crates/mc/tests/` run the binary against the real router in-process;
  `--help` is the agent-facing documentation, pinned by `tests/help.rs`,
  so change help and its test together.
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

`Dockerfile`, `compose.yaml` (production, run with `-f compose.yaml`),
`compose.override.yaml` (local dev only), `.github/workflows/pipeline.yml`
(the only workflow: jobs `rust`, `config` → `build` → `deploy`; pull
requests stop at a dry-run build, only pushes to `main` push and deploy;
beside them `mc` → `mc-release` build the client and, on `main`, publish
the `mc-latest` prerelease, and `e2e` runs `scripts/e2e.sh` against
`compose.ci.yaml` and posts hygiene-checked evidence; nothing needs it),
`deploy/deploy.sh` (example host command). Their contract (who may deploy,
what CI may run on the host, ports, secrets, permissions) is in
`docs/deployment.md` and enforced by `scripts/check_config.py`: change the
check together with the contract. Keep ports on `${BIND_IP:-127.0.0.1}`,
secrets as `${VAR:?...}`, `packages: write` on the build job only,
`contents: write` on `mc-release` only, nothing in build/deploy needing
the `mc` jobs, and
host-side actions inside the forced `deploy` command.
