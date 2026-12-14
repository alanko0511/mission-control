# mission-control

A self-hosted "home data warehouse": one Rust program that ingests documents
(PDF and office files), extracts their text locally to Markdown, keeps the
originals on a configurable directory (for example a mounted NAS share),
stores documents and structured records (transactions, balances, bills,
usage, orders, ...) in Postgres, indexes them into Meilisearch, and exposes
them to AI bots through an MCP server and to people through a small web UI.

> **Status: early development.** What works today: configuration, database
> migrations, `/healthz` and `/readyz`, and bot token creation. Ingestion,
> extraction, search, the MCP tools and the web UI are coming next.

## Security

The web UI has **no login**. Only expose it on a private network, or put it
behind a reverse proxy that handles authentication. The default bind address
is loopback (`127.0.0.1:8080`).

## Quick start (development)

Requirements: Rust (stable, 1.94+), Postgres 15+, and Meilisearch (needed only
for `/readyz` today).

```sh
cp .env.example .env               # adjust values; .env is git-ignored
set -a; . ./.env; set +a
cargo run -- migrate               # apply database migrations
cargo run -- serve                 # also migrates on startup
cargo run -- create-token --name example-bot --scope read --scope write
```

## Commands

| command | what it does |
|---|---|
| `serve` | apply migrations, then serve HTTP on `BIND_ADDR` |
| `migrate` | apply pending migrations and exit |
| `reindex` | rebuild the search index from Postgres (not implemented yet) |
| `create-token --name N [--scope read\|write]...` | print a new bot token once; only its SHA-256 is stored |

## Configuration

| variable | default | notes |
|---|---|---|
| `DATABASE_URL` | (required) | `postgres://...` |
| `MEILI_URL` | `http://127.0.0.1:7700` | |
| `MEILI_MASTER_KEY` | unset | |
| `ORIGINALS_DIR` | `./data/originals` | where the original files are stored |
| `INBOX_DIR` | unset | optional watched inbox |
| `BIND_ADDR` | `127.0.0.1:8080` | |
| `MAX_UPLOAD_BYTES` | `52428800` (50 MiB) | |
| `RUST_LOG` | `info` | log filter |

## Tests

The integration tests need a Postgres role that can create databases. Each
test gets its own throwaway database.

```sh
export DATABASE_URL=postgres://user:password@127.0.0.1:5432/postgres
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

## Documentation

- [docs/data-model.md](docs/data-model.md): database schema (proposal)
- [docs/extraction.md](docs/extraction.md): extraction pipeline and library research

## License

MIT, see [LICENSE](LICENSE).
