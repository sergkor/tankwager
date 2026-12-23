# Wallet Login Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace Firebase login with browser wallet login verified on our own server, and remove Google Analytics.

**Architecture:** A new `server/src/auth/` module issues sign-in messages, checks wallet signatures and stores sessions in MySQL. The game keeps using opaque player IDs, now read from a session cookie instead of a Firebase token. The client gets a small `wallet.ts` module in place of `firebase.ts`.

**Tech Stack:** Rust (axum 0.7, mysql 25, k256, sha3), TypeScript with webpack, Playwright and ethers for browser tests.

**Spec:** `docs/superpowers/specs/2026-12-23-wallet-login-design.md`

**How this plan was checked:** the code below was built as a prototype outside the repository. Each task compiled and passed its server tests in order, and the browser tests passed on both the development and the obfuscated production build.

## Global Constraints

- Rust stays on `nightly-2024-07-20`. Crates that need edition 2024 do not build on it, so keep the exact pins in Task 1 and never run a bare `cargo update`.
- Browser wallets with 65-byte signatures only. The server makes no blockchain calls.
- Wallet addresses never reach other players. The game only sees the random player ID.
- Sign-in messages expire after 5 minutes and work once. At most 10,000 can be pending. Chain ID is 8453.
- Cookie: `session=<token>; HttpOnly; SameSite=Strict; Path=/; Max-Age=604800`, plus `Secure` when `PRODUCTION` is `true`.
- Guest FFA keeps working without a wallet.
- Use `npm install --legacy-peer-deps` in the repository root.
- Do not commit `.env` or `server/tokens.txt`.
- Run every command from the repository root. Apply `diff` blocks exactly as shown; line numbers assume the earlier tasks are done.

## Files

| File | Responsibility |
|---|---|
| `server/src/auth/signature.rs` | Wallet addresses and signature recovery |
| `server/src/auth/challenge.rs` | Pending sign-in messages |
| `server/src/auth/session.rs` | Accounts, sessions and the cookie |
| `server/src/auth/request.rs` | Allowed origins and the client IP |
| `server/src/auth/routes.rs` | `/auth/*` endpoints |
| `server/src/auth/mod.rs` | Shared login state and helpers |
| `server/src/connection/apis.rs` | Player names and ELO in `USERS` |
| `server/src/server.rs` | Uses sessions for sandboxes, names and WebSockets |
| `views/ts/auth/wallet.ts` | Wallet login in the browser |
| `e2e/` | Browser tests |

---

### Task 1: Check wallet signatures

**Files:**
- Modify: `.gitignore`, `server/Cargo.toml`, `server/Cargo.lock`, `server/src/main.rs`
- Create: `server/src/auth/mod.rs`, `server/src/auth/signature.rs` (with tests)

**Interfaces:**
- Consumes: nothing
- Produces: `recover_address(message: &str, signature: &str) -> Result<String, SignatureError>` (lowercase address), `normalise_address(&str) -> Option<String>`, `checksum_address(&str) -> String`, and the test helper `signature::tests::sign(key: &[u8; 32], message: &str) -> (String, String)` returning address and signature

- [ ] **Step 1: Create a branch with the current state as its baseline**

Most of the project is still untracked, so later commits need a baseline. This keeps `.env` out of it.

```bash
git switch -c wallet-login
printf '\n.env\n.DS_Store\n' >> .gitignore
git add -A
git status --short | grep -E '\.env$|tokens\.txt|node_modules|target/'
```

Expected: the last command prints nothing. Then:

```bash
git commit -m "chore: add project sources and local setup"
```

- [ ] **Step 2: Add the crates**

In `server/Cargo.toml`, add above the `eliza` line:

```toml
hex = "0.4.3"
k256 = { version = "=0.13.4", default-features = false, features = ["ecdsa", "std"] }
sha2 = "0.10.8"
sha3 = "=0.10.8"
```

Then pin two indirect dependencies whose newest versions need edition 2024. Do not pipe these commands into `head`, which can stop cargo before it writes the lockfile.

```bash
(cd server && cargo update -w && cargo update -p base64ct --precise 1.6.0 && cargo update -p zeroize --precise 1.8.1)
```

- [ ] **Step 3: Write the failing tests**

In `server/src/main.rs`, add `mod auth;` above `mod connection;`. Create `server/src/auth/mod.rs`:

```rust
pub mod signature;
```

Create `server/src/auth/signature.rs` with only its tests:

```rust
#[cfg(test)]
pub mod tests
{
    use super::*;
    use k256::ecdsa::SigningKey;

    /// Signs like a wallet would. The key is a public test key; never fund it.
    pub fn sign(key: &[u8; 32], message: &str) -> (String, String)
    {
        let key = SigningKey::from_slice(key).unwrap();
        let (signature, id) = key.sign_prehash_recoverable(&personal_digest(message)).unwrap();
        let mut bytes = signature.to_bytes().to_vec();
        bytes.push(id.to_byte() + 27);
        (address_of(key.verifying_key()), format!("0x{}", hex::encode(bytes)))
    }

    #[test]
    fn derives_the_known_address_for_private_key_one()
    {
        let mut key = [0u8; 32];
        key[31] = 1;
        let (address, _) = sign(&key, "x");
        assert_eq!(address, "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf");
    }

    #[test]
    fn recovers_a_wallet_signature()
    {
        // Produced with ethers v6: new Wallet("0x00..01").signMessage("Tankwager test vector")
        let signature = "0x32a8256d6cf83aafdaab6055ceea9601145a74d326cf55ea368f1fd4904aa2f92e2520ffebc2fcc943d7c33a88b010da5a9da9295702445848dfdd97b4c07baf1c";
        assert_eq!(
            recover_address("Tankwager test vector", signature),
            Ok("0x7e5f4552091a69125d5dfcb7b8c2659029395bdf".to_string())
        );
    }

    #[test]
    fn altered_message_does_not_match()
    {
        let (address, signature) = sign(&[7; 32], "hello");
        assert_eq!(recover_address("hello", &signature), Ok(address.clone()));
        assert_ne!(recover_address("hellp", &signature), Ok(address));
    }

    #[test]
    fn malformed_signatures_are_rejected()
    {
        for bad in ["", "0x", "zz", "0x1234", &"00".repeat(65), &"ff".repeat(65), &"00".repeat(200)] {
            assert_eq!(recover_address("hello", bad), Err(SignatureError::Malformed), "{bad}");
        }
    }

    #[test]
    fn addresses_are_validated_and_checksummed()
    {
        // From the EIP-55 specification.
        let checksummed = "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed";
        let lowercase = normalise_address(checksummed).unwrap();
        assert_eq!(lowercase, checksummed.to_lowercase());
        assert_eq!(checksum_address(&lowercase), checksummed);
        assert_eq!(normalise_address("0x1234"), None);
        assert_eq!(normalise_address("5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed00"), None);
        assert_eq!(normalise_address("0xzzAeb6053F3E94C9b9A09f33669435E7Ef1BeAed"), None);
    }
}
```

- [ ] **Step 4: Run the tests to verify they fail**

Run: `(cd server && cargo test signature)`
Expected: compile errors such as ``cannot find function `recover_address` in this scope``

- [ ] **Step 5: Add the implementation above the tests**

```rust
use k256::ecdsa::{RecoveryId, Signature, VerifyingKey};
use sha3::{Digest, Keccak256};

#[derive(Debug, PartialEq, Eq)]
pub enum SignatureError
{
    Malformed,
    Unrecoverable,
}

fn address_of(key: &VerifyingKey) -> String
{
    let point = key.to_encoded_point(false);
    let hash = Keccak256::digest(&point.as_bytes()[1..]);
    format!("0x{}", hex::encode(&hash[12..]))
}

/// The EIP-191 `personal_sign` digest of a message.
pub fn personal_digest(message: &str) -> [u8; 32]
{
    let mut hasher = Keccak256::new();
    hasher.update(format!("\x19Ethereum Signed Message:\n{}", message.len()));
    hasher.update(message.as_bytes());
    hasher.finalize().into()
}

/// Validates an address and returns it in lowercase.
pub fn normalise_address(address: &str) -> Option<String>
{
    let digits = address.strip_prefix("0x")?;
    (digits.len() == 40 && digits.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| address.to_ascii_lowercase())
}

/// Converts a lowercase address to its EIP-55 mixed-case form.
pub fn checksum_address(lowercase: &str) -> String
{
    let digits = &lowercase[2..];
    let hash = hex::encode(Keccak256::digest(digits.as_bytes()));
    let mixed: String = digits
        .chars()
        .zip(hash.chars())
        .map(|(c, h)| if h >= '8' { c.to_ascii_uppercase() } else { c })
        .collect();
    format!("0x{mixed}")
}

/// Recovers the lowercase address that signed `message`.
pub fn recover_address(message: &str, signature: &str) -> Result<String, SignatureError>
{
    let bytes = hex::decode(signature.strip_prefix("0x").unwrap_or(signature))
        .map_err(|_| SignatureError::Malformed)?;
    if bytes.len() != 65 {
        return Err(SignatureError::Malformed);
    }

    let recovery_id = match bytes[64] {
        v @ (0 | 1) => v,
        v @ (27 | 28) => v - 27,
        _ => return Err(SignatureError::Malformed),
    };
    let recovery_id = RecoveryId::from_byte(recovery_id).ok_or(SignatureError::Malformed)?;
    let signature =
        Signature::from_slice(&bytes[..64]).map_err(|_| SignatureError::Malformed)?;

    VerifyingKey::recover_from_prehash(&personal_digest(message), &signature, recovery_id)
        .map(|key| address_of(&key))
        .map_err(|_| SignatureError::Unrecoverable)
}
```

- [ ] **Step 6: Run the tests to verify they pass**

Run: `(cd server && cargo test signature)`
Expected: `5 passed`

- [ ] **Step 7: Commit**

```bash
git add server && git commit -m "feat: verify wallet signatures"
```

### Task 2: Issue sign-in messages

**Files:**
- Modify: `server/src/auth/mod.rs`
- Create: `server/src/auth/challenge.rs` (with tests)

**Interfaces:**
- Consumes: `checksum_address` from Task 1
- Produces: `random_hex::<N>() -> String` (N random bytes); `ChallengeStore` (implements `Default`) with `issue(&mut self, address: &str, origin: &str, now: Instant, utc: DateTime<Utc>) -> Option<(String, String)>` returning nonce and message, and `consume(&mut self, nonce: &str, now: Instant) -> Option<Challenge>`; `Challenge` has public `address` and `message`

- [ ] **Step 1: Write the failing tests**

Replace `server/src/auth/mod.rs`:

```rust
use rand::Rng;

pub mod challenge;
pub mod signature;

/// `N` cryptographically random bytes, as hex.
pub fn random_hex<const N: usize>() -> String
{
    let mut bytes = [0u8; N];
    rand::thread_rng().fill(&mut bytes[..]);
    hex::encode(bytes)
}
```

Create `server/src/auth/challenge.rs` with only its tests:

```rust
#[cfg(test)]
mod tests
{
    use super::*;

    const ADDRESS: &str = "0x7e5f4552091a69125d5dfcb7b8c2659029395bdf";
    const ORIGIN: &str = "https://play.example";

    #[test]
    fn message_contains_the_signed_fields()
    {
        let utc = DateTime::from_timestamp(1_767_225_600, 0).unwrap();
        let (nonce, message) = ChallengeStore::default()
            .issue(ADDRESS, ORIGIN, Instant::now(), utc)
            .unwrap();
        let expected = format!(
            "play.example wants you to sign in with your Ethereum account:\n\
             0x7E5F4552091A69125d5DfCb7b8C2659029395Bdf\n\n\
             Sign in to play. This does not send a transaction or cost gas.\n\n\
             URI: https://play.example\nVersion: 1\nChain ID: 8453\nNonce: {nonce}\n\
             Issued At: 2026-01-01T00:00:00Z\nExpiration Time: 2026-01-01T00:05:00Z"
        );
        assert_eq!(message, expected);
    }

    #[test]
    fn a_nonce_works_once()
    {
        let mut store = ChallengeStore::default();
        let now = Instant::now();
        let (nonce, _) = store.issue(ADDRESS, ORIGIN, now, Utc::now()).unwrap();
        assert!(store.consume(&nonce, now).is_some());
        assert!(store.consume(&nonce, now).is_none());
    }

    #[test]
    fn a_nonce_expires()
    {
        let mut store = ChallengeStore::default();
        let now = Instant::now();
        let (nonce, _) = store.issue(ADDRESS, ORIGIN, now, Utc::now()).unwrap();
        assert!(store.consume(&nonce, now + CHALLENGE_LIFETIME).is_none());
    }

    #[test]
    fn pending_logins_are_capped_until_they_expire()
    {
        let mut store = ChallengeStore::default();
        let now = Instant::now();
        for _ in 0..MAX_CHALLENGES {
            assert!(store.issue(ADDRESS, ORIGIN, now, Utc::now()).is_some());
        }
        assert!(store.issue(ADDRESS, ORIGIN, now, Utc::now()).is_none());
        assert!(store
            .issue(ADDRESS, ORIGIN, now + CHALLENGE_LIFETIME, Utc::now())
            .is_some());
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `(cd server && cargo test challenge)`
Expected: compile errors such as ``use of undeclared type `ChallengeStore` ``

- [ ] **Step 3: Add the implementation above the tests**

```rust
use chrono::{
    DateTime,
    SecondsFormat,
    Utc,
};
use std::{
    collections::HashMap,
    time::{
        Duration,
        Instant,
    },
};

use super::{
    random_hex,
    signature::checksum_address,
};

pub const CHALLENGE_LIFETIME: Duration = Duration::from_secs(5 * 60);
pub const MAX_CHALLENGES: usize = 10_000;
/// Base mainnet. Only part of the signed text; no chain is contacted.
const CHAIN_ID: u32 = 8453;

/// A sign-in message waiting for its signature.
pub struct Challenge
{
    /// The lowercase address that must have signed the message.
    pub address: String,
    pub message: String,
    expires: Instant,
}

/// Pending sign-in messages, keyed by nonce.
#[derive(Default)]
pub struct ChallengeStore
{
    entries: HashMap<String, Challenge>,
}

impl ChallengeStore
{
    /// Creates a sign-in message. `origin` must come from the allowed origins list.
    /// Returns the nonce and message, or `None` if too many logins are pending.
    pub fn issue(
        &mut self,
        address: &str,
        origin: &str,
        now: Instant,
        utc: DateTime<Utc>,
    ) -> Option<(String, String)>
    {
        if self.entries.len() >= MAX_CHALLENGES {
            self.entries.retain(|_, challenge| challenge.expires > now);
            if self.entries.len() >= MAX_CHALLENGES {
                return None;
            }
        }

        let nonce = random_hex::<16>();
        let domain = origin.split("://").nth(1).unwrap_or(origin);
        let expires_utc = utc + chrono::Duration::seconds(CHALLENGE_LIFETIME.as_secs() as i64);
        let message = format!(
            "{domain} wants you to sign in with your Ethereum account:\n\
             {address}\n\n\
             Sign in to play. This does not send a transaction or cost gas.\n\n\
             URI: {origin}\n\
             Version: 1\n\
             Chain ID: {CHAIN_ID}\n\
             Nonce: {nonce}\n\
             Issued At: {issued}\n\
             Expiration Time: {expires}",
            address = checksum_address(address),
            issued = utc.to_rfc3339_opts(SecondsFormat::Secs, true),
            expires = expires_utc.to_rfc3339_opts(SecondsFormat::Secs, true),
        );

        self.entries.insert(
            nonce.clone(),
            Challenge {
                address: address.to_string(),
                message: message.clone(),
                expires: now + CHALLENGE_LIFETIME,
            },
        );
        Some((nonce, message))
    }

    /// Removes a challenge, so each nonce works at most once.
    pub fn consume(&mut self, nonce: &str, now: Instant) -> Option<Challenge>
    {
        self.entries
            .remove(nonce)
            .filter(|challenge| challenge.expires > now)
    }
}
```

- [ ] **Step 4: Run the tests to verify they pass**

Run: `(cd server && cargo test challenge)`
Expected: `4 passed`

- [ ] **Step 5: Commit**

```bash
git add server && git commit -m "feat: issue single-use sign-in messages"
```

### Task 3: Store accounts, sessions and names

**Files:**
- Modify: `server/src/auth/mod.rs`, `server/src/connection/apis.rs` (with tests), `server/src/game/server.rs:618-624`
- Create: `server/src/auth/session.rs` (with tests)

**Interfaces:**
- Consumes: `random_hex` from Task 2
- Produces, in `session`: `SESSION_LIFETIME: i64`, `ensure_tables(&Pool)`, `find_or_create_account(&Pool, wallet: &str) -> mysql::Result<String>`, `create_session(&Pool, uid: &str, lifetime: i64) -> mysql::Result<String>`, `find_session(&Pool, token: &str) -> mysql::Result<Option<String>>`, `revoke_session(&Pool, token: &str)`, `purge_expired(&Pool)`, `cookie(token: &str, lifetime: i64, secure: bool) -> String`, `token_from(&HeaderMap) -> Option<String>`
- Produces, on `DatabaseContext`: `from_url(&str) -> Self`, `register_name(pool: &Pool, id: &str, name: &str) -> mysql::Result<bool>` (`false` means the name is taken), `save_elo(&self, &UserData)`; and the test helper `apis::tests::test_pool() -> Pool`

Saving ELO must not write the name. The match holds a copy from when it started, and with unique names a stale one could collide with another player's row.

- [ ] **Step 1: Write the failing tests**

In `server/src/auth/mod.rs`, add `pub mod session;` above `pub mod signature;`.

Create `server/src/auth/session.rs` with only its tests:

```rust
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
```

Append to `server/src/connection/apis.rs`:

```rust
#[cfg(test)]
pub mod tests
{
    use super::*;
    use crate::auth::random_hex;
    use std::sync::Once;

    /// A connection to the `polyfight_test` database in the local MySQL container.
    pub fn test_pool() -> Pool
    {
        const SERVER: &str = "mysql://root:localdev@127.0.0.1:3306";
        static SETUP: Once = Once::new();

        let url = format!("{SERVER}/polyfight_test");
        SETUP.call_once(|| {
            Pool::new(SERVER)
                .and_then(|pool| pool.get_conn())
                .and_then(|mut conn| conn.query_drop("CREATE DATABASE IF NOT EXISTS polyfight_test"))
                .expect("Start the database with `docker start tankwager-mysql`.");
            DatabaseContext::from_url(&url);
        });
        Pool::new(url.as_str()).unwrap()
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn renaming_keeps_elo_and_saving_elo_keeps_the_name()
    {
        let db = DatabaseContext {
            pool: test_pool(),
            leaderboard: Default::default(),
        };
        let id = random_hex::<16>();
        let (old, new) = (random_hex::<6>(), random_hex::<6>());

        assert!(DatabaseContext::register_name(&db.pool, &id, &old).unwrap());
        let mut user = db.read_user_by_id(&id).unwrap().unwrap();
        user.elo[0].rating = 1800.0;
        db.save_elo(&user).unwrap();

        assert!(DatabaseContext::register_name(&db.pool, &id, &new).unwrap());
        db.save_elo(&user).unwrap(); // `user` still has the old name.
        let user = db.read_user_by_id(&id).unwrap().unwrap();
        assert_eq!((user.name, user.elo[0].rating), (new, 1800.0));
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn names_are_unique()
    {
        let pool = test_pool();
        let name = random_hex::<6>();
        let (first, second) = (random_hex::<16>(), random_hex::<16>());
        assert!(DatabaseContext::register_name(&pool, &first, &name).unwrap());
        assert!(DatabaseContext::register_name(&pool, &first, &name).unwrap());
        assert!(!DatabaseContext::register_name(&pool, &second, &name).unwrap());
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `docker start tankwager-mysql && (cd server && cargo test -- --include-ignored)`
Expected: compile errors such as ``cannot find function `find_or_create_account` in this scope``

- [ ] **Step 3: Add the session implementation above its tests**

```rust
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
```

- [ ] **Step 4: Update the database code**

`create_user` and `get_token_information` stay until Task 4, because `server.rs` still uses them. The test module from Step 1 is already in place, so the diff leaves it out.

```diff
diff --git a/server/src/connection/apis.rs b/server/src/connection/apis.rs
--- a/server/src/connection/apis.rs
+++ b/server/src/connection/apis.rs
@@ -1,3 +1,4 @@
 use crate::{
+    auth::session,
     env,
     error,
@@ -89,4 +90,21 @@ pub struct DatabaseContext
 }
 
+/// MySQL's error code for a violated unique index.
+const DUPLICATE_ENTRY: u16 = 1062;
+
+/// Adds a unique index on player names if the table does not have one yet.
+fn ensure_unique_names(conn: &mut PooledConn) -> mysql::Result<()>
+{
+    let exists: Option<u8> = conn.query_first(
+        "SELECT 1 FROM information_schema.statistics
+         WHERE table_schema = DATABASE() AND table_name = 'USERS' AND index_name = 'unique_name'
+         LIMIT 1",
+    )?;
+    if exists.is_none() {
+        conn.query_drop("ALTER TABLE USERS ADD UNIQUE INDEX unique_name (name)")?;
+    }
+    Ok(())
+}
+
 impl DatabaseContext
 {
@@ -103,5 +121,11 @@ impl DatabaseContext
             }
         );
-        let pool = Pool::new(url.as_str()).expect("Could not initialise database connection.");
+        Self::from_url(&url)
+    }
+
+    /// Connects to a database and creates the tables it needs.
+    pub fn from_url(url: &str) -> Self
+    {
+        let pool = Pool::new(url).expect("Could not initialise database connection.");
 
         let mut conn = pool
@@ -117,4 +141,6 @@ impl DatabaseContext
         )
         .expect("Could not ensure the USERS table exists.");
+        ensure_unique_names(&mut conn).expect("Could not make player names unique.");
+        session::ensure_tables(&pool).expect("Could not ensure the login tables exist.");
 
         DatabaseContext {
@@ -155,4 +181,51 @@ impl DatabaseContext
     }
 
+    /// Sets a player's name, creating the player on first registration. Keeps existing ELO.
+    /// Returns `false` if another player has the name.
+    pub fn register_name(pool: &Pool, id: &str, name: &str) -> mysql::Result<bool>
+    {
+        let mut conn = pool.get_conn()?;
+        let exists: Option<u8> = conn.exec_first(
+            "SELECT 1 FROM USERS WHERE id = :id",
+            params! { "id" => id },
+        )?;
+
+        let result = if exists.is_some() {
+            conn.exec_drop(
+                "UPDATE USERS SET name = :name WHERE id = :id",
+                params! { "id" => id, "name" => name },
+            )
+        } else {
+            let elo = [Glicko2Rating::default(); TankCategories::COUNT - 1];
+            conn.exec_drop(
+                "INSERT INTO USERS (id, name, elo) VALUES (:id, :name, :elo)",
+                params! {
+                    "id" => id,
+                    "name" => name,
+                    "elo" => serde_json::to_string(&elo).expect("ELO is always serialisable."),
+                },
+            )
+        };
+
+        match result {
+            Ok(()) => Ok(true),
+            Err(mysql::Error::MySqlError(e)) if e.code == DUPLICATE_ENTRY => Ok(false),
+            Err(e) => Err(e),
+        }
+    }
+
+    /// Saves a player's ELO after a match. Leaves the name alone, as it may have changed.
+    pub fn save_elo(&self, user_data: &UserData) -> Result<(), Box<dyn std::error::Error>>
+    {
+        self.pool.get_conn()?.exec_drop(
+            "UPDATE USERS SET elo = :elo WHERE id = :id",
+            params! {
+                "id" => &user_data.id,
+                "elo" => serde_json::to_string(&user_data.elo)?,
+            },
+        )?;
+        Ok(())
+    }
+
     pub fn read_user_by_id(
         &self,
```

```diff
diff --git a/server/src/game/server.rs b/server/src/game/server.rs
--- a/server/src/game/server.rs
+++ b/server/src/game/server.rs
@@ -620,5 +620,7 @@ impl GameServer
                     if let GameMode::Ranked(map) = &mut self.config.game_mode {
                         for request in map.values() {
-                            let _ = ws_server.db.create_user(request.user_data.clone());
+                            if let Err(e) = ws_server.db.save_elo(&request.user_data) {
+                                crate::error!("Could not save ELO: {}", e);
+                            }
                         }
                     }
```

- [ ] **Step 5: Run the tests to verify they pass**

Run: `(cd server && cargo test -- --include-ignored)`
Expected: `14 passed`

- [ ] **Step 6: Commit**

```bash
git add server && git commit -m "feat: store wallet accounts, sessions and unique names"
```

### Task 4: Switch the server from Firebase to sessions

**Files:**
- Create: `server/src/auth/request.rs`, `server/src/auth/routes.rs` (both with tests)
- Modify: `server/src/auth/mod.rs`, `server/src/server.rs`, `server/src/connection/apis.rs`, `server/src/connection/wss.rs:546`, `server/src/game/entity/tank_entity.rs:251`, `server/Cargo.toml`, `server/Cargo.lock`
- Local only: `server/tokens.txt`

**Interfaces:**
- Consumes: everything produced by Tasks 1 to 3
- Produces: `AuthState { pool, origins, secure, challenges }`, `current_uid(&Arc<AuthState>, &HeaderMap) -> Result<Option<String>, StatusCode>`, `blocking(&Arc<AuthState>, FnOnce(&Pool) -> mysql::Result<T>) -> Result<T, StatusCode>`
- HTTP for the client: `POST /auth/nonce {address}` returns `{nonce, message}`; `POST /auth/verify {nonce, signature}` and `GET /auth/me` return `{uid, name}` with `name` nullable; `POST /auth/logout` returns `204`; `POST /create_server?private=`; `POST /register {name}`. `/is_registered` and the `token` query parameter are gone.

- [ ] **Step 1: Write the failing tests**

Replace `server/src/auth/mod.rs`:

```rust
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
```

Create `server/src/auth/request.rs` with only its tests:

```rust
#[cfg(test)]
mod tests
{
    use super::*;

    #[test]
    fn only_listed_origins_match()
    {
        let allowed = parse_origins("https://play.example/, http://localhost:3000");
        assert_eq!(allowed, ["https://play.example", "http://localhost:3000"]);

        let mut headers = HeaderMap::new();
        assert_eq!(allowed_origin(&allowed, &headers), None);
        for (origin, ok) in [
            ("https://play.example", true),
            ("http://play.example", false),
            ("https://play.example.evil.com", false),
            ("null", false),
        ] {
            headers.insert(ORIGIN, origin.parse().unwrap());
            assert_eq!(allowed_origin(&allowed, &headers).is_some(), ok, "{origin}");
        }
    }

    #[test]
    fn real_ip_is_trusted_only_from_the_local_proxy()
    {
        let proxy: IpAddr = "127.0.0.1".parse().unwrap();
        let stranger: IpAddr = "203.0.113.9".parse().unwrap();
        let mut headers = HeaderMap::new();
        assert_eq!(client_ip(proxy, &headers, true), "127.0.0.1");

        headers.insert("x-real-ip", "198.51.100.7".parse().unwrap());
        assert_eq!(client_ip(proxy, &headers, true), "198.51.100.7");
        assert_eq!(client_ip(stranger, &headers, true), "203.0.113.9");
        assert_eq!(client_ip(proxy, &headers, false), "127.0.0.1");

        headers.insert("x-real-ip", "garbage".parse().unwrap());
        assert_eq!(client_ip(proxy, &headers, true), "127.0.0.1");
    }
}
```

Create `server/src/auth/routes.rs` with only its tests:

```rust
#[cfg(test)]
mod tests
{
    use super::*;
    use crate::{
        auth::{
            random_hex,
            request::require_origin,
            signature::tests::sign,
        },
        connection::apis::tests::test_pool,
    };
    use axum::{
        body::{
            to_bytes,
            Body,
        },
        http::Request,
        middleware::from_fn,
    };
    use serde_json::{
        json,
        Value,
    };
    use tower::ServiceExt;

    const ORIGIN: &str = "http://localhost:3000";

    fn app() -> Router
    {
        let auth = Arc::new(AuthState {
            pool: test_pool(),
            origins: vec![ORIGIN.to_string()],
            secure: false,
            challenges: Default::default(),
        });
        router().layer(from_fn(require_origin)).layer(Extension(auth))
    }

    /// Returns the status, the `Set-Cookie` header and the JSON body.
    async fn send(
        app: &Router,
        method: &str,
        path: &str,
        origin: &str,
        cookie: &str,
        body: Value,
    ) -> (StatusCode, String, Value)
    {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("origin", origin)
            .header("cookie", cookie)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let cookie = response
            .headers()
            .get(SET_COOKIE)
            .map(|value| value.to_str().unwrap().to_string())
            .unwrap_or_default();
        let bytes = to_bytes(response.into_body(), 65_536).await.unwrap();
        (status, cookie, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// Requests a nonce for `key`'s wallet and returns the body for `/auth/verify`.
    async fn signed_login(app: &Router, key: &[u8; 32]) -> Value
    {
        let (address, _) = sign(key, "");
        let (status, _, body) =
            send(app, "POST", "/auth/nonce", ORIGIN, "", json!({ "address": address })).await;
        assert_eq!(status, StatusCode::OK);
        let (_, signature) = sign(key, body["message"].as_str().unwrap());
        json!({ "nonce": body["nonce"], "signature": signature })
    }

    fn random_key() -> [u8; 32]
    {
        hex::decode(random_hex::<32>()).unwrap().try_into().unwrap()
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn login_restores_and_logout_revokes()
    {
        let (app, key) = (app(), random_key());
        let login = signed_login(&app, &key).await;
        let (status, set_cookie, user) =
            send(&app, "POST", "/auth/verify", ORIGIN, "", login.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(user["name"], Value::Null);
        let cookie = set_cookie.split(';').next().unwrap();

        let (status, _, me) = send(&app, "GET", "/auth/me", ORIGIN, cookie, json!({})).await;
        assert_eq!((status, &me["uid"]), (StatusCode::OK, &user["uid"]));

        // The same signature cannot be used again.
        let (status, ..) = send(&app, "POST", "/auth/verify", ORIGIN, "", login).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // A second login reaches the same account.
        let again = signed_login(&app, &key).await;
        let (_, _, second) = send(&app, "POST", "/auth/verify", ORIGIN, "", again).await;
        assert_eq!(second["uid"], user["uid"]);

        let (status, cleared, _) =
            send(&app, "POST", "/auth/logout", ORIGIN, cookie, json!({})).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(cleared.contains("Max-Age=0"));
        let (status, ..) = send(&app, "GET", "/auth/me", ORIGIN, cookie, json!({})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn bad_logins_are_rejected()
    {
        let app = app();

        let mut login = signed_login(&app, &random_key()).await;
        login["signature"] = json!(sign(&random_key(), "something else").1);
        let (status, ..) = send(&app, "POST", "/auth/verify", ORIGIN, "", login).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, ..) =
            send(&app, "POST", "/auth/nonce", ORIGIN, "", json!({ "address": "0x12" })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (address, _) = sign(&random_key(), "");
        let body = json!({ "address": address });
        let (status, ..) =
            send(&app, "POST", "/auth/nonce", "https://evil.example", "", body).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `(cd server && cargo test -- --include-ignored)`
Expected: compile errors such as ``cannot find function `parse_origins` in this scope``

- [ ] **Step 3: Add the request checks above the tests in `request.rs`**

```rust
use axum::{
    extract::Request,
    middleware::Next,
    response::{
        IntoResponse,
        Response,
    },
    Extension,
};
use hyper::{
    header::{
        ORIGIN,
        UPGRADE,
    },
    HeaderMap,
    Method,
    StatusCode,
};
use std::{
    net::IpAddr,
    sync::Arc,
};

use super::AuthState;

/// Parses the comma-separated `ALLOWED_ORIGINS` setting.
pub fn parse_origins(setting: &str) -> Vec<String>
{
    setting
        .split(',')
        .map(|origin| origin.trim().trim_end_matches('/').to_string())
        .filter(|origin| !origin.is_empty())
        .collect()
}

/// Returns the entry of `allowed` that matches the request's `Origin` header.
pub fn allowed_origin<'a>(allowed: &'a [String], headers: &HeaderMap) -> Option<&'a String>
{
    let origin = headers.get(ORIGIN)?.to_str().ok()?;
    allowed.iter().find(|entry| *entry == origin)
}

/// Blocks requests other websites make on behalf of a logged-in player.
/// Browsers always send `Origin` on WebSocket handshakes and POST requests.
pub async fn require_origin(
    Extension(auth): Extension<Arc<AuthState>>,
    request: Request,
    next: Next,
) -> Response
{
    let headers = request.headers();
    let must_have_origin = request.method() == Method::POST || headers.contains_key(UPGRADE);
    let has_origin = headers.contains_key(ORIGIN);

    if (must_have_origin || has_origin) && allowed_origin(&auth.origins, headers).is_none() {
        return (StatusCode::FORBIDDEN, "This origin is not allowed.").into_response();
    }
    next.run(request).await
}

/// The player's IP. `X-Real-IP` is trusted only from a reverse proxy on this machine.
pub fn client_ip(peer: IpAddr, headers: &HeaderMap, production: bool) -> String
{
    let forwarded = headers
        .get("x-real-ip")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<IpAddr>().ok());

    match forwarded {
        Some(ip) if production && peer.is_loopback() => ip.to_string(),
        _ => peer.to_string(),
    }
}
```

- [ ] **Step 4: Add the endpoints above the tests in `routes.rs`**

```rust
use axum::{
    extract::Extension,
    response::{
        IntoResponse,
        Response,
    },
    routing::{
        get,
        post,
    },
    Json,
    Router,
};
use chrono::Utc;
use hyper::{
    header::SET_COOKIE,
    HeaderMap,
    StatusCode,
};
use mysql::{
    params,
    prelude::Queryable,
    Pool,
};
use std::{
    sync::Arc,
    time::Instant,
};

use super::{
    blocking,
    current_uid,
    request::allowed_origin,
    session::{
        self,
        SESSION_LIFETIME,
    },
    signature::{
        normalise_address,
        recover_address,
    },
    AuthState,
};

#[derive(serde::Deserialize)]
struct NonceRequest
{
    address: String,
}

#[derive(serde::Serialize)]
struct NonceResponse
{
    nonce: String,
    message: String,
}

#[derive(serde::Deserialize)]
struct VerifyRequest
{
    nonce: String,
    signature: String,
}

#[derive(serde::Serialize)]
struct UserResponse
{
    uid: String,
    /// `None` until the player registers a name.
    name: Option<String>,
}

pub fn router<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/auth/nonce", post(nonce))
        .route("/auth/verify", post(verify))
        .route("/auth/me", get(me))
        .route("/auth/logout", post(logout))
}

fn find_name(pool: &Pool, uid: &str) -> mysql::Result<Option<String>>
{
    pool.get_conn()?
        .exec_first("SELECT name FROM USERS WHERE id = :uid", params! { "uid" => uid })
}

async fn nonce(
    Extension(auth): Extension<Arc<AuthState>>,
    headers: HeaderMap,
    Json(body): Json<NonceRequest>,
) -> Response
{
    let Some(address) = normalise_address(&body.address) else {
        return (StatusCode::BAD_REQUEST, "Invalid wallet address.").into_response();
    };
    let Some(origin) = allowed_origin(&auth.origins, &headers) else {
        return StatusCode::FORBIDDEN.into_response();
    };

    let issued =
        auth.challenges
            .lock()
            .unwrap()
            .issue(&address, origin, Instant::now(), Utc::now());
    match issued {
        Some((nonce, message)) => Json(NonceResponse { nonce, message }).into_response(),
        None => (StatusCode::SERVICE_UNAVAILABLE, "Too many pending logins.").into_response(),
    }
}

async fn verify(
    Extension(auth): Extension<Arc<AuthState>>,
    Json(body): Json<VerifyRequest>,
) -> Result<Response, StatusCode>
{
    let challenge = auth
        .challenges
        .lock()
        .unwrap()
        .consume(&body.nonce, Instant::now())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let signer = recover_address(&challenge.message, &body.signature)
        .map_err(|_| StatusCode::UNAUTHORIZED)?;
    if signer != challenge.address {
        return Err(StatusCode::UNAUTHORIZED);
    }

    let (token, user) = blocking(&auth, move |pool| {
        let uid = session::find_or_create_account(pool, &signer)?;
        let token = session::create_session(pool, &uid, SESSION_LIFETIME)?;
        let name = find_name(pool, &uid)?;
        Ok((token, UserResponse { uid, name }))
    })
    .await?;

    let cookie = session::cookie(&token, SESSION_LIFETIME, auth.secure);
    Ok(([(SET_COOKIE, cookie)], Json(user)).into_response())
}

async fn me(
    Extension(auth): Extension<Arc<AuthState>>,
    headers: HeaderMap,
) -> Result<Json<UserResponse>, StatusCode>
{
    let uid = current_uid(&auth, &headers)
        .await?
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let user = blocking(&auth, move |pool| {
        let name = find_name(pool, &uid)?;
        Ok(UserResponse { uid, name })
    })
    .await?;
    Ok(Json(user))
}

async fn logout(
    Extension(auth): Extension<Arc<AuthState>>,
    headers: HeaderMap,
) -> Result<Response, StatusCode>
{
    if let Some(token) = session::token_from(&headers) {
        blocking(&auth, move |pool| session::revoke_session(pool, &token)).await?;
    }
    let cookie = session::cookie("", 0, auth.secure);
    Ok((StatusCode::NO_CONTENT, [(SET_COOKIE, cookie)]).into_response())
}
```

- [ ] **Step 5: Use sessions in `server.rs`**

```diff
diff --git a/server/src/server.rs b/server/src/server.rs
--- a/server/src/server.rs
+++ b/server/src/server.rs
@@ -19,12 +19,9 @@ use axum::{
         Response,
     },
+    Extension,
     Json,
     Router,
 };
 use axum_extra::{
-    extract::{
-        cookie::Cookie,
-        CookieJar,
-    },
     headers::{
         Upgrade,
@@ -41,5 +38,10 @@ use futures_util::{
 };
 use hyper::{
+    header::{
+        HeaderValue,
+        CONTENT_TYPE,
+    },
     HeaderMap,
+    Method,
     StatusCode,
 };
@@ -74,7 +76,17 @@ use tokio::sync::Mutex as AsyncMutex;
 
 use crate::{
+    auth::{
+        self,
+        current_uid,
+        request::{
+            client_ip,
+            parse_origins,
+            require_origin,
+        },
+        session,
+        AuthState,
+    },
     connection::{
         apis::{
-            get_token_information,
             DatabaseContext,
             LeaderboardEntry,
@@ -93,4 +105,5 @@ use crate::{
     },
     debug,
+    env,
     error,
     game::{
@@ -131,5 +144,4 @@ use crate::{
         config::{
             self,
-            BLACKLISTED_HEADER_ORDERS,
             DISCONNECT_TIMEOUT,
             PRODUCTION,
@@ -183,5 +195,4 @@ struct RequestQueryParams
 {
     id: String,
-    token: String,
 }
 
@@ -336,38 +347,9 @@ impl WebSocketServer
 }
 
-fn verify_client(headers: &HeaderMap) -> Result<bool, ()>
-{
-    Ok(true)
-
-    // let host = headers.get("host").ok_or(())?.to_str().map_err(|_| ())?;
-    // let origin = headers.get("origin").ok_or(())?.to_str().map_err(|_| ())?;
-    // let user_agent = headers.get("user-agent").ok_or(())?.to_str().map_err(|_| ())?;
-
-    // for &name in &["accept-encoding", "accept-language"]
-    // {
-    //     let value = headers.get(name).ok_or(())?.to_str().map_err(|_| ())?;
-    // }
-
-    // let header_keys_vec: Vec<&str> = headers.keys().map(|e| e.as_str()).collect();
-    // for header_order in BLACKLISTED_HEADER_ORDERS.iter()
-    // {
-    //     if *header_order == header_keys_vec
-    //     {
-    //         return Ok(false);
-    //     }
-    // }
-
-    // let valid_header_content =
-    //     (host == "polyfight.io" || host == "polyfight.live" || host == "localhost:8080" || host
-    // == "100.33.16.208:8080") && // Host Check     (origin == "https://polyfight.io" || origin == "https://polyfight.live" || origin == "http://localhost:3000" || origin == "http://100.33.16.208:3000") && // Origin Check
-    //     (user_agent.contains("Mozilla")); // User Agent Check
-
-    // Ok(valid_header_content)
-}
-
 async fn connect_1v1_client(
     ws: WebSocketUpgrade,
     headers: HeaderMap,
     State((server, _)): State<(Arc<AsyncMutex<Server>>, Arc<Mutex<Vec<ServerInfo>>>)>,
+    Extension(auth): Extension<Arc<AuthState>>,
     query: Query<RequestQueryParams>,
     req: Request<Body>,
@@ -379,30 +361,13 @@ async fn connect_1v1_client(
     let id = query.0.id;
 
-    if PRODUCTION {
-        let verification = verify_client(&headers);
-        if verification.is_err() || !verification.unwrap() {
+    let uid = match current_uid(&auth, &headers).await {
+        Ok(Some(uid)) => uid,
+        Ok(None) => {
             return Response::builder()
-                .status(StatusCode::UPGRADE_REQUIRED)
-                .body("`Upgrade` header did not include 'websocket'".into())
-                .unwrap();
+                .status(StatusCode::UNAUTHORIZED)
+                .body("You need to be logged in to play 1v1.".into())
+                .unwrap()
         }
-    }
-
-    let token = match query.0.token.as_str() {
-        "undefined" => "",
-        o => o,
-    };
-
-    if token.is_empty() {
-        return Response::builder()
-            .status(StatusCode::BAD_REQUEST)
-            .body("You need to be logged in to play 1v1.".into())
-            .unwrap();
-    }
-
-    let mut uid = if token.is_empty() {
-        String::new()
-    } else {
-        get_token_information(token).await.unwrap_or(String::new())
+        Err(status) => return status.into_response(),
     };
 
@@ -416,4 +381,5 @@ async fn connect_scoring_client(
     ConnectInfo(addr): ConnectInfo<SocketAddr>,
     State((server, _)): State<(Arc<AsyncMutex<Server>>, Arc<Mutex<Vec<ServerInfo>>>)>,
+    Extension(auth): Extension<Arc<AuthState>>,
     query: Query<RequestQueryParams>,
     req: Request<Body>,
@@ -425,23 +391,7 @@ async fn connect_scoring_client(
     let id = query.0.id;
 
-    if PRODUCTION {
-        let verification = verify_client(&headers);
-        if verification.is_err() || !verification.unwrap() {
-            return Response::builder()
-                .status(StatusCode::UPGRADE_REQUIRED)
-                .body("`Upgrade` header did not include 'websocket'".into())
-                .unwrap();
-        }
-    }
-
-    let token = match query.0.token.as_str() {
-        "undefined" => "",
-        o => o,
-    };
-
-    let mut uid = if token.is_empty() {
-        String::new()
-    } else {
-        get_token_information(token).await.unwrap_or(String::new())
+    let uid = match current_uid(&auth, &headers).await {
+        Ok(uid) => uid.unwrap_or_default(),
+        Err(status) => return status.into_response(),
     };
 
@@ -478,13 +428,5 @@ async fn connect_scoring_client(
             let id = full_server.ws_server.counter;
 
-            let ip = if PRODUCTION {
-                if let Ok(ip) = headers["cf-connecting-ip"].to_str() {
-                    ip.to_string()
-                } else {
-                    addr.ip().to_string()
-                }
-            } else {
-                addr.ip().to_string()
-            };
+            let ip = client_ip(addr.ip(), &headers, PRODUCTION);
 
             let client = WebSocketClient::new(
@@ -515,15 +457,4 @@ async fn connect_scoring_client(
 }
 
-async fn auth_middleware(req: Request, next: Next) -> Result<Response, (StatusCode, &'static str)>
-{
-    match verify_client(req.headers()) {
-        Ok(true) => Ok(next.run(req).await),
-        _ => Err((
-            StatusCode::UPGRADE_REQUIRED,
-            "`Upgrade` header did not include 'websocket'",
-        )),
-    }
-}
-
 impl Server
 {
@@ -535,4 +466,25 @@ impl Server
         // ws_server.db.drop_database();
 
+        let auth = Arc::new(AuthState {
+            pool: ws_server.db.pool.clone(),
+            origins: parse_origins(env!("ALLOWED_ORIGINS")),
+            secure: PRODUCTION,
+            challenges: Default::default(),
+        });
+        let allowed_origins: Vec<HeaderValue> = auth
+            .origins
+            .iter()
+            .map(|origin| origin.parse().expect("ALLOWED_ORIGINS has an invalid entry."))
+            .collect();
+        assert!(!allowed_origins.is_empty(), "ALLOWED_ORIGINS is empty.");
+
+        let session_pool = auth.pool.clone();
+        std::thread::spawn(move || loop {
+            if let Err(e) = session::purge_expired(&session_pool) {
+                error!("Could not delete expired sessions: {}", e);
+            }
+            std::thread::sleep(Duration::from_secs(60 * 60));
+        });
+
         for (id, config) in configs.into_iter() {
             let id = id.clone();
@@ -587,8 +539,8 @@ impl Server
                         .unwrap()
                 }))
-                .route("/create_server", axum::routing::get(move
+                .route("/create_server", axum::routing::post(move
                 |
                     headers: HeaderMap,
-                    jar: CookieJar,
+                    Extension(auth): Extension<Arc<AuthState>>,
                     Query(params): Query<HashMap<String, bool>>,
                     State((_, _)): State<(Arc<AsyncMutex<Server>>, Arc<Mutex<Vec<ServerInfo>>>)>
@@ -597,24 +549,19 @@ impl Server
                     let private = params.get("private").unwrap_or(&false);
 
-                    let token = match jar.get("token")
+                    let uid = match current_uid(&auth, &headers).await
                     {
-                        Some(t) => t.value(),
-                        None =>
+                        Ok(Some(uid)) => uid,
+                        Ok(None) =>
                         {
                             return Response::builder()
-                                .status(StatusCode::BAD_REQUEST)
-                                .body("Guest users are not allowed to create sandboxes. Please log in with Google.".to_string())
+                                .status(StatusCode::UNAUTHORIZED)
+                                .body("Guests cannot create sandboxes. Please connect a wallet.".to_string())
                                 .unwrap();
                         }
-                    };
-
-                    let uid = match get_token_information(token).await
-                    {
-                        Ok(u) => u,
-                        Err(_) =>
+                        Err(status) =>
                         {
                             return Response::builder()
-                                .status(StatusCode::BAD_REQUEST)
-                                .body("Your Google account is not recognisable. Please contact the developers.".to_string())
+                                .status(status)
+                                .body("Something went wrong. Please try again.".to_string())
                                 .unwrap();
                         }
@@ -717,111 +664,53 @@ impl Server
                         .unwrap()
                 }))
-                .route("/is_registered", axum::routing::get(move
-                |
-                    jar: CookieJar,
-                    State((server, _)): State<(Arc<AsyncMutex<Server>>, Arc<Mutex<Vec<ServerInfo>>>)>
-                | async move
-                {
-                    let token = match jar.get("token")
-                    {
-                        Some(t) => t.value(),
-                        None =>
-                        {
-                            return Response::builder()
-                                .status(StatusCode::BAD_REQUEST)
-                                .body("Please log in with Google".to_string())
-                                .unwrap();
-                        }
-                    };
-
-                    let uid = match get_token_information(token).await
-                    {
-                        Ok(u) => u,
-                        Err(_) =>
-                        {
-                            return Response::builder()
-                                .status(StatusCode::BAD_REQUEST)
-                                .body("Your Google account is not recognisable. Please contact the developers.".to_string())
-                                .unwrap();
-                        }
-                    };
-
-                    let mut full_server = server.lock_with_timeout().await;
-                    let exists = matches!(full_server.ws_server.db.read_user_by_id(&uid), Ok(Some(_)));
-
-                    Response::builder()
-                        .status(if exists { StatusCode::OK } else { StatusCode::NOT_FOUND })
-                        .body("".to_string())
-                        .unwrap()
-                }))
                 .route("/register", axum::routing::post(move
                 |
-                    jar: CookieJar,
-                    State((server, _)): State<(Arc<AsyncMutex<Server>>, Arc<Mutex<Vec<ServerInfo>>>)>,
+                    headers: HeaderMap,
+                    Extension(auth): Extension<Arc<AuthState>>,
                     Json(body): Json<RegistrationInfo>
                 | async move
                 {
-                    if body.name.len() > 18
+                    let name = body.name.trim().to_string();
+                    if name.is_empty() || name.len() > 18
                     {
                         return Response::builder()
                             .status(StatusCode::BAD_REQUEST)
-                            .body("Name is too long.".to_string())
+                            .body("Names must be 1 to 18 characters long.".to_string())
                             .unwrap();
                     }
 
-                    let token = match jar.get("token")
+                    let uid = match current_uid(&auth, &headers).await
                     {
-                        Some(t) => t.value(),
-                        None =>
+                        Ok(Some(uid)) => uid,
+                        Ok(None) =>
                         {
                             return Response::builder()
-                                .status(StatusCode::BAD_REQUEST)
-                                .body("Please log in with Google".to_string())
+                                .status(StatusCode::UNAUTHORIZED)
+                                .body("Please connect a wallet.".to_string())
                                 .unwrap();
                         }
-                    };
-
-                    let uid = match get_token_information(token).await
-                    {
-                        Ok(u) => u,
-                        Err(_) =>
+                        Err(status) =>
                         {
                             return Response::builder()
-                                .status(StatusCode::BAD_REQUEST)
-                                .body("Your Google account is not recognisable. Please contact the developers.".to_string())
+                                .status(status)
+                                .body("Something went wrong. Please try again.".to_string())
                                 .unwrap();
                         }
                     };
 
-                    let mut full_server = server.lock_with_timeout().await;
-                    if matches!(full_server.ws_server.db.read_user_by_name(&body.name), Ok(Some(_)))
-                    {
-                        return Response::builder()
-                            .status(StatusCode::CONFLICT)
-                            .body("".to_string())
-                            .unwrap();
-                    }
-
-                    if let Err(x) = full_server.ws_server.db.create_user(UserData
-                    {
-                        id: uid.clone(),
-                        name: body.name.clone(),
-                        elo: [Glicko2Rating::default(); TankCategories::COUNT - 1]
-                    })
+                    let registered = auth::blocking(&auth, move |pool|
                     {
-                        dbg!(x);
+                        DatabaseContext::register_name(pool, &uid, &name)
+                    }).await;
 
-                        Response::builder()
-                            .status(StatusCode::INTERNAL_SERVER_ERROR)
-                            .body("".to_string())
-                            .unwrap()
-                    }
-                    else
-                    {
-                        Response::builder()
-                            .status(StatusCode::OK)
-                            .body("".to_string())
-                            .unwrap()
-                    }
+                    Response::builder()
+                        .status(match registered
+                        {
+                            Ok(true) => StatusCode::OK,
+                            Ok(false) => StatusCode::CONFLICT,
+                            Err(status) => status,
+                        })
+                        .body("".to_string())
+                        .unwrap()
                 }))
                 .route("/leaderboard", axum::routing::get(move
@@ -837,6 +726,14 @@ impl Server
                         .unwrap()
                 }))              
-                .layer(tower_http::cors::CorsLayer::very_permissive())
-                .layer(axum::middleware::from_fn(auth_middleware))
+                .merge(auth::routes::router())
+                .layer(axum::middleware::from_fn(require_origin))
+                .layer(Extension(auth))
+                .layer(
+                    tower_http::cors::CorsLayer::new()
+                        .allow_origin(allowed_origins)
+                        .allow_methods([Method::GET, Method::POST])
+                        .allow_headers([CONTENT_TYPE])
+                        .allow_credentials(true),
+                )
                 .with_state(server_state);
 
```

- [ ] **Step 6: Remove the Firebase code**

```diff
diff --git a/server/Cargo.toml b/server/Cargo.toml
--- a/server/Cargo.toml
+++ b/server/Cargo.toml
@@ -16,5 +16,5 @@ async-trait = "0.1.77"
 
 axum = { version = "0.7.3", features = ["ws"] }
-axum-extra = { version = "0.9.1", features = ["typed-header", "cookie"] }
+axum-extra = { version = "0.9.1", features = ["typed-header"] }
 hyper = "1.1.0"
 bichannel = { version = "0.0.4", features = ["crossbeam"] }
@@ -24,5 +24,4 @@ tower = "0.4.13"
 tower-http = { version = "0.5.2", features = ["cors"] }
 reqwest = "0.12.4"
-firebase-auth = { version = "0.4.3", features = ["axum"] }
 skillratings = { version = "0.27.0", features = ["serde"] }
 mysql = "25.0.1"
diff --git a/server/src/connection/apis.rs b/server/src/connection/apis.rs
--- a/server/src/connection/apis.rs
+++ b/server/src/connection/apis.rs
@@ -33,38 +33,4 @@ pub async fn safe_get(url: String) -> Result<String, Box<dyn std::error::Error>>
 }
 
-/// FIREBASE API ///
-pub async fn get_token_information(token: &str) -> Result<String, Box<dyn std::error::Error>>
-{
-    let url = format!(
-        "https://identitytoolkit.googleapis.com/v1/accounts:lookup?key={}",
-        env!("FIREBASE_API_KEY")
-    );
-
-    let client = reqwest::Client::new();
-    let response = client
-        .post(url)
-        .header("Content-Type", "application/json")
-        .body(
-            serde_json::json!({
-                "id_token": token
-            })
-            .to_string(),
-        )
-        .send()
-        .await?;
-
-    let body: serde_json::Value = serde_json::from_str(&response.text().await?)?;
-    Ok(body["users"]
-        .as_array()
-        .ok_or("No array")?
-        .first()
-        .ok_or("No first el")?
-        .as_object()
-        .ok_or("No object")?["localId"]
-        .as_str()
-        .ok_or("No local id")?
-        .to_string())
-}
-
 /// DATABASE API ///
 #[derive(Debug, Clone, PartialEq, serde::Deserialize, serde::Serialize)]
@@ -156,29 +122,4 @@ impl DatabaseContext
     }
 
-    pub fn create_user(&self, user_data: UserData) -> Result<UserData, Box<dyn std::error::Error>>
-    {
-        // dbg!("create started!");
-        // let time = Instant::now();
-
-        let elo_json = serde_json::to_string(&user_data.elo)?;
-        let mut conn = self.pool.get_conn()?;
-        conn.exec_drop(
-            r"INSERT INTO USERS (id, name, elo)
-                    VALUES (:id, :name, :elo)
-                    ON DUPLICATE KEY UPDATE
-                    name = VALUES(name),
-                    elo = VALUES(elo)",
-            params! {
-                "id" => user_data.id.clone(),
-                "name" => user_data.name.clone(),
-                "elo" => elo_json
-            },
-        )?;
-
-        // println!("Create time: {:?}", time.elapsed());
-
-        Ok(user_data)
-    }
-
     /// Sets a player's name, creating the player on first registration. Keeps existing ELO.
     /// Returns `false` if another player has the name.
diff --git a/server/src/connection/wss.rs b/server/src/connection/wss.rs
--- a/server/src/connection/wss.rs
+++ b/server/src/connection/wss.rs
@@ -544,5 +544,5 @@ async fn on_message(
                             // {
                             //     needs_close = Some((true, CloseReason(4002, "Guest users are not
-                            // allowed to use VPNs. Please log in with Google or disable the
+                            // allowed to use VPNs. Please connect a wallet or disable the
                             // VPN.".to_string()))); }
                         }
diff --git a/server/src/game/entity/tank_entity.rs b/server/src/game/entity/tank_entity.rs
--- a/server/src/game/entity/tank_entity.rs
+++ b/server/src/game/entity/tank_entity.rs
@@ -249,5 +249,5 @@ pub struct TankEntity
     /// The hardware fingerprint of the player.
     pub fingerprint: String,
-    /// The Google ID of the player.
+    /// The player ID, or an empty string for guests.
     pub uid: String,
     /// Whether or not the player is privileged.
```

- [ ] **Step 7: Update your local settings**

```bash
sed -i.bak '/^FIREBASE_API_KEY/d; /^ALLOWED_ORIGINS/d' server/tokens.txt && rm server/tokens.txt.bak
printf 'ALLOWED_ORIGINS= http://localhost:3000,http://127.0.0.1:3000\n' >> server/tokens.txt
```

- [ ] **Step 8: Run the tests to verify they pass**

Run: `(cd server && cargo test -- --include-ignored)`
Expected: `18 passed`

Run: `grep -rniE "firebase|google" server/src server/Cargo.toml server/Cargo.lock`
Expected: no output

- [ ] **Step 9: Commit**

```bash
git add server && git commit -m "feat: replace Firebase tokens with wallet sessions on the server"
```

### Task 5: Switch the client to wallet login

**Files:**
- Create: `views/ts/auth/wallet.ts`, `e2e/package.json`, `e2e/wallet.test.mjs`
- Delete: `views/ts/auth/firebase.ts`
- Modify: `views/public/index.html`, `views/ts/rendering/elements.ts`, `views/ts/connection/websocket.ts`, `views/ts/entity/base_entity.ts`, `views/ts/const/consts.ts`, `information.txt`, `package.json`, `views/public/client.js` (generated)

**Interfaces:**
- Consumes: the HTTP endpoints from Task 4
- Produces: default export `wallet` with `current_user(): User | null`, `connect(): Promise<void>`, `logout(): Promise<void>`, `refresh(): Promise<void>`, `on_change(callback)`; type `User { uid: string, name: string | null }`; the button ID `wallet-button`

- [ ] **Step 1: Write the browser tests**

Create `e2e/package.json`:

```json
{
  "private": true,
  "type": "module",
  "scripts": {
    "test": "node --test --test-concurrency=4 wallet.test.mjs"
  },
  "devDependencies": {
    "ethers": "^6.13.0",
    "playwright": "^1.50.0"
  }
}
```

Create `e2e/wallet.test.mjs`:

```js
// Browser tests for wallet login. Needs the server on 8081 and the client on 3000.
import assert from "node:assert/strict";
import { after, before, describe, it } from "node:test";
import { randomBytes } from "node:crypto";
import { Wallet } from "ethers";
import { chromium } from "playwright";

const CLIENT = process.env.CLIENT_URL ?? "http://localhost:3000";
const SERVER = "http://127.0.0.1:8081";
const random_name = () => "t" + randomBytes(5).toString("hex");

let browser;
// The production client disconnects browsers that announce they are automated.
before(async () => { browser = await chromium.launch({ args: ["--disable-blink-features=AutomationControlled"] }); });
after(() => browser.close());

/** Opens the game as a new visitor. `sign` replaces the wallet's signing, and `wallet: null` means no wallet. */
async function open({ wallet = Wallet.createRandom(), sign = message => wallet.signMessage(message) } = {})
{
    const context = await browser.newContext();
    const page = await context.newPage();
    page.setDefaultTimeout(10_000);
    const log = { urls: [], bodies: [], errors: [] };
    page.on("request", request => log.urls.push(request.url()));
    page.on("websocket", socket => log.urls.push(socket.url()));
    page.on("pageerror", error => log.errors.push(error.message));
    page.on("response", async response =>
    {
        if (new URL(response.url()).port === "8081") log.bodies.push(await response.text().catch(() => ""));
    });

    await page.addInitScript(() => localStorage.setItem("has_visited", "1"));
    if (wallet)
    {
        await page.exposeFunction("test_wallet", async (method, params) =>
        {
            if (method === "eth_requestAccounts") return [wallet.address];
            const message = Buffer.from(params[0].slice(2), "hex").toString();
            return sign(message);
        });
        await page.addInitScript(() =>
        {
            window.ethereum =
            {
                async request({ method, params })
                {
                    const result = await window.test_wallet(method, params);
                    if (result === "REJECT") throw { code: 4001, message: "User rejected" };
                    return result;
                }
            };
        });
    }

    await page.goto(CLIENT);
    await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});
    await page.locator("#enter").waitFor();
    return { page, context, log, wallet };
}

async function log_in(options)
{
    const session = await open(options);
    const name = random_name();
    await session.page.click("#wallet-button");
    await session.page.fill(".swal2-input", name);
    await session.page.click(".swal2-confirm");
    await session.page.getByText("You have successfully registered.").waitFor();
    await session.page.click(".swal2-confirm");
    await session.page.getByText(`Play as ${name}`).waitFor();
    return { ...session, name };
}

async function spawn(page, name)
{
    await page.fill("#name", name);
    await page.click("#enter");
    await page.locator(".container.show").waitFor({ state: "hidden" });
}

async function player_info(name)
{
    const response = await fetch(`${SERVER}/get_player_info`,
    {
        method: "POST",
        headers: { "Content-Type": "application/json", Origin: CLIENT },
        body: JSON.stringify({ identifier: name, category: "name" })
    });
    assert.equal(response.status, 200);
    return response.json();
}

describe("wallet login", { concurrency: true }, () =>
{
    it("lets guests play but not create sandboxes", async () =>
    {
        const { page, log } = await open({ wallet: null });
        await page.click("#new_server", { force: true });
        assert.equal(await page.locator("#region-selector").count(), 0);
        await spawn(page, "guest");

        await page.reload();
        await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});
        await page.click("#wallet-button");
        await page.getByText("No wallet found.").waitFor();

        assert.deepEqual(log.errors, []);
        assert.deepEqual(log.urls.filter(url => /firebase|identitytoolkit|googletagmanager|google-analytics|scoring.*token=/.test(url)), []);
    });

    it("logs in, survives a reload, creates a sandbox and logs out", async () =>
    {
        const { page, context, log, wallet, name } = await log_in();
        const [cookie] = await context.cookies(CLIENT);
        assert.deepEqual([cookie.name, cookie.httpOnly, cookie.sameSite], ["session", true, "Strict"]);

        await page.reload();
        await page.getByText(`Play as ${name}`).waitFor();
        await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});

        const created = page.waitForResponse(response => response.url().includes("/create_server"));
        await page.click("#new_server");
        await page.click(".swal2-confirm");
        const response = await created;
        assert.equal(response.status(), 200);
        assert.equal((await response.json()).host, (await player_info(name)).id);
        await page.keyboard.press("Escape");

        await page.click("#wallet-button");
        await page.getByText("Play as guest").waitFor();
        assert.equal((await context.cookies(CLIENT)).length, 0);

        // Only the player's own sign-in message may contain their address.
        const leaks = log.bodies.filter(body =>
            body.toLowerCase().includes(wallet.address.toLowerCase()) && !body.includes("wants you to sign in"));
        assert.deepEqual(leaks, []);
        assert.deepEqual(log.errors, []);
    });

    it("explains declined, unsupported and invalid signatures", async () =>
    {
        const other = Wallet.createRandom();
        const cases =
        [
            [() => "REJECT", "Sign-in cancelled."],
            [() => "0x" + "ab".repeat(200), "Smart contract wallets are not supported yet."],
            [message => other.signMessage(message), "Sign-in expired. Please try again."]
        ];
        await Promise.all(cases.map(async ([sign, text]) =>
        {
            const { page } = await open({ sign });
            await page.click("#wallet-button");
            await page.getByText(text).waitFor();
            assert.equal(await page.locator("#wallet-button").innerText(), "Connect wallet");
        }));
    });

    it("plays a 1v1 and changes both ELO ratings", { timeout: 150_000 }, async () =>
    {
        const players = await Promise.all([log_in(), log_in()]);
        const before = await Promise.all(players.map(({ name }) => player_info(name)));

        for (const { page, name } of players)
        {
            await page.locator("[id='1v1']").click();
            await page.locator("#close").click({ timeout: 3_000 }).catch(() => {});
            await page.fill("#name", name);
            await page.click("#enter");
        }
        await Promise.all(players.map(async ({ page, name }) =>
        {
            await page.getByText("Match found!").waitFor({ timeout: 20_000 });
            await page.waitForTimeout(1_000);
            await spawn(page, name);
        }));

        // Leaving forfeits the match after about a minute.
        await players[1].context.close();
        const changed = async index =>
            JSON.stringify((await player_info(players[index].name)).elo) !== JSON.stringify(before[index].elo);
        for (let i = 0; i < 100 && !(await changed(0) && await changed(1)); i++)
            await new Promise(resolve => setTimeout(resolve, 1_000));
        assert.ok(await changed(0), "the winner's ELO did not change");
        assert.ok(await changed(1), "the loser's ELO did not change");
    });
});
```

- [ ] **Step 2: Run the tests to verify they fail**

Start the server and the existing client in two terminals. Check the address `serve` prints: if port 3000 is taken, it silently uses another one.

```bash
(cd server && cargo run --release)
```

```bash
npm run serve
```

Then run:

```bash
(cd e2e && npm install && npx playwright install chromium && npm test)
```

Expected: 4 failures, because `#wallet-button` does not exist

- [ ] **Step 3: Add the wallet module**

Delete `views/ts/auth/firebase.ts` and create `views/ts/auth/wallet.ts`:

```ts
import { SERVER_URLS } from "../const/consts";

/** A logged-in player. `name` is null until they register one. */
export interface User { uid: string, name: string | null }

/** The part of an EIP-1193 wallet that login uses. */
interface WalletProvider
{
    request(args: { method: string, params?: unknown[] }): Promise<any>;
}

/** A wallet that announced itself through EIP-6963. */
interface AnnouncedWallet
{
    info: { uuid: string, name: string };
    provider: WalletProvider;
}

type Listener = (user: User | null) => void;

/** "0x" and 65 bytes. Smart contract wallets return other lengths. */
const SIGNATURE_LENGTH: number = 132;
/** The EIP-1193 error code for a request the player declined. */
const REJECTED: number = 4001;

const API_URL: string = SERVER_URLS.nyc.replace("wss", "https").replace("ws", "http");

const wallets: Map<string, AnnouncedWallet> = new Map();
let user: User | null = null;
let listener: Listener = () => {};

window.addEventListener("eip6963:announceProvider", (event: any) =>
{
    wallets.set(event.detail.info.uuid, event.detail);
});
window.dispatchEvent(new Event("eip6963:requestProvider"));

function post(path: string, body: object): Promise<Response>
{
    return fetch(API_URL + path,
    {
        method: "POST",
        credentials: "include",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body)
    });
}

function set_user(new_user: User | null): void
{
    user = new_user;
    listener(user);
}

/** Lets the player pick a wallet if they have several. Returns null if they cancel. */
async function choose_provider(): Promise<WalletProvider | null>
{
    const announced = [...wallets.values()];
    if (announced.length === 0)
    {
        /** @ts-ignore */
        if (window.ethereum) return window.ethereum;
        throw new Error("No wallet found. Install a browser wallet, or open this page in your wallet app's browser.");
    }
    if (announced.length === 1) return announced[0].provider;

    /** @ts-ignore */
    const choice = await window.Swal.fire({
        title: "Choose a wallet",
        input: "select",
        inputOptions: new Map(announced.map(wallet => [wallet.info.uuid, wallet.info.name])),
        showCancelButton: true
    });
    return wallets.get(choice.value)?.provider ?? null;
}

async function sign_in(provider: WalletProvider): Promise<User>
{
    const [address] = await provider.request({ method: "eth_requestAccounts" });

    const challenge = await post("/auth/nonce", { address });
    if (!challenge.ok) throw new Error(await challenge.text() || "Could not start the login.");
    const { nonce, message } = await challenge.json();

    const hex = [...new TextEncoder().encode(message)].map(byte => byte.toString(16).padStart(2, "0")).join("");
    const signature: string = await provider.request({ method: "personal_sign", params: ["0x" + hex, address] });
    if (signature.length !== SIGNATURE_LENGTH) throw new Error("Smart contract wallets are not supported yet.");

    const verified = await post("/auth/verify", { nonce, signature });
    if (verified.status === 401) throw new Error("Sign-in expired. Please try again.");
    if (!verified.ok) throw new Error("Could not log in. Please try again.");
    return verified.json();
}

const wallet =
{
    /** The logged-in player, or null for guests. */
    current_user: (): User | null => user,

    /** Logs in with a browser wallet. Throws an error whose message can be shown to the player. */
    async connect(): Promise<void>
    {
        const provider = await choose_provider();
        if (!provider) return;

        try
        {
            set_user(await sign_in(provider));
        }
        catch (error: any)
        {
            throw error?.code === REJECTED ? new Error("Sign-in cancelled.") : error;
        }
    },

    async logout(): Promise<void>
    {
        const response = await post("/auth/logout", {});
        if (!response.ok) throw new Error("Could not log out. Please try again.");
        set_user(null);
    },

    /** Loads the player from the session cookie. Falls back to guest if the server is unreachable. */
    async refresh(): Promise<void>
    {
        let restored: User | null = null;
        try
        {
            const response = await fetch(API_URL + "/auth/me", { credentials: "include" });
            if (response.ok) restored = await response.json();
        }
        catch (_) {}
        set_user(restored);
    },

    /** Sets the function called after every login, logout and refresh. */
    on_change(callback: Listener): void
    {
        listener = callback;
    }
};

export default wallet;
```

- [ ] **Step 4: Edit `views/public/index.html`**

1. Delete the whole `<script type="module">` block that imports Firebase (lines 13-44).
2. Delete the Google Analytics tags directly after `<body>`: the `googletagmanager.com` script and the inline script that defines `gtag`.
3. On the login button, change `id="google-signin"` to `id="wallet-button"` and its text from `Sign in with Google` to `Connect wallet`.

- [ ] **Step 5: Use the wallet module**

```diff
diff --git a/information.txt b/information.txt
--- a/information.txt
+++ b/information.txt
@@ -15,5 +15,5 @@ Controls
 - Press ; to enable godmode (in permissive lobbies).
 - You may upgrade your stats by pressing digits.
-- Press the Social button to join/create clans (if you are logged in via Google).
+- Press the Social button to join/create clans (no login needed).
 - Press Settings to change your theme.
 
diff --git a/package.json b/package.json
--- a/package.json
+++ b/package.json
@@ -20,5 +20,4 @@
     "dotenv": "^16.3.1",
     "esprima": "^4.0.1",
-    "firebase": "^10.11.0",
     "google-closure-compiler": "^20240317.0.0",
     "js-confuser": "^1.7.1",
diff --git a/views/ts/connection/websocket.ts b/views/ts/connection/websocket.ts
--- a/views/ts/connection/websocket.ts
+++ b/views/ts/connection/websocket.ts
@@ -1,3 +1,3 @@
-import firebase from "../auth/firebase";
+import wallet from "../auth/wallet";
 import Client from "../client";
 import { IS_PROD, PROTIPS, SERVER_URLS } from "../const/consts";
@@ -8,6 +8,4 @@ import PacketHandler from "./packets";
 import SwiftStream from "./stream";
 
-const { auth } = firebase;
-
 const MAX_RETRIES: number = 5;
 
@@ -79,5 +77,6 @@ export default class WebSocketManager
     public get is_host()
     {
-        return auth.currentUser?.uid && this.current_server?.host == auth.currentUser?.uid;
+        const uid = wallet.current_user()?.uid;
+        return uid && this.current_server?.host == uid;
     }
 
@@ -287,5 +286,5 @@ export default class WebSocketManager
         if (this.client.polyfight_elements) this.notify_disconnected("Connecting to server...");
         
-        this.polyfight_connection = new WebSocket(url + `&token=${auth.currentUser?.accessToken || "undefined"}`);
+        this.polyfight_connection = new WebSocket(url);
         // this.polyfight_connection = new WebSocket(url, undefined);
         this.polyfight_connection.binaryType = "arraybuffer";
diff --git a/views/ts/const/consts.ts b/views/ts/const/consts.ts
--- a/views/ts/const/consts.ts
+++ b/views/ts/const/consts.ts
@@ -7,6 +7,6 @@ const IS_LOCAL: boolean = ["localhost", "127.0.0.1"].includes(window.location.ho
 export const SERVER_URLS: { [key: string]: any } = IS_LOCAL ?
 {
-    nyc: "ws://localhost:8081",
-    fra: "ws://localhost:8081",
+    nyc: `ws://${window.location.hostname}:8081`,
+    fra: `ws://${window.location.hostname}:8081`,
 } :
 {
diff --git a/views/ts/entity/base_entity.ts b/views/ts/entity/base_entity.ts
--- a/views/ts/entity/base_entity.ts
+++ b/views/ts/entity/base_entity.ts
@@ -13,6 +13,4 @@ import ShapeEntity from "./shape_entity";
 import TankEntity from "./tank_entity";
 
-import firebase from "../auth/firebase";
-const { app, auth, provider, GoogleAuthProvider, onAuthStateChanged, signInWithPopup, signOut } = firebase;
 
 /** A class representing a the base entity. */
diff --git a/views/ts/rendering/elements.ts b/views/ts/rendering/elements.ts
--- a/views/ts/rendering/elements.ts
+++ b/views/ts/rendering/elements.ts
@@ -7,10 +7,9 @@ import Vector from "../utils/vector";
 
 import theme from "../const/default_theme";
-import firebase from "../auth/firebase";
+import wallet, { User } from "../auth/wallet";
 import Colour from "../utils/color";
 import { TANK_DEFS } from "../const/tankdefs";
 import SwiftStream from "../connection/stream";
 import { constrain, normalise_angle, sleep } from "../utils/functions";
-const { app, auth, provider, GoogleAuthProvider, onAuthStateChanged, signInWithPopup, signOut } = firebase;
 
 /** A representation of the HTML elements created. */
@@ -35,6 +34,6 @@ export default class Elements
     /** The play button element. */
     public readonly play_button: HTMLButtonElement = document.getElementById("enter")! as HTMLButtonElement;
-    /** The sign in with Google button. */
-    public readonly google_signin: HTMLButtonElement = document.getElementById("google-signin")! as HTMLButtonElement;
+    /** The wallet login and logout button. */
+    public readonly wallet_button: HTMLButtonElement = document.getElementById("wallet-button")! as HTMLButtonElement;
     
     /** The clan button element. */
@@ -401,5 +400,5 @@ export default class Elements
             }
             
-            this.play_button.innerText = `Play as ${auth.currentUser.displayName || "guest"}`;
+            this.play_button.innerText = `Play as ${wallet.current_user()?.name || "guest"}`;
 
             this.scoring.classList.add("selected");
@@ -455,4 +454,5 @@ export default class Elements
             const server_info = await (await fetch(url,
             {
+                method: "POST",
                 credentials: "include",
             })).text();
@@ -1410,81 +1410,35 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
         });
 
-        this.google_signin.addEventListener("click", () =>
+        this.wallet_button.addEventListener("click", async () =>
         {
-            if (this.google_signin.innerText == "Sign out")
+            this.wallet_button.disabled = true;
+            try
             {
-                signOut(auth)
-                    .then(() => (this.google_signin.innerText = "Sign in with Google"))
-                    .catch((error: any) => alert("Uh oh! Something went wrong. " + error.message + ` [${error.code}]`));
+                if (wallet.current_user()) await wallet.logout();
+                else await wallet.connect();
             }
-            else
+            catch (error: any)
             {
-                signInWithPopup(auth, provider)
-                    .catch((error: any) => alert("Uh oh! Something went wrong. " + error.message + ` [${error.code}]`));
+                /** @ts-ignore */
+                window.Swal.fire({ icon: "error", title: "Error", text: error.message });
             }
+            this.wallet_button.disabled = false;
         });
 
-        let initial = false;
-        onAuthStateChanged(auth, async (user: any) =>
+        wallet.on_change((user: User | null) =>
         {
-            if (!initial)
-            {
-                this.reload_servers();
-                initial = true;
-            }
-
-            if (user)
-            {
-                document.cookie = `token=${await user.getIdToken()}; expires=Fri, 31 Dec 9999 23:59:59 GMT; path=/;`;
-
-                this.new_server.classList.remove("disabled");
-                // delete this.new_server.dataset.tooltip;
-                this.new_server.onclick = null;
-                this.ranked.onclick = this.ranked_onclick.bind(this, false);
-
-                this.clan_button.classList.remove("disabled");
-                this.google_signin.innerText = "Sign out";
-                this.play_button.innerText = "Play as " + user.displayName;
-
-
-                fetch(`${SERVER_URLS[this.client.polyfight_connection.preferred_region].replace("wss", "https").replace("ws", "http")}/is_registered`,
-                {
-                    method: "GET",
-                    credentials: "include"
-                })
-                    .then(async r =>
-                    {
-                        if (r.status == 400)
-                        {
-                            const message = await r.text();
-
-                            /** @ts-ignore */
-                            await window.Swal.fire({
-                                icon: "error",
-                                title: "Error",
-                                text: message
-                            });
-                        }
-                        else if (r.status == 404)
-                        {
-                            await this.choose_name();
-                        }
-                    })
-            }
-            else
-            {
-                document.cookie = "";
+            // Reconnects, so the game connection uses the new identity.
+            this.reload_servers();
 
-                this.new_server.classList.add("disabled");
-                // this.new_server.dataset.tooltip = "Log into Google to create a new server.";
-                this.new_server.onclick = this.new_server_on_click.bind(this);
-                this.ranked.onclick = this.ranked_onclick.bind(this, true);
+            this.clan_button.classList.remove("disabled");
+            this.new_server.classList.toggle("disabled", !user);
+            this.new_server.onclick = user ? null : this.new_server_on_click.bind(this);
+            this.ranked.onclick = this.ranked_onclick.bind(this, !user);
+            this.wallet_button.innerText = user ? "Log out" : "Connect wallet";
+            this.play_button.innerText = `Play as ${user?.name || "guest"}`;
 
-                this.clan_button.classList.remove("disabled");
-                // this.clan_button.classList.add("disabled");
-                this.google_signin.innerText = "Sign in with Google";
-                this.play_button.innerText = "Play as guest";
-            };
+            if (user && !user.name) this.choose_name();
         });
+        wallet.refresh();
 
         this.client.polyfight_canvas.minimap_canvas.addEventListener("click", () =>
@@ -2263,4 +2217,5 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
             }
         });
+        if (!name.value) return;
 
         fetch(`${SERVER_URLS[this.client.polyfight_connection.preferred_region].replace("wss", "https").replace("ws", "http")}/register`,
@@ -2294,4 +2249,5 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
                         text: "You have successfully registered."
                     });
+                    await wallet.refresh();
                 }
             });
@@ -2452,5 +2408,5 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
         
         /** @ts-ignore */
-        const fetch_data = window.fetch_data = async (identifier = auth.currentUser.uid) =>
+        const fetch_data = window.fetch_data = async (identifier = wallet.current_user()?.uid ?? "") =>
         {
             this.stats_leaderboard_categories.innerHTML = "<span class='stroke' style='font-size: 36px;'>Loading, please wait...</span>";
@@ -2460,5 +2416,5 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
                 method: "POST",
                 headers: { "Content-Type": "application/json" },
-                body: JSON.stringify({ identifier, category: identifier == auth.currentUser.uid ? "uid" : "name" })
+                body: JSON.stringify({ identifier, category: identifier == wallet.current_user()?.uid ? "uid" : "name" })
             })
                 .then(r =>
@@ -2681,11 +2637,5 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
     private clan_button_on_click(): void
     {
-        /*const user = auth.currentUser;
-        if (user == null)
-        {
-            this.client.polyfight_canvas.add_notification({ message: "You must be signed in via Google to join a clan.", r: 255, g: 0, b: 0 });
-            return;
-        }
-        else */if (this.clan_button.classList.contains("disabled"))
+        if (this.clan_button.classList.contains("disabled"))
         {
             this.client.polyfight_canvas.add_notification({ message: "Clans are not available in this gamemode.", r: 255, g: 0, b: 0 });
@@ -2763,5 +2713,5 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
     private new_server_on_click(): void
     {
-        this.client.polyfight_canvas.add_notification({ message: "Log into Google to create a new server.", r: 255, g: 0, b: 0 });
+        this.client.polyfight_canvas.add_notification({ message: "Connect a wallet to create a new server.", r: 255, g: 0, b: 0 });
     };
 
@@ -2770,5 +2720,5 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
         if (disabled)
         {
-            this.client.polyfight_canvas.add_notification({ message: "Log into Google to play in 1v1 modes.", r: 255, g: 0, b: 0 });
+            this.client.polyfight_canvas.add_notification({ message: "Connect a wallet to play in 1v1 modes.", r: 255, g: 0, b: 0 });
         }
         else
```

- [ ] **Step 6: Rebuild the client**

```bash
npm install --legacy-peer-deps && PROD=false npm run build
```

Expected: `compiled with` warnings only, no `ERROR`

Run: `grep -rniE "firebase|googletagmanager|gtag|google-signin" views/ts views/public/index.html package.json`
Expected: no output

- [ ] **Step 7: Run the browser tests to verify they pass**

With the server and `npm run serve` still running:

Run: `(cd e2e && npm test)`
Expected: 4 tests pass in about 90 seconds. The 1v1 test waits for a forfeit.

- [ ] **Step 8: Commit**

```bash
git add -A && git commit -m "feat: log in with a browser wallet and remove Firebase and analytics"
```

### Task 6: Check the production client and update the guide

**Files:**
- Modify: `docs/LOCAL_SETUP.md`

**Interfaces:**
- Consumes: the finished server, client and browser tests
- Produces: setup, test and deployment instructions

The production build renames properties, which can break calls to wallets and JSON fields even when the development build works.

- [ ] **Step 1: Make a production client in a temporary copy**

This does not touch the version numbers or the built client in the repository.

```bash
PROD_COPY=$(mktemp -d)
rsync -a --exclude node_modules --exclude .git --exclude server --exclude e2e ./ "$PROD_COPY/"
ln -s "$PWD/node_modules" "$PROD_COPY/node_modules"
sed -i.bak 's/IS_PROD: boolean = false/IS_PROD: boolean = true/' "$PROD_COPY/views/ts/const/consts.ts"
(cd "$PROD_COPY" && PROD=true npm run build)
```

Expected: `OBFUSCATING DONE!`

- [ ] **Step 2: Run the browser tests against it**

Stop the development client on port 3000, serve the copy there instead and check that it printed port 3000:

```bash
(cd "$PROD_COPY" && npx serve views/public --no-clipboard -l 3000)
```

Run: `(cd e2e && npm test)`
Expected: 4 tests pass

- [ ] **Step 3: Update the guide**

````diff
diff --git a/docs/LOCAL_SETUP.md b/docs/LOCAL_SETUP.md
--- a/docs/LOCAL_SETUP.md
+++ b/docs/LOCAL_SETUP.md
@@ -38,10 +38,10 @@ cat > server/tokens.txt <<'EOF'
 MYSQL_IP= 127.0.0.1:3306
 MYSQL_PASSWORD= localdev
-FIREBASE_API_KEY= placeholder
+ALLOWED_ORIGINS= http://localhost:3000,http://127.0.0.1:3000
 PROXY_API_KEY= placeholder
 EOF
 ```
 
-Keep the `KEY= value` format, including the space after `=`. The file is gitignored; never commit real keys. Placeholders are enough for guest play.
+Keep the `KEY= value` format, including the space after `=`. The file is gitignored; never commit real keys. `ALLOWED_ORIGINS` lists the sites players may log in from, separated by commas.
 
 ### 3. Install client dependencies
@@ -75,5 +75,17 @@ Open <http://localhost:3000>. After changing client code, rebuild and refresh. A
 ## Test
 
-There are no automated tests, so use these checks.
+### Automated tests
+
+The server tests need the MySQL container. They use a separate `polyfight_test` database.
+
+```sh
+(cd server && cargo test --locked -- --include-ignored)
+```
+
+The browser tests need the server and client running. They use throwaway wallets and take about 90 seconds, because the 1v1 test waits for a forfeit.
+
+```sh
+(cd e2e && npm install && npx playwright install chromium && npm test)
+```
 
 ### API
@@ -97,9 +109,14 @@ Both should return `200`. `/servers` should list one `FFA` server.
 For multiplayer, open a second browser window and join with another name.
 
-### What needs real credentials
+### Wallet login
+
+1. Install a browser wallet such as MetaMask. An empty account is enough; logging in is free.
+2. Click **Connect wallet**, approve the connection and sign the message.
+3. Choose a player name. The button changes to **Log out**, and **New** can now create a sandbox.
+4. Reload the page. You should still be logged in.
 
-Google login, creating sandboxes, 1v1 and ELO need a real `FIREBASE_API_KEY` for the Firebase project configured in `views/public/index.html`, with `localhost` as an authorized domain. These have not been tested locally.
+To try a 1v1 by hand, log in with a different wallet in a second browser profile.
 
-The wallet, escrow and payout features described in the README are not in this repository.
+The escrow and payout features described in the README are not in this repository.
 
 ## Troubleshooting
@@ -113,4 +130,5 @@ The wallet, escrow and payout features described in the README are not in this r
 | npm `ERESOLVE` error | Use `--legacy-peer-deps`. |
 | Client stays on "Connecting..." | Check that the server is running, you opened `localhost` or `127.0.0.1` (not a LAN address), and the client was rebuilt. |
+| `403` "This origin is not allowed." | Add the exact address in the browser bar (scheme, host and port) to `ALLOWED_ORIGINS` in `server/tokens.txt`, then restart the server. |
 | A script gets `ECONNREFUSED ::1:8081` | The server listens on IPv4 only. Use `127.0.0.1`. |
 
@@ -127,5 +145,7 @@ To delete the local database as well, run `docker rm tankwager-mysql`.
 ## Before deploying
 
-- Set `PRODUCTION` to `true` in `server/src/utils/config.rs`. It selects the `polyfight_prod` database and reads client IPs from Cloudflare's `cf-connecting-ip` header; game connections without that header fail.
+- Set `PRODUCTION` to `true` in `server/src/utils/config.rs`. It selects the `polyfight_prod` database and restricts login cookies to HTTPS.
+- Set `ALLOWED_ORIGINS` to your site, for example `https://play.example`, with no local addresses.
+- Run the reverse proxy on the same machine and have it set `X-Real-IP` to the client address, replacing any value the client sent. Block port 8081 in the firewall, because the server listens on all interfaces.
 - The server port changed from 8080 to 8081. Update the reverse proxy or change `PORT` back.
 - Build the client with `PROD=true`.
````

- [ ] **Step 4: Run the server tests with the command from the guide**

Run: `(cd server && cargo test --locked -- --include-ignored)`
Expected: `18 passed`

- [ ] **Step 5: Commit, then stop the local services**

```bash
git add docs && git commit -m "docs: cover wallet login, tests and production settings"
docker stop tankwager-mysql
```

Stop the server and client with Ctrl+C.
