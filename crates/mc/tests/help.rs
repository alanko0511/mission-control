//! `--help` is the only documentation agents get: these tests pin the
//! sections each help text must have.

mod common;

use common::{Mc, Output};

async fn help(args: &[&str]) -> String {
    let home = tempfile::tempdir().unwrap();
    let mut args = args.to_vec();
    args.push("--help");
    let out: Output = Mc::new(home.path()).run(&args).await;
    out.assert_code(0);
    out.stdout()
}

fn assert_contains(text: &str, needles: &[&str]) {
    for needle in needles {
        assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
    }
}

#[tokio::test]
async fn top_level_help_explains_mc_config_workflow_output_and_exit_codes() {
    let text = help(&[]).await;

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
            "mc get",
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
}
