use hyper::{
    HeaderMap,
    StatusCode,
};
use mysql::Pool;
use rand::Rng;
use std::sync::{
    Arc,
    Mutex,
};

use crate::error;
use challenge::ChallengeStore;

pub mod account;
pub mod challenge;
pub mod google;
pub mod request;
pub mod routes;
pub mod session;
pub mod signature;

/// Everything login needs. Separate from the game lock, so logins never stall the game loop.
pub struct AuthState
{
    pub pool: Pool,
    pub origins: Vec<String>,
    /// Whether cookies are restricted to HTTPS.
    pub secure: bool,
    pub challenges: Mutex<ChallengeStore>,
}

/// `N` cryptographically random bytes, as hex.
pub fn random_hex<const N: usize>() -> String
{
    let mut bytes = [0u8; N];
    rand::thread_rng().fill(&mut bytes[..]);
    hex::encode(bytes)
}

/// Runs a database call without blocking the async runtime.
pub async fn blocking<T, F>(auth: &Arc<AuthState>, call: F) -> Result<T, StatusCode>
where
    T: Send + 'static,
    F: FnOnce(&Pool) -> mysql::Result<T> + Send + 'static,
{
    let pool = auth.pool.clone();
    match tokio::task::spawn_blocking(move || call(&pool)).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => {
            error!("Database error during authentication: {}", e);
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
        Err(e) => {
            error!("Authentication task failed: {}", e);
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

/// The player ID of the request's session, or `None` for guests.
pub async fn current_uid(
    auth: &Arc<AuthState>,
    headers: &HeaderMap,
) -> Result<Option<String>, StatusCode>
{
    match session::token_from(headers) {
        Some(token) => {
            let session = blocking(auth, move |pool| session::find_session(pool, &token)).await?;
            Ok(session.map(|session| session.uid))
        }
        None => Ok(None),
    }
}

/// Reads an optional setting from the contents of `tokens.txt`. Empty values count as missing.
pub fn optional_setting(contents: &str, key: &str) -> Option<String>
{
    contents
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(name, _)| name.trim() == key)
        .map(|(_, value)| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests
{
    use super::*;

    #[test]
    fn optional_settings_can_be_missing_or_empty()
    {
        let contents = "A= 1\nGOOGLE_CLIENT_ID= abc.example \nEMPTY= \n";
        let id = optional_setting(contents, "GOOGLE_CLIENT_ID");
        assert_eq!(id.as_deref(), Some("abc.example"));
        assert_eq!(optional_setting(contents, "EMPTY"), None);
        assert_eq!(optional_setting(contents, "CLIENT_ID"), None);
    }
}
