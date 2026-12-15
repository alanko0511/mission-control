# mission-control

[![Pipeline](https://github.com/alanko0511/mission-control/actions/workflows/pipeline.yml/badge.svg?branch=main)](https://github.com/alanko0511/mission-control/actions/workflows/pipeline.yml?query=branch%3Amain)

A self-hosted "home data warehouse": one Rust program that ingests documents
(PDF and office files), extracts their text locally to Markdown, keeps the
originals on a configurable directory (for example a mounted NAS share),
stores documents and structured records (transactions, balances, bills,
usage, orders, ...) in Postgres, indexes them into Meilisearch, and exposes
them to bots and scripts through a REST API (`/api/v1`) with its `mc`
command-line client and an MCP server, and to people through a small web UI.

> **Status: early development.** What works today: configuration, database
> migrations, `/healthz` and `/readyz`, bot tokens, document ingestion
> (HTTP upload API, web UI, MCP and an optional inbox directory) with local
> text extraction and OCR, the originals store, search indexing with
> `reindex`, the REST API under `/api/v1` and the `mc` client, the MCP
> server with its six tools, the browsing web UI, and a Docker image,
> compose stack and CI/CD pipeline.

## Architecture

```
            private network only (loopback or BIND_IP)
 people ──► web UI ─┐
 bots ────► /mcp ───┼─► mission-control (one Rust binary, uid 1000)
 bots ────► /api ───┘     │  ingest ─► extraction (anydoc, local OCR: ONNX Runtime + PP-OCRv5)
 inbox dir ───────────────┤
                          ├─► Postgres 17   source of truth: documents, records, tokens
                          ├─► Meilisearch   search index, rebuilt from Postgres by `reindex`
                          └─► documents share on the storage host / NAS (SMB volume)
                                ├─ originals/   content-addressed original files
                                └─ db-dumps/    nightly pg_dump (compose `dump` service)

 GitHub: push to main ─► CI ─► image on GHCR ─► ssh "deploy <sha>" ─► app host pulls and restarts
```

## How ingestion works

```
HTTP upload ─┐                                   ┌─► originals store (ORIGINALS_DIR/<aa>/<sha256>)
UI upload  ──┤
inbox dir  ──┼─► ingest: dedupe by SHA-256 ──────┼─► extraction: anydoc, email, OCR fallback (local)
MCP upload ──┘   ingestion_jobs row              ├─► documents row in Postgres (source of truth)
                                                 └─► Meilisearch index (rebuildable with `reindex`)
```

Extraction details, crate versions and known gaps: [docs/extraction.md](docs/extraction.md).

**Extraction runs inline:** an upload (API, web UI or MCP) returns once the text
is extracted, so a large scan that needs OCR makes that request slow (at
most two extractions run at once). This keeps the system simple and the
result immediate. A background queue (the reserved `queued` state of
`ingestion_jobs`) is a possible later option if uploads start timing out.

## Web UI

Server-rendered pages (askama templates) with htmx for partial updates;
htmx is vendored and embedded in the binary, so there is no JavaScript
build step and no CDN. Everything works without JavaScript too.

| path | what it shows |
|---|---|
| `GET /` | search box with filters (type, correspondent, owner, date range); htmx swaps the results as you type. If Meilisearch is down it says so (503) and points to the list. |
| `GET /documents` | all documents, newest document date first, same filters, 25 per page (read from Postgres); each shows the first 160 characters of its description |
| `GET /documents/{id}` | description, metadata, the original (PDF in the browser's viewer, PNG/JPEG as an image, other types as a download link) next to the extracted text, and linked records |
| `GET /documents/{id}/file` | the original. PDF, PNG and JPEG are served inline with their type; everything else as an `application/octet-stream` attachment |
| `GET /upload`, `POST /upload` | upload form (file and a required description, plus title, correspondent, type, date, owner, tags); shows the new document, the existing one for a duplicate, or why it failed. Source is `ui`. |

The `<PUBLIC_BASE_URL>/documents/{id}` links that MCP tools hand to bots
open the document page.

## REST API and the `mc` client

`/api/v1` is the JSON API for bots and scripts: search, get a document,
download its original (with an `X-Content-SHA256` header), upload, set a
description, add records, and read-only lists and reports (records,
accounts, documents, spending, monthly totals, balances). Same bearer
tokens and `read`/`write` scopes as below, one JSON error shape
(`{"error": {"code", "message"}}`), and no SQL endpoint: every list and
report runs fixed, parameterized SQL. Reference:
[docs/api.md](docs/api.md).

`mc` is the command-line client for it (`crates/mc`), with Linux x86_64
and macOS arm64 builds on the rolling
[`mc-latest`](https://github.com/alanko0511/mission-control/releases/tag/mc-latest)
prerelease:

```sh
mc search "power bill march" --target documents
mc upload bill.pdf --description "March 2026 power bill from Example Utility." --doc-type bill
mc report spending --from 2026-03-01 --to 2026-03-31
```

Install and configuration: [docs/cli.md](docs/cli.md). For everything
else, people and agents alike should run **`mc --help`** and
`mc <command> --help`: the help is the authoritative, tested reference.

## MCP server

Bots connect to `POST /mcp` (MCP streamable HTTP, stateless, JSON
responses) with `Authorization: Bearer <token>`. Tools:

| tool | scope | what it does |
|---|---|---|
| `search` | read | full-text search over documents and records, filtered by type, source, date range and amount range |
| `get_document` | read | a document's description, Markdown, tags, metadata, linked records and the URL of its page |
| `query` | read | read-only SQL (one statement, read-only transaction, timeout, row cap) or named presets such as `spending_by_counterparty` |
| `add_records` | write | idempotent batch upsert of records keyed by `source` + `external_id` |
| `upload_document` | write | base64 file, a required `description` and optional metadata, through the same ingest pipeline as uploads |
| `set_description` | write | set or replace a stored document's description (`document_id`, `description`) and re-index it |

A missing or invalid token gets 401; a token without the tool's scope gets
an error result. Bots usually reach the server by a name other than
`localhost`, so set `MCP_ALLOWED_HOSTS` (rmcp rejects unknown `Host`
headers with 403) and `PUBLIC_BASE_URL` (used in document links). Tool
schemas, client configuration and the `query` guard rails, including the
recommended `QUERY_ROLE`: [docs/mcp.md](docs/mcp.md).

## Security

The web UI is meant for a **private network** only. It has no user
accounts; the only protection it can add is optional HTTP basic auth: set
both `UI_BASIC_AUTH_USER` and `UI_BASIC_AUTH_PASSWORD` and every UI route
(pages, originals, static files, uploads) requires them (compared in
constant time). Without TLS in front, basic auth sends the password in
clear text on every request, so use it on a trusted network or behind a
TLS reverse proxy (which may also do the authentication instead). The
default bind address is loopback (`127.0.0.1:8080`). `/healthz`, `/readyz`,
`/api` and `/mcp` are not affected by basic auth.

Hardening of the UI:

- All text is HTML-escaped by the templates. Extracted Markdown is
  rendered with raw HTML shown as text, links limited to `http`, `https`
  and `mailto`, and images replaced by their alt text (nothing remote is
  fetched).
- Pages are served with a Content-Security-Policy that only allows
  scripts, styles, images and frames from the same origin (no inline
  script, no eval; htmx runs with `allowEval: false` and does not keep
  page snapshots in `localStorage`), plus `X-Content-Type-Options:
  nosniff`, `X-Frame-Options: SAMEORIGIN` (the viewer frames originals
  from the same origin) and `Referrer-Policy: same-origin`.
- Originals are only served inline as PDF, PNG or JPEG; anything else is
  a download, so a stored file can never run as HTML or script here.
- The only state-changing UI route is `POST /upload`. Besides the private
  network and the optional basic auth, it refuses cross-site requests: a
  browser's `Origin` must match the `Host` header and `Sec-Fetch-Site`
  must not be `cross-site` or `same-site`. A reverse proxy must therefore
  pass the original `Host` header through. Requests without these headers
  (curl, scripts) are not browser form posts and are accepted.

Deployment hardening: the containers publish nothing on `0.0.0.0`
(only the app, on `BIND_IP`; Postgres and Meilisearch not at all), the
app runs as uid 1000 with a read-only root filesystem, no capabilities
and `no-new-privileges`, and compose refuses to start without its
secrets. CI deploys only from `main`, through the `production`
environment's secrets, and its SSH key can only run the deploy command,
which refuses any commit not on `origin/main`. See
[docs/deployment.md](docs/deployment.md).

The bot API (`/api/...`) and the MCP endpoint (`/mcp`) require a per-bot
bearer token with the right scope. Only a SHA-256 of each token is stored; `revoke-token` disables one.
Extraction and OCR run locally: document contents are never sent to an
outside service. The MCP `query` tool runs bot SQL read-only with a
timeout; in production also set `QUERY_ROLE` to a SELECT-only role and
never connect the app as a Postgres superuser (see
[docs/mcp.md](docs/mcp.md#query-read)).

## Quick start (development)

### With Docker

```sh
cp .env.example .env     # placeholders are fine locally; .env is git-ignored
mkdir -p data/share      # stands in for the documents share; writable by uid 1000
docker compose up --build
```

`docker compose` loads `compose.override.yaml` automatically: it builds the
image from the checkout, uses `./data/share` instead of the SMB volume and
publishes the app on `127.0.0.1:8080` (Meilisearch on `127.0.0.1:7700`).
OCR works out of the box: the image bundles ONNX Runtime and the models.
Run commands inside the container, for example
`docker compose exec app mission-control create-token --name example-bot --scope read`.

### With cargo

Requirements: Rust (stable, 1.95+), Postgres 15+ and Meilisearch. OCR is
optional: ONNX Runtime 1.17+ as a shared library plus the model files (see
[OCR](#ocr)). Building downloads nothing beyond crates.

```sh
cp .env.example .env               # adjust values; .env is git-ignored
set -a; . ./.env; set +a
cargo run -- migrate               # apply database migrations
cargo run -- serve                 # also migrates on startup
TOKEN=$(cargo run -q -- create-token --name example-bot --scope read --scope write)
curl -H "Authorization: Bearer $TOKEN" -F file=@statement.pdf \
     --form-string description="January statement for the joint checking account" \
     -F correspondent="Example Bank" -F doc_type=statement -F doc_date=2026-01-31 \
     http://127.0.0.1:8080/api/documents
```

## Commands

| command | what it does |
|---|---|
| `serve` | apply migrations, then serve HTTP on `BIND_ADDR` |
| `migrate` | apply pending migrations and exit |
| `reindex` | apply index settings and rebuild the search indexes from Postgres |
| `create-token --name N [--scope read\|write]...` | print a new bot token once; only its SHA-256 is stored |
| `revoke-token --name N` | revoke the bot's active token |
| `delete-document --id N [--force]` | delete a document, its search entry and its original; refuses (exit 3) while records link to it unless `--force`, which unlinks them |
| `reextract --id N` | detect the type of a stored document again and re-extract its text from the original (metadata is kept) |
| `healthcheck` | exit 0 if the server on `BIND_ADDR` answers `GET /healthz` with 200 (the container health check; needs no other settings) |

`delete-document` and `reextract` run on the host only (no HTTP route or
MCP tool can delete or re-extract a document). Exit codes: 0 done, 1 failed, 2 invalid arguments, 3 refused
(linked records), 4 done in Postgres but the index or file cleanup failed
(run `reindex`). See [docs/deployment.md](docs/deployment.md#admin-commands).

## Bot API

Every `/api` request needs `Authorization: Bearer <token>`. A missing,
unknown or revoked token gets 401; a token without the needed scope 403.
Errors are JSON: `{"error": "..."}`.

| method and path | scope | what it does |
|---|---|---|
| `POST /api/documents` | write | multipart upload, see below. 201 with `{document, duplicate: false, job_id}`; 200 with `duplicate: true` if the same bytes were already stored (existing document returned, new metadata ignored) |
| `GET /api/documents/{id}` | read | description, metadata, extraction status and Markdown |
| `PATCH /api/documents/{id}` | write | JSON `{"description": "..."}`: set or replace the description and re-index the document; 200 with the updated document, 400 for an invalid body or description, 404 for an unknown id |
| `GET /api/documents/{id}/original` | read | the original file |

Upload fields: `file` (required, one per request), `description`
(required: a short plain-text summary of what the file is about, at most
2000 characters after trimming), and optional `title`,
`correspondent`, `doc_type`, `doc_date` (`YYYY-MM-DD`), `owner` (person
name; created if new), `amounts` (JSON array of
`{"label": "total", "amount": "42.50", "currency": "CAD"}`, amounts as
decimal strings), `tags` (repeat the field or separate with commas) and
`source_bot` (stored as the document's `source`; defaults to the token's
bot name, which is always kept as `extra.uploaded_by`). Unknown fields are
rejected. Files up to `MAX_UPLOAD_BYTES`; larger requests get 413.

A missing, blank or too-long description is a 400 naming the field, e.g.
`{"error": "description must not be blank"}`. A duplicate upload still
needs a valid description; it does not overwrite the stored one, but fills
it in if the stored document has none. The full bot contract (fields, tool
arguments, every error message) is in
[docs/mcp.md](docs/mcp.md#bot-contract-document-descriptions).

Extraction runs during the request. If it fails (unsupported type, OCR not
configured, ...) the document is still stored, with `extraction_status`
`failed` or `unsupported` and the reason in `extraction_error`.

## Inbox directory

With `INBOX_DIR` set, `serve` scans it every `INBOX_POLL_SECS`. A file is
ingested once its size and modification time are unchanged between two
scans (so files still being copied are left alone), then moved to
`processed/` (also duplicates), or to `failed/` with a `<name>.error.txt`
explaining why. Hidden files and subdirectories are ignored. Inbox
documents have `source = inbox`, no metadata and no description (add one
with `set_description` or `PATCH /api/documents/{id}`).

## OCR

Scanned PDFs and JPEG/PNG/TIFF images are OCR'd locally with oar-ocr
(PaddleOCR models on ONNX Runtime). Nothing is loaded at startup; without
OCR the server runs normally and documents that need it are stored with
the error "OCR models not configured". To enable it:

1. Install ONNX Runtime 1.17+ (`libonnxruntime.so`) and point
   `ORT_DYLIB_PATH` at it (or put it on the library path).
2. Put the model files in `OCR_MODELS_DIR`: `pp-ocrv5_mobile_det.onnx`,
   `en_pp-ocrv5_mobile_rec.onnx` and `ppocrv5_en_dict.txt` (for
   `OCR_LANGUAGE=latin`: `latin_pp-ocrv5_mobile_rec.onnx` and
   `ppocrv5_latin_dict.txt`).

The Docker image bundles ONNX Runtime 1.31.1 and both model sets
(checksum-verified at build time) and sets `OCR_MODELS_DIR` and
`ORT_DYLIB_PATH`, so OCR needs no setup there.

## Configuration

| variable | default | notes |
|---|---|---|
| `DATABASE_URL` | (required) | `postgres://...` |
| `MEILI_URL` | `http://127.0.0.1:7700` | |
| `MEILI_MASTER_KEY` | unset | |
| `ORIGINALS_DIR` | `./data/originals` | where the original files are stored |
| `INBOX_DIR` | unset | optional watched inbox |
| `INBOX_POLL_SECS` | `30` | inbox scan interval |
| `BIND_ADDR` | `127.0.0.1:8080` | |
| `MAX_UPLOAD_BYTES` | `52428800` (50 MiB) | uploads (HTTP and MCP) and inbox files |
| `PUBLIC_BASE_URL` | `http://<BIND_ADDR>` | base of document page links handed to bots |
| `MCP_ALLOWED_HOSTS` | `localhost,127.0.0.1,::1` | `Host` values `/mcp` accepts (comma-separated `host` or `host:port`) |
| `MCP_MAX_BODY_BYTES` | base64 of `MAX_UPLOAD_BYTES` + 1 MiB | largest `/mcp` request |
| `QUERY_TIMEOUT_SECS` | `5` | `statement_timeout` for the `query` tool |
| `QUERY_MAX_ROWS` | `500` | row cap for the `query` tool |
| `QUERY_ROLE` | unset | Postgres role `query` runs as (`SET LOCAL ROLE`); recommended |
| `UI_BASIC_AUTH_USER` | unset | with `UI_BASIC_AUTH_PASSWORD`: basic auth for the web UI (set both or neither) |
| `UI_BASIC_AUTH_PASSWORD` | unset | |
| `OCR_MODELS_DIR` | unset | OCR model directory; unset disables OCR |
| `OCR_LANGUAGE` | `en` | `en` or `latin` |
| `ORT_DYLIB_PATH` | `libonnxruntime.so` on the library path | ONNX Runtime shared library |
| `RUST_LOG` | `info` | log filter |

Docker Compose settings (`compose.yaml`; in the host env file passed with
`--env-file`, or `.env` locally). In the container, compose sets
`DATABASE_URL`, `MEILI_URL` and `ORIGINALS_DIR=/data/share/originals`
itself and passes the app settings above through.

| variable | default | notes |
|---|---|---|
| `POSTGRES_PASSWORD` | (required) | password of the `mission_control` Postgres role; URL-safe characters |
| `MEILI_MASTER_KEY` | (required) | also given to Meilisearch, at least 16 bytes |
| `MC_SMB_HOST` | (required) | storage host / NAS, e.g. `nas.example.com` |
| `MC_SMB_SHARE` | (required) | documents share, e.g. `documents` |
| `MC_SMB_USER`, `MC_SMB_PASS` | (required) | SMB account for the share |
| `BIND_IP` | `127.0.0.1` | address the app port is published on (the host's private address, e.g. `100.x.y.z`); never `0.0.0.0` |
| `MC_PORT` | `8080` | published app port |
| `MC_IMAGE` | `ghcr.io/alanko0511/mission-control` | image to run |
| `MC_IMAGE_TAG` | `main` | image tag; the deploy command sets it to the commit sha |
| `MC_DUMP_KEEP_DAYS` | `14` | days of dumps kept in `db-dumps/` |

## Deployment

One workflow, `.github/workflows/pipeline.yml`, runs in stages, each only
after the previous ones passed: CI (`rust`: formatting, clippy, build,
tests; `config`: the deployment files), then `build`, then `deploy`. For a
pull request, `build` is a dry run of the arm64 image build (no push, no
deploy). On `main`, `build` pushes `ghcr.io/<owner>/<repo>:<sha>` and
`:main`, and `deploy` joins the private network with Tailscale and runs
`ssh <deploy user>@<app host> "deploy <sha>"`.
On the app host that key may only run a forced command
([`deploy/deploy.sh`](deploy/deploy.sh), an example), which accepts:

| command | what it does |
|---|---|
| `deploy <sha>` | the full 40-character commit sha, which must be on `origin/main`: check out that commit's `compose.yaml`, pull its image, restart, wait for the health check, roll back to the previous commit if it fails |
| `status` | the deployed commit and `docker compose ps` |
| `logs` | the last 200 lines of the app's logs |

so `ssh deploy@app-host.example.com status` and `... logs` work for the
operator too. Migrations run when the app starts. The host only pulls
images and never builds. Setup of the host, GitHub, GHCR and Tailscale,
the secrets, backups and rollback: [docs/deployment.md](docs/deployment.md).

## Tests

The integration tests need a Postgres role that can create databases. Each
test gets its own throwaway database.

```sh
export DATABASE_URL=postgres://user:password@127.0.0.1:5432/postgres
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

The repository is a Cargo workspace: the server is the root package and
`mc` is `crates/mc`. `mc`'s tests run the binary against the real server
in-process.

Search and OCR are faked in the tests, and test PDFs are generated in code.
One test runs against a real Meilisearch (random index prefix, removed
afterwards) and is ignored by default:

```sh
MEILI_URL=http://127.0.0.1:7700 cargo test --test meili -- --ignored
```

Real OCR (ONNX Runtime plus the models, as bundled in the image) is
another ignored test:

```sh
OCR_MODELS_DIR=/path/to/models ORT_DYLIB_PATH=/path/to/libonnxruntime.so \
  cargo test --lib -- --ignored real_ocr
```

The deployment files have their own checks: `scripts/check-config.sh`
runs policy checks on the compose files, workflows and Dockerfile,
`docker compose config`, actionlint and shellcheck (each skipped with a
notice if not installed; CI installs them and runs it strictly) and the
`deploy/deploy.sh` tests (`scripts/test-deploy.sh`, needs bash and git).

## Documentation

- [docs/data-model.md](docs/data-model.md): database schema (proposal)
- [docs/extraction.md](docs/extraction.md): extraction pipeline and library research
- [docs/api.md](docs/api.md): the REST API under `/api/v1`: auth, errors, every endpoint
- [docs/cli.md](docs/cli.md): installing and configuring `mc` (then see `mc --help`)
- [docs/mcp.md](docs/mcp.md): MCP endpoint, tools and their schemas, client setup
- [docs/deployment.md](docs/deployment.md): image, compose, CI/CD, app host setup, backups, rollback
- [CONTRIBUTING.md](CONTRIBUTING.md): how to work on the code (test-first)

## License

MIT, see [LICENSE](LICENSE).
