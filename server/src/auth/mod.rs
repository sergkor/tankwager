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

pub mod challenge;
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
        Some(token) => blocking(auth, move |pool| session::find_session(pool, &token)).await,
        None => Ok(None),
    }
}
