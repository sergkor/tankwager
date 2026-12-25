use hyper::{
    header::COOKIE,
    HeaderMap,
};
use mysql::{
    params,
    prelude::Queryable,
    Pool,
};
use sha2::{
    Digest,
    Sha256,
};

use super::random_hex;

pub const COOKIE_NAME: &str = "session";
/// Seven days, in seconds.
pub const SESSION_LIFETIME: i64 = 604_800;

/// A logged-in player.
#[derive(Debug, Clone, PartialEq)]
pub struct Session
{
    pub uid: String,
    /// Whether the player has linked a wallet.
    pub has_wallet: bool,
}

/// Only hashes are stored, so a leaked database cannot be used to log in.
fn hash(token: &str) -> String
{
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub fn ensure_table(pool: &Pool) -> mysql::Result<()>
{
    pool.get_conn()?.query_drop(
        "CREATE TABLE IF NOT EXISTS SESSIONS (
            token_hash CHAR(64) PRIMARY KEY,
            uid CHAR(32) NOT NULL,
            expires_at DATETIME NOT NULL
        )",
    )
}

/// Creates a session lasting `lifetime` seconds and returns its token.
pub fn create_session(pool: &Pool, uid: &str, lifetime: i64) -> mysql::Result<String>
{
    let token = random_hex::<32>();
    pool.get_conn()?.exec_drop(
        "INSERT INTO SESSIONS (token_hash, uid, expires_at)
         VALUES (:hash, :uid, UTC_TIMESTAMP() + INTERVAL :lifetime SECOND)",
        params! { "hash" => hash(&token), "uid" => uid, "lifetime" => lifetime },
    )?;
    Ok(token)
}

/// Finds a session that has not expired and whose account still exists.
pub fn find_session(pool: &Pool, token: &str) -> mysql::Result<Option<Session>>
{
    let row: Option<(String, bool)> = pool.get_conn()?.exec_first(
        "SELECT a.uid, a.wallet IS NOT NULL FROM SESSIONS s JOIN ACCOUNTS a ON a.uid = s.uid
         WHERE s.token_hash = :hash AND s.expires_at > UTC_TIMESTAMP()",
        params! { "hash" => hash(token) },
    )?;
    Ok(row.map(|(uid, has_wallet)| Session { uid, has_wallet }))
}

pub fn revoke_session(pool: &Pool, token: &str) -> mysql::Result<()>
{
    pool.get_conn()?.exec_drop(
        "DELETE FROM SESSIONS WHERE token_hash = :hash",
        params! { "hash" => hash(token) },
    )
}

pub fn purge_expired(pool: &Pool) -> mysql::Result<()>
{
    pool.get_conn()?
        .query_drop("DELETE FROM SESSIONS WHERE expires_at <= UTC_TIMESTAMP()")
}

/// Builds a `Set-Cookie` value. An empty token with a zero lifetime clears the cookie.
pub fn build_cookie(name: &str, token: &str, lifetime: i64, secure: bool) -> String
{
    let secure = if secure { "; Secure" } else { "" };
    format!("{name}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={lifetime}{secure}")
}

/// Builds the `Set-Cookie` value of a session.
pub fn cookie(token: &str, lifetime: i64, secure: bool) -> String
{
    build_cookie(COOKIE_NAME, token, lifetime, secure)
}

/// Reads one cookie of a request. Empty values count as missing.
pub fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String>
{
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(key, value)| *key == name && !value.is_empty())
        .map(|(_, value)| value.to_string())
}

/// Reads the session token from a request's cookies.
pub fn token_from(headers: &HeaderMap) -> Option<String>
{
    cookie_value(headers, COOKIE_NAME)
}

#[cfg(test)]
mod tests
{
    use super::*;
    use crate::{
        auth::account::{
            self,
            Login,
        },
        connection::apis::tests::test_pool,
    };

    #[test]
    fn cookies_are_locked_down_and_round_trip()
    {
        assert_eq!(
            cookie("abc", 604_800, true),
            "session=abc; HttpOnly; SameSite=Strict; Path=/; Max-Age=604800; Secure"
        );
        assert!(!cookie("abc", 604_800, false).contains("Secure"));

        let mut headers = HeaderMap::new();
        headers.insert(COOKIE, "theme=dark; session=abc".parse().unwrap());
        assert_eq!(token_from(&headers), Some("abc".to_string()));
        headers.insert(COOKIE, "xsession=abc; session=".parse().unwrap());
        assert_eq!(token_from(&headers), None);
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn sessions_can_be_revoked_and_expire()
    {
        let pool = test_pool();
        let login = Login::Wallet(format!("0x{}", random_hex::<20>()));
        let uid = account::log_in(&pool, &login).unwrap();

        let token = create_session(&pool, &uid, SESSION_LIFETIME).unwrap();
        let session = find_session(&pool, &token).unwrap().unwrap();
        assert_eq!((session.uid, session.has_wallet), (uid.clone(), true));
        assert_eq!(find_session(&pool, "wrong").unwrap(), None);
        revoke_session(&pool, &token).unwrap();
        assert_eq!(find_session(&pool, &token).unwrap(), None);

        let expired = create_session(&pool, &uid, -1).unwrap();
        assert_eq!(find_session(&pool, &expired).unwrap(), None);
        purge_expired(&pool).unwrap();
    }
}
