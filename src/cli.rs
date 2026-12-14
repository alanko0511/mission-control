//! Command-line interface.

use std::sync::Arc;

use anyhow::Context;
use clap::{Parser, Subcommand};
use sqlx::PgPool;

use crate::config::Config;
use crate::extract::LocalExtractor;
use crate::extract::ocr::OarOcr;
use crate::inbox::Inbox;
use crate::ingest::Ingestor;
use crate::originals::OriginalsStore;
use crate::search::{self, Meili, SearchIndex};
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
    /// Revoke the active token of a bot.
    RevokeToken {
        #[arg(long)]
        name: String,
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
            let search = meili(&config)?;
            // Not fatal: Meilisearch may start later; `reindex` applies settings too.
            if let Err(e) = search.configure().await {
                tracing::warn!("cannot configure the search indexes yet: {e}");
            }
            let ingestor = ingestor(&config, &pool, search.clone()).await?;
            if let Some(dir) = &config.inbox_dir {
                let inbox = Inbox::new(dir, ingestor.clone(), config.max_upload_bytes);
                tokio::spawn(inbox.run(config.inbox_poll));
            }
            let listener = tokio::net::TcpListener::bind(config.bind_addr)
                .await
                .with_context(|| format!("cannot listen on {}", config.bind_addr))?;
            tracing::info!(addr = %config.bind_addr, "listening");
            let state = http::AppState {
                db: pool,
                search,
                ingestor,
                max_upload_bytes: config.max_upload_bytes,
            };
            http::serve(listener, state).await?;
        }
        Command::Reindex => {
            let search = meili(&config)?;
            let stats = search::reindex(&pool, search.as_ref())
                .await
                .context("reindex failed")?;
            tracing::info!(
                documents = stats.documents,
                records = stats.records,
                "search index rebuilt"
            );
        }
        Command::CreateToken { name, scopes } => {
            let token = tokens::create(&pool, &name, &scopes).await?;
            println!("{token}");
            eprintln!("Token for {name:?} created. Store it now: it cannot be shown again.");
        }
        Command::RevokeToken { name } => {
            if !tokens::revoke(&pool, &name).await? {
                anyhow::bail!("{name:?} has no active token");
            }
            eprintln!("Token for {name:?} revoked.");
        }
    }
    Ok(())
}

fn meili(config: &Config) -> anyhow::Result<Arc<dyn SearchIndex>> {
    let meili = Meili::new(&config.meili_url, config.meili_master_key.as_deref())
        .context("invalid Meilisearch client configuration")?;
    Ok(Arc::new(meili))
}

async fn ingestor(
    config: &Config,
    pool: &PgPool,
    search: Arc<dyn SearchIndex>,
) -> anyhow::Result<Arc<Ingestor>> {
    let dir = &config.originals_dir;
    if !tokio::fs::try_exists(dir).await.unwrap_or(false) {
        tracing::warn!(dir = %dir.display(), "ORIGINALS_DIR does not exist; creating it");
    }
    tokio::fs::create_dir_all(dir)
        .await
        .with_context(|| format!("cannot create ORIGINALS_DIR {}", dir.display()))?;
    let extractor = LocalExtractor::new(OarOcr::new(config.ocr.clone()));
    Ok(Arc::new(Ingestor::new(
        pool.clone(),
        OriginalsStore::new(dir),
        Arc::new(extractor),
        search,
    )))
}
