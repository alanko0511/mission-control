//! `--help` is the only documentation agents get: these tests pin the
//! sections each help text must have.

use test_support::mc::{Mc, Output};

async fn help(args: &[&str]) -> anyhow::Result<String> {
    let home = tempfile::tempdir()?;
    let mut args = args.to_vec();
    args.push("--help");
    let out: Output = Mc::new(home.path()).run(&args).await?;
    out.assert_code(0);
    Ok(out.stdout())
}

fn assert_contains(text: &str, needles: &[&str]) {
    for needle in needles {
        assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
    }
}

#[tokio::test]
async fn help_shows_the_version_and_the_version_flag() -> anyhow::Result<()> {
    let version = format!("mc {}", env!("CARGO_PKG_VERSION"));
    for flag in ["--help", "-h"] {
        let home = tempfile::tempdir().unwrap();
        let out = Mc::new(home.path()).run([flag]).await?;
        out.assert_code(0);
        let text = out.stdout();
        assert!(text.starts_with(&version), "{flag}:\n{text}");
        assert_contains(&text, &["-V, --version", "--compact"]);
    }

    let home = tempfile::tempdir().unwrap();
    let out = Mc::new(home.path()).run(["--version"]).await?;
    out.assert_code(0);
    assert_eq!(out.stdout().trim(), version);
    Ok(())
}

#[tokio::test]
async fn top_level_help_explains_mc_config_workflow_output_and_exit_codes() -> anyhow::Result<()> {
    let text = help(&[]).await?;

    assert_contains(
        &text,
        &[
            // Overview
            "mission-control",
            "self-hosted",
            "documents",
            "records",
            // Configuration and precedence
            "MC_ENDPOINT",
            "MC_TOKEN",
            "MC_TOKEN_FILE",
            "MC_CONFIG",
            "$XDG_CONFIG_HOME/mc/config.toml",
            "~/.config/mc/config.toml",
            "endpoint = \"https://mc.example.com\"",
            "token_file = ",
            "MC_TOKEN wins over MC_TOKEN_FILE",
            "--endpoint",
            "--token-file",
            // Workflow
            "mc search",
            "duplicate",
            "--description",
            "--amount AMT[:CUR[:LABEL]]",
            "--amount AMT:CUR:balance",
            "mc get",
            "mc whoami",
            "mc records list",
            "mc accounts list",
            "mc report spending",
            "mc report monthly",
            "mc report balances",
            // Output
            "JSON on stdout",
            "stderr",
            // Exit codes
            "Exit codes:",
        ],
    );
    for code in 0..=9 {
        assert!(
            text.lines()
                .any(|line| line.trim_start().starts_with(&format!("{code}  "))),
            "exit code {code} is not in the table:\n{text}"
        );
    }
    Ok(())
}

/// Sections every command's help has: a usage line, a copy-paste example,
/// the JSON output shape and its exit codes.
async fn command_help(path: &[&str], extra: &[&str]) -> anyhow::Result<()> {
    let text = help(path).await?;
    let example = format!("  mc {}", path.join(" "));
    assert_contains(&text, &["Examples:", &example, "Output:", "Exit codes:"]);
    assert_contains(&text, extra);
    Ok(())
}

#[tokio::test]
async fn search_help() -> anyhow::Result<()> {
    command_help(
        &["search"],
        &[
            "--target",
            "all",
            "documents",
            "records",
            "YYYY-MM-DD",
            "--min-amount",
            "1 to 500 (default 20)",
            "\"documents\"",
            "\"records\"",
            "\"data\"",
            "Amounts are exact decimal strings",
            "5 auth error",
        ],
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn get_help() -> anyhow::Result<()> {
    command_help(
        &["get"],
        &[
            "\"description\"",
            "\"markdown\"",
            "\"records\"",
            "\"url\"",
            "as mc records list prints them",
            "6 not found",
        ],
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn download_help() -> anyhow::Result<()> {
    command_help(
        &["download"],
        &[
            "X-Content-SHA256",
            "--out -",
            "--force",
            "\"sha256\"",
            "\"path\"",
            "\"size_bytes\"",
            "9 SHA-256 mismatch",
            "6 not found",
        ],
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn upload_help() -> anyhow::Result<()> {
    command_help(
        &["upload"],
        &[
            "AMT[:CUR[:LABEL]]",
            "--amount 61.20:CAD:due",
            "--currency",
            "repeat",
            "--tags",
            "YYYY-MM-DD",
            "--dry-run",
            "mc search",
            "\"duplicate\"",
            "\"document\"",
            "what the document is",
            // The server's rules, checked locally first.
            "bill, invoice and receipt need at least one --amount",
            "a statement needs its closing balance",
            "--amount AMT:CUR:balance",
            "LABEL balance marks a statement's closing balance",
            "description_required",
            "amounts_required",
            "invalid_amount",
            "invalid_currency",
            "at most 4 decimal places",
            "exit 2 before anything is sent",
            "mc reports every broken rule",
            "server's order and words",
            "mc: description_required: description must not be blank; amount",
            "  hint: --description must not be blank",
            "hint lines in mc's own terms",
            "exit 7",
            "2 usage error",
            "7 invalid request",
        ],
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn whoami_help() -> anyhow::Result<()> {
    command_help(
        &["whoami"],
        &[
            "\"name\"",
            "\"scope\"",
            "\"scopes\"",
            "read/write",
            "never the token",
            "5 auth error",
        ],
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn describe_help() -> anyhow::Result<()> {
    command_help(&["describe"], &["\"description\"", "2000", "6 not found"]).await?;
    Ok(())
}

#[tokio::test]
async fn records_add_help() -> anyhow::Result<()> {
    command_help(
        &["records", "add"],
        &[
            "\"records\"",
            "\"kind\"",
            "\"external_id\"",
            "\"occurred_on\"",
            "\"amount\"",
            "\"currency\"",
            "\"account\"",
            "\"document_id\"",
            "inserted",
            "updated",
            "unchanged",
            "1000",
            "stdin",
            "transaction, balance, bill, order and tax_room need an amount and a currency",
            "usage does not",
            "amounts_required",
            "invalid_amount",
            "invalid_currency",
            "exit 2 before anything is sent",
            "2 usage error",
            "7 invalid request",
        ],
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn list_and_report_help_lists_accepted_values_limits_and_shapes() -> anyhow::Result<()> {
    use mission_control::records::KINDS;

    let mut records_list = vec![
        "date_desc",
        "date_asc",
        "amount_desc",
        "amount_asc",
        "default 50",
        "max 500",
        "--offset",
        "YYYY-MM-DD",
        "\"records\"",
        "\"count\"",
        "\"limit\"",
        "\"offset\"",
    ];
    records_list.extend(KINDS);
    command_help(&["records", "list"], &records_list).await?;

    command_help(
        &["accounts", "list"],
        &[
            "default 50",
            "max 500",
            "\"accounts\"",
            "\"label\"",
            "\"records\"",
        ],
    )
    .await?;
    command_help(
        &["documents", "list"],
        &[
            "doc_date_desc",
            "doc_date_asc",
            "created_desc",
            "created_asc",
            "default 50",
            "max 500",
            "--tags",
            "YYYY-MM-DD",
            "\"documents\"",
            "\"count\"",
            "--correspondent matches any correspondent containing the text",
            "case-insensitive",
        ],
    )
    .await?;
    command_help(
        &["report", "spending"],
        &[
            "YYYY-MM-DD",
            "default",
            "\"counterparties\"",
            "\"totals\"",
            "no counterparty are grouped by their description",
        ],
    )
    .await?;
    let mut monthly = vec!["YYYY-MM-DD", "\"months\"", "\"month\"", "transaction"];
    monthly.extend(KINDS);
    command_help(&["report", "monthly"], &monthly).await?;
    command_help(
        &["report", "balances"],
        &[
            "--as-of",
            "YYYY-MM-DD",
            "today",
            "\"balances\"",
            "\"as_of\"",
        ],
    )
    .await?;
    Ok(())
}
