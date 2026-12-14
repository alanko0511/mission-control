//! Thin wrapper around the Meilisearch client.

use meilisearch_sdk::client::Client;

#[derive(Clone)]
pub struct Search {
    client: Client,
}

impl Search {
    pub fn new(url: &str, api_key: Option<&str>) -> Result<Self, meilisearch_sdk::errors::Error> {
        Ok(Self {
            client: Client::new(url, api_key)?,
        })
    }

    /// True when Meilisearch answers its health endpoint with "available".
    pub async fn is_healthy(&self) -> bool {
        self.client.is_healthy().await
    }
}
