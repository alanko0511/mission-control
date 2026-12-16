//! Long help of each command: examples, output shape and exit codes.
//! `mc --help` and `mc <command> --help` are the whole documentation.

use crate::exit::{Exit, summary};

/// Exit codes of commands that only read through the API.
const READ: &[Exit] = &[
    Exit::Usage,
    Exit::Config,
    Exit::Network,
    Exit::Auth,
    Exit::Invalid,
    Exit::Server,
];

fn page(examples: &str, output: &str, codes: &[Exit]) -> String {
    format!(
        "Examples:\n{}\nOutput:\n{}\n{}",
        indent(examples),
        indent(output),
        summary(codes)
    )
}

fn indent(text: &str) -> String {
    text.trim_matches('\n')
        .lines()
        .map(|line| format!("  {line}\n"))
        .collect()
}

fn with(codes: &[Exit], more: &[Exit]) -> Vec<Exit> {
    let mut all = codes.to_vec();
    all.extend_from_slice(more);
    all.sort_by_key(|exit| exit.code());
    all
}

pub const WHOAMI: &str = "\
Show the bot the configured token belongs to and its scopes. The name is the
bot's configured name, never the token. The scope is read (search, get,
download, list, report), write (upload, describe, records add) or
read/write. Any valid token may ask.";

pub fn whoami() -> String {
    page(
        "mc whoami",
        r#"
{"name": "example-bot", "scope": "read" | "write" | "read/write",
 "scopes": ["read", "write"]}
"#,
        READ,
    )
}

pub const SEARCH: &str = "\
Typo-tolerant full-text search over document text and metadata and over
records. Use it before uploading, to check the document is not stored yet.
Filters narrow both indexes; the query may be empty to list by filter only.
--limit is hits per index, 1 to 500 (default 20, max 500), as in the lists.";

pub fn search() -> String {
    page(
        r#"
mc search "power bill march" --target documents
mc search --type transaction --from 2026-03-01 --to 2026-03-31 --min-amount -100
"#,
        r#"
{"documents": [{"id", "title", "description", "original_filename",
  "correspondent", "doc_type", "doc_date", "owner", "tags", "source",
  "snippet", "url"}, ...],
 "records": [{"id", "kind", "source", "external_id", "occurred_on",
  "period_start", "period_end", "amount", "currency", "account_id",
  "account", "document_id", "counterparty", "description", "data",
  "created_at", "updated_at"}, ...]}
Records have the same fields as in mc records list; "data" holds any other
values the record was stored with. Amounts are exact decimal strings, e.g.
"-12.50".
"#,
        READ,
    )
}

pub const GET: &str = "\
Print one document: metadata, description, the full extracted text
(markdown), its linked records and its page in the web UI.";

pub fn get() -> String {
    page(
        "mc get 42",
        r#"
{"id", "sha256", "mime", "original_filename", "size_bytes", "title",
 "description", "correspondent", "doc_type", "doc_date", "owner",
 "amounts": [{"label", "amount", "currency"}], "tags", "markdown",
 "extraction_status", "source", "created_at", "updated_at", "url",
 "records": [...]}
"records" are the linked records, as mc records list prints them (amounts
as exact decimal strings).
"#,
        &with(READ, &[Exit::NotFound]),
    )
}

pub const DOWNLOAD: &str = "\
Download a document's original file. The bytes are streamed to a hidden
partial file next to the target and hashed on the way; the file is kept
only if its SHA-256 matches the server's X-Content-SHA256 header, otherwise
the partial file is deleted and mc exits 9.

The default target is the server's file name in the current directory. The
name is reduced to a single safe file name (no directories, not hidden), or
document-<id> if there is none. An existing file is never overwritten
unless --force is given. --out - writes the raw bytes to stdout (no JSON);
they are still checked, but a mismatch is only reported afterwards.";

pub fn download() -> String {
    page(
        "
mc download 42
mc download 42 --out ~/Downloads/
mc download 42 --out bill.pdf --force
mc download 42 --out - > bill.pdf
",
        r#"
{"id", "path" (absolute), "filename" (the server's, sanitised), "mime",
 "size_bytes", "sha256"}
"#,
        &with(READ, &[Exit::NotFound, Exit::Checksum]),
    )
}

pub const UPLOAD: &str = "\
Upload a document file (PDF, image, email, office document...). The server
stores it, extracts its text and indexes it. Uploading identical bytes again
returns the existing document with \"duplicate\": true; run mc search first
anyway, to avoid storing a second copy of the same document under a
different scan or file.

--description is ALWAYS required. Write one or two plain sentences saying
what the document is, who it is from, the date or period it covers and
anything notable (amount due, deadline, account). At most 2000 characters.

Add every amount on the document with --amount AMT[:CUR[:LABEL]] (repeat the
flag for each): AMT is a decimal (negative for money out) with at most 4 decimal
places and 15 digits before the point, CUR a 3-letter currency code, LABEL a
short word like total, due, tax or balance. CUR may be left out when
--currency gives a default. LABEL balance marks a statement's closing balance
(\"closing balance\" and \"closing\" work too).

The server's rules for a new document, which mc checks itself first: a broken
rule is exit 2 before anything is sent. mc reports every broken rule, in the
server's order and words (the description, then each --amount: AMT, CUR, its
precision, then what --doc-type needs): the first one's code, then all the
messages joined with \"; \". That first line is exactly what the server would
answer; hint lines in mc's own terms (its flags) follow it, e.g.
  mc: description_required: description must not be blank; amount \"12,50\" ...
  hint: --description must not be blank: one or two plain sentences ...
  hint: --amount \"12,50:CAD\": AMT must be a decimal number like -12.50
The rules and their codes:
  description_required  --description is missing or blank
  invalid_amount        AMT is not a decimal like -12.50, or has more than 4
                        decimal places (1.00000 counts as 5) or more than 15
                        digits before the point
  invalid_currency      CUR is not a 3-letter code, or there is no CUR and
                        no --currency
  amounts_required      bill, invoice and receipt need at least one --amount;
                        a statement needs its closing balance, written
                        --amount AMT:CUR:balance (e.g. 2726.46:CAD:balance)
--doc-type is matched trimmed and in any case. Whatever the server refuses on
its own (e.g. an empty file) comes back as exit 7 with its code and message.
mc checks every upload, even of bytes already stored (the server returns such
a duplicate without these checks).

--dry-run checks everything locally (file readable, description, dates,
amounts, the rules above) and prints the request instead of sending it; it
needs no server.";

pub fn upload() -> String {
    page(
        r#"
mc upload bill.pdf --description "March 2026 power bill from Example Utility; 61.20 CAD due April 15." \
  --doc-type bill --doc-date 2026-03-31 --correspondent "Example Utility" \
  --tags power,house --amount 61.20:CAD:due --amount 4.20:CAD:tax
mc upload receipt.jpg --description "Hardware store receipt for paint, paid by card." \
  --doc-type receipt --amount 42.50:CAD:total --dry-run
"#,
        r#"
{"id", "duplicate": false, "job_id", "url",
 "document": {"id", "sha256", "original_filename", "mime", "size_bytes",
  "title", "description", "doc_type", "doc_date", "correspondent", "tags",
  "amounts", "source", "extraction_status", ...}}
With --dry-run: {"dry_run": true, "method", "path",
 "file": {"name", "size_bytes", "sha256"}, "fields": {...}}
"#,
        READ,
    )
}

pub const DESCRIBE: &str = "\
Replace a document's description (plain text, trimmed, not blank, at most
2000 characters) and re-index it.";

pub fn describe() -> String {
    page(
        r#"mc describe 42 "March 2026 power bill from Example Utility; paid April 3.""#,
        r#"The updated document, as mc get prints it: {"id", "description", ...}"#,
        &with(READ, &[Exit::NotFound]),
    )
}

pub const RECORDS_ADD: &str = "\
Add or update records from a JSON file, or from stdin when FILE is - or
left out. The input is {\"records\": [...]} or a bare array, at most 1000
records. The batch is all-or-nothing and idempotent: a record is identified
by source + external_id (source defaults to the token's bot name), so
sending it again updates it or leaves it unchanged.

Record fields:
  kind          transaction, balance, bill, usage, order or tax_room (required)
  external_id   stable id within the source, e.g. the bank's id (required)
  occurred_on   YYYY-MM-DD (required)
  amount        decimal string, negative for money out, e.g. \"-12.50\"
  currency      3-letter code, required with amount
  counterparty, description, period_start, period_end (YYYY-MM-DD),
  account       {\"institution\": \"Example Bank\", \"name\": \"Chequing\"}
  document_id   id of the stored document the record comes from
  data          any other values, as a JSON object

transaction, balance, bill, order and tax_room need an amount and a currency;
usage does not. mc checks the server's money rules itself first: a broken
rule is exit 2 before anything is sent, with the server's code first in the
message (e.g. \"mc: amounts_required: records[0]: ...\"):
  amounts_required   a record of those kinds has no amount
  invalid_amount     not a decimal like \"-12.50\", or more than 4 decimal
                     places or 15 digits before the point
  invalid_currency   not a 3-letter code, or an amount without a currency
Everything else (kinds, ids, dates, document ids) the server checks: exit 7
with its code and message.";

pub fn records_add() -> String {
    page(
        r#"
mc records add batch.json
echo '{"records": [{"kind": "transaction", "external_id": "tx-1001",
  "occurred_on": "2026-03-02", "amount": "-12.50", "currency": "CAD",
  "counterparty": "Example Grocer",
  "account": {"institution": "Example Bank", "name": "Chequing"},
  "document_id": 42}]}' | mc records add
"#,
        r#"
{"records": [{"id", "source", "external_id",
  "status": "inserted" | "updated" | "unchanged"}, ...]}  (input order)
"#,
        READ,
    )
}

pub const RECORDS_LIST: &str = "\
List stored records, newest first by default. Filters combine with AND.
--limit is 1 to 500 (default 50, max 500); page with --offset.";

pub fn records_list() -> String {
    page(
        "
mc records list --kind transaction --from 2026-03-01 --to 2026-03-31
mc records list --account chequing --text grocer --sort amount_asc --limit 20
mc records list --document 42
",
        r#"
{"records": [{"id", "kind", "source", "external_id", "occurred_on",
  "period_start", "period_end", "amount", "currency", "account_id",
  "account", "document_id", "counterparty", "description", "data",
  "created_at", "updated_at"}, ...],
 "count", "limit", "offset"}
Amounts are exact decimal strings, e.g. "-12.50".
"#,
        READ,
    )
}

pub const ACCOUNTS_LIST: &str = "\
List accounts by institution and name, each with its record count and the
dates of its first and last record. --limit is 1 to 500 (default 50, max
500); page with --offset.";

pub fn accounts_list() -> String {
    page(
        "mc accounts list",
        r#"
{"accounts": [{"id", "institution", "name", "label", "kind", "currency",
  "owner", "records", "first_record_on", "last_record_on"}, ...],
 "count", "limit", "offset"}
"#,
        READ,
    )
}

pub const DOCUMENTS_LIST: &str = "\
List document metadata (no text), newest document date first by default.
Filters combine with AND and are exact, except:
--correspondent matches any correspondent containing the text,
case-insensitive (\"utility\" finds \"Example Utility\"; % and _ are plain
characters). --limit is 1 to 500 (default 50, max 500); page with --offset.
For words inside documents use mc search.";

pub fn documents_list() -> String {
    page(
        r#"
mc documents list --doc-type bill --correspondent utility
mc documents list --tags power,house --from 2026-01-01 --sort created_desc
"#,
        r#"
{"documents": [{"id", "title", "description", "original_filename",
  "mime", "size_bytes", "doc_type", "doc_date", "correspondent", "owner",
  "tags", "source", "extraction_status", "created_at", "updated_at",
  "url"}, ...],
 "count", "limit", "offset"}
"#,
        READ,
    )
}

pub const SPENDING: &str = "\
Money out (transaction records with a negative amount) per counterparty and
currency between two dates, largest first. Dates are YYYY-MM-DD; by default
the period is the current month up to today.
Records with no counterparty are grouped by their description instead
(imports often carry the payee only there); \"counterparty\" is null only
when both are missing.";

pub fn spending() -> String {
    page(
        "mc report spending --from 2026-03-01 --to 2026-03-31",
        r#"
{"from", "to",
 "counterparties": [{"counterparty", "currency", "total", "count"}, ...],
 "count", "limit",
 "totals": [{"currency", "total", "count"}, ...]}
Totals are positive decimal strings; "totals" covers all counterparties.
"#,
        READ,
    )
}

pub const MONTHLY: &str = "\
Signed totals (money out is negative) and counts of one record kind per
month and currency. --kind defaults to transaction; dates are YYYY-MM-DD and
default to the twelve months up to today.";

pub fn monthly() -> String {
    page(
        "mc report monthly --kind transaction --from 2026-01-01 --to 2026-06-30",
        r#"
{"kind", "from", "to",
 "months": [{"month": "YYYY-MM", "currency", "total", "count"}, ...]}
"#,
        READ,
    )
}

pub const BALANCES: &str = "\
The latest balance record per account and currency on or before a date
(--as-of YYYY-MM-DD, default today).";

pub fn balances() -> String {
    page(
        "mc report balances\nmc report balances --as-of 2026-03-31",
        r#"
{"as_of",
 "balances": [{"account_id", "account", "occurred_on", "amount",
  "currency", "record_id"}, ...]}
"#,
        READ,
    )
}
