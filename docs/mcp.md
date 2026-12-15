# MCP server

mission-control exposes its data to AI bots as an
[MCP](https://modelcontextprotocol.io) server, built with
[rmcp](https://crates.io/crates/rmcp) 3.13 (the official Rust SDK).

- **Endpoint:** `POST <PUBLIC_BASE_URL>/mcp`, the *streamable HTTP*
  transport, served by the same process and port as the web UI and API.
- **Stateless:** no `Mcp-Session-Id`; every request stands alone, so
  restarts and multiple clients need no session bookkeeping. Responses are
  plain `application/json` (no SSE stream), since every tool is a single
  request and response. Clients may still send `initialize` first; it works,
  but nothing depends on it.
- **Protocol versions:** whatever rmcp 3.13 negotiates (2024-11-05 through
  2026-07-28). Send `MCP-Protocol-Version` on requests after `initialize`.

The same data is also served as plain JSON by the REST API under
`/api/v1` ([docs/api.md](api.md)), which the `mc` command-line client
([docs/cli.md](cli.md)) uses. Both use the same tokens and scopes, and
the MCP tools and the v1 handlers are thin adapters over the same
services, so `search`, `get_document`, `add_records`, `upload_document`
and `set_description` return the same results either way. The MCP server
stays available alongside the REST API.

## Authentication and scopes

Every request needs `Authorization: Bearer <token>`. Create one token per
bot:

```sh
mission-control create-token --name example-bot --scope read            # read-only
mission-control create-token --name example-bot --scope read --scope write
mission-control revoke-token --name example-bot
```

A missing, unknown or revoked token gets HTTP 401 before any MCP
processing. A valid token without the scope a tool needs gets a normal
tool result with `isError: true` and the text
`this token lacks the write scope` (or `read`), and nothing is changed.

| tool | scope |
|---|---|
| `search`, `get_document`, `query` | read |
| `add_records`, `upload_document`, `set_description` | write |

`tools/list` shows all six tools to every token; the descriptions say
which need `write`.

## Network settings

| variable | default | notes |
|---|---|---|
| `PUBLIC_BASE_URL` | `http://<BIND_ADDR>` | base for the document page links returned by `get_document`, `search` and `upload_document`. Set it to the address bots and people actually use, e.g. `https://records.example.com`. |
| `MCP_ALLOWED_HOSTS` | `localhost,127.0.0.1,::1` | comma-separated `host` or `host:port` values accepted in the `Host` header. rmcp rejects other hosts with 403 to block DNS-rebinding attacks. **If bots reach the server by any other name or IP (a private-network hostname, a reverse proxy name, the app host's address), list it here**, e.g. `MCP_ALLOWED_HOSTS=records.example.com,192.0.2.10:8080`. An entry without a port matches any port. |
| `MCP_MAX_BODY_BYTES` | room for a base64 `MAX_UPLOAD_BYTES` file plus 1 MiB | larger requests get 413. Base64 makes a file 4/3 larger, so the default for 50 MiB uploads is about 67 MiB. |

The endpoint is meant for a private network, like the rest of the app;
the bearer token is the access control, the host allow-list only guards
against browser-based DNS rebinding. Put TLS in front of it (reverse proxy
or a private-network HTTPS feature) when bots connect from other machines.

## Client configuration

Any MCP client that supports streamable HTTP with custom headers works.
A generic example (the exact file name and key names depend on the client):

```json
{
  "mcpServers": {
    "mission-control": {
      "type": "http",
      "url": "https://records.example.com/mcp",
      "headers": {
        "Authorization": "Bearer mc_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
      }
    }
  }
}
```

Raw JSON-RPC with curl (useful for checking a deployment):

```sh
curl -s https://records.example.com/mcp \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -H "Accept: application/json, text/event-stream" \
  -H "MCP-Protocol-Version: 2025-06-18" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/call",
       "params":{"name":"search","arguments":{"query":"electricity","type":"bill"}}}'
```

## Tools

Input and output JSON Schemas are generated from the Rust types (schemars)
and returned by `tools/list`; that output is authoritative. Results come
back both as `structuredContent` and as JSON text in `content[0].text`.
Errors (bad input, not found, rejected SQL, missing scope) are tool results
with `isError: true` and a message meant to be read by the model;
unexpected server failures say only `internal error` (details go to the
server log).

### `search` (read)

Full-text, typo-tolerant search over the Meilisearch indexes. Documents
match on their title, description, correspondent, type, tags, file name
and extracted text, ranked in that order (a match in the description
counts for more than one deep in the text).

| argument | type | notes |
|---|---|---|
| `query` | string | words to find; empty matches everything |
| `target` | `"all"` (default), `"documents"`, `"records"` | which indexes |
| `type` | string | document `doc_type` or record `kind` |
| `source` | string | bot name, `inbox` or `ui` |
| `date_from`, `date_to` | `YYYY-MM-DD` | document date or record date, inclusive |
| `amount_min`, `amount_max` | number | record amount; for documents, any of their amounts |
| `limit` | 1-100, default 20 | hits per index |

Returns `{"documents": [...], "records": [...]}`. A document hit has `id`,
`title`, `description` (`null` if the document has none), `original_filename`, `correspondent`, `doc_type`, `doc_date`,
`owner`, `tags`, `source`, `snippet` (cropped text around the match) and
`url`; use `get_document` for the full text. A record hit has the record's
fields (`kind`, `source`, `external_id`, `occurred_on`, `amount`,
`currency`, `account`, `counterparty`, `description`, `data`, ...).

### `get_document` (read)

`{"id": 42}` returns the document's metadata (`title`, `description`
(`null` if it has none), `correspondent`,
`doc_type`, `doc_date`, `owner`, `amounts`, `tags`, `mime`,
`original_filename`, `size_bytes`, `sha256`, `source`, `extra`,
timestamps), its extracted `markdown`, `extraction_method`,
`extraction_status` and `extraction_error`, the `records` linked to it,
and `url`: `<PUBLIC_BASE_URL>/documents/42`, the document's page with the
original file. (The page is part of the web UI.)

### `query` (read)

Give exactly one of:

- `sql`: one `SELECT`, `WITH`, `VALUES` or `TABLE` statement. Trailing
  semicolons are fine; a second statement is rejected.
- `preset`: a named query, one of
  - `{"name": "spending_by_counterparty", "from": "2026-01-01", "to": "2026-01-31"}`:
    money out (negative transaction amounts) per counterparty and currency,
    largest first, as `{counterparty, currency, spent, transactions}`;
  - `{"name": "monthly_totals", "kind": "transaction", "from": ..., "to": ...}`
    (`kind` defaults to `transaction`): `{month, currency, total, records}`;
  - `{"name": "latest_balances", "as_of": "2026-02-15"}` (`as_of` defaults
    to today): the latest `balance` record per account and currency,
    `{account, occurred_on, amount, currency}`.

Returns `{"rows": [{column: value, ...}, ...], "row_count", "truncated"}`.
Rows are JSON objects in column order (give columns unique names). Numbers
come back as JSON numbers, so cast `numeric` columns to text
(`amount::text`) when exact decimals matter; presets already return
amounts as decimal strings.

Guard rails, each enforced independently:

1. The statement must start with `SELECT`, `WITH`, `VALUES` or `TABLE` and
   contain a single statement (a small lexer that understands quotes,
   dollar quotes and comments gives a clear error).
2. It runs wrapped as `SELECT row_to_json(q) FROM (<sql>) q LIMIT n`, so
   only a query expression can run at all, and it is sent as a single
   prepared statement (Postgres refuses multiple commands there).
3. It runs inside `BEGIN READ ONLY`, which Postgres enforces for writes,
   DDL, `nextval`, `SELECT ... FOR UPDATE` and so on, and the transaction
   is always rolled back.
4. `SET LOCAL statement_timeout` (`QUERY_TIMEOUT_SECS`, default 5 s), a row
   cap (`QUERY_MAX_ROWS`, default 500) and a 1 MiB result cap; `truncated`
   says when a cap cut the result.
5. Optional `QUERY_ROLE`: queries run after `SET LOCAL ROLE <role>`.
   **Recommended in production.** Without it, queries run with the
   application's own database privileges, so they can read every table
   (including `api_tokens`, which holds only token hashes) and call
   functions such as `pg_cancel_backend` on the app's own connections.
   Never connect the app as a Postgres superuser. A suitable role:

   ```sql
   CREATE ROLE mc_reader NOLOGIN;
   GRANT USAGE ON SCHEMA public TO mc_reader;
   GRANT SELECT ON documents, records, accounts, people TO mc_reader;
   GRANT mc_reader TO mission_control;   -- the role the app connects as
   ```

   then set `QUERY_ROLE=mc_reader`. Grant new tables explicitly as they
   are added.

### `add_records` (write)

`{"records": [ ... up to 1000 ... ]}`; each record:

| field | type | notes |
|---|---|---|
| `kind` | string, required | `transaction`, `balance`, `bill`, `usage`, `order`, `tax_room` |
| `external_id` | string, required | stable id within `source` |
| `occurred_on` | `YYYY-MM-DD`, required | |
| `source` | string | defaults to the bot's token name |
| `amount` | decimal string or number | `"-12.50"`; negative is money out |
| `currency` | ISO 4217 | required with `amount` |
| `period_start`, `period_end` | `YYYY-MM-DD` | billing or usage period |
| `counterparty`, `description` | string | searchable |
| `account` | `{"institution", "name"}` | created on first use |
| `document_id` | integer | link to a stored document; must exist |
| `data` | object | anything else, e.g. `{"kwh": "412.5"}` |

The batch is all-or-nothing: every record is validated first (the error
names the first bad one, e.g. `records[3]: currency is required when
amount is set`), then all are written in one transaction and indexed.
Returns `{"records": [{"id", "source", "external_id", "status"}]}` in
input order, where `status` is `inserted`, `updated` (same source and
external_id, different values) or `unchanged` (identical; nothing is
written, so re-sending a batch is safe).

### `upload_document` (write)

| argument | type | notes |
|---|---|---|
| `filename` | string, required | the extension helps with CSV and `.eml` detection |
| `content_base64` | string, required | standard base64 with padding, at most `MAX_UPLOAD_BYTES` once decoded |
| `description` | string, required | a short plain-text summary of what the file is about, 1 to 2000 characters after trimming (see the bot contract below) |
| `metadata` | object | `title`, `correspondent`, `doc_type`, `doc_date`, `owner` (person name; created if new), `amounts` (`[{"label", "amount", "currency"}]`), `tags` |
| `source` | string | defaults to the bot's token name; the bot name is always kept in `extra.uploaded_by` |

The upload goes through the same ingest service as the HTTP API and the
inbox: SHA-256 dedupe, originals store, local text extraction (anydoc, OCR
fallback), Postgres, search index. Extraction runs before the tool returns
(see "Extraction runs inline" in the README). Returns `document_id`,
`duplicate` (true if the same bytes were already stored; the existing
document is returned and the new metadata ignored, except that a stored
document without a description takes this one), `job_id`,
`extraction_status`, `extraction_error` and `url`.

### `set_description` (write)

| argument | type | notes |
|---|---|---|
| `document_id` | integer, required | from `search`, `get_document` or `upload_document` |
| `description` | string, required | replaces the current description; same rules as on upload |

Sets or replaces the description of a stored document, for example one
dropped into the inbox (those have none) or one whose summary was wrong.
Postgres is updated and the document re-indexed (an index failure is only
logged; `reindex` repairs it). Returns `{"document_id", "description"
(as stored, trimmed), "url"}`.

## Bot contract: document descriptions

Every document a bot uploads carries a **description**: a short plain-text
summary, written by the bot, of what the file is about ("March power bill
for the house, due April 15", "Signed lease renewal for the flat,
2026-2027"). It is searchable (ranked right after the title), returned
with the document and shown in the web UI. Write it for a person skimming
a list: what the document is, who it is from or about, and the period or
date if that matters. No Markdown or HTML; it is shown as text.

Rules, the same on every entry point:

- trimmed of surrounding whitespace before it is stored;
- required and must not be blank after trimming;
- at most 2000 characters after trimming (characters, not bytes; the
  constant is `MAX_DESCRIPTION_CHARS` in `src/description.rs`, and a
  database CHECK enforces the same limit).

| action | MCP | HTTP |
|---|---|---|
| upload a document | `upload_document` with `description` (string) | `POST /api/documents`, multipart field `description` |
| read it | `get_document` and `search` hits: `description` (`null` if none) | `GET /api/documents/{id}`: `description` |
| set or replace it | `set_description` with `document_id` (integer), `description` (string) | `PATCH /api/documents/{id}`, JSON `{"description": "..."}` |

Errors (MCP: a tool result with `isError: true` and this text; HTTP: 400
with `{"error": "<text>"}`):

| case | message |
|---|---|
| missing (or JSON `null`) | `description is required: a short plain-text summary of the file` |
| blank or only whitespace | `description must not be blank` |
| too long | `description is 2001 characters long; the maximum is 2000` (with the actual length) |
| unknown document (`set_description` / `PATCH`) | MCP: `document 42 not found`; HTTP: 404 `not found` |
| token without the write scope | MCP: `this token lacks the write scope`; HTTP: 403 `token lacks the write scope` |
| missing or invalid token | HTTP 401 (for MCP too, before any tool runs) |

Duplicates: re-uploading bytes that are already stored still needs a valid
description. The existing document is returned unchanged (`duplicate:
true`) and its description is **not** overwritten; the one exception is a
document that has no description yet (an inbox drop, or one stored before
descriptions existed), which takes the uploaded one. Use `set_description`
to change an existing description.

Documents without a description (inbox drops, older documents) show
`null` in the API and nothing in the web UI; nothing invents a placeholder.

## Implementation notes

- `src/mcp.rs` holds the rmcp `ServerHandler` (`#[tool_router]` /
  `#[tool_handler]` macros). Tools are thin adapters over the services in
  `src/records.rs`, `src/query.rs`, `src/search/`, `src/ingest.rs` and
  `src/documents.rs` (`set_description`); descriptions are validated by
  `description::Description`, shared with the HTTP API and the web UI.
- The `/mcp` route is an rmcp `StreamableHttpService` with
  `NeverSessionManager`, `legacy_session_mode = false` and
  `json_response = true`, wrapped in axum middleware that authenticates the
  token and inserts the `Bot` into the request extensions. rmcp passes the
  HTTP request parts to each tool (`Extension<http::request::Parts>`),
  which reads the `Bot` and checks the scope.
- Tests (`tests/mcp.rs`) drive the real router over HTTP JSON-RPC against
  Postgres, with an in-memory search index and a fake extractor.
