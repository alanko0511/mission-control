//! Command-line interface.

use anyhow::Context;
use clap::{Parser, Subcommand};

use crate::config::Config;
use crate::search::Search;
use crate::tokens::{self, Scope};
use crate::{db, http};

#[derive(Debug, Parser)]
#[command(name = "mission-control", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the HTTP server (web UI, MCP endpoint, health checks). Applies
    /// pending migrations first.
    Serve,
    /// Apply pending database migrations and exit.
    Migrate,
    /// Rebuild the search index from Postgres.
    Reindex,
    /// Create a bearer token for a bot. The token is printed once; only its
    /// hash is stored.
    CreateToken {
        /// Bot name the token belongs to (one active token per name).
        #[arg(long)]
        name: String,
        /// Scopes to grant; repeat for several.
        #[arg(long = "scope", value_enum, default_values_t = [Scope::Read])]
        scopes: Vec<Scope>,
    },
}

pub async fn run(cli: Cli) -> anyhow::Result<()> {
    let config = Config::from_env().context("invalid configuration")?;
    tracing::debug!(?config, "configuration loaded");
    let pool = db::connect(&config.database_url)
        .await
        .context("cannot connect to Postgres")?;

    match cli.command {
        Command::Migrate => {
            db::migrate(&pool).await.context("migration failed")?;
            tracing::info!("migrations applied");
        }
        Command::Serve => {
            db::migrate(&pool).await.context("migration failed")?;
            let search = Search::new(&config.meili_url, config.meili_master_key.as_deref())
                .context("invalid Meilisearch client configuration")?;
            let listener = tokio::net::TcpListener::bind(config.bind_addr)
                .await
                .with_context(|| format!("cannot listen on {}", config.bind_addr))?;
            tracing::info!(addr = %config.bind_addr, "listening");
            http::serve(listener, http::AppState { db: pool, search }).await?;
        }
        Command::Reindex => {
            anyhow::bail!("reindex is not implemented yet: it arrives with search indexing");
        }
        Command::CreateToken { name, scopes } => {
            let token = tokens::create(&pool, &name, &scopes).await?;
            println!("{token}");
            eprintln!("Token for {name:?} created. Store it now: it cannot be shown again.");
        }
    }
    Ok(())
}
