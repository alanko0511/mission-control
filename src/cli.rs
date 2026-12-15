//! Command-line interface.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use clap::{Parser, Subcommand};
use sqlx::PgPool;

use crate::config::{self, Config};
use crate::extract::LocalExtractor;
use crate::extract::ocr::OarOcr;
use crate::inbox::Inbox;
use crate::ingest::Ingestor;
use crate::originals::OriginalsStore;
use crate::search::{self, Meili, SearchIndex};
use crate::tokens::{self, Scope};
use crate::{admin, db, healthcheck, http};

/// How long `healthcheck` waits for `/healthz`.
const HEALTHCHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Exit statuses: 0 success, 1 failure, 2 usage error (clap), 3 refused
/// (records link to the document; use `--force`), 4 done in Postgres but
/// the search index or file cleanup failed.
pub const EXIT_FAILURE: u8 = 1;
pub const EXIT_REFUSED: u8 = 3;
pub const EXIT_INCOMPLETE: u8 = 4;

#[derive(Debug, Parser)]
#[command(name = "mission-control", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    // The commands that need the configuration and Postgres, listed first
    // in `--help`.
    #[command(flatten)]
    Database(DatabaseCommand),
    /// Exit 0 if the server on `BIND_ADDR` answers `GET /healthz` with 200
    /// (the container health check). Needs no other configuration.
    Healthcheck,
}

#[derive(Debug, Subcommand)]
pub enum DatabaseCommand {
    /// Run the HTTP server (web UI, REST API, health checks). Applies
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
    /// Delete a document: its row, search entry and stored original
    /// (host-only admin command). Refuses (exit 3) while records link to
    /// it, unless `--force`.
    DeleteDocument {
        /// Document id.
        #[arg(long)]
        id: i64,
        /// Also delete when records link to it; they are kept, unlinked.
        #[arg(long)]
        force: bool,
    },
    /// Detect the type of a stored document again and re-extract its text
    /// from the original (host-only admin command). Metadata is kept.
    Reextract {
        /// Document id.
        #[arg(long)]
        id: i64,
    },
}

pub async fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.command {
        Command::Healthcheck => {
            let bind_addr = config::bind_addr_from_env()?;
            healthcheck::probe(healthcheck::target(bind_addr), HEALTHCHECK_TIMEOUT).await
        }
        Command::Database(command) => run_with_database(command).await,
    }
}

async fn run_with_database(command: DatabaseCommand) -> anyhow::Result<()> {
    let config = Config::from_env().context("invalid configuration")?;
    tracing::debug!(?config, "configuration loaded");
    let pool = db::connect(&config.database_url)
        .await
        .context("cannot connect to Postgres")?;

    match command {
        DatabaseCommand::Migrate => {
            db::migrate(&pool).await.context("migration failed")?;
            tracing::info!("migrations applied");
        }
        DatabaseCommand::Serve => {
            db::migrate(&pool).await.context("migration failed")?;
            let search = meili(&config)?;
            // Not fatal: Meilisearch may start later; `reindex` applies settings too.
            if let Err(e) = search.configure().await {
                tracing::warn!("cannot configure the search indexes yet: {e}");
            }
            let state = app_state(&config, pool, search).await?;
            if let Some(dir) = &config.inbox_dir {
                let inbox = Inbox::new(dir, state.ingestor.clone(), config.max_upload_bytes);
                tokio::spawn(inbox.run(config.inbox_poll));
            }
            let listener = tokio::net::TcpListener::bind(config.bind_addr)
                .await
                .with_context(|| format!("cannot listen on {}", config.bind_addr))?;
            tracing::info!(addr = %config.bind_addr, "listening");
            http::serve(listener, state).await?;
        }
        DatabaseCommand::Reindex => {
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
        DatabaseCommand::CreateToken { name, scopes } => {
            let token = tokens::create(&pool, &name, &scopes).await?;
            println!("{token}");
            eprintln!("Token for {name:?} created. Store it now: it cannot be shown again.");
        }
        DatabaseCommand::DeleteDocument { id, force } => {
            let search = meili(&config)?;
            let store = OriginalsStore::new(&config.originals_dir);
            let deleted = admin::delete_document(&pool, &store, search.as_ref(), id, force).await?;
            println!("Deleted document {id}.");
            if deleted.unlinked_records > 0 {
                println!(
                    "Unlinked {} record(s) (kept, now without a document).",
                    deleted.unlinked_records
                );
            }
            if deleted.original == admin::OriginalFile::AlreadyMissing {
                println!("Its original file was already missing.");
            }
            incomplete(deleted.problems)?;
        }
        DatabaseCommand::Reextract { id } => {
            let extractor = LocalExtractor::new(OarOcr::new(config.ocr.clone()));
            let ingestor = Ingestor::new(
                pool,
                OriginalsStore::new(&config.originals_dir),
                Arc::new(extractor),
                meili(&config)?,
            );
            let done = ingestor.reextract(id).await?;
            println!(
                "Re-extracted document {id}: {}, {}, {}.",
                done.mime, done.extraction_method, done.extraction_status
            );
            if let Some(error) = &done.extraction_error {
                println!("Extraction error: {error}");
            }
            incomplete(
                done.index_problem
                    .map(|e| format!("{e} (run `reindex` to rebuild the index)"))
                    .into_iter()
                    .collect(),
            )?;
        }
        DatabaseCommand::RevokeToken { name } => {
            if !tokens::revoke(&pool, &name).await? {
                anyhow::bail!("{name:?} has no active token");
            }
            eprintln!("Token for {name:?} revoked.");
        }
    }
    Ok(())
}

/// Fail with [`Incomplete`] if a follow-up step went wrong.
fn incomplete(problems: Vec<String>) -> anyhow::Result<()> {
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Incomplete(problems).into())
    }
}

/// The main change is committed in Postgres, but some follow-up steps
/// (search index, file removal) failed.
#[derive(Debug, thiserror::Error)]
#[error("done in Postgres, but incomplete:\n  - {}", .0.join("\n  - "))]
pub struct Incomplete(pub Vec<String>);

/// Exit status for an error from [`run`] (clap exits with 2 on usage errors
/// before `run` starts).
pub fn exit_code(error: &anyhow::Error) -> u8 {
    if matches!(
        error.downcast_ref(),
        Some(admin::DeleteError::LinkedRecords { .. })
    ) {
        EXIT_REFUSED
    } else if error.is::<Incomplete>() {
        EXIT_INCOMPLETE
    } else {
        EXIT_FAILURE
    }
}

fn meili(config: &Config) -> anyhow::Result<Arc<dyn SearchIndex>> {
    let meili = Meili::new(&config.meili_url, config.meili_master_key.as_deref())
        .context("invalid Meilisearch client configuration")?;
    Ok(Arc::new(meili))
}

/// The application `serve` runs: the originals store (its directory is
/// created if missing), the local extractor and the settings from `config`.
pub async fn app_state(
    config: &Config,
    pool: PgPool,
    search: Arc<dyn SearchIndex>,
) -> anyhow::Result<http::AppState> {
    let dir = &config.originals_dir;
    if !tokio::fs::try_exists(dir).await.unwrap_or(false) {
        tracing::warn!(dir = %dir.display(), "ORIGINALS_DIR does not exist; creating it");
    }
    tokio::fs::create_dir_all(dir)
        .await
        .with_context(|| format!("cannot create ORIGINALS_DIR {}", dir.display()))?;
    let extractor = LocalExtractor::new(OarOcr::new(config.ocr.clone()));
    let ingestor = Arc::new(Ingestor::new(
        pool.clone(),
        OriginalsStore::new(dir),
        Arc::new(extractor),
        search.clone(),
    ));
    Ok(http::AppState {
        db: pool,
        search,
        ingestor,
        max_upload_bytes: config.max_upload_bytes,
        public_base_url: config.public_base_url.clone(),
        ui_basic_auth: config.ui_basic_auth.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Command, clap::Error> {
        Cli::try_parse_from(std::iter::once("mission-control").chain(args.iter().copied()))
            .map(|cli| cli.command)
    }

    #[test]
    fn create_token_defaults_to_read_scope() {
        match parse(&["create-token", "--name", "bot"]).unwrap() {
            Command::Database(DatabaseCommand::CreateToken { name, scopes }) => {
                assert_eq!(name, "bot");
                assert_eq!(scopes, [Scope::Read]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn create_token_accepts_repeated_scopes() {
        match parse(&[
            "create-token",
            "--name",
            "bot",
            "--scope",
            "read",
            "--scope",
            "write",
        ])
        .unwrap()
        {
            Command::Database(DatabaseCommand::CreateToken { scopes, .. }) => {
                assert_eq!(scopes, [Scope::Read, Scope::Write]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn invalid_invocations_are_rejected() {
        assert!(parse(&["create-token"]).is_err(), "name is required");
        assert!(parse(&["create-token", "--name", "b", "--scope", "admin"]).is_err());
        assert!(parse(&["revoke-token"]).is_err());
        assert!(parse(&["bogus"]).is_err());
        assert!(matches!(
            parse(&["revoke-token", "--name", "bot"]).unwrap(),
            Command::Database(DatabaseCommand::RevokeToken { name }) if name == "bot"
        ));
        assert!(matches!(
            parse(&["serve"]).unwrap(),
            Command::Database(DatabaseCommand::Serve)
        ));
        assert!(matches!(
            parse(&["healthcheck"]).unwrap(),
            Command::Healthcheck
        ));
        assert!(parse(&["delete-document"]).is_err(), "id is required");
        assert!(parse(&["reextract"]).is_err(), "id is required");
        assert!(matches!(
            parse(&["reextract", "--id", "7"]).unwrap(),
            Command::Database(DatabaseCommand::Reextract { id: 7 })
        ));
        assert!(parse(&["delete-document", "--id", "x"]).is_err());
        assert!(matches!(
            parse(&["delete-document", "--id", "7"]).unwrap(),
            Command::Database(DatabaseCommand::DeleteDocument {
                id: 7,
                force: false
            })
        ));
        assert!(matches!(
            parse(&["delete-document", "--id", "7", "--force"]).unwrap(),
            Command::Database(DatabaseCommand::DeleteDocument { id: 7, force: true })
        ));
    }
}
