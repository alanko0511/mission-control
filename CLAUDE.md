# mission-control: notes for Claude Code

## We work test-first

Every behaviour change follows red-green-refactor with the `tdd` skill
(mattpocock-skills): write one failing test through a public interface,
watch it go red, make it green with the minimal change, then refactor.
Work in vertical slices (one test, one implementation). A bug fix starts
with a test that reproduces it. Code without tests gets tests backfilled
before new work builds on it; a backfilled test is checked by briefly
breaking the code and watching it go red.

## Public repo: keep it generic

This repo is public. Everything in it (code, comments, docs, tests,
fixtures, commit messages) describes a generic deployment: "storage host
/ NAS", "app host", "documents share", "bots", "the operator", with
placeholder values (`example.com`, `100.x.y.z`, `mc_...` tokens). The
only personal name is the copyright line in `LICENSE`. Real hostnames,
IPs, usernames, bot names and secrets live outside the repo; only
`.env.example` is committed.

## Checks

```sh
export DATABASE_URL=postgres://user:password@127.0.0.1:5432/postgres  # role that can CREATE DATABASE
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

Integration tests use `#[sqlx::test]` (a throwaway database per test),
`MemoryIndex` instead of Meilisearch and fake extractors from
`tests/common`. Real-Meilisearch tests are `#[ignore]`d.

## Conventions

- Seams are traits: `Extractor` (text extraction), `SearchIndex`
  (Meilisearch); tests fake them, never Postgres.
- All ingestion (HTTP upload, inbox, MCP `upload_document`) goes through
  `ingest::Ingestor`. MCP tools (`src/mcp.rs`) stay thin adapters over the
  services (`records`, `query`, `search`, `ingest`); test them through
  `/mcp` in `tests/mcp.rs`. Postgres is the source of truth; the search index is
  derived and rebuilt by `reindex`.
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
