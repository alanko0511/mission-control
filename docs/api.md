# REST API (`/api/v1`)

The JSON API for bots, scripts and the [`mc` client](cli.md). The v1
handlers are thin adapters over the same services as the older
`/api/documents` endpoints, so an upload or a document looks the same
through either.

There is deliberately **no SQL endpoint**. Every list and report runs
fixed, parameterized SQL; if a question needs SQL, the API is missing an
endpoint and should get one.

Examples use `https://mc.example.com` for the server (`PUBLIC_BASE_URL`)
and `mc_example_token` for a token.

## Authentication and scopes

Every request needs `Authorization: Bearer <token>`. These are the same
per-bot tokens as the older `/api` endpoints:

```sh
mission-control create-token --name example-bot --scope read            # read-only
mission-control create-token --name example-bot --scope read --scope write
mission-control revoke-token --name example-bot
```

| scope | endpoints |
|---|---|
| `read` | `GET` search, documents (list, one, file), records list, accounts, reports |
| `write` | `POST /documents`, `PUT /documents/{id}/description`, `POST /records` |
| any | `GET /whoami` |

A write token does not include read: give both scopes to a bot that
does both. A missing, unknown or revoked token is a **401** (with
`WWW-Authenticate: Bearer`). A valid token without the scope is a
**403**, and nothing changes.

## Errors

Every error, from a bad token to an unknown path, has one shape:

```json
{"error": {"code": "not_found", "message": "document 7 not found"}}
```

`code` is stable and meant for programs. `message` is for people and may
change.

| code | status | when |
|---|---|---|
| `unauthorized` | 401 | missing, unknown or revoked bearer token |
| `forbidden` | 403 | the token lacks the scope |
| `not_found` | 404 | unknown document id or unknown `/api/v1` path |
| `method_not_allowed` | 405 | the path exists, but not with this method |
| `invalid_request` | 400 (or a more precise 4xx, e.g. 415 for a JSON body without `Content-Type: application/json`) | bad query parameters, path or body; unknown parameters are rejected too, so a typo never silently drops a filter |
| `description_required` | 400 | a new document uploaded without a description, or with a blank one |
| `amounts_required` | 400 | a new `bill`, `invoice` or `receipt` without an amount, a new `statement` without its closing balance, or a record of a money kind without `amount` (see [Required amounts](#required-amounts)) |
| `invalid_amount` | 400 | an amount that is not a decimal number like `-12.50`, or has more than 4 decimal places or more than 15 digits before the point |
| `invalid_currency` | 400 | a currency that is not a 3-letter ISO 4217 code, or no currency with an amount |
| `payload_too_large` | 413 | upload over `MAX_UPLOAD_BYTES` |
| `original_missing` | 410 | the document exists, but its original file is not in the store |
| `internal` | 500 | anything else; details only go to the server log |

`original_missing` is 410 rather than 404 so that clients can tell "no
such document" from "the document's file is lost" by status alone.

The four rule codes (`description_required`, `amounts_required`,
`invalid_amount`, `invalid_currency`) are enforced by the server on
every upload path (this API, `POST /api/documents`, the web UI form) and
on `POST /api/v1/records`. There is no override. Two exemptions: files
dropped in the watched inbox, and re-uploads of bytes already stored
(see `POST /api/v1/documents`). The rules live in `crates/mc-rules`,
which the `mc` client uses too: it refuses the same requests with the
same codes before sending them (exit 2, see
[cli.md](cli.md#rules-checked-before-sending)).

## Conventions

- Dates are `YYYY-MM-DD`. Date ranges (`from`, `to`) are inclusive, and
  `from` after `to` is a 400.
- Amounts in search hits, lists and reports are **exact decimal strings**
  with at least two decimals (`"-12.50"`, `"80.00"`, `"1.2345"`); negative
  is money out. Totals are per currency and never mix currencies.
- A record has the same fields wherever it appears (records list, search
  hits, a document's linked records): `{"id", "kind", "source",
  "external_id", "occurred_on", "period_start", "period_end", "amount",
  "currency", "account_id", "account", "document_id", "counterparty",
  "description", "data", "created_at", "updated_at"}`. `data` is the JSON
  object of any other values the record was stored with.
- Paged lists take `limit` (1 to 500, default 50) and `offset` (default
  0). A larger `limit` is a 400, not silently clamped. Each page reports
  `count` (rows in this page), `limit` and `offset`: a page with
  `count < limit` is the last one.
- `sort` takes one of the listed values. Anything else is a 400.
- Blank text filters are the same as leaving them out.
- `url` fields link to the document's page in the web UI
  (`<PUBLIC_BASE_URL>/documents/{id}`).

## Endpoints

| method and path | scope | what it does |
|---|---|---|
| [`GET /api/v1/whoami`](#get-apiv1whoami) | any | the calling token's bot name and scopes |
| [`GET /api/v1/search`](#get-apiv1search) | read | full-text search over documents and records |
| [`GET /api/v1/documents`](#get-apiv1documents) | read | document metadata, filtered, sorted and paged |
| [`GET /api/v1/documents/{id}`](#get-apiv1documentsid) | read | one document with its text and linked records |
| [`GET /api/v1/documents/{id}/file`](#get-apiv1documentsidfile) | read | the original file |
| [`POST /api/v1/documents`](#post-apiv1documents) | write | upload a document |
| [`PUT /api/v1/documents/{id}/description`](#put-apiv1documentsiddescription) | write | replace a document's description |
| [`GET /api/v1/records`](#get-apiv1records) | read | records, filtered, sorted and paged |
| [`POST /api/v1/records`](#post-apiv1records) | write | add or update a batch of records |
| [`GET /api/v1/accounts`](#get-apiv1accounts) | read | accounts with record counts and dates |
| [`GET /api/v1/reports/spending`](#get-apiv1reportsspending) | read | money out per counterparty |
| [`GET /api/v1/reports/monthly`](#get-apiv1reportsmonthly) | read | one record kind's totals per month |
| [`GET /api/v1/reports/balances`](#get-apiv1reportsbalances) | read | latest balance per account |

### `GET /api/v1/whoami`

Which bot the calling token belongs to. Any valid token may ask, whatever
its scopes; a missing or unknown token is a 401.

200: `{"name": "example-bot", "scope": "read/write", "scopes": ["read",
"write"]}`. `name` is the bot name the token was created with (never the
token itself); `scope` is `read`, `write` or `read/write`, and `scopes`
the same as a list.

```sh
curl -sS -H "Authorization: Bearer mc_example_token" https://mc.example.com/api/v1/whoami
```

### `GET /api/v1/search`

Typo-tolerant full-text search (Meilisearch) over documents and records,
Query parameters, all optional:

| parameter | meaning |
|---|---|
| `query` | words to look for; empty matches everything |
| `target` | `all` (default), `documents` or `records` |
| `type` | document type (e.g. `bill`) or record kind (e.g. `transaction`) |
| `source` | who supplied it: a bot name, `inbox` or `ui` |
| `date_from`, `date_to` | document date / record date range |
| `amount_min`, `amount_max` | records: the amount; documents: any of their amounts |
| `limit` | hits per index, 1 to 500 (default 20); outside that range is a 400, as in the lists (earlier versions silently capped it at 100) |

200:

```json
{
  "documents": [{"id": 42, "title": "...", "description": "...", "original_filename": "bill.pdf",
                 "correspondent": "Example Utility", "doc_type": "bill", "doc_date": "2026-03-31",
                 "owner": null, "tags": ["power"], "source": "example-bot",
                 "snippet": "...", "url": "https://mc.example.com/documents/42"}],
  "records": [{"id": 7, "kind": "transaction", "source": "example-bot", "external_id": "tx-1001",
               "occurred_on": "2026-03-02", "amount": "-12.50", "currency": "CAD",
               "account": "Example Bank / Chequing", "counterparty": "Example Grocer",
               "data": {}, ...}]
}
```

Record hits are found in the search index but returned from Postgres, in
the index's order, with the same fields as `GET /api/v1/records` (see
[Conventions](#conventions)): `amount` is an exact decimal string.
Earlier versions returned record `amount`s here (and in a document's
linked records) as JSON numbers, with an internal `occurred_on_ts` field;
amounts are now strings and that field is gone.

If the search index is unreachable: 500 `internal`.

```sh
curl -sS -H "Authorization: Bearer mc_example_token" \
  "https://mc.example.com/api/v1/search?query=power+bill&target=documents"
```

### `GET /api/v1/documents`

Document metadata without the extracted text, read from Postgres.

| parameter | meaning |
|---|---|
| `doc_type`, `owner`, `source` | exact match |
| `correspondent` | case-insensitive partial match: `utility` finds `Example Utility`; `%` and `_` are plain characters, not wildcards (earlier versions matched exactly) |
| `tags` | comma-separated; a document must have all of them |
| `from`, `to` | document date range (undated documents never match a date filter) |
| `sort` | `doc_date_desc` (default; undated last), `doc_date_asc`, `created_desc`, `created_asc` |
| `limit`, `offset` | paging |

200: `{"documents": [{"id", "title", "description", "original_filename",
"mime", "size_bytes", "doc_type", "doc_date", "correspondent", "owner",
"tags", "source", "extraction_status", "created_at", "updated_at",
"url"}, ...], "count", "limit", "offset"}`.

```sh
curl -sS -H "Authorization: Bearer mc_example_token" \
  "https://mc.example.com/api/v1/documents?doc_type=bill&from=2026-01-01&limit=20"
```

### `GET /api/v1/documents/{id}`

One document: metadata, description, the extracted Markdown, linked
records and its page URL.

200: `{"id", "sha256", "mime", "original_filename", "size_bytes",
"title", "description", "correspondent", "doc_type", "doc_date",
"owner", "amounts": [{"label", "amount", "currency"}], "tags",
"markdown", "extraction_method", "extraction_status",
"extraction_error", "source", "extra", "created_at", "updated_at",
"url", "records": [...]}`, `records` being the linked records with the
same fields as `GET /api/v1/records` (exact decimal amounts). 404 `not_found` for an unknown id; 400 for an
id that is not a number.

```sh
curl -sS -H "Authorization: Bearer mc_example_token" https://mc.example.com/api/v1/documents/42
```

### `GET /api/v1/documents/{id}/file`

The original file, streamed. Response headers:

| header | value |
|---|---|
| `Content-Type` | the stored MIME type |
| `Content-Length` | the stored size in bytes |
| `Content-Disposition` | `attachment` with the original file name (an ASCII fallback plus the exact UTF-8 name, RFC 6266) |
| `X-Content-SHA256` | lowercase hex SHA-256 of the body |
| `X-Content-Type-Options` | `nosniff` |

`X-Content-SHA256` is the document's `sha256` field. The store is
content-addressed by it: it was computed from the uploaded bytes at
ingestion, and those bytes are what is served. The server does not
re-read the file to hash it. A client should hash the bytes as they
arrive and compare: a mismatch means a truncated or corrupted download
(`mc download` does this and deletes the partial file).

404 `not_found` for an unknown document, 410 `original_missing` if the
file is gone from the store.

```sh
curl -sS -fOJ -H "Authorization: Bearer mc_example_token" \
  https://mc.example.com/api/v1/documents/42/file
```

### `POST /api/v1/documents`

Upload a document as `multipart/form-data`, through the same ingest
pipeline as `POST /api/documents`, the web UI and the inbox. Extraction
runs during the request.

| field | |
|---|---|
| `file` | required, exactly one |
| `description` | required for a new document: one or two plain sentences on what the document is (trimmed, not blank, at most 2000 characters) |
| `title`, `correspondent`, `doc_type`, `owner` | optional text (`owner` is a person's name, created if new) |
| `doc_date` | optional, `YYYY-MM-DD` |
| `amounts` | JSON array of `{"label": "total", "amount": "42.50", "currency": "CAD"}`; `amount` is a decimal string with at most 4 decimal places and 15 digits before the point, `currency` a 3-letter code (required). Required for some document types, see [Required amounts](#required-amounts) |
| `tags` | optional; repeat the field or separate with commas |
| `source_bot` | optional; stored as the document's `source` (default: the token's bot name, always kept as `extra.uploaded_by`) |

Unknown fields are a 400.

- **201** for a new document, **200** if the same bytes are already
  stored: the existing document is returned unchanged (`"duplicate":
  true`), except that a description sent with the upload replaces the
  stored one (without one, the stored description is kept). A duplicate
  is returned even without a description or required amounts: those
  rules apply to new documents only. The format checks (a malformed
  amount or currency, a too-long description, a bad field) still apply.
- Body: `{"id", "duplicate", "job_id", "url", "document": {...}}`, the
  document as in `GET /api/v1/documents/{id}` without `url` and
  `records`.
- 400: `invalid_request` for a missing file or an unknown or malformed
  field. A new document is then checked against every rule at once, and
  all broken ones are reported in one error, in this order: the
  description (`description_required`, or `invalid_request` when too
  long); each amount in turn, its format (`invalid_amount`), its
  currency (`invalid_currency`), then its precision (`invalid_amount`);
  then what the document type needs (`amounts_required`). `code` is the
  first problem's code and `message` is every problem's message in that
  order, joined with `"; "`. A duplicate is checked for the format only
  (description length, amount, currency), first problem only. An empty
  file is `invalid_request`. 413 `payload_too_large` over
  `MAX_UPLOAD_BYTES`.

Rejections look like this:

```json
{"error": {"code": "description_required", "message": "description is required: a short plain-text summary of the file"}}
{"error": {"code": "amounts_required", "message": "doc_type \"bill\" needs at least one amount, e.g. amounts [{\"label\": \"total\", \"amount\": \"42.50\", \"currency\": \"CAD\"}]"}}
{"error": {"code": "amounts_required", "message": "doc_type \"statement\" needs its closing balance: an amount labelled \"balance\", \"closing balance\" or \"closing\", e.g. amounts [{\"label\": \"balance\", \"amount\": \"1234.56\", \"currency\": \"CAD\"}]"}}
{"error": {"code": "invalid_amount", "message": "amount \"12.34567\" has more than 4 decimal places"}}
{"error": {"code": "invalid_currency", "message": "currency is required when amount is set"}}
{"error": {"code": "description_required", "message": "description must not be blank; amount \"12,50\" is not a decimal number like \"-12.50\""}}
```

```sh
curl -sS -H "Authorization: Bearer mc_example_token" \
  -F file=@bill.pdf \
  -F "description=March 2026 power bill from Example Utility; 61.20 CAD due April 15." \
  -F doc_type=bill -F doc_date=2026-03-31 -F "correspondent=Example Utility" \
  -F 'amounts=[{"label": "due", "amount": "61.20", "currency": "CAD"}]' \
  https://mc.example.com/api/v1/documents
```

A statement carries its closing balance as an amount labelled `balance`:

```sh
curl -sS -H "Authorization: Bearer mc_example_token" \
  -F file=@statement.pdf \
  -F "description=April 2026 Chequing statement from Example Bank; closing balance 2726.46 CAD." \
  -F doc_type=statement -F doc_date=2026-04-30 -F "correspondent=Example Bank" \
  -F 'amounts=[{"label": "balance", "amount": "2726.46", "currency": "CAD"}]' \
  https://mc.example.com/api/v1/documents
```

#### Required amounts

`doc_type` is matched trimmed and in any case (`Bill`, ` RECEIPT `):

| `doc_type` | needs |
|---|---|
| `bill`, `invoice`, `receipt` | at least one amount (any label) |
| `statement` | an amount labelled as its **closing balance**: `balance`, `closing balance` or `closing` |
| anything else, or none | nothing |

A closing-balance label is matched in any case, ignoring surrounding
whitespace, with `_`, `-` and runs of spaces read as one space
(`Closing_Balance` and `closing-balance` count). `balance` is the
preferred label: it is the word `mc --amount AMT:CUR:balance` already
suggests and the name of the record kind that `GET
/api/v1/reports/balances` reads. Other amounts on a statement (opening
balance, fees) may carry any other label.

### `PUT /api/v1/documents/{id}/description`

Replace a document's description and re-index it. Body (JSON,
`Content-Type: application/json`): `{"description": "..."}`, same rules
as on upload.

200: the document as `GET /api/v1/documents/{id}` returns it. 400 for a
missing, blank or too-long description or another field in the body,
404 for an unknown id.

```sh
curl -sS -X PUT -H "Authorization: Bearer mc_example_token" \
  -H "Content-Type: application/json" \
  -d '{"description": "March 2026 power bill from Example Utility; paid April 3."}' \
  https://mc.example.com/api/v1/documents/42/description
```

### `GET /api/v1/records`

Stored records, read from Postgres.

| parameter | meaning |
|---|---|
| `kind` | `transaction`, `balance`, `bill`, `usage`, `order` or `tax_room` |
| `source` | the record's producer, exact |
| `q` | case-insensitive text in the counterparty or description |
| `account` | case-insensitive text in the account label "Institution / Name" |
| `account_id` | the account's id (see `GET /api/v1/accounts`) |
| `document_id` | records linked to this document |
| `from`, `to` | `occurred_on` range |
| `min_amount`, `max_amount` | decimal like `-12.50`; records without an amount never match |
| `sort` | `date_desc` (default), `date_asc`, `amount_desc`, `amount_asc` (no amount last) |
| `limit`, `offset` | paging |

200: `{"records": [{"id", "kind", "source", "external_id",
"occurred_on", "period_start", "period_end", "amount", "currency",
"account_id", "account", "document_id", "counterparty", "description",
"data", "created_at", "updated_at"}, ...], "count", "limit", "offset"}`.

```sh
curl -sS -H "Authorization: Bearer mc_example_token" \
  "https://mc.example.com/api/v1/records?kind=transaction&from=2026-03-01&to=2026-03-31&sort=amount_asc"
```

### `POST /api/v1/records`

Add or update a batch of records. Body
(JSON): `{"records": [...]}`, at most 1000 records. Record fields:

| field | |
|---|---|
| `kind` | required: `transaction`, `balance`, `bill`, `usage`, `order` or `tax_room` |
| `external_id` | required: stable id within the source |
| `occurred_on` | required, `YYYY-MM-DD` |
| `source` | default: the token's bot name |
| `amount` | decimal string (`"-12.50"`) or number; negative is money out; at most 4 decimal places and 15 digits before the point (the column is `numeric(19, 4)`, so nothing is rounded or overflows). Required for every kind except `usage` |
| `currency` | ISO 4217 code, required with `amount` |
| `counterparty`, `description` | text |
| `period_start`, `period_end` | `YYYY-MM-DD` |
| `account` | `{"institution": "Example Bank", "name": "Chequing"}`, created on first use |
| `document_id` | id of a stored document the record comes from |
| `data` | any other values, a JSON object |

The batch is all-or-nothing and idempotent on `source + external_id`.
200: `{"records": [{"id", "source", "external_id", "status"}, ...]}`,
one per submitted record in order, `status` being `inserted`, `updated`
or `unchanged`. An invalid record is a 400 whose message starts with
`records[<index>]`, and nothing is written: `amounts_required` for a
`transaction`, `balance`, `bill`, `order` or `tax_room` without `amount`
(`kind` is matched trimmed, case-sensitive, as before), `invalid_amount`
for a malformed, too precise or too large amount, `invalid_currency` for
a missing or malformed currency, `invalid_request` for anything else.

```json
{"error": {"code": "amounts_required", "message": "records[0]: amount is required for kind \"balance\""}}
```

```sh
curl -sS -H "Authorization: Bearer mc_example_token" -H "Content-Type: application/json" \
  -d '{"records": [{"kind": "transaction", "external_id": "tx-1001", "occurred_on": "2026-03-02",
        "amount": "-12.50", "currency": "CAD", "counterparty": "Example Grocer",
        "account": {"institution": "Example Bank", "name": "Chequing"}}]}' \
  https://mc.example.com/api/v1/records
```

### `GET /api/v1/accounts`

Every account (also those without records), by institution and name.
Parameters: `limit`, `offset`.

200: `{"accounts": [{"id", "institution", "name", "label", "kind",
"currency", "owner", "records", "first_record_on", "last_record_on"},
...], "count", "limit", "offset"}`. `label` is "Institution / Name", as
records show their account. `records` is the number of records.

```sh
curl -sS -H "Authorization: Bearer mc_example_token" https://mc.example.com/api/v1/accounts
```

### `GET /api/v1/reports/spending`

Money out: `transaction` records with a negative amount, per
counterparty and currency.

| parameter | meaning |
|---|---|
| `from` | first day (default: the first day of `to`'s month) |
| `to` | last day, inclusive (default: today on the server) |
| `limit` | counterparty rows, 1 to 500 (default 50) |

200: `{"from", "to", "counterparties": [{"counterparty", "currency",
"total", "count"}, ...], "count", "limit", "totals": [{"currency",
"total", "count"}, ...]}`. Counterparties come largest total first;
`total` is a positive decimal string. Records without a counterparty
(null or blank) are grouped by their description instead, since imported
records often carry the payee only there; `counterparty` is `null` only
for spending with neither. `totals` cover all counterparties, not only the
rows returned.

```sh
curl -sS -H "Authorization: Bearer mc_example_token" \
  "https://mc.example.com/api/v1/reports/spending?from=2026-03-01&to=2026-03-31"
```

### `GET /api/v1/reports/monthly`

One record kind's signed totals per month and currency (records without
an amount are left out).

| parameter | meaning |
|---|---|
| `kind` | record kind (default `transaction`) |
| `from` | first day (default: twelve months up to `to`'s month) |
| `to` | last day, inclusive (default: today) |

200: `{"kind", "from", "to", "months": [{"month": "2026-03",
"currency", "total", "count"}, ...]}`, by month then currency; months
without records are left out.

```sh
curl -sS -H "Authorization: Bearer mc_example_token" \
  "https://mc.example.com/api/v1/reports/monthly?kind=transaction&from=2026-01-01"
```

### `GET /api/v1/reports/balances`

Per account and currency, the latest `balance` record with an amount on
or before `as_of` (default: today).

200: `{"as_of", "balances": [{"account_id", "account", "occurred_on",
"amount", "currency", "record_id"}, ...]}`, by account label (balances
without an account last), then currency.

```sh
curl -sS -H "Authorization: Bearer mc_example_token" \
  "https://mc.example.com/api/v1/reports/balances?as_of=2026-03-31"
```

## Bot contract: document descriptions

Every document a bot uploads carries a **description**: a short plain-text
summary, written by the bot, of what the file is about ("March power bill,
due April 15", "Signed lease renewal, 2026-2027"). It is searchable
(ranked right after the title), returned with the document and shown in
the web UI. Write it for a person skimming a list: what the document is,
who it is from or about, and the period or date if that matters. No
Markdown or HTML; it is shown as text.

Rules, the same on every entry point (`POST /api/v1/documents`,
`PUT /api/v1/documents/{id}/description`, the older `POST /api/documents`
and `PATCH /api/documents/{id}`, the web UI):

- trimmed of surrounding whitespace before it is stored;
- required and must not be blank after trimming (on upload: for a new
  document);
- at most 2000 characters after trimming (characters, not bytes; the
  constant is `MAX_DESCRIPTION_CHARS` in `src/description.rs`, and a
  database CHECK enforces the same limit).

Error messages (400 `{"error": "<text>"}` on the older endpoints; on
`/api/v1` the code is in the table):

| case | code on upload | code on `PUT .../description` | message |
|---|---|---|---|
| missing (or JSON `null`) | `description_required` | `invalid_request` | `description is required: a short plain-text summary of the file` |
| blank or only whitespace | `description_required` | `invalid_request` | `description must not be blank` |
| too long | `invalid_request` | `invalid_request` | `description is 2001 characters long; the maximum is 2000` (with the actual length) |

Duplicates: re-uploading bytes that are already stored needs no
description (a too-long one is still refused). The existing document is
returned unchanged (`duplicate: true`), except for its description: a
description sent with the re-upload replaces the stored one (or fills it
in, for an inbox drop or a document stored before descriptions existed);
a re-upload without one (missing or blank) keeps the stored description.
`PUT /api/v1/documents/{id}/description` also changes it.

Documents without a description (inbox drops, older documents) show
`null` in the API and nothing in the web UI; nothing invents a placeholder.

## Older endpoints

`POST /api/documents`, `GET`/`PATCH /api/documents/{id}` and
`GET /api/documents/{id}/original` (see the [README](../README.md#bot-api))
keep working unchanged, with their own error shape
`{"error": "..."}`. New clients should use `/api/v1`.
