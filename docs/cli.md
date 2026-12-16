# `mc`, the command-line client

`mc` talks to a mission-control server over the [REST API](api.md)
(`/api/v1`): search, read and download documents, upload them, list
records and accounts, and run money reports. Every command prints JSON
on stdout, so it works the same for people, scripts and AI agents.

**`mc --help` and `mc <command> --help` are the full, authoritative
documentation**: every flag, examples, the output shape and the exit
codes of each command. This page covers installing and configuring
`mc` and gives an overview; when in doubt, run `--help`.

## Install

### From the `mc-latest` release

Every push to `main` publishes Linux x86_64 and macOS arm64 (Apple
silicon) builds to the rolling prerelease
[`mc-latest`](https://github.com/alanko0511/mission-control/releases/tag/mc-latest).
Each tarball holds the single `mc` binary and comes with a `.sha256`
file.

| platform | asset |
|---|---|
| Linux x86_64 (glibc 2.34 or newer, e.g. Ubuntu 22.04, Debian 12; built on Ubuntu 24.04) | `mc-x86_64-unknown-linux-gnu.tar.gz` |
| macOS arm64 | `mc-aarch64-apple-darwin.tar.gz` |

Linux:

```sh
target=x86_64-unknown-linux-gnu
base=https://github.com/alanko0511/mission-control/releases/download/mc-latest
cd "$(mktemp -d)"
curl -fsSLO "$base/mc-$target.tar.gz"
curl -fsSLO "$base/mc-$target.tar.gz.sha256"
sha256sum -c "mc-$target.tar.gz.sha256"
tar xzf "mc-$target.tar.gz"
install -D -m 755 mc ~/.local/bin/mc
```

macOS (Apple silicon):

```sh
target=aarch64-apple-darwin
base=https://github.com/alanko0511/mission-control/releases/download/mc-latest
cd "$(mktemp -d)"
curl -fsSLO "$base/mc-$target.tar.gz"
curl -fsSLO "$base/mc-$target.tar.gz.sha256"
shasum -a 256 -c "mc-$target.tar.gz.sha256"
tar xzf "mc-$target.tar.gz"
mkdir -p ~/.local/bin && install -m 755 mc ~/.local/bin/mc
```

Make sure `~/.local/bin` is on your `PATH`, then check with
`mc --version`. The binary is not signed: if macOS refuses to run it
when downloaded through a browser, remove the quarantine flag with
`xattr -d com.apple.quarantine ~/.local/bin/mc` (`curl` downloads are
not quarantined).

The release always holds the latest build of `main` (its tag moves with
each push). Pull request builds are workflow artifacts (`mc-<target>`)
on the pull request's run, kept for 30 days.

### From source

With Rust 1.95 or newer, from a checkout of this repository:

```sh
cargo install --locked --path crates/mc
```

This installs `mc` into `~/.cargo/bin`. It needs no OpenSSL or other
system libraries (TLS is rustls with the aws-lc-rs provider and bundled web
PKI roots); building it needs a C compiler (`cc`), which aws-lc-sys uses.

## Configure

`mc` needs the server's base URL and an API token (see
[Authentication and scopes](api.md#authentication-and-scopes); ask the
operator for one with the scopes you need). Each setting is taken from
the first place that has it:

1. flags: `--endpoint URL`, `--token-file PATH`
2. environment: `MC_ENDPOINT`, `MC_TOKEN`, `MC_TOKEN_FILE`
3. config file: `$MC_CONFIG` if set (it must exist), else
   `$XDG_CONFIG_HOME/mc/config.toml`, else `~/.config/mc/config.toml`

```toml
# ~/.config/mc/config.toml
endpoint = "https://mc.example.com"
token_file = "/home/me/.config/mc/token"   # or: token = "mc_..."
```

```sh
mkdir -p ~/.config/mc
printf '%s\n' 'mc_example_token' > ~/.config/mc/token
chmod 600 ~/.config/mc/token
```

There is no `--token` flag, since command lines are visible to other
users, and `mc` never prints the token. The precedence details are in
`mc --help`. `mc whoami` checks the setup: it prints the bot name and
scope of the token in use.

## Commands

| command | scope | what it does |
|---|---|---|
| `mc whoami` | any | the token's bot name and scope (`read`, `write` or `read/write`), never the token |
| `mc search [QUERY]` | read | full-text search over documents and records |
| `mc get ID` | read | one document: metadata, description, text, linked records |
| `mc download ID` | read | the original file, verified against its SHA-256 |
| `mc documents list` | read | document metadata, filtered, sorted, paged (`--correspondent` is a case-insensitive partial match) |
| `mc records list` | read | records, filtered, sorted, paged |
| `mc accounts list` | read | accounts with record counts and dates |
| `mc report spending` | read | money out per counterparty (or description, when there is none) |
| `mc report monthly` | read | one record kind's totals per month |
| `mc report balances` | read | latest balance per account |
| `mc upload FILE --description TEXT` | write | upload a document (`--dry-run` checks it locally) |
| `mc describe ID TEXT` | write | replace a document's description |
| `mc records add [FILE]` | write | add or update a batch of records (JSON file or stdin) |

A typical session:

```sh
mc search "example utility march" --target documents   # already stored?
mc upload bill.pdf --description "March 2026 power bill from Example Utility; 61.20 CAD due April 15." \
  --doc-type bill --doc-date 2026-03-31 --correspondent "Example Utility" --amount 61.20:CAD:due
mc get 42
mc report spending --from 2026-03-01 --to 2026-03-31
```

## Output and exit codes

Results are pretty-printed JSON on stdout, or single-line JSON with the
global `--compact` flag (`mc --compact search ...` or `mc search ...
--compact`); `mc download --out -` writes the file's bytes instead. Errors go to stderr as
`mc: HTTP <status> <code>: <message>`, using the API's
[error codes](api.md#errors).

Amounts are exact decimal strings (`"-12.50"`) in every command's output,
including the records `mc search` and `mc get` print; a record has the
same fields everywhere, `data` holding any other values it was stored
with (see [Conventions](api.md#conventions)). Earlier versions printed
search amounts as JSON numbers plus an internal `occurred_on_ts` field.

| exit code | meaning |
|---|---|
| 0 | success; the result is on stdout |
| 1 | unexpected error (e.g. a local I/O failure) |
| 2 | usage error: bad arguments or bad local input (before any request) |
| 3 | config error: no endpoint or token, unreadable token or config file |
| 4 | network error: the server could not be reached |
| 5 | auth error: token missing or invalid (401) or lacking the scope (403) |
| 6 | not found: no such document (404) or its file is missing (410) |
| 7 | invalid request: rejected by the server (400, 405, 413, 415, 422) |
| 8 | server error (5xx) |
| 9 | download failed its SHA-256 check; the partial file is deleted |

On a server rejection, stderr carries the status and the server's code and
message, e.g. `mc: HTTP 400 invalid_request: the file is empty`; the codes
are listed in [api.md](api.md#errors).

## Rules checked before sending

`mc upload` (also with `--dry-run`) and `mc records add` check the
server's rules for new documents and records themselves, before reading
the token or making any request. A broken rule is exit 2, with the
server's code first in the message. `mc upload` reports every broken
rule, with the server's code and message word for word (the first
problem's code; the messages in the server's order, joined with `; `).
That first line is what the server would answer, word for word; since the
server's messages describe the JSON API, `mc upload` follows it with
`  hint:` lines in its own terms (its flags), in the same order:

```
mc: amounts_required: doc_type "bill" needs at least one amount, e.g. amounts [{"label": "total", "amount": "42.50", "currency": "CAD"}]
  hint: a bill needs at least one --amount, e.g. --amount 42.50:CAD:total
mc: description_required: description must not be blank; amount "12,50" is not a decimal number like "-12.50"
  hint: --description must not be blank: one or two plain sentences saying what the document is
  hint: --amount "12,50:CAD": AMT must be a decimal number like -12.50
mc: amounts_required: records[0]: kind "balance" needs an "amount" and a "currency", ...
```

| code | `mc upload` | `mc records add` |
|---|---|---|
| `description_required` | `--description` missing or blank | |
| `amounts_required` | `--doc-type` `bill`, `invoice` or `receipt` (trimmed, any case) without an `--amount`; `statement` without its closing balance, written `--amount AMT:CUR:balance` (`closing balance` and `closing` work too) | a `transaction`, `balance`, `bill`, `order` or `tax_room` record without `amount` (`usage` needs none) |
| `invalid_amount` | AMT not a decimal like `-12.50`, or more than 4 decimal places (`1.00000` counts as 5) or 15 digits before the point | the same for `amount` |
| `invalid_currency` | CUR not a 3-letter code, or no CUR and no `--currency` | `currency` not a 3-letter code, or an `amount` without one |

The rules are not a copy: mc and the server both call the `mc-rules`
crate (`crates/mc-rules`), so a new document breaking several rules gets
the same code and message from both (mc's first line; `crates/mc/tests/parity.rs` checks
this against the real server). `mc records add` still stops at the first
problem, in its own words. The server stays authoritative:
it checks every request again, and what it refuses on its own (an empty
file, an unknown record kind, a bad date) still comes back as exit 7.
Two differences are deliberate: the server does not apply these rules to
inbox drops or to a re-upload of bytes it already stores (it returns the
existing document), but mc cannot know what is stored, so it checks every
upload; and in a batch with several broken records, mc and the server may
name different ones first when one of them breaks a rule mc does not
check. mc has no flag to skip its checks; to send such a request anyway,
use the API directly ([api.md](api.md)).

## For AI agents

Point the agent at `mc --help`. It starts with the client's version
(also printed by `mc --version`) and explains what mission-control holds,
the configuration, the upload workflow (search first, always write a
description, add every amount) and the exit codes; each
`mc <command> --help` lists the flags, examples and output fields. The
help texts are tested (`crates/mc/tests/help.rs`), so they stay in step
with the commands.
