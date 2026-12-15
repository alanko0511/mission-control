//! The command line: arguments and help texts.

use clap::{Parser, Subcommand};

use crate::{exit, help};

const ABOUT: &str = "Client for a mission-control server: a self-hosted warehouse of \
documents and financial records";

const LONG_ABOUT: &str = "\
mc is the command-line client for mission-control, a self-hosted warehouse of
documents (bills, statements, receipts, letters: the original file, its
extracted text and metadata) and records (transactions, balances, bills and
other dated amounts, optionally linked to accounts and documents).

mc talks to the server's REST API (/api/v1) with a bearer token. A token has
the read scope (search, get, download, list, report), the write scope
(upload, describe, records add), or both.

Every command prints JSON on stdout; diagnostics and errors go to stderr.
Run `mc <command> --help` for each command's flags, examples and output.";

fn after_long_help() -> String {
    format!(
        "\
Configuration:
  Each setting is taken from the first place that has it:
    1. flags: --endpoint URL, --token-file PATH
    2. environment: MC_ENDPOINT, MC_TOKEN, MC_TOKEN_FILE
    3. config file: $MC_CONFIG if set (it must exist), else
       $XDG_CONFIG_HOME/mc/config.toml, else ~/.config/mc/config.toml
  MC_TOKEN wins over MC_TOKEN_FILE; in the config file token wins over
  token_file (a relative token_file is relative to the config file).
  A token file holds only the token; surrounding whitespace is ignored.
  There is no --token flag: command lines are visible to other users.
  mc never prints the token.

  Example config.toml:
    endpoint = \"https://mc.example.com\"
    token_file = \"/home/me/.config/mc/token\"   # or: token = \"mc_...\"

Typical workflow:
  1. Before uploading, search for the document to avoid a duplicate:
       mc search \"example utility march\" --target documents
     (Uploading identical bytes again is harmless: the existing document is
     returned with \"duplicate\": true.)
  2. Upload with a description. --description is ALWAYS required: one or two
     plain sentences saying what the document is, who it is from, the period
     or date it covers and anything notable (e.g. \"March 2026 power bill from
     Example Utility for the main house; due April 15.\").
     Add --amount AMT[:CUR[:LABEL]] (repeatable) for every amount on the
     document. A bill, invoice or receipt needs at least one; a statement
     needs its closing balance as --amount AMT:CUR:balance. mc checks these
     rules before sending (exit 2), e.g. --amount 61.20:CAD:due:
       mc upload bill.pdf --description \"...\" --doc-type bill \\
         --doc-date 2026-03-31 --correspondent \"Example Utility\" \\
         --amount 61.20:CAD:due
  3. Verify what was stored (metadata, extracted text, linked records):
       mc get <id>
  Check which bot the token belongs to and what it may do with: mc whoami
  Fix a description later with: mc describe <id> \"...\"

Questions about money:
  mc records list      transactions, balances, bills... with filters
  mc accounts list     accounts with record counts and date ranges
  mc report spending   money out per counterparty for a period
  mc report monthly    totals of one record kind per month
  mc report balances   latest balance per account as of a date
  Add new records with: mc records add FILE.json

Output:
  JSON on stdout (pretty-printed; one line with --compact), errors on stderr as
  \"mc: HTTP <status> <code>: <message>\". `mc download --out -` writes the
  file's bytes to stdout instead.

{}",
        exit::table()
    )
}

#[derive(Debug, Parser)]
#[command(
    name = "mc",
    version,
    help_template = "{name} {version}\n{about-with-newline}\n{usage-heading} {usage}\n\n{all-args}{after-help}",
    about = ABOUT,
    long_about = LONG_ABOUT,
    after_long_help = after_long_help(),
)]
pub struct Cli {
    /// Server base URL, e.g. https://mc.example.com (overrides MC_ENDPOINT
    /// and the config file).
    #[arg(long, global = true, value_name = "URL", display_order = 900)]
    pub endpoint: Option<String>,
    /// File holding the API token (overrides MC_TOKEN, MC_TOKEN_FILE and
    /// the config file). There is no flag for the token itself: command
    /// lines are visible to other users.
    #[arg(long, global = true, value_name = "PATH", display_order = 901)]
    pub token_file: Option<std::path::PathBuf>,
    /// Print JSON on a single line instead of pretty-printed.
    #[arg(long, global = true, display_order = 902)]
    pub compact: bool,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Show which bot the token belongs to and its scopes.
    #[command(long_about = help::WHOAMI, after_long_help = help::whoami())]
    Whoami,
    /// Full-text search over documents and records.
    #[command(long_about = help::SEARCH, after_long_help = help::search())]
    Search(SearchArgs),
    /// Print one document: metadata, description, text and linked records.
    #[command(long_about = help::GET, after_long_help = help::get())]
    Get {
        /// Document id.
        id: i64,
    },
    /// Download a document's original file, verified by SHA-256.
    #[command(long_about = help::DOWNLOAD, after_long_help = help::download())]
    Download {
        /// Document id.
        id: i64,
        /// File or existing directory to write to (default: the server's file
        /// name in the current directory), or - for stdout.
        #[arg(long, value_name = "PATH")]
        out: Option<std::path::PathBuf>,
        /// Overwrite an existing file (without it, mc refuses and exits 2).
        #[arg(long)]
        force: bool,
    },
    /// Upload a document file with a description and metadata.
    #[command(
        long_about = help::UPLOAD,
        after_long_help = help::upload(),
        override_usage = "mc upload [OPTIONS] --description <TEXT> <FILE>"
    )]
    Upload(UploadArgs),
    /// Replace a document's description.
    #[command(long_about = help::DESCRIBE, after_long_help = help::describe())]
    Describe {
        /// Document id.
        id: i64,
        /// The new description.
        #[arg(value_parser = description)]
        description: String,
    },
    /// Records: transactions, balances, bills and other dated amounts.
    Records {
        #[command(subcommand)]
        command: RecordsCommand,
    },
    /// Documents.
    Documents {
        #[command(subcommand)]
        command: DocumentsCommand,
    },
    /// Accounts.
    Accounts {
        #[command(subcommand)]
        command: AccountsCommand,
    },
    /// Money reports over the records.
    Report {
        #[command(subcommand)]
        command: ReportCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum RecordsCommand {
    /// Add or update a batch of records from a JSON file or stdin.
    #[command(long_about = help::RECORDS_ADD, after_long_help = help::records_add())]
    Add {
        /// JSON file with {"records": [...]} or an array; - or nothing reads
        /// stdin.
        #[arg(value_name = "FILE")]
        file: Option<std::path::PathBuf>,
    },
    /// List stored records, filtered, sorted and paged.
    #[command(long_about = help::RECORDS_LIST, after_long_help = help::records_list())]
    List(Box<RecordsListArgs>),
}

#[derive(Debug, Subcommand)]
pub enum DocumentsCommand {
    /// List document metadata (no text), filtered, sorted and paged.
    #[command(long_about = help::DOCUMENTS_LIST, after_long_help = help::documents_list())]
    List(DocumentsListArgs),
}

#[derive(Debug, Subcommand)]
pub enum ReportCommand {
    /// Money out per counterparty and currency over a period.
    #[command(long_about = help::SPENDING, after_long_help = help::spending())]
    Spending(SpendingArgs),
    /// One record kind's totals per month and currency.
    #[command(long_about = help::MONTHLY, after_long_help = help::monthly())]
    Monthly(MonthlyArgs),
    /// The latest balance per account and currency as of a date.
    #[command(long_about = help::BALANCES, after_long_help = help::balances())]
    Balances(BalancesArgs),
}

#[derive(Debug, Subcommand)]
pub enum AccountsCommand {
    /// List accounts with their record counts and first and last record dates.
    #[command(long_about = help::ACCOUNTS_LIST, after_long_help = help::accounts_list())]
    List(Paging),
}

#[derive(Debug, clap::Args)]
pub struct Paging {
    /// Rows to return: 1 to 500 (default 50, max 500).
    #[arg(long, value_parser = clap::value_parser!(i64).range(1..=MAX_LIMIT))]
    pub limit: Option<i64>,
    /// Rows to skip, for the next page (default 0).
    #[arg(long, value_parser = clap::value_parser!(i64).range(0..))]
    pub offset: Option<i64>,
}

impl Paging {
    pub fn query(&self) -> Vec<(&'static str, String)> {
        let mut query = Vec::new();
        push(&mut query, "limit", self.limit);
        push(&mut query, "offset", self.offset);
        query
    }
}

/// Add `key=value` if the value is set.
pub fn push<T: ToString>(
    query: &mut Vec<(&'static str, String)>,
    key: &'static str,
    value: Option<T>,
) {
    if let Some(value) = value {
        query.push((key, value.to_string()));
    }
}

/// A calendar date, YYYY-MM-DD (checked locally, passed on as text).
pub fn date(value: &str) -> Result<String, String> {
    let bad = || format!("{value:?} is not a date in YYYY-MM-DD form");
    let parts: Vec<&str> = value.split('-').collect();
    let [year, month, day] = parts[..] else {
        return Err(bad());
    };
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    if !(digits(year, 4) && digits(month, 2) && digits(day, 2)) {
        return Err(bad());
    }
    let (year, month, day): (u32, u32, u32) = (
        year.parse().map_err(|_| bad())?,
        month.parse().map_err(|_| bad())?,
        day.parse().map_err(|_| bad())?,
    );
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return Err(bad()),
    };
    if day == 0 || day > days {
        return Err(bad());
    }
    Ok(value.to_owned())
}

/// Which indexes `mc search` covers.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Target {
    All,
    Documents,
    Records,
}

impl Target {
    pub fn as_str(self) -> &'static str {
        match self {
            Target::All => "all",
            Target::Documents => "documents",
            Target::Records => "records",
        }
    }
}

#[derive(Debug, clap::Args)]
pub struct SearchArgs {
    /// Words to look for (typo-tolerant); omit to match everything.
    pub query: Option<String>,
    /// Which indexes to search.
    #[arg(long, value_enum)]
    pub target: Option<Target>,
    /// Document type (e.g. bill) or record kind (e.g. transaction).
    #[arg(long = "type", value_name = "TYPE")]
    pub r#type: Option<String>,
    /// Who supplied it: a bot name, inbox or ui.
    #[arg(long)]
    pub source: Option<String>,
    /// Earliest document or record date, YYYY-MM-DD.
    #[arg(long, value_parser = date, value_name = "YYYY-MM-DD")]
    pub from: Option<String>,
    /// Latest document or record date, YYYY-MM-DD (inclusive).
    #[arg(long, value_parser = date, value_name = "YYYY-MM-DD")]
    pub to: Option<String>,
    /// Smallest amount, e.g. -100 (documents match if any of their amounts
    /// does).
    #[arg(long, value_name = "AMOUNT", allow_hyphen_values = true)]
    pub min_amount: Option<f64>,
    /// Largest amount.
    #[arg(long, value_name = "AMOUNT", allow_hyphen_values = true)]
    pub max_amount: Option<f64>,
    /// Hits per index: 1 to 500 (default 20).
    #[arg(long, value_parser = clap::value_parser!(i64).range(1..=MAX_LIMIT))]
    pub limit: Option<i64>,
}

impl SearchArgs {
    pub fn query(&self) -> Vec<(&'static str, String)> {
        let mut query = Vec::new();
        push(&mut query, "query", self.query.as_ref());
        push(&mut query, "target", self.target.map(Target::as_str));
        push(&mut query, "type", self.r#type.as_ref());
        push(&mut query, "source", self.source.as_ref());
        push(&mut query, "date_from", self.from.as_ref());
        push(&mut query, "date_to", self.to.as_ref());
        push(&mut query, "amount_min", self.min_amount);
        push(&mut query, "amount_max", self.max_amount);
        push(&mut query, "limit", self.limit);
        query
    }
}

/// A decimal amount like 12, -12.50 or 0.125 (checked locally).
pub fn decimal(value: &str) -> Result<String, String> {
    if mc_rules::is_decimal(value) {
        Ok(value.to_owned())
    } else {
        Err(format!("{value:?} is not a decimal number like -12.50"))
    }
}

/// Record kinds the server accepts.
pub use mc_rules::KINDS;

/// `--sort` values of `mc records list`.
pub const RECORD_SORTS: [(&str, &str); 4] = [
    ("date_desc", "newest date first (default)"),
    ("date_asc", "oldest date first"),
    (
        "amount_desc",
        "largest amount first; records without an amount last",
    ),
    (
        "amount_asc",
        "smallest (most negative) amount first; no amount last",
    ),
];

/// Largest `--limit` of the list commands (default 50) and of search
/// (default 20).
pub const MAX_LIMIT: i64 = 500;

fn kinds() -> clap::builder::PossibleValuesParser {
    clap::builder::PossibleValuesParser::new(KINDS)
}

fn sorts(values: &'static [(&'static str, &'static str)]) -> clap::builder::PossibleValuesParser {
    clap::builder::PossibleValuesParser::new(
        values
            .iter()
            .map(|(name, help)| clap::builder::PossibleValue::new(name).help(help)),
    )
}

#[derive(Debug, clap::Args)]
pub struct RecordsListArgs {
    /// Record kind.
    #[arg(long, value_parser = kinds())]
    pub kind: Option<String>,
    /// Case-insensitive text in the account label "Institution / Name".
    #[arg(long, value_name = "TEXT")]
    pub account: Option<String>,
    /// Account id (see mc accounts list).
    #[arg(long, value_name = "ID")]
    pub account_id: Option<i64>,
    /// Case-insensitive text in the counterparty or description.
    #[arg(long, visible_alias = "q", value_name = "TEXT")]
    pub text: Option<String>,
    /// Who produced the record (a bot name), exact.
    #[arg(long)]
    pub source: Option<String>,
    /// Earliest date, YYYY-MM-DD (inclusive).
    #[arg(long, value_parser = date, value_name = "YYYY-MM-DD")]
    pub from: Option<String>,
    /// Latest date, YYYY-MM-DD (inclusive).
    #[arg(long, value_parser = date, value_name = "YYYY-MM-DD")]
    pub to: Option<String>,
    /// Smallest amount, a decimal like -50 or 12.50.
    #[arg(long, value_parser = decimal, value_name = "DECIMAL", allow_hyphen_values = true)]
    pub min_amount: Option<String>,
    /// Largest amount, a decimal.
    #[arg(long, value_parser = decimal, value_name = "DECIMAL", allow_hyphen_values = true)]
    pub max_amount: Option<String>,
    /// Only records linked to this document id.
    #[arg(long, value_name = "ID")]
    pub document: Option<i64>,
    /// Order of the rows.
    #[arg(long, value_parser = sorts(&RECORD_SORTS))]
    pub sort: Option<String>,
    #[command(flatten)]
    pub page: Paging,
}

impl RecordsListArgs {
    pub fn query(&self) -> Vec<(&'static str, String)> {
        let mut query = Vec::new();
        push(&mut query, "kind", self.kind.as_ref());
        push(&mut query, "account", self.account.as_ref());
        push(&mut query, "account_id", self.account_id);
        push(&mut query, "q", self.text.as_ref());
        push(&mut query, "source", self.source.as_ref());
        push(&mut query, "from", self.from.as_ref());
        push(&mut query, "to", self.to.as_ref());
        push(&mut query, "min_amount", self.min_amount.as_ref());
        push(&mut query, "max_amount", self.max_amount.as_ref());
        push(&mut query, "document_id", self.document);
        push(&mut query, "sort", self.sort.as_ref());
        query.extend(self.page.query());
        query
    }
}

/// `--sort` values of `mc documents list`.
pub const DOCUMENT_SORTS: [(&str, &str); 4] = [
    (
        "doc_date_desc",
        "newest document date first, undated last (default)",
    ),
    ("doc_date_asc", "oldest document date first, undated last"),
    ("created_desc", "most recently uploaded first"),
    ("created_asc", "first uploaded first"),
];

#[derive(Debug, clap::Args)]
pub struct DocumentsListArgs {
    /// Document type, exact (e.g. bill, statement, receipt).
    #[arg(long, value_name = "TYPE")]
    pub doc_type: Option<String>,
    /// Text the correspondent contains, case-insensitive (e.g. utility
    /// matches "Example Utility").
    #[arg(long, value_name = "TEXT")]
    pub correspondent: Option<String>,
    /// Tags the document must all have: comma-separated and/or repeated,
    /// e.g. --tags power,house.
    #[arg(long, value_name = "TAG[,TAG...]")]
    pub tags: Vec<String>,
    /// Who supplied it: a bot name, inbox or ui, exact.
    #[arg(long)]
    pub source: Option<String>,
    /// Earliest document date, YYYY-MM-DD (inclusive; undated documents never match).
    #[arg(long, value_parser = date, value_name = "YYYY-MM-DD")]
    pub from: Option<String>,
    /// Latest document date, YYYY-MM-DD (inclusive).
    #[arg(long, value_parser = date, value_name = "YYYY-MM-DD")]
    pub to: Option<String>,
    /// Order of the rows.
    #[arg(long, value_parser = sorts(&DOCUMENT_SORTS))]
    pub sort: Option<String>,
    #[command(flatten)]
    pub page: Paging,
}

impl DocumentsListArgs {
    pub fn query(&self) -> Vec<(&'static str, String)> {
        let mut query = Vec::new();
        push(&mut query, "doc_type", self.doc_type.as_ref());
        push(&mut query, "correspondent", self.correspondent.as_ref());
        push(&mut query, "tags", join_tags(&self.tags));
        push(&mut query, "source", self.source.as_ref());
        push(&mut query, "from", self.from.as_ref());
        push(&mut query, "to", self.to.as_ref());
        push(&mut query, "sort", self.sort.as_ref());
        query.extend(self.page.query());
        query
    }
}

/// Repeated and comma-separated tags as one comma-separated list.
pub fn join_tags(tags: &[String]) -> Option<String> {
    let tags: Vec<&str> = tags
        .iter()
        .flat_map(|t| t.split(','))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect();
    (!tags.is_empty()).then(|| tags.join(","))
}

#[derive(Debug, clap::Args)]
pub struct SpendingArgs {
    /// First day, YYYY-MM-DD (default: the first day of --to's month).
    #[arg(long, value_parser = date, value_name = "YYYY-MM-DD")]
    pub from: Option<String>,
    /// Last day, YYYY-MM-DD, inclusive (default: today).
    #[arg(long, value_parser = date, value_name = "YYYY-MM-DD")]
    pub to: Option<String>,
    /// Counterparty rows, 1 to 500 (default 50); totals cover all of them.
    #[arg(long, value_parser = clap::value_parser!(i64).range(1..=MAX_LIMIT))]
    pub limit: Option<i64>,
}

impl SpendingArgs {
    pub fn query(&self) -> Vec<(&'static str, String)> {
        let mut query = Vec::new();
        push(&mut query, "from", self.from.as_ref());
        push(&mut query, "to", self.to.as_ref());
        push(&mut query, "limit", self.limit);
        query
    }
}

#[derive(Debug, clap::Args)]
pub struct MonthlyArgs {
    /// Record kind to sum (default: transaction).
    #[arg(long, value_parser = kinds())]
    pub kind: Option<String>,
    /// First day, YYYY-MM-DD (default: twelve months up to --to).
    #[arg(long, value_parser = date, value_name = "YYYY-MM-DD")]
    pub from: Option<String>,
    /// Last day, YYYY-MM-DD, inclusive (default: today).
    #[arg(long, value_parser = date, value_name = "YYYY-MM-DD")]
    pub to: Option<String>,
}

impl MonthlyArgs {
    pub fn query(&self) -> Vec<(&'static str, String)> {
        let mut query = Vec::new();
        push(&mut query, "kind", self.kind.as_ref());
        push(&mut query, "from", self.from.as_ref());
        push(&mut query, "to", self.to.as_ref());
        query
    }
}

#[derive(Debug, clap::Args)]
pub struct BalancesArgs {
    /// Date, YYYY-MM-DD (default: today, on the server).
    #[arg(long, value_parser = date, value_name = "YYYY-MM-DD")]
    pub as_of: Option<String>,
}

impl BalancesArgs {
    pub fn query(&self) -> Vec<(&'static str, String)> {
        let mut query = Vec::new();
        push(&mut query, "as_of", self.as_of.as_ref());
        query
    }
}

/// A description: trimmed, not blank, at most
/// [`mc_rules::MAX_DESCRIPTION_CHARS`] characters.
pub fn description(value: &str) -> Result<String, String> {
    match mc_rules::check_description(value) {
        Ok(trimmed) => Ok(trimmed.to_owned()),
        Err(problem) => Err(description_problem(problem)),
    }
}

/// What is wrong with a description, in mc's words.
pub fn description_problem(problem: mc_rules::DescriptionProblem) -> String {
    match problem {
        mc_rules::DescriptionProblem::Blank => "the description must not be blank".to_owned(),
        mc_rules::DescriptionProblem::TooLong(chars) => format!(
            "the description is {chars} characters long; the maximum is {}",
            mc_rules::MAX_DESCRIPTION_CHARS
        ),
    }
}

#[derive(Debug, clap::Args)]
pub struct UploadArgs {
    /// The file to upload.
    pub file: std::path::PathBuf,
    /// Required. One or two plain sentences: what the document is, who it
    /// is from, the date or period it covers, anything notable. At most
    /// 2000 characters.
    // Checked by `upload::Prepared` (not clap), in the server's order.
    #[arg(long, value_name = "TEXT")]
    pub description: Option<String>,
    /// Title.
    #[arg(long)]
    pub title: Option<String>,
    /// Document type, e.g. bill, statement, receipt, letter. A bill,
    /// invoice or receipt needs at least one --amount; a statement needs its
    /// closing balance, --amount AMT:CUR:balance.
    #[arg(long, value_name = "TYPE")]
    pub doc_type: Option<String>,
    /// The document's own date, YYYY-MM-DD.
    #[arg(long, value_parser = date, value_name = "YYYY-MM-DD")]
    pub doc_date: Option<String>,
    /// Who the document is from or about, e.g. "Example Utility".
    #[arg(long, value_name = "NAME")]
    pub correspondent: Option<String>,
    /// Tags: comma-separated and/or repeated, e.g. --tags power,house or
    /// --tags power --tags house.
    #[arg(long, value_name = "TAG[,TAG...]")]
    pub tags: Vec<String>,
    /// An amount on the document, AMT[:CUR[:LABEL]]; repeat the flag for
    /// each amount. AMT is a decimal (negative for money out, at most 4
    /// decimal places), CUR a 3-letter code (default: --currency), LABEL a
    /// word like total, due, tax or balance (a statement's closing balance
    /// must be labelled balance). Examples: --amount 61.20:CAD:due,
    /// --amount 2726.46:CAD:balance, --amount 42.50 --currency CAD.
    #[arg(long, value_name = "AMT[:CUR[:LABEL]]", allow_hyphen_values = true)]
    pub amount: Vec<String>,
    /// Currency for --amount values that give none, e.g. CAD.
    #[arg(long, value_name = "CUR")]
    pub currency: Option<String>,
    /// Check everything locally and print the request instead of sending it.
    #[arg(long)]
    pub dry_run: bool,
}
