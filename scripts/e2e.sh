#!/usr/bin/env bash
# End-to-end test: real `mc` commands against a running mission-control
# server, with every result asserted. CI runs it in the e2e job of
# .github/workflows/pipeline.yml against the Compose stack
# (compose.ci.yaml); locally, point it at any fresh server (see
# CONTRIBUTING.md, "End-to-end test").
#
# Needs a FRESH server (empty database and index): the first upload must
# not be a duplicate and the report totals are exact.
#
# Inputs (env):
#   MC_URL          server base URL, e.g. http://127.0.0.1:8080 (required)
#   E2E_RW_TOKEN    token with read and write scopes (required; never printed)
#   E2E_RO_TOKEN    token with the read scope only (required; never printed)
#   E2E_BOT_NAME    bot name of E2E_RW_TOKEN (default e2e-bot)
#   E2E_READER_NAME bot name of E2E_RO_TOKEN (default e2e-reader)
#   MC_BIN          the mc binary (default: mc on PATH)
#   EVIDENCE_DIR    where the transcript and page captures go (required)
#
# Output: a transcript on stdout and in $EVIDENCE_DIR/transcript.txt (the
# PASS/FAIL tally first), tokens redacted. Exit 0 when every assertion
# passed, 1 otherwise; all assertions run even after a failure.
# The data is synthetic example data only (Example Utilities Ltd, Example
# Bank, made-up amounts), generated below.
set -euo pipefail

: "${MC_URL:?set MC_URL to the server base URL}"
: "${E2E_RW_TOKEN:?set E2E_RW_TOKEN (read and write scopes)}"
: "${E2E_RO_TOKEN:?set E2E_RO_TOKEN (read scope only)}"
: "${EVIDENCE_DIR:?set EVIDENCE_DIR}"
E2E_BOT_NAME=${E2E_BOT_NAME:-e2e-bot}
E2E_READER_NAME=${E2E_READER_NAME:-e2e-reader}
MC_BIN=${MC_BIN:-mc}
MC_URL=${MC_URL%/}

# Tokens are mc_ plus 64 hex digits; anything else is refused before it can
# reach a transcript (the message never shows the value).
for var in E2E_RW_TOKEN E2E_RO_TOKEN; do
  if [[ ! ${!var} =~ ^mc_[0-9a-f]{64}$ ]]; then
    echo "e2e: $var does not look like a mission-control token (mc_ + 64 hex)" >&2
    exit 2
  fi
done
for tool in jq curl sha256sum "$MC_BIN"; do
  command -v "$tool" >/dev/null || { echo "e2e: $tool not found" >&2; exit 2; }
done

mkdir -p "$EVIDENCE_DIR/pages"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

# Defensive redaction of everything that reaches the transcript.
redact() {
  sed -E -e 's/mc_[0-9a-f]{64}/mc_<redacted>/g' \
    -e 's/(Bearer|bearer) [^[:space:]"]+/\1 <redacted>/g'
}

# --- assertions ----------------------------------------------------------------

passed=0
failed=0

pass() { passed=$((passed + 1)); echo "PASS: $1"; }
fail() { failed=$((failed + 1)); echo "FAIL: $1"; }

# assert_eq NAME EXPECTED ACTUAL
assert_eq() {
  if [[ $3 == "$2" ]]; then pass "$1"; else fail "$1 (expected ${2@Q}, got ${3@Q})"; fi
}

# assert_contains NAME NEEDLE HAYSTACK
assert_contains() {
  if [[ $3 == *"$2"* ]]; then pass "$1"; else fail "$1 (${2@Q} not found)"; fi
}

# assert_exit NAME CODE CMD...: run CMD (through `call`), check its exit code.
assert_exit() {
  local name=$1 code=$2
  shift 2
  call "$@"
  assert_eq "$name (exit $code)" "$code" "$STATUS"
}

# --- running mc ----------------------------------------------------------------

# A config-free environment: only MC_ENDPOINT and MC_TOKEN (from env, never
# on the command line) configure mc.
CONFIG_HOME=$WORK/config
mkdir -p "$CONFIG_HOME"
TOKEN=$E2E_RW_TOKEN
ENDPOINT=$MC_URL
mc() {
  env -u MC_TOKEN_FILE -u MC_CONFIG XDG_CONFIG_HOME="$CONFIG_HOME" HOME="$WORK" \
    MC_ENDPOINT="$ENDPOINT" MC_TOKEN="$TOKEN" "$MC_BIN" --compact "$@"
}
# offline: point mc at a dead loopback port (discard, nothing listens), so
# any request it made would fail with exit 4; online: back to the server.
offline() { ENDPOINT=http://127.0.0.1:9; }
online() { ENDPOINT=$MC_URL; }
as_reader() { TOKEN=$E2E_RO_TOKEN; }
as_writer() { TOKEN=$E2E_RW_TOKEN; }

# call CMD...: run CMD, print it with its output; sets OUT (stdout), ERR
# (stderr) and STATUS. Paths under the work dir are shortened to <work>.
OUT='' ERR='' STATUS=0
call() {
  STATUS=0
  OUT=$("$@" 2>"$WORK/stderr") || STATUS=$?
  ERR=$(cat "$WORK/stderr")
  local shown
  shown=$(printf ' %q' "$@")
  echo "\$${shown//"$WORK"/<work>}"
  [[ -z $OUT ]] || printf '%s\n' "${OUT//"$WORK"/<work>}"
  [[ -z $ERR ]] || printf 'stderr: %s\n' "${ERR//"$WORK"/<work>}"
  echo "(exit $STATUS)"
}

# field FILTER: a jq filter over OUT, "<no json>" when OUT is not JSON.
field() { jq -r "$1" <<<"$OUT" 2>/dev/null || echo "<no json>"; }

# search_ids QUERY: document ids `mc search` finds for QUERY, comma-joined.
# The index is updated right after each write; retry briefly in case
# Meilisearch is still processing the task.
search_ids() {
  local ids='' _
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    call mc search "$1" --target documents >&2
    ids=$(field '[.documents[].id] | sort | map(tostring) | join(",")')
    [[ -z $ids || $ids == "<no json>" ]] || break
    sleep 1
  done
  printf '%s' "$ids"
}

section() { printf '\n== %s\n' "$1"; }

# --- fixtures ------------------------------------------------------------------

# A March 2026 bill as an email (extracted locally, no OCR) and an April
# 2026 bank statement as CSV. "Zephyrgrid" appears only in the bill's text.
BILL=$WORK/example-utilities-2026-03.eml
STATEMENT=$WORK/example-bank-2026-04.csv
cat >"$BILL" <<'EOF'
From: Example Utilities Ltd <billing@example.com>
To: Account Holder <holder@example.com>
Subject: Example Utilities Ltd bill for March 2026
Date: Tue, 31 Mar 2026 09:00:00 +0000
Content-Type: text/plain; charset=utf-8

Your electricity bill for March 2026 on the Zephyrgrid Saver plan.
Account: EX-0001
Amount due: 61.20 CAD by 2026-04-15.
EOF
cat >"$STATEMENT" <<'EOF'
Example Bank statement,Chequing,April 2026
Date,Description,Amount,Balance
2026-04-01,Opening balance,,1234.56
2026-04-07,Example Grocer,-8.10,1226.46
2026-04-15,Example Employer payroll,1500.00,2726.46
2026-04-30,Closing balance,,2726.46
EOF
BILL_SHA=$(sha256sum "$BILL" | cut -d' ' -f1)

BILL_DESCRIPTION="March 2026 electricity bill from Example Utilities Ltd; 61.20 CAD due 2026-04-15."
# "Paidkestrel" appears only in the new description.
NEW_DESCRIPTION="March 2026 electricity bill from Example Utilities Ltd; paid in full on 2026-04-03, confirmation Paidkestrel."

# Records, all CAD, accounts "Example Bank / Chequing" and "Example Bank / Savings":
#   e2e-tx-1  2026-03-05  transaction    -61.20  Example Utilities Ltd (from the bill)
#   e2e-tx-2  2026-03-18  transaction    -23.45  Example Grocer
#   e2e-tx-3  2026-04-07  transaction     -8.10  Example Grocer
#   e2e-tx-4  2026-04-15  transaction   1500.00  Example Employer
#   e2e-bal-1 2026-03-31  balance       1234.56  Chequing
#   e2e-bal-2 2026-04-30  balance       2726.46  Chequing (from the statement)
#   e2e-bal-3 2026-04-30  balance        500.00  Savings
# Expected reports (2026-03-01 .. 2026-04-30):
#   spending:  Example Utilities Ltd 61.20 (1); Example Grocer 23.45 + 8.10 = 31.55 (2);
#              total 61.20 + 31.55 = 92.75 (3); money in (1500.00) is not spending.
#   monthly:   2026-03: -61.20 - 23.45 = -84.65 (2); 2026-04: -8.10 + 1500.00 = 1491.90 (2).
#   balances:  as of 2026-04-30: Chequing 2726.46, Savings 500.00;
#              as of 2026-03-31: Chequing 1234.56 only.
records_json() { # bill-id statement-id
  jq -n --argjson bill "$1" --argjson statement "$2" '
    {"institution": "Example Bank", "name": "Chequing"} as $chq
    | {"institution": "Example Bank", "name": "Savings"} as $sav
    | {records: [
      {kind: "transaction", external_id: "e2e-tx-1", occurred_on: "2026-03-05", amount: "-61.20",
       currency: "CAD", counterparty: "Example Utilities Ltd", account: $chq, document_id: $bill},
      {kind: "transaction", external_id: "e2e-tx-2", occurred_on: "2026-03-18", amount: "-23.45",
       currency: "CAD", counterparty: "Example Grocer", account: $chq},
      {kind: "transaction", external_id: "e2e-tx-3", occurred_on: "2026-04-07", amount: "-8.10",
       currency: "CAD", counterparty: "Example Grocer", account: $chq, document_id: $statement},
      {kind: "transaction", external_id: "e2e-tx-4", occurred_on: "2026-04-15", amount: "1500.00",
       currency: "CAD", counterparty: "Example Employer", account: $chq, document_id: $statement},
      {kind: "balance", external_id: "e2e-bal-1", occurred_on: "2026-03-31", amount: "1234.56",
       currency: "CAD", account: $chq},
      {kind: "balance", external_id: "e2e-bal-2", occurred_on: "2026-04-30", amount: "2726.46",
       currency: "CAD", account: $chq, document_id: $statement},
      {kind: "balance", external_id: "e2e-bal-3", occurred_on: "2026-04-30", amount: "500.00",
       currency: "CAD", account: $sav}
    ]}'
}

# --- the test ------------------------------------------------------------------

main() {
  echo "mission-control e2e against $MC_URL with $(mc --version 2>/dev/null || echo "mc (unknown version)")"

  section "whoami"
  as_writer
  assert_exit "whoami (read/write token)" 0 mc whoami
  assert_eq "whoami name" "$E2E_BOT_NAME" "$(field .name)"
  assert_eq "whoami scope" "read/write" "$(field .scope)"
  assert_eq "whoami scopes" "read,write" "$(field '.scopes | join(",")')"
  as_reader
  assert_exit "whoami (read-only token)" 0 mc whoami
  assert_eq "read-only whoami name" "$E2E_READER_NAME" "$(field .name)"
  assert_eq "read-only whoami scope" "read" "$(field .scope)"
  as_writer

  section "upload"
  assert_exit "upload the bill" 0 mc upload "$BILL" --description "$BILL_DESCRIPTION" \
    --doc-type bill --doc-date 2026-03-31 --correspondent "Example Utilities Ltd" \
    --amount 61.20:CAD:due --tags e2e
  local bill_id
  bill_id=$(field .id)
  assert_eq "upload: not a duplicate (fresh server)" "false" "$(field .duplicate)"
  assert_eq "upload: description" "$BILL_DESCRIPTION" "$(field .document.description)"
  assert_eq "upload: doc_type" "bill" "$(field .document.doc_type)"
  assert_eq "upload: doc_date" "2026-03-31" "$(field .document.doc_date)"
  assert_eq "upload: correspondent" "Example Utilities Ltd" "$(field .document.correspondent)"
  assert_eq "upload: amounts" "61.20 CAD due" \
    "$(field '.document.amounts | map("\(.amount) \(.currency) \(.label)") | join(";")')"
  assert_eq "upload: sha256 is the fixture's" "$BILL_SHA" "$(field .document.sha256)"
  assert_eq "upload: source is the bot" "$E2E_BOT_NAME" "$(field .document.source)"
  assert_eq "upload: text extracted" "succeeded" "$(field .document.extraction_status)"

  assert_exit "upload the same bill again" 0 mc upload "$BILL" --description "$BILL_DESCRIPTION" \
    --doc-type bill --doc-date 2026-03-31 --amount 61.20:CAD:due
  assert_eq "re-upload: duplicate" "true" "$(field .duplicate)"
  assert_eq "re-upload: same document id" "$bill_id" "$(field .id)"

  assert_exit "upload the statement" 0 mc upload "$STATEMENT" \
    --description "April 2026 Chequing statement from Example Bank; closing balance 2726.46 CAD." \
    --doc-type statement --doc-date 2026-04-30 --correspondent "Example Bank" \
    --amount 2726.46:CAD:balance
  local statement_id
  statement_id=$(field .id)
  assert_eq "statement: not a duplicate" "false" "$(field .duplicate)"
  if [[ $statement_id =~ ^[0-9]+$ && $statement_id != "$bill_id" ]]; then
    pass "statement: a new document id"
  else
    fail "statement: a new document id (bill ${bill_id@Q}, statement ${statement_id@Q})"
  fi

  section "search, get, download"
  assert_eq "search by a word of the extracted text finds only the bill" "$bill_id" \
    "$(search_ids zephyrgrid)"
  as_reader
  assert_exit "get the bill (read-only token)" 0 mc get "$bill_id"
  assert_eq "get: description" "$BILL_DESCRIPTION" "$(field .description)"
  assert_contains "get: extracted text" "Zephyrgrid Saver plan" "$(field .markdown)"
  mkdir -p "$WORK/download"
  assert_exit "download the bill" 0 mc download "$bill_id" --out "$WORK/download/"
  local path
  path=$(field .path)
  assert_eq "download: reported sha256" "$BILL_SHA" "$(field .sha256)"
  if [[ -f $path ]]; then
    assert_eq "download: file sha256 equals the fixture's" "$BILL_SHA" \
      "$(sha256sum "$path" | cut -d' ' -f1)"
  else
    fail "download: file sha256 equals the fixture's (no file at the reported path)"
  fi
  as_writer

  section "describe"
  call mc search paidkestrel --target documents
  assert_eq "before describe: the new word finds nothing" "" \
    "$(field '[.documents[].id] | map(tostring) | join(",")')"
  assert_exit "describe the bill" 0 mc describe "$bill_id" "$NEW_DESCRIPTION"
  assert_eq "describe: new description" "$NEW_DESCRIPTION" "$(field .description)"
  assert_eq "after describe: a word only in the new description finds the bill" "$bill_id" \
    "$(search_ids paidkestrel)"
  call mc get "$bill_id"
  assert_eq "get after describe: new description" "$NEW_DESCRIPTION" "$(field .description)"

  section "records"
  records_json "${bill_id:-0}" "${statement_id:-0}" >"$WORK/records.json"
  assert_exit "records add (7 records)" 0 mc records add "$WORK/records.json"
  assert_eq "records add: statuses" "inserted x7" \
    "$(field '"\([.records[].status] | unique | join(",")) x\(.records | length)"')"
  # The same batch again changes nothing (idempotent by source + external_id).
  assert_exit "records add again" 0 mc records add "$WORK/records.json"
  assert_eq "records add again: all unchanged" "unchanged x7" \
    "$(field '"\([.records[].status] | unique | join(",")) x\(.records | length)"')"
  assert_exit "records list" 0 mc records list --source "$E2E_BOT_NAME"
  assert_eq "records list: count" "7" "$(field .count)"
  assert_eq "records list: external ids" "e2e-bal-1,e2e-bal-2,e2e-bal-3,e2e-tx-1,e2e-tx-2,e2e-tx-3,e2e-tx-4" \
    "$(field '[.records[].external_id] | sort | join(",")')"
  assert_exit "records list --text 'Example Grocer'" 0 mc records list --text "Example Grocer"
  assert_eq "records list --text: grocer amounts" "-23.45,-8.10" \
    "$(field '[.records[].amount] | sort | join(",")')"
  assert_exit "records linked to the bill" 0 mc records list --document "$bill_id"
  assert_eq "records list --document: the bill's transaction" "e2e-tx-1 -61.20" \
    "$(field '.records | map("\(.external_id) \(.amount)") | join(";")')"

  section "reports"
  assert_exit "report spending" 0 mc report spending --from 2026-03-01 --to 2026-04-30
  assert_eq "spending per counterparty (largest first)" \
    "Example Utilities Ltd CAD 61.20 (1);Example Grocer CAD 31.55 (2)" \
    "$(field '.counterparties | map("\(.counterparty) \(.currency) \(.total) (\(.count))") | join(";")')"
  assert_eq "spending total" "CAD 92.75 (3)" \
    "$(field '.totals | map("\(.currency) \(.total) (\(.count))") | join(";")')"
  assert_exit "report monthly" 0 mc report monthly --kind transaction --from 2026-03-01 --to 2026-04-30
  assert_eq "monthly totals" "2026-03 CAD -84.65 (2);2026-04 CAD 1491.90 (2)" \
    "$(field '.months | map("\(.month) \(.currency) \(.total) (\(.count))") | join(";")')"
  assert_exit "report balances as of 2026-04-30" 0 mc report balances --as-of 2026-04-30
  assert_eq "balances as of 2026-04-30" \
    "Example Bank / Chequing 2026-04-30 2726.46 CAD;Example Bank / Savings 2026-04-30 500.00 CAD" \
    "$(field '.balances | map("\(.account) \(.occurred_on) \(.amount) \(.currency)") | sort | join(";")')"
  assert_exit "report balances as of 2026-03-31" 0 mc report balances --as-of 2026-03-31
  assert_eq "balances as of 2026-03-31" "Example Bank / Chequing 2026-03-31 1234.56 CAD" \
    "$(field '.balances | map("\(.account) \(.occurred_on) \(.amount) \(.currency)") | sort | join(";")')"

  section "refusals"
  assert_exit "upload without --description is a usage error" 2 mc upload "$BILL"
  assert_contains "upload without --description: says what is missing" "--description" "$ERR"
  assert_contains "upload without --description: description_required" \
    "mc: description_required:" "$ERR"

  # Client-side rules: mc checks the server's rules itself before any
  # request. Pointed at a dead loopback port, a request would be a network
  # error (exit 4); a local refusal is exit 2 with the server's code.
  local unstored=$WORK/unstored-bill.eml
  sed 's/Amount due: 61.20/Amount due: 72.80/' "$BILL" >"$unstored"
  offline
  assert_exit "offline: bill without an amount is refused locally" 2 mc upload "$unstored" \
    --description "A bill sent without its amount." --doc-type bill
  assert_contains "offline: bill without an amount: amounts_required" \
    'mc: amounts_required: doc_type "bill" needs at least one amount' "$ERR"
  assert_exit "offline: amount 12,50 is refused locally" 2 mc upload "$unstored" \
    --description "A bill with a comma decimal." --doc-type bill --amount 12,50:CAD:due
  assert_contains "offline: amount 12,50: invalid_amount" "mc: invalid_amount:" "$ERR"
  assert_exit "offline: statement with only a total is refused locally" 2 mc upload \
    "$unstored" --description "A statement sent without its closing balance." \
    --doc-type statement --amount 12.00:CAD:total
  assert_contains "offline: statement with only a total: amounts_required" \
    "mc: amounts_required:" "$ERR"
  assert_contains "offline: statement with only a total: says how to write it" \
    "--amount 2726.46:CAD:balance" "$ERR"
  assert_exit "offline: same statement with --dry-run is refused too" 2 mc upload \
    "$unstored" --description "A statement sent without its closing balance." \
    --doc-type statement --amount 12.00:CAD:total --dry-run
  assert_exit "offline: transaction without an amount is refused locally" 2 mc records add - \
    < <(jq -n '{records: [{kind: "transaction", external_id: "e2e-bad-0", occurred_on: "2026-04-30"}]}')
  assert_contains "offline: transaction without an amount: amounts_required" \
    "mc: amounts_required: records[0]:" "$ERR"
  assert_exit "offline: a valid upload does try the network" 4 mc upload "$unstored" \
    --description "A bill with its amount." --doc-type bill --amount 72.80:CAD:due
  online

  # Server-side rules: the server stays authoritative. Sent straight to the
  # API (mc would refuse them first), each gets its typed code. Fresh bytes
  # each time, so no request can hit the duplicate exemption.
  api_upload "$unstored" -F "description=A bill sent without its amount." -F doc_type=bill
  assert_eq "bill without an amount over the API: HTTP 400" "400" "$HTTP_STATUS"
  assert_eq "bill without an amount over the API: amounts_required" "amounts_required" \
    "$(field .error.code)"
  api_upload "$unstored" -F "description=A statement sent without its closing balance." \
    -F doc_type=statement -F 'amounts=[{"label": "fees", "amount": "12.00", "currency": "CAD"}]'
  assert_eq "statement without a closing balance over the API: amounts_required" \
    "amounts_required" "$(field .error.code)"
  assert_contains "statement without a closing balance over the API: says what is needed" \
    "closing balance" "$(field .error.message)"
  api_upload "$unstored" -F "description=A receipt with a too precise amount." -F doc_type=receipt \
    -F 'amounts=[{"label": "total", "amount": "1.00001", "currency": "CAD"}]'
  assert_eq "amount with 5 decimal places over the API: invalid_amount" "invalid_amount" \
    "$(field .error.code)"
  api_upload "$unstored" -F "description=A bill with a comma decimal." -F doc_type=bill \
    -F 'amounts=[{"label": "due", "amount": "12,50", "currency": "CAD"}]'
  assert_eq "amount 12,50 over the API: HTTP 400" "400" "$HTTP_STATUS"
  assert_eq "amount 12,50 over the API: invalid_amount" "invalid_amount" "$(field .error.code)"
  api_upload "$unstored" -F doc_type=bill
  assert_eq "no description over the API: HTTP 400" "400" "$HTTP_STATUS"
  assert_eq "no description over the API: description_required" "description_required" \
    "$(field .error.code)"
  api_records "$(jq -nc '{records: [{kind: "balance", external_id: "e2e-bad-1", occurred_on: "2026-04-30"}]}')"
  assert_eq "record without an amount over the API: HTTP 400" "400" "$HTTP_STATUS"
  assert_eq "record without an amount over the API: amounts_required" "amounts_required" \
    "$(field .error.code)"
  # What only the server checks still comes back through mc as exit 7.
  assert_exit "unknown record kind is refused by the server" 7 mc records add - \
    < <(jq -n '{records: [{kind: "salary", external_id: "e2e-bad-2", occurred_on: "2026-04-30"}]}')
  assert_contains "unknown record kind: HTTP 400 invalid_request" "HTTP 400 invalid_request" "$ERR"
  # Exemption: the stored bill again, with no description and no amounts,
  # returns the existing document.
  api_upload "$BILL"
  assert_eq "duplicate without a description: HTTP 200" "200" "$HTTP_STATUS"
  assert_eq "duplicate without a description: duplicate" "true" "$(field .duplicate)"
  assert_eq "duplicate without a description: the existing id" "$bill_id" "$(field .id)"
  as_reader
  assert_exit "read-only token cannot upload (auth error)" 5 mc upload "$STATEMENT" \
    --description "Should be refused: the token has no write scope."
  assert_contains "read-only upload: HTTP 403 forbidden" "HTTP 403 forbidden" "$ERR"
  assert_exit "read-only token cannot add records (auth error)" 5 mc records add "$WORK/records.json"
  assert_contains "read-only records add: HTTP 403 forbidden" "HTTP 403 forbidden" "$ERR"
  as_writer

  section "web UI"
  page "documents list" "/documents" documents.html
  assert_contains "/documents shows the bill" "example-utilities-2026-03.eml" "$PAGE"
  assert_contains "/documents shows the statement" "example-bank-2026-04.csv" "$PAGE"
  page "search page" "/?q=zephyrgrid" search.html
  assert_contains "/?q=zephyrgrid shows the bill" "example-utilities-2026-03.eml" "$PAGE"
  page "document page" "/documents/$bill_id" document.html
  assert_contains "/documents/<id> shows the new description" "confirmation Paidkestrel" "$PAGE"
}

# api_upload FILE CURL_ARGS...: POST FILE to /api/v1/documents with curl
# (the token goes in a header file, never on the command line); sets OUT
# (the body) and HTTP_STATUS.
HTTP_STATUS=''
api_upload() {
  local file=$1
  shift
  printf 'Authorization: Bearer %s\n' "$TOKEN" >"$WORK/auth-header"
  echo "\$ curl -X POST $MC_URL/api/v1/documents -F file=@${file//"$WORK"/<work>} $*"
  HTTP_STATUS=$(curl -sS -o "$WORK/api-body" -w '%{http_code}' -H "@$WORK/auth-header" \
    -F "file=@$file" "$@" "$MC_URL/api/v1/documents" 2>&1) || true
  rm -f "$WORK/auth-header"
  OUT=$(cat "$WORK/api-body" 2>/dev/null || true)
  printf '%s\n(HTTP %s)\n' "$OUT" "$HTTP_STATUS"
}

# api_records JSON: POST JSON to /api/v1/records with curl (token in a
# header file, as above); sets OUT and HTTP_STATUS.
api_records() {
  printf 'Authorization: Bearer %s\n' "$TOKEN" >"$WORK/auth-header"
  echo "\$ curl -X POST $MC_URL/api/v1/records -H 'Content-Type: application/json' -d '$1'"
  HTTP_STATUS=$(curl -sS -o "$WORK/api-body" -w '%{http_code}' -H "@$WORK/auth-header" \
    -H 'Content-Type: application/json' --data-binary "$1" "$MC_URL/api/v1/records" 2>&1) || true
  rm -f "$WORK/auth-header"
  OUT=$(cat "$WORK/api-body" 2>/dev/null || true)
  printf '%s\n(HTTP %s)\n' "$OUT" "$HTTP_STATUS"
}

# page NAME PATH FILE: GET a UI page (no auth), assert 200 HTML, keep a copy
# in the evidence; sets PAGE.
PAGE=''
page() {
  local name=$1 url=$MC_URL$2 file=$EVIDENCE_DIR/pages/$3 status type
  echo "\$ curl $url"
  status=$(curl -sS -o "$file" -w '%{http_code} %{content_type}' "$url" 2>&1) || true
  type=${status#* }
  echo "($status, $(wc -c <"$file" 2>/dev/null || echo 0) bytes, saved as pages/$3)"
  assert_eq "$name: HTTP 200" "200" "${status%% *}"
  assert_contains "$name: HTML" "text/html" "$type"
  PAGE=$(cat "$file" 2>/dev/null || true)
}

tally() {
  if ((failed == 0)); then
    echo "e2e: ALL PASSED ($passed passed, 0 failed)"
  else
    echo "e2e: FAILED ($passed passed, $failed failed)"
  fi
}

run_all() {
  main
  echo
  tally
  tally >"$WORK/tally"
  ((failed == 0))
}

status=0
run_all 2>&1 | redact | tee "$WORK/body" || status=$?
if [[ ! -s $WORK/tally ]]; then
  echo "e2e: FAILED (the run stopped before its tally)" >"$WORK/tally"
  status=1
fi
{ cat "$WORK/tally"; echo; cat "$WORK/body"; } >"$EVIDENCE_DIR/transcript.txt"
exit "$status"
