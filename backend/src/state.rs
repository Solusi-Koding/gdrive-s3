use std::sync::Arc;

use crate::{config::Config, drive::OAuthCreds, limit::Limiter, storage::Storage};

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub storage: Arc<Storage>,
    pub limiter: Arc<Limiter>,
}

impl AppState {
    pub async fn setting(&self, key: &str) -> Option<String> {
        sqlx::query_as::<_, (String,)>("SELECT value FROM settings WHERE key = ?")
            .bind(key)
            .fetch_optional(&self.storage.db)
            .await
            .ok()
            .flatten()
            .map(|(v,)| v)
            .filter(|v| !v.is_empty())
    }

    /// Env vars win over values saved from the console.
    pub async fn oauth_creds(&self) -> Option<OAuthCreds> {
        let client_id = match &self.cfg.google_client_id {
            Some(v) => v.clone(),
            None => self.setting("google_client_id").await?,
        };
        let client_secret = match &self.cfg.google_client_secret {
            Some(v) => v.clone(),
            None => self.setting("google_client_secret").await?,
        };
        Some(OAuthCreds {
            client_id,
            client_secret,
        })
    }
}
