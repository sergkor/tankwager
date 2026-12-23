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

/// Only hashes are stored, so a leaked database cannot be used to log in.
fn hash(token: &str) -> String
{
    hex::encode(Sha256::digest(token.as_bytes()))
}

pub fn ensure_tables(pool: &Pool) -> mysql::Result<()>
{
    let mut conn = pool.get_conn()?;
    conn.query_drop(
        "CREATE TABLE IF NOT EXISTS ACCOUNTS (
            wallet CHAR(42) PRIMARY KEY,
            uid CHAR(32) UNIQUE NOT NULL,
            created_at DATETIME NOT NULL
        )",
    )?;
    conn.query_drop(
        "CREATE TABLE IF NOT EXISTS SESSIONS (
            token_hash CHAR(64) PRIMARY KEY,
            uid CHAR(32) NOT NULL,
            expires_at DATETIME NOT NULL
        )",
    )
}

/// Returns the player ID for a lowercase wallet address, creating it on first login.
pub fn find_or_create_account(pool: &Pool, wallet: &str) -> mysql::Result<String>
{
    let mut conn = pool.get_conn()?;
    // `wallet = wallet` changes nothing, so simultaneous first logins share one account.
    conn.exec_drop(
        "INSERT INTO ACCOUNTS (wallet, uid, created_at) VALUES (:wallet, :uid, UTC_TIMESTAMP())
         ON DUPLICATE KEY UPDATE wallet = wallet",
        params! { "wallet" => wallet, "uid" => random_hex::<16>() },
    )?;
    let uid = conn.exec_first(
        "SELECT uid FROM ACCOUNTS WHERE wallet = :wallet",
        params! { "wallet" => wallet },
    )?;
    Ok(uid.expect("The account was just inserted."))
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

/// Returns the player ID of a session that exists and has not expired.
pub fn find_session(pool: &Pool, token: &str) -> mysql::Result<Option<String>>
{
    pool.get_conn()?.exec_first(
        "SELECT uid FROM SESSIONS WHERE token_hash = :hash AND expires_at > UTC_TIMESTAMP()",
        params! { "hash" => hash(token) },
    )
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

/// Builds the `Set-Cookie` value. An empty token with a zero lifetime clears the cookie.
pub fn cookie(token: &str, lifetime: i64, secure: bool) -> String
{
    let secure = if secure { "; Secure" } else { "" };
    format!("{COOKIE_NAME}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={lifetime}{secure}")
}

/// Reads the session token from a request's cookies.
pub fn token_from(headers: &HeaderMap) -> Option<String>
{
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, value)| *name == COOKIE_NAME && !value.is_empty())
        .map(|(_, value)| value.to_string())
}

#[cfg(test)]
mod tests
{
    use super::*;
    use crate::connection::apis::tests::test_pool;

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
    fn a_wallet_keeps_one_account()
    {
        let pool = test_pool();
        let (a, b) = (random_hex::<20>(), random_hex::<20>());
        let first = find_or_create_account(&pool, &format!("0x{a}")).unwrap();
        assert_eq!(find_or_create_account(&pool, &format!("0x{a}")).unwrap(), first);
        assert_ne!(find_or_create_account(&pool, &format!("0x{b}")).unwrap(), first);
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn sessions_can_be_revoked_and_expire()
    {
        let pool = test_pool();
        let uid = random_hex::<16>();

        let token = create_session(&pool, &uid, SESSION_LIFETIME).unwrap();
        assert_eq!(find_session(&pool, &token).unwrap(), Some(uid.clone()));
        assert_eq!(find_session(&pool, "wrong").unwrap(), None);
        revoke_session(&pool, &token).unwrap();
        assert_eq!(find_session(&pool, &token).unwrap(), None);

        let expired = create_session(&pool, &uid, -1).unwrap();
        assert_eq!(find_session(&pool, &expired).unwrap(), None);
        purge_expired(&pool).unwrap();
    }
}
