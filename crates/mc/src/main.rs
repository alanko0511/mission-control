//! `mc`: command-line client for a mission-control server's `/api/v1`.

mod cli;
mod client;
mod config;
mod download;
mod error;
mod exit;
mod help;
mod records;
mod tls;
mod upload;

use std::io::Write;
use std::process::ExitCode;

use clap::Parser;
use serde_json::Value;

use cli::{AccountsCommand, Cli, Command, DocumentsCommand, RecordsCommand, ReportCommand};
use client::{Client, Method};
use config::{Config, Flags};
use error::{Error, Result};

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mc: {e}");
            ExitCode::from(e.exit.code() as u8)
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let flags = Flags {
        endpoint: cli.endpoint,
        token_file: cli.token_file,
    };
    let client = || Config::load(&flags).map(Client::new);
    let print_json = |value: &Value| print_json(value, cli.compact);
    match cli.command {
        Command::Whoami => print_json(&client()?.get_json("/whoami", &[])?),
        Command::Search(args) => print_json(&client()?.get_json("/search", &args.query())?),
        Command::Get { id } => {
            let client = client()?;
            print_json(&client.get_json(&format!("/documents/{id}"), &[])?)
        }
        Command::Download { id, out, force } => {
            let target = download::Target::new(out.as_deref());
            let (headers, body) = client()?.get_file(&format!("/documents/{id}/file"))?;
            let header = |name: &str| {
                headers
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned)
            };
            let meta = download::Meta {
                id,
                filename: download::filename(header("content-disposition").as_deref(), id),
                mime: header("content-type"),
                sha256: header("x-content-sha256"),
            };
            match download::save(&meta, body, &target, force)? {
                Some(result) => print_json(&result),
                None => Ok(()),
            }
        }
        Command::Upload(args) => {
            let prepared = upload::Prepared::new(&args)?;
            if args.dry_run {
                return print_json(&prepared.describe());
            }
            let client = client()?;
            let (boundary, body) = prepared.multipart();
            print_json(&client.post_multipart("/documents", &boundary, body)?)
        }
        Command::Describe { id, description } => print_json(&client()?.send_json(
            Method::Put,
            &format!("/documents/{id}/description"),
            &serde_json::json!({ "description": description }),
        )?),
        Command::Records {
            command: RecordsCommand::Add { file },
        } => {
            let batch = read_batch(file.as_deref())?;
            records::check(&batch)?;
            print_json(&client()?.send_json(Method::Post, "/records", &batch)?)
        }
        Command::Records {
            command: RecordsCommand::List(args),
        } => print_json(&client()?.get_json("/records", &args.query())?),
        Command::Documents {
            command: DocumentsCommand::List(args),
        } => print_json(&client()?.get_json("/documents", &args.query())?),
        Command::Report { command } => {
            let (path, query) = match &command {
                ReportCommand::Spending(args) => ("/reports/spending", args.query()),
                ReportCommand::Monthly(args) => ("/reports/monthly", args.query()),
                ReportCommand::Balances(args) => ("/reports/balances", args.query()),
            };
            print_json(&client()?.get_json(path, &query)?)
        }
        Command::Accounts {
            command: AccountsCommand::List(paging),
        } => {
            let client = client()?;
            print_json(&client.get_json("/accounts", &paging.query())?)
        }
    }
}

/// The `{"records": [...]}` body from `file` (stdin for none or "-"); a
/// bare array is wrapped.
fn read_batch(file: Option<&std::path::Path>) -> Result<Value> {
    let (name, text) = match file {
        Some(path) if path.as_os_str() != "-" => (
            path.display().to_string(),
            std::fs::read_to_string(path)
                .map_err(|e| Error::usage(format!("cannot read {}: {e}", path.display())))?,
        ),
        _ => {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
                .map_err(|e| Error::usage(format!("cannot read stdin: {e}")))?;
            ("stdin".to_owned(), text)
        }
    };
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| Error::usage(format!("{name} is not valid JSON: {e}")))?;
    match value {
        Value::Array(_) => Ok(serde_json::json!({ "records": value })),
        Value::Object(_) => Ok(value),
        _ => Err(Error::usage(format!(
            "{name} must hold {{\"records\": [...]}} or an array of records"
        ))),
    }
}

/// JSON and a newline on stdout: pretty-printed, or on one line if `compact`.
fn print_json(value: &Value, compact: bool) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    if compact {
        serde_json::to_writer(&mut stdout, value)
    } else {
        serde_json::to_writer_pretty(&mut stdout, value)
    }
    .map_err(|e| Error::other(format!("cannot write output: {e}")))?;
    writeln!(stdout).map_err(|e| Error::other(format!("cannot write output: {e}")))
}
