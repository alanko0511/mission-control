use clap::Parser;
use mission_control::cli::{self, Cli};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    mission_control::telemetry::init();
    cli::run(cli).await
}
