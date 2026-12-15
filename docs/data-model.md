# Data model (PROPOSAL)

> Status: **proposal**. This is the initial schema shipped in `migrations/`.
> It is expected to evolve as ingestion, the REST API and the UI are built;
> changes always land as new migrations, never by editing applied ones.

Postgres is the source of truth. Meilisearch holds a derived index that
`mission-control reindex` can rebuild at any time from these tables.

## Conventions

- Primary keys are `bigint GENERATED ALWAYS AS IDENTITY`: compact, ordered,
  readable in URLs (`/documents/42`). The UI and API are private, so
  id enumeration is not a concern; idempotency for external producers comes
  from natural keys (`sha256`, `source + external_id`), not from ids.
- Every table has `created_at`; mutable tables also have `updated_at`, kept
  current by the `set_updated_at()` trigger.
- Open-ended attributes go into a `jsonb` column (`extra` / `data`) that must
  be a JSON object (or array for `documents.amounts`). Promote a field to a
  real column once it is queried or filtered on regularly.
- Enumerations are `text` with a `CHECK (... IN (...))` constraint rather
  than Postgres enum types: adding a value is a one-line migration and sqlx
  decodes them as plain strings.
- Money is `numeric(19,4)` plus an ISO 4217 `currency` code (`^[A-Z]{3}$`).
  Inside jsonb, amounts are decimal **strings** (`"123.45"`) to avoid float
  rounding.

## Tables

### `people`
People that documents, accounts and records can belong to.
`name` is unique.

### `accounts`
Bank, card, brokerage, utility or shop accounts. Unique per
`(institution, name)`. Optional `owner_id → people`, `kind`
(free text such as `checking`, `credit_card`, `utility`) and default
`currency`.

### `documents`
One row per distinct original file.

| column | notes |
|---|---|
| `sha256` | lowercase hex SHA-256 of the original bytes. **UNIQUE**: uploading the same bytes twice returns the existing document. |
| `file_ref` | path of the original **relative to `ORIGINALS_DIR`** (unique, never absolute), so the store can be remounted elsewhere. New files are stored as `<aa>/<sha256>` (content only, no extension, so the same bytes under another name never make a second file); older refs with an extension stay valid. |
| `mime`, `original_filename`, `size_bytes` | as uploaded / detected (`message/rfc822` for emails). `reextract` re-detects `mime` and re-runs extraction. |
| `description` | short plain-text summary of what the file is about, written by the uploader. Required for a new document by every upload API (HTTP, `/api/v1`, web UI; re-uploads of stored bytes are exempt) but **nullable** in the table: documents stored before it existed and inbox drops have none (no backfill, no placeholder). A `CHECK` keeps a non-NULL value non-blank and at most 2000 characters; the API trims it first (`src/description.rs`, `MAX_DESCRIPTION_CHARS`). Set or replaced with `PUT /api/v1/documents/{id}/description` (`mc describe`) or `PATCH /api/documents/{id}`. Migration `20261214000001_documents_description.sql`. |
| `title`, `correspondent`, `doc_type`, `doc_date`, `owner_id` | metadata supplied by the uploader (bot or UI). |
| `amounts` | jsonb array of `{"label", "amount", "currency"}` objects. Uploads check them (`src/validation.rs`): decimal strings with at most 4 decimal places and 15 digits before the point, a 3-letter currency; a new `bill`, `invoice` or `receipt` needs at least one, a new `statement` its closing balance, an amount labelled `balance` (also `closing balance` or `closing`). Inbox drops and older documents may have none. |
| `tags` | `text[]` with a GIN index. |
| `markdown` | extracted text (NULL until extraction succeeds). |
| `extraction_method` | `anydoc`, `ocr`, `email` (email messages, see [extraction.md](extraction.md#email-messages-eml)) or `none`. |
| `extraction_status` | `pending`, `succeeded`, `failed`, `unsupported`; `extraction_error` holds the reason. |
| `source` | who supplied it: the bot token name (or the upload's `source_bot` field), `ui` or `inbox`. |
| `extra` | jsonb object for anything else. HTTP uploads record the authenticated token name as `uploaded_by`. |

Ingestion notes:

- Uploading bytes that already exist returns the existing document; the
  new metadata is ignored (no merge). The one exception: if the stored
  document has no description, it takes the (validated) one from the new
  upload. An existing description is never overwritten by an upload.
- `owner` is given as a person name and created in `people` when it does
  not exist yet.
- `title` is only set when supplied; nothing is guessed from the content.

### `records`
Structured facts: `kind ∈ {transaction, balance, bill, usage, order, tax_room}`.

| column | notes |
|---|---|
| `source`, `external_id` | **UNIQUE together**. Producers (bots/importers) choose a stable `external_id` within their `source`, which makes `add_records` an idempotent upsert (`ON CONFLICT (source, external_id) DO UPDATE`). The same `external_id` under a different `source` is a different record. |
| `occurred_on` | the date the fact applies to (transaction date, statement date, usage period end, ...). |
| `period_start`, `period_end` | optional period the record covers (billing or usage period). A `CHECK` keeps `period_start <= period_end`; either may be NULL. |
| `amount`, `currency` | nullable; a `CHECK` requires `currency` whenever `amount` is set. The API requires both for every kind except `usage`, and an amount that fits `numeric(19, 4)` exactly (at most 4 decimal places, 15 digits before the point); older rows may lack them. Usage records may carry only `data` (e.g. `{"kwh": "312.5"}`). **Sign convention:** amounts are signed from the account holder's point of view, negative = money out (a purchase is `-4.50`, a salary deposit `2500.00`); balances are the balance as stated. The `spending_by_counterparty` preset relies on this. |
| `account_id`, `document_id` | optional links (`ON DELETE SET NULL`). `add_records` takes the account as `{institution, name}` and creates it on first use; an unknown `document_id` rejects the batch. `delete-document` refuses to delete a document records still link to, unless `--force`, which unlinks them. |
| `counterparty`, `description` | merchant/payee and free text, both searchable. |
| `data` | jsonb object with kind-specific fields. |

### `api_tokens`
Per-bot bearer tokens. Only `token_hash` (hex SHA-256 of the token) is
stored; the plaintext is printed once by `mission-control create-token`.
Tokens are 256-bit random values, so a fast hash is sufficient (no password
hashing needed). `scopes ⊆ {read, write}`, non-empty. At most one
**active** (non-revoked) token per `name`; revoked rows are kept for audit.
`last_used_at` is updated on use.

### `ingestion_jobs`
One row per ingestion attempt (HTTP upload, `/api/v1` upload, web UI,
inbox file): `status ∈ {queued, running, succeeded, failed}`, `error` (required
when failed), `attempts`, timing columns and an optional `document_id`.

Lifecycle today: ingestion runs inline, so a job is inserted as `running`
(`started_at`, `attempts = 1`) after the metadata validates, then becomes
`succeeded` with the `document_id` (also for duplicates, pointing at the
existing document) or `failed` with the error (storage or database
failures). A failed *extraction* still counts as a succeeded job: the
document exists, and its `extraction_status` says what went wrong.
`queued` is reserved for a future background queue. Requests rejected
during validation (empty file, bad amounts, a new document without its
description or required amounts) create no job. When the
operator deletes a document (`delete-document`), its jobs stay as history
with `document_id` NULL.

## Search index (Meilisearch)

Derived from Postgres by `src/search/` and rebuilt by `reindex`.

| index | searchable | filterable | sortable |
|---|---|---|---|
| `documents` | title, description, correspondent, doc_type, tags, original_filename, markdown | doc_type, correspondent, owner, tags, source, mime, extraction_status, doc_date_ts, created_at_ts, amount_values | doc_date_ts, created_at_ts |
| `records` | description, counterparty, account, kind, source, external_id | kind, source, currency, account_id, document_id, occurred_on_ts, amount | occurred_on_ts, amount |

Dates are indexed as `YYYY-MM-DD` strings and as Unix-second `*_ts`
numbers (Meilisearch filters ranges and sorts only on numbers). Record
amounts are floats in the index; Postgres keeps the exact decimal.
Documents also carry `amount_values`, the numeric values of their
`amounts`, so the search amount filter (`amount_min`, `amount_max`) matches a document when
any of its amounts is in range. After upgrading, run `reindex` once so the
new filterable attribute is applied.

Searchable attributes are listed in ranking order: Meilisearch ranks a
match in an earlier attribute higher, so `description` sits right after
`title` and before the extracted `markdown`. Index settings are applied on
every `serve` startup and by `reindex`, so an existing index picks up the
`description` attribute when the new version starts (if Meilisearch is
unreachable at startup, run `reindex`). Documents have no description
until one is set, and setting one re-indexes the document, so no reindex
is needed for the data itself.

## Deliberately not (yet) included

- **`sources` table**: `source` is plain text on `documents`, `records` and
  `ingestion_jobs`. A lookup table would force bots to register a source
  before writing and adds a join for no current benefit. Revisit if per-source
  settings are needed.
- **Full-text search columns** (`tsvector`): search is Meilisearch's job;
  lists and reports in `/api/v1` run fixed, parameterized SQL.
- **Soft deletes**: not needed yet.

## Decisions

- `doc_type` and `correspondent` stay free text (no lookup tables).
- A document has a single owner (`owner_id`); no multi-owner join table.
- Records have nullable `period_start` / `period_end` columns
  (migration `20261213000006_records_period.sql`).
