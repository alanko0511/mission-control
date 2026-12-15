//! `mc`: command-line client for a mission-control server's `/api/v1`.

mod cli;
mod client;
mod config;
mod error;
mod exit;

use std::io::Write;
use std::process::ExitCode;

use clap::Parser;
use serde_json::Value;

use cli::{AccountsCommand, Cli, Command, DocumentsCommand, RecordsCommand, ReportCommand};
use client::Client;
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
    match cli.command {
        Command::Search(args) => print_json(&client()?.get_json("/search", &args.query())?),
        Command::Get { id } => {
            let client = client()?;
            print_json(&client.get_json(&format!("/documents/{id}"), &[])?)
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

/// Pretty JSON and a newline on stdout.
fn print_json(value: &Value) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, value)
        .map_err(|e| Error::other(format!("cannot write output: {e}")))?;
    writeln!(stdout).map_err(|e| Error::other(format!("cannot write output: {e}")))
}
