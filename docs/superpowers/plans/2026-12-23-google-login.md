# Google Login Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add Google sign-in next to wallet login, let players link the two, and keep players without a wallet in the arena.

**Architecture:** The server verifies Google's signed ID tokens itself and issues the same session cookie as wallet login. An account holds an optional wallet and an optional Google ID, and linking merges the two inside one database transaction. Every session lookup reports whether the account has a wallet, and the server uses that to guard everything beyond the arena.

**Tech Stack:** Rust (axum 0.7, mysql 25, jsonwebtoken 9.3.0, reqwest), TypeScript with webpack, Google Identity Services, Playwright.

**Spec:** `docs/superpowers/specs/2026-12-23-google-login-design.md`

**How this plan was checked:** the code was built as a prototype outside the repository. Each server task passed its tests in order, and all 7 browser tests passed on the development and the obfuscated production build. Google was simulated, so one real Google login still has to be tried by hand.

## Global Constraints

- Work on the `wallet-login` branch.
- Rust stays on `nightly-2024-07-20`. Never run a bare `cargo update`, and use `--locked` when testing. Newer crates need edition 2024 and do not build.
- A player without a wallet can only play in the arena: a server without a host that is not a ranked match.
- An account has at most one wallet and one Google login. Only accounts without a wallet are ever deleted.
- Wallet addresses and Google IDs are never sent to clients. Only Google's `sub` is stored.
- Google codes expire after 5 minutes, work once, and have their own limit of 10,000.
- Google login is off when `GOOGLE_CLIENT_ID` is missing or empty. `GOOGLE_KEYS_URL` is ignored in production.
- Google's script is loaded only when a player opens the Google dialog.
- Do not commit `server/tokens.txt` or `e2e/test-key.pem`.
- Run every command from the repository root. Apply `diff` blocks exactly; line numbers assume the earlier tasks are done.

## Files

| File | Responsibility |
|---|---|
| `server/src/auth/google.rs` | Token verification and Google's key cache |
| `server/src/auth/account.rs` | Finding, creating and linking accounts |
| `server/src/auth/challenge.rs` | Single-use codes for both login methods |
| `server/src/auth/session.rs` | Sessions, now with `has_wallet` |
| `server/src/auth/routes.rs` | Google endpoints and linking |
| `server/src/auth/mod.rs` | `require_wallet` and optional settings |
| `server/src/server.rs` | Applies the access rules |
| `views/ts/auth/session.ts` | The signed-in player and session calls |
| `views/ts/auth/google.ts`, `wallet.ts` | One login method each |

---

### Task 1: Verify Google tokens

**Files:**
- Modify: `server/Cargo.toml`, `server/Cargo.lock`, `server/src/auth/mod.rs`, `server/src/auth/challenge.rs`
- Create: `server/src/auth/google.rs` (with tests)

**Interfaces:**
- Consumes: `random_hex` and `checksum_address` from the wallet work
- Produces: `Pending<T>` (implements `Default`) with `issue(&mut self, now: Instant, create: impl FnOnce(&str) -> T) -> Option<String>` and `consume(&mut self, nonce: &str, now: Instant) -> Option<T>`; `Google::new(client_id: String, keys_url: String)`, public fields `client_id` and `nonces: Mutex<Pending<()>>`, and `log_in(&self, token: &str) -> Result<String, StatusCode>` returning Google's account ID; `google::KEYS_URL`; `optional_setting(contents: &str, key: &str) -> Option<String>`; test helpers `google::tests::{google_token(sub, nonce) -> String, test_google() -> Google}`

- [ ] **Step 1: Add the crates**

```diff
diff --git a/server/Cargo.toml b/server/Cargo.toml
--- a/server/Cargo.toml
+++ b/server/Cargo.toml
@@ -29,8 +29,12 @@ chrono = "0.4.38"
 hex = "0.4.3"
 k256 = { version = "=0.13.4", default-features = false, features = ["ecdsa", "std"] }
+jsonwebtoken = "=9.3.0"
 sha2 = "0.10.8"
 sha3 = "=0.10.8"
 eliza = { git = "https://github.com/Altanis/eliza-rs" }
 
+[dev-dependencies]
+base64 = "0.22"
+
 [[bin]]
 name = "polyfight"
```

Their newest helper crates do not build on the pinned Rust. The first commit on this branch still has versions that do, from the old Firebase code, so copy those entries:

```bash
(cd server && git show 2c0b484:server/Cargo.lock | awk -v RS= -v ORS='\n\n' '/name = "(jsonwebtoken|ring|simple_asn1|spin|untrusted)"\n/' >> Cargo.lock && cargo update -w)
git diff server/Cargo.lock | grep '^[+-]name'
```

Expected: only `jsonwebtoken`, `ring`, `simple_asn1`, `spin` and `untrusted` are added

- [ ] **Step 2: Write the failing tests**

In `server/src/auth/mod.rs`, add `pub mod google;` below `pub mod challenge;` and append:

```rust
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
```

Create `server/src/auth/google.rs` with only its tests:

```rust
#[cfg(test)]
pub mod tests
{
    use super::*;
    use base64::{
        prelude::BASE64_URL_SAFE_NO_PAD,
        Engine,
    };
    use jsonwebtoken::{
        encode,
        EncodingKey,
        Header,
    };
    use serde_json::{
        json,
        Value,
    };
    use std::{
        io::Write,
        process::{
            Command,
            Stdio,
        },
        sync::LazyLock,
    };

    pub const CLIENT_ID: &str = "test.apps.googleusercontent.com";

    fn openssl(args: &[&str], input: &[u8]) -> Vec<u8>
    {
        let mut child = Command::new("openssl")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("The tests need the openssl command.");
        child.stdin.take().unwrap().write_all(input).unwrap();
        child.wait_with_output().unwrap().stdout
    }

    /// A private key generated for this test run, and its public key set.
    static KEY: LazyLock<(EncodingKey, JwkSet)> = LazyLock::new(|| {
        let pem = openssl(&["genrsa", "2048"], b"");
        let modulus = String::from_utf8(openssl(&["rsa", "-noout", "-modulus"], &pem)).unwrap();
        let modulus = hex::decode(modulus.trim().strip_prefix("Modulus=").unwrap()).unwrap();
        let keys = json!({ "keys": [{
            "kty": "RSA", "alg": "RS256", "use": "sig", "kid": "test", "e": "AQAB",
            "n": BASE64_URL_SAFE_NO_PAD.encode(modulus),
        }] });
        (
            EncodingKey::from_rsa_pem(&pem).unwrap(),
            serde_json::from_value(keys).unwrap(),
        )
    });

    fn claims(nonce: &str) -> Value
    {
        json!({
            "iss": ISSUERS[0], "aud": CLIENT_ID, "sub": "12345", "nonce": nonce,
            "exp": chrono::Utc::now().timestamp() + 600,
        })
    }

    fn signed(claims: &Value, key_id: &str) -> String
    {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(key_id.to_string());
        encode(&header, claims, &KEY.0).unwrap()
    }

    /// A token as Google would issue it.
    pub fn google_token(sub: &str, nonce: &str) -> String
    {
        let mut claims = claims(nonce);
        claims["sub"] = json!(sub);
        signed(&claims, "test")
    }

    /// Google login with the test key already cached, so nothing is fetched.
    pub fn test_google() -> Google
    {
        let mut google = Google::new(CLIENT_ID.to_string(), "http://127.0.0.1:1".to_string());
        google.cache = AsyncMutex::new(KeyCache {
            keys: Some(KEY.1.clone()),
            expires: Some(Instant::now() + DEFAULT_KEY_LIFETIME),
            last_attempt: Some(Instant::now()),
        });
        google
    }

    #[test]
    fn valid_tokens_pass()
    {
        let expected = Claims {
            sub: "12345".to_string(),
            nonce: "n".to_string(),
        };
        for issuer in ISSUERS {
            let mut claims = claims("n");
            claims["iss"] = json!(issuer);
            let token = signed(&claims, "test");
            assert_eq!(verify_token(&token, &KEY.1, CLIENT_ID).as_ref(), Ok(&expected));
        }
    }

    #[test]
    fn wrong_claims_are_rejected()
    {
        let past = chrono::Utc::now().timestamp() - 120;
        for (field, value) in [
            ("iss", json!("https://evil.example")),
            ("aud", json!("other.apps.googleusercontent.com")),
            ("exp", json!(past)),
            ("iss", Value::Null),
            ("aud", Value::Null),
            ("exp", Value::Null),
            ("nonce", Value::Null),
        ] {
            let mut claims = claims("n");
            if value.is_null() {
                claims.as_object_mut().unwrap().remove(field);
            } else {
                claims[field] = value.clone();
            }
            let result = verify_token(&signed(&claims, "test"), &KEY.1, CLIENT_ID);
            assert_eq!(result, Err(TokenError::Invalid), "{field} = {value}");
        }
    }

    #[test]
    fn forged_tokens_are_rejected()
    {
        let token = signed(&claims("n"), "test");
        let (content, _) = token.rsplit_once('.').unwrap();
        let other = signed(&claims("other"), "test");
        let forged = format!("{content}.{}", other.rsplit_once('.').unwrap().1);
        assert_eq!(verify_token(&forged, &KEY.1, CLIENT_ID), Err(TokenError::Invalid));

        // A token signed with a shared secret instead of Google's private key.
        let mut header = Header::new(Algorithm::HS256);
        header.kid = Some("test".to_string());
        let hmac = encode(&header, &claims("n"), &EncodingKey::from_secret(b"x")).unwrap();
        assert_eq!(verify_token(&hmac, &KEY.1, CLIENT_ID), Err(TokenError::Invalid));

        let unknown = signed(&claims("n"), "rotated");
        assert_eq!(verify_token(&unknown, &KEY.1, CLIENT_ID), Err(TokenError::UnknownKey));
        assert_eq!(verify_token("garbage", &KEY.1, CLIENT_ID), Err(TokenError::Invalid));
    }

    #[test]
    fn keys_are_refreshed_when_needed_but_not_too_often()
    {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut cache = KeyCache::default();
        assert!(cache.should_fetch(start, false));

        // A failed first attempt is retried after a short delay.
        cache.last_attempt = Some(start);
        assert!(!cache.should_fetch(at(4), false));
        assert!(cache.should_fetch(at(5), false));

        cache.keys = Some(KEY.1.clone());
        cache.expires = Some(at(3600));
        assert!(!cache.should_fetch(at(100), false));
        assert!(!cache.should_fetch(at(59), true));
        assert!(cache.should_fetch(at(60), true));
        assert!(cache.should_fetch(at(3600), false));

        assert_eq!(max_age("public, max-age=19204, no-transform"), Some(Duration::from_secs(19204)));
        assert_eq!(max_age("no-store"), None);
    }

    #[tokio::test]
    async fn unreachable_keys_are_reported()
    {
        let google = Google::new(CLIENT_ID.to_string(), "http://127.0.0.1:1".to_string());
        let result = google.log_in(&google_token("1", "n")).await;
        assert_eq!(result, Err(StatusCode::SERVICE_UNAVAILABLE));
    }
}
```

- [ ] **Step 3: Run the tests to verify they fail**

Run: `docker start tankwager-mysql && (cd server && cargo test --locked -- --include-ignored)`
Expected: compile errors such as ``cannot find function `verify_token` in this scope``

- [ ] **Step 4: Share the single-use code store**

`ChallengeStore` keeps its interface, so its tests stay unchanged.

```diff
diff --git a/server/src/auth/challenge.rs b/server/src/auth/challenge.rs
--- a/server/src/auth/challenge.rs
+++ b/server/src/auth/challenge.rs
@@ -22,4 +22,50 @@ pub const MAX_CHALLENGES: usize = 10_000;
 const CHAIN_ID: u32 = 8453;
 
+/// Values waiting to be claimed once, keyed by nonce.
+pub struct Pending<T>
+{
+    entries: HashMap<String, (T, Instant)>,
+}
+
+impl<T> Default for Pending<T>
+{
+    fn default() -> Self
+    {
+        Pending {
+            entries: HashMap::new(),
+        }
+    }
+}
+
+impl<T> Pending<T>
+{
+    /// Stores the value `create` builds for a new nonce, and returns the nonce.
+    /// Returns `None` if too many logins are pending.
+    pub fn issue(&mut self, now: Instant, create: impl FnOnce(&str) -> T) -> Option<String>
+    {
+        if self.entries.len() >= MAX_CHALLENGES {
+            self.entries.retain(|_, (_, expires)| *expires > now);
+            if self.entries.len() >= MAX_CHALLENGES {
+                return None;
+            }
+        }
+
+        let nonce = random_hex::<16>();
+        let value = create(&nonce);
+        self.entries
+            .insert(nonce.clone(), (value, now + CHALLENGE_LIFETIME));
+        Some(nonce)
+    }
+
+    /// Removes a value, so each nonce works at most once.
+    pub fn consume(&mut self, nonce: &str, now: Instant) -> Option<T>
+    {
+        self.entries
+            .remove(nonce)
+            .filter(|(_, expires)| *expires > now)
+            .map(|(value, _)| value)
+    }
+}
+
 /// A sign-in message waiting for its signature.
 pub struct Challenge
@@ -28,12 +74,11 @@ pub struct Challenge
     pub address: String,
     pub message: String,
-    expires: Instant,
 }
 
-/// Pending sign-in messages, keyed by nonce.
+/// Pending wallet sign-in messages.
 #[derive(Default)]
 pub struct ChallengeStore
 {
-    entries: HashMap<String, Challenge>,
+    pending: Pending<Challenge>,
 }
 
@@ -50,38 +95,28 @@ impl ChallengeStore
     ) -> Option<(String, String)>
     {
-        if self.entries.len() >= MAX_CHALLENGES {
-            self.entries.retain(|_, challenge| challenge.expires > now);
-            if self.entries.len() >= MAX_CHALLENGES {
-                return None;
-            }
-        }
-
-        let nonce = random_hex::<16>();
         let domain = origin.split("://").nth(1).unwrap_or(origin);
         let expires_utc = utc + chrono::Duration::seconds(CHALLENGE_LIFETIME.as_secs() as i64);
-        let message = format!(
-            "{domain} wants you to sign in with your Ethereum account:\n\
-             {address}\n\n\
-             Sign in to play. This does not send a transaction or cost gas.\n\n\
-             URI: {origin}\n\
-             Version: 1\n\
-             Chain ID: {CHAIN_ID}\n\
-             Nonce: {nonce}\n\
-             Issued At: {issued}\n\
-             Expiration Time: {expires}",
-            address = checksum_address(address),
-            issued = utc.to_rfc3339_opts(SecondsFormat::Secs, true),
-            expires = expires_utc.to_rfc3339_opts(SecondsFormat::Secs, true),
-        );
-
-        self.entries.insert(
-            nonce.clone(),
+        let mut text = String::new();
+        let nonce = self.pending.issue(now, |nonce| {
+            text = format!(
+                "{domain} wants you to sign in with your Ethereum account:\n\
+                 {address}\n\n\
+                 Sign in to play. This does not send a transaction or cost gas.\n\n\
+                 URI: {origin}\n\
+                 Version: 1\n\
+                 Chain ID: {CHAIN_ID}\n\
+                 Nonce: {nonce}\n\
+                 Issued At: {issued}\n\
+                 Expiration Time: {expires}",
+                address = checksum_address(address),
+                issued = utc.to_rfc3339_opts(SecondsFormat::Secs, true),
+                expires = expires_utc.to_rfc3339_opts(SecondsFormat::Secs, true),
+            );
             Challenge {
                 address: address.to_string(),
-                message: message.clone(),
-                expires: now + CHALLENGE_LIFETIME,
-            },
-        );
-        Some((nonce, message))
+                message: text.clone(),
+            }
+        })?;
+        Some((nonce, text))
     }
 
@@ -89,7 +124,5 @@ impl ChallengeStore
     pub fn consume(&mut self, nonce: &str, now: Instant) -> Option<Challenge>
     {
-        self.entries
-            .remove(nonce)
-            .filter(|challenge| challenge.expires > now)
+        self.pending.consume(nonce, now)
     }
 }
```

- [ ] **Step 5: Add the implementation**

In `server/src/auth/mod.rs`, above its tests:

```rust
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
```

In `server/src/auth/google.rs`, above its tests:

```rust
use hyper::{
    header::CACHE_CONTROL,
    StatusCode,
};
use jsonwebtoken::{
    decode,
    decode_header,
    jwk::JwkSet,
    Algorithm,
    DecodingKey,
    Validation,
};
use std::{
    sync::Mutex,
    time::{
        Duration,
        Instant,
    },
};
use tokio::sync::Mutex as AsyncMutex;

use super::challenge::Pending;
use crate::error;

pub const KEYS_URL: &str = "https://www.googleapis.com/oauth2/v3/certs";
const ISSUERS: [&str; 2] = ["https://accounts.google.com", "accounts.google.com"];
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
/// The shortest time between refreshes caused by tokens with an unknown key.
const UNKNOWN_KEY_DELAY: Duration = Duration::from_secs(60);
/// The shortest time between attempts while no usable keys are available.
const RETRY_DELAY: Duration = Duration::from_secs(5);
const DEFAULT_KEY_LIFETIME: Duration = Duration::from_secs(60 * 60);

/// The parts of a Google ID token the game uses.
#[derive(Debug, PartialEq, serde::Deserialize)]
pub struct Claims
{
    /// Google's permanent account ID.
    pub sub: String,
    pub nonce: String,
}

#[derive(Debug, PartialEq)]
pub enum TokenError
{
    /// The token is signed with a key that is not in the set, which may be out of date.
    UnknownKey,
    Invalid,
}

/// Checks a token's signature, algorithm, issuer, audience and expiry. The caller checks the nonce.
pub fn verify_token(token: &str, keys: &JwkSet, client_id: &str) -> Result<Claims, TokenError>
{
    let header = decode_header(token).map_err(|_| TokenError::Invalid)?;
    let key_id = header.kid.ok_or(TokenError::Invalid)?;
    let key = keys.find(&key_id).ok_or(TokenError::UnknownKey)?;
    let key = DecodingKey::from_jwk(key).map_err(|_| TokenError::Invalid)?;

    let mut validation = Validation::new(Algorithm::RS256);
    validation.leeway = 60;
    validation.set_audience(&[client_id]);
    validation.set_issuer(&ISSUERS);
    validation.set_required_spec_claims(&["exp", "iss", "aud"]);
    decode::<Claims>(token, &key, &validation)
        .map(|token| token.claims)
        .map_err(|_| TokenError::Invalid)
}

/// Reads `max-age` from a `Cache-Control` header.
fn max_age(header: &str) -> Option<Duration>
{
    header
        .split(',')
        .find_map(|part| part.trim().strip_prefix("max-age="))
        .and_then(|seconds| seconds.parse().ok())
        .map(Duration::from_secs)
}

/// Google's public keys and when they were fetched.
#[derive(Default)]
struct KeyCache
{
    keys: Option<JwkSet>,
    expires: Option<Instant>,
    last_attempt: Option<Instant>,
}

impl KeyCache
{
    fn usable(&self, now: Instant) -> bool
    {
        self.keys.is_some() && self.expires.is_some_and(|expires| expires > now)
    }

    /// Whether to fetch keys now. `unknown_key` means the cached keys did not include the token's.
    fn should_fetch(&self, now: Instant, unknown_key: bool) -> bool
    {
        let delay = match (self.usable(now), unknown_key) {
            (true, false) => return false,
            (true, true) => UNKNOWN_KEY_DELAY,
            (false, _) => RETRY_DELAY,
        };
        self.last_attempt
            .map_or(true, |attempt| now.duration_since(attempt) >= delay)
    }
}

/// Google login. Exists only when a client ID is configured.
pub struct Google
{
    pub client_id: String,
    /// One-time codes given to Google's sign-in button.
    pub nonces: Mutex<Pending<()>>,
    keys_url: String,
    cache: AsyncMutex<KeyCache>,
}

impl Google
{
    pub fn new(client_id: String, keys_url: String) -> Self
    {
        Google {
            client_id,
            nonces: Default::default(),
            keys_url,
            cache: Default::default(),
        }
    }

    /// Returns the Google account ID of a valid token. Each token works once.
    pub async fn log_in(&self, token: &str) -> Result<String, StatusCode>
    {
        let claims = self.verify(token).await?;
        self.nonces
            .lock()
            .unwrap()
            .consume(&claims.nonce, Instant::now())
            .ok_or(StatusCode::UNAUTHORIZED)?;
        Ok(claims.sub)
    }

    async fn verify(&self, token: &str) -> Result<Claims, StatusCode>
    {
        let mut cache = self.cache.lock().await;
        let mut unknown_key = false;
        loop {
            let now = Instant::now();
            let fetched = cache.should_fetch(now, unknown_key);
            if fetched {
                cache.last_attempt = Some(now);
                match self.fetch_keys().await {
                    Ok((keys, lifetime)) => {
                        cache.keys = Some(keys);
                        cache.expires = Some(now + lifetime);
                    }
                    Err(e) => error!("Could not fetch Google's keys: {}", e),
                }
            }

            if !cache.usable(now) {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            let keys = cache.keys.as_ref().expect("Usable caches have keys.");
            match verify_token(token, keys, &self.client_id) {
                Ok(claims) => return Ok(claims),
                Err(TokenError::UnknownKey) if !unknown_key && !fetched => unknown_key = true,
                Err(_) => return Err(StatusCode::UNAUTHORIZED),
            }
        }
    }

    async fn fetch_keys(&self) -> Result<(JwkSet, Duration), Box<dyn std::error::Error + Send + Sync>>
    {
        let client = reqwest::Client::builder().timeout(FETCH_TIMEOUT).build()?;
        let response = client
            .get(&self.keys_url)
            .send()
            .await?
            .error_for_status()?;
        let lifetime = response
            .headers()
            .get(CACHE_CONTROL)
            .and_then(|value| value.to_str().ok())
            .and_then(max_age)
            .unwrap_or(DEFAULT_KEY_LIFETIME);
        Ok((serde_json::from_str(&response.text().await?)?, lifetime))
    }
}
```

- [ ] **Step 6: Run the tests to verify they pass**

Run: `(cd server && cargo test --locked -- --include-ignored)`
Expected: `24 passed`

- [ ] **Step 7: Commit**

```bash
git add server && git commit -m "feat: verify Google sign-in tokens"
```

### Task 2: Accounts with a wallet, a Google login or both

**Files:**
- Create: `server/src/auth/account.rs` (with tests)
- Modify: `server/src/auth/session.rs`, `server/src/auth/mod.rs`, `server/src/auth/routes.rs`, `server/src/connection/apis.rs`

**Interfaces:**
- Consumes: `random_hex`, `test_pool`, `DatabaseContext::register_name`
- Produces: `Login::Wallet(String)` and `Login::Google(String)`; `account::ensure_table(&Pool)`; `account::log_in(&Pool, &Login) -> mysql::Result<String>`; `account::link(&Pool, current: &str, &Login) -> mysql::Result<LinkOutcome>` with `Linked(String)`, `Conflict` and `NoAccount`; `Session { uid: String, has_wallet: bool }`; `session::find_session` now returns `mysql::Result<Option<Session>>`

The `ACCOUNTS` table changes shape. Tests now recreate `polyfight_test` on every run, so they always use the current tables. Your development database is reset in Task 3.

- [ ] **Step 1: Write the failing tests**

In `server/src/auth/mod.rs`, add `pub mod account;` above `pub mod challenge;`. Create `server/src/auth/account.rs` with only its tests:

```rust
#[cfg(test)]
mod tests
{
    use super::*;
    use crate::{
        auth::session::{
            create_session,
            find_session,
        },
        connection::apis::{
            tests::test_pool,
            DatabaseContext,
        },
    };
    use LinkOutcome::*;

    fn wallet() -> Login
    {
        Login::Wallet(format!("0x{}", random_hex::<20>()))
    }

    fn google() -> Login
    {
        Login::Google(random_hex::<10>())
    }

    /// Creates an account that has both logins.
    fn full(pool: &Pool, wallet: &Login, google: &Login) -> String
    {
        let uid = log_in(pool, wallet).unwrap();
        assert_eq!(link(pool, &uid, google).unwrap(), Linked(uid.clone()));
        uid
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn each_login_keeps_one_account()
    {
        let pool = test_pool();
        for login in [wallet(), google()] {
            assert_eq!(log_in(&pool, &login).unwrap(), log_in(&pool, &login).unwrap());
        }
        assert_ne!(log_in(&pool, &google()).unwrap(), log_in(&pool, &google()).unwrap());
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn an_unused_login_is_added_to_the_current_account()
    {
        let pool = test_pool();
        for (first, second) in [(wallet(), google()), (google(), wallet())] {
            let uid = log_in(&pool, &first).unwrap();
            assert_eq!(link(&pool, &uid, &second).unwrap(), Linked(uid.clone()));
            assert_eq!(log_in(&pool, &second).unwrap(), uid);
            // Linking it again changes nothing.
            assert_eq!(link(&pool, &uid, &second).unwrap(), Linked(uid));
        }
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn the_wallet_account_survives_with_its_name()
    {
        let pool = test_pool();
        for current_is_google in [true, false] {
            let (wallet, google) = (wallet(), google());
            let wallet_uid = log_in(&pool, &wallet).unwrap();
            let google_uid = log_in(&pool, &google).unwrap();
            let name = random_hex::<6>();
            assert!(DatabaseContext::register_name(&pool, &wallet_uid, &name).unwrap());
            let google_session = create_session(&pool, &google_uid, 60).unwrap();

            let outcome = if current_is_google {
                link(&pool, &google_uid, &wallet)
            } else {
                link(&pool, &wallet_uid, &google)
            };
            assert_eq!(outcome.unwrap(), Linked(wallet_uid.clone()));
            assert_eq!(log_in(&pool, &google).unwrap(), wallet_uid);
            assert_eq!(log_in(&pool, &wallet).unwrap(), wallet_uid);
            assert_eq!(find_session(&pool, &google_session).unwrap(), None);
            assert_eq!(link(&pool, &google_uid, &wallet).unwrap(), NoAccount);

            let kept: Option<String> = pool
                .get_conn()
                .unwrap()
                .exec_first("SELECT name FROM USERS WHERE id = ?", (&wallet_uid,))
                .unwrap();
            assert_eq!(kept, Some(name));
        }
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn conflicting_logins_are_refused()
    {
        let pool = test_pool();
        let (taken_wallet, taken_google) = (wallet(), google());
        full(&pool, &taken_wallet, &taken_google);

        let google_only = log_in(&pool, &google()).unwrap();
        assert_eq!(link(&pool, &google_only, &taken_wallet).unwrap(), Conflict);
        let wallet_only = log_in(&pool, &wallet()).unwrap();
        assert_eq!(link(&pool, &wallet_only, &taken_google).unwrap(), Conflict);

        // An account cannot have two wallets or two Google logins.
        assert_eq!(link(&pool, &wallet_only, &wallet()).unwrap(), Conflict);
        assert_eq!(link(&pool, &google_only, &google()).unwrap(), Conflict);
    }

    #[test]
    #[ignore = "needs the local MySQL container"]
    fn simultaneous_links_leave_one_owner()
    {
        let pool = test_pool();
        for _ in 0..10 {
            let google = google();
            let uids: Vec<String> = (0..4).map(|_| log_in(&pool, &wallet()).unwrap()).collect();
            let outcomes: Vec<LinkOutcome> = std::thread::scope(|scope| {
                let threads: Vec<_> = uids
                    .iter()
                    .map(|uid| scope.spawn(|| link(&pool, uid, &google).unwrap()))
                    .collect();
                threads.into_iter().map(|t| t.join().unwrap()).collect()
            });
            let linked = outcomes.iter().filter(|o| matches!(o, Linked(_))).count();
            assert_eq!(linked, 1, "{outcomes:?}");
        }
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `(cd server && cargo test --locked -- --include-ignored)`
Expected: compile errors such as ``unresolved import `LinkOutcome` ``

- [ ] **Step 3: Add the implementation above the tests**

```rust
use mysql::{
    params,
    prelude::Queryable,
    Pool,
    TxOpts,
};

use super::random_hex;

const DUPLICATE_ENTRY: u16 = 1062;
const DEADLOCK: u16 = 1213;

/// A verified way to log in.
#[derive(Debug, Clone, PartialEq)]
pub enum Login
{
    /// A lowercase wallet address.
    Wallet(String),
    /// Google's permanent account ID.
    Google(String),
}

impl Login
{
    /// The `ACCOUNTS` column and value of this login.
    fn parts(&self) -> (&'static str, &str)
    {
        match self {
            Login::Wallet(address) => ("wallet", address),
            Login::Google(id) => ("google_id", id),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum LinkOutcome
{
    /// The player ID to use from now on.
    Linked(String),
    /// A login belongs to another full account, or the account already has a different one.
    Conflict,
    /// The current account no longer exists.
    NoAccount,
}

struct Account
{
    uid: String,
    wallet: Option<String>,
    google_id: Option<String>,
}

pub fn ensure_table(pool: &Pool) -> mysql::Result<()>
{
    pool.get_conn()?.query_drop(
        "CREATE TABLE IF NOT EXISTS ACCOUNTS (
            uid CHAR(32) PRIMARY KEY,
            wallet CHAR(42) NULL UNIQUE,
            google_id VARCHAR(255) CHARACTER SET ascii COLLATE ascii_bin NULL UNIQUE,
            created_at DATETIME NOT NULL
        )",
    )
}

/// Returns the player ID for a login, creating the account on first use.
pub fn log_in(pool: &Pool, login: &Login) -> mysql::Result<String>
{
    let (column, id) = login.parts();
    let mut conn = pool.get_conn()?;
    // The update changes nothing, so simultaneous first logins share one account.
    conn.exec_drop(
        format!(
            "INSERT INTO ACCOUNTS (uid, {column}, created_at) VALUES (:uid, :id, UTC_TIMESTAMP())
             ON DUPLICATE KEY UPDATE {column} = {column}"
        ),
        params! { "uid" => random_hex::<16>(), "id" => id },
    )?;
    let uid = conn.exec_first(
        format!("SELECT uid FROM ACCOUNTS WHERE {column} = :id"),
        params! { "id" => id },
    )?;
    Ok(uid.expect("The account was just inserted."))
}

/// Adds a login to an existing account. See the linking table in the design document.
pub fn link(pool: &Pool, current: &str, login: &Login) -> mysql::Result<LinkOutcome>
{
    let mut attempts = 0;
    loop {
        attempts += 1;
        match try_link(pool, current, login) {
            // Another link changed the same rows first. Look again at what it left behind.
            Err(mysql::Error::MySqlError(e))
                if attempts < 5 && (e.code == DUPLICATE_ENTRY || e.code == DEADLOCK) => {}
            result => return result,
        }
    }
}

fn try_link(pool: &Pool, current: &str, login: &Login) -> mysql::Result<LinkOutcome>
{
    let (column, id) = login.parts();
    let mut tx = pool.start_transaction(TxOpts::default())?;
    let accounts: Vec<Account> = tx.exec_map(
        format!(
            "SELECT uid, wallet, google_id FROM ACCOUNTS WHERE uid = :uid OR {column} = :id
             FOR UPDATE"
        ),
        params! { "uid" => current, "id" => id },
        |(uid, wallet, google_id)| Account {
            uid,
            wallet,
            google_id,
        },
    )?;
    let (mine, others): (Vec<_>, Vec<_>) = accounts
        .into_iter()
        .partition(|account| account.uid == current);

    let Some(mine) = mine.into_iter().next() else {
        return Ok(LinkOutcome::NoAccount);
    };
    let existing = match login {
        Login::Wallet(_) => &mine.wallet,
        Login::Google(_) => &mine.google_id,
    };
    if let Some(existing) = existing {
        return Ok(if existing == id {
            LinkOutcome::Linked(mine.uid)
        } else {
            LinkOutcome::Conflict
        });
    }

    let Some(other) = others.into_iter().next() else {
        tx.exec_drop(
            format!("UPDATE ACCOUNTS SET {column} = :id WHERE uid = :uid"),
            params! { "id" => id, "uid" => &mine.uid },
        )?;
        tx.commit()?;
        return Ok(LinkOutcome::Linked(mine.uid));
    };
    if other.wallet.is_some() && other.google_id.is_some() {
        return Ok(LinkOutcome::Conflict);
    }

    // One account has only a wallet and the other only Google. Names and ELO need a wallet,
    // so the Google one has nothing to lose.
    let (keep, remove) = if mine.wallet.is_some() {
        (mine, other)
    } else {
        (other, mine)
    };
    tx.exec_drop(
        "DELETE FROM ACCOUNTS WHERE uid = :uid AND wallet IS NULL",
        params! { "uid" => &remove.uid },
    )?;
    tx.exec_drop(
        "DELETE FROM SESSIONS WHERE uid = :uid",
        params! { "uid" => &remove.uid },
    )?;
    tx.exec_drop(
        "UPDATE ACCOUNTS SET google_id = :google_id WHERE uid = :uid",
        params! { "google_id" => remove.google_id, "uid" => &keep.uid },
    )?;
    tx.commit()?;
    Ok(LinkOutcome::Linked(keep.uid))
}
```

- [ ] **Step 4: Use it in the existing code**

```diff
diff --git a/server/src/auth/routes.rs b/server/src/auth/routes.rs
--- a/server/src/auth/routes.rs
+++ b/server/src/auth/routes.rs
@@ -29,4 +29,8 @@ use std::{
 
 use super::{
+    account::{
+        self,
+        Login,
+    },
     blocking,
     current_uid,
@@ -130,5 +134,5 @@ async fn verify(
 
     let (token, user) = blocking(&auth, move |pool| {
-        let uid = session::find_or_create_account(pool, &signer)?;
+        let uid = account::log_in(pool, &Login::Wallet(signer))?;
         let token = session::create_session(pool, &uid, SESSION_LIFETIME)?;
         let name = find_name(pool, &uid)?;
diff --git a/server/src/auth/session.rs b/server/src/auth/session.rs
--- a/server/src/auth/session.rs
+++ b/server/src/auth/session.rs
@@ -19,4 +19,13 @@ pub const COOKIE_NAME: &str = "session";
 pub const SESSION_LIFETIME: i64 = 604_800;
 
+/// A logged-in player.
+#[derive(Debug, Clone, PartialEq)]
+pub struct Session
+{
+    pub uid: String,
+    /// Players without a wallet can only play in the arena.
+    pub has_wallet: bool,
+}
+
 /// Only hashes are stored, so a leaked database cannot be used to log in.
 fn hash(token: &str) -> String
@@ -25,15 +34,7 @@ fn hash(token: &str) -> String
 }
 
-pub fn ensure_tables(pool: &Pool) -> mysql::Result<()>
+pub fn ensure_table(pool: &Pool) -> mysql::Result<()>
 {
-    let mut conn = pool.get_conn()?;
-    conn.query_drop(
-        "CREATE TABLE IF NOT EXISTS ACCOUNTS (
-            wallet CHAR(42) PRIMARY KEY,
-            uid CHAR(32) UNIQUE NOT NULL,
-            created_at DATETIME NOT NULL
-        )",
-    )?;
-    conn.query_drop(
+    pool.get_conn()?.query_drop(
         "CREATE TABLE IF NOT EXISTS SESSIONS (
             token_hash CHAR(64) PRIMARY KEY,
@@ -44,21 +45,4 @@ pub fn ensure_tables(pool: &Pool) -> mysql::Result<()>
 }
 
-/// Returns the player ID for a lowercase wallet address, creating it on first login.
-pub fn find_or_create_account(pool: &Pool, wallet: &str) -> mysql::Result<String>
-{
-    let mut conn = pool.get_conn()?;
-    // `wallet = wallet` changes nothing, so simultaneous first logins share one account.
-    conn.exec_drop(
-        "INSERT INTO ACCOUNTS (wallet, uid, created_at) VALUES (:wallet, :uid, UTC_TIMESTAMP())
-         ON DUPLICATE KEY UPDATE wallet = wallet",
-        params! { "wallet" => wallet, "uid" => random_hex::<16>() },
-    )?;
-    let uid = conn.exec_first(
-        "SELECT uid FROM ACCOUNTS WHERE wallet = :wallet",
-        params! { "wallet" => wallet },
-    )?;
-    Ok(uid.expect("The account was just inserted."))
-}
-
 /// Creates a session lasting `lifetime` seconds and returns its token.
 pub fn create_session(pool: &Pool, uid: &str, lifetime: i64) -> mysql::Result<String>
@@ -73,11 +57,13 @@ pub fn create_session(pool: &Pool, uid: &str, lifetime: i64) -> mysql::Result<St
 }
 
-/// Returns the player ID of a session that exists and has not expired.
-pub fn find_session(pool: &Pool, token: &str) -> mysql::Result<Option<String>>
+/// Finds a session that has not expired and whose account still exists.
+pub fn find_session(pool: &Pool, token: &str) -> mysql::Result<Option<Session>>
 {
-    pool.get_conn()?.exec_first(
-        "SELECT uid FROM SESSIONS WHERE token_hash = :hash AND expires_at > UTC_TIMESTAMP()",
+    let row: Option<(String, bool)> = pool.get_conn()?.exec_first(
+        "SELECT a.uid, a.wallet IS NOT NULL FROM SESSIONS s JOIN ACCOUNTS a ON a.uid = s.uid
+         WHERE s.token_hash = :hash AND s.expires_at > UTC_TIMESTAMP()",
         params! { "hash" => hash(token) },
-    )
+    )?;
+    Ok(row.map(|(uid, has_wallet)| Session { uid, has_wallet }))
 }
 
@@ -120,5 +106,11 @@ mod tests
 {
     use super::*;
-    use crate::connection::apis::tests::test_pool;
+    use crate::{
+        auth::account::{
+            self,
+            Login,
+        },
+        connection::apis::tests::test_pool,
+    };
 
     #[test]
@@ -138,15 +130,4 @@ mod tests
     }
 
-    #[test]
-    #[ignore = "needs the local MySQL container"]
-    fn a_wallet_keeps_one_account()
-    {
-        let pool = test_pool();
-        let (a, b) = (random_hex::<20>(), random_hex::<20>());
-        let first = find_or_create_account(&pool, &format!("0x{a}")).unwrap();
-        assert_eq!(find_or_create_account(&pool, &format!("0x{a}")).unwrap(), first);
-        assert_ne!(find_or_create_account(&pool, &format!("0x{b}")).unwrap(), first);
-    }
-
     #[test]
     #[ignore = "needs the local MySQL container"]
@@ -154,8 +135,10 @@ mod tests
     {
         let pool = test_pool();
-        let uid = random_hex::<16>();
+        let login = Login::Wallet(format!("0x{}", random_hex::<20>()));
+        let uid = account::log_in(&pool, &login).unwrap();
 
         let token = create_session(&pool, &uid, SESSION_LIFETIME).unwrap();
-        assert_eq!(find_session(&pool, &token).unwrap(), Some(uid.clone()));
+        let session = find_session(&pool, &token).unwrap().unwrap();
+        assert_eq!((session.uid, session.has_wallet), (uid.clone(), true));
         assert_eq!(find_session(&pool, "wrong").unwrap(), None);
         revoke_session(&pool, &token).unwrap();
diff --git a/server/src/connection/apis.rs b/server/src/connection/apis.rs
--- a/server/src/connection/apis.rs
+++ b/server/src/connection/apis.rs
@@ -1,4 +1,7 @@
 use crate::{
-    auth::session,
+    auth::{
+        account,
+        session,
+    },
     env,
     error,
@@ -108,5 +111,6 @@ impl DatabaseContext
         .expect("Could not ensure the USERS table exists.");
         ensure_unique_names(&mut conn).expect("Could not make player names unique.");
-        session::ensure_tables(&pool).expect("Could not ensure the login tables exist.");
+        account::ensure_table(&pool).expect("Could not ensure the ACCOUNTS table exists.");
+        session::ensure_table(&pool).expect("Could not ensure the SESSIONS table exists.");
 
         DatabaseContext {
@@ -366,5 +370,9 @@ pub mod tests
             Pool::new(SERVER)
                 .and_then(|pool| pool.get_conn())
-                .and_then(|mut conn| conn.query_drop("CREATE DATABASE IF NOT EXISTS polyfight_test"))
+                .and_then(|mut conn| {
+                    // Starts empty, so changes to the tables always apply.
+                    conn.query_drop("DROP DATABASE IF EXISTS polyfight_test")?;
+                    conn.query_drop("CREATE DATABASE polyfight_test")
+                })
                 .expect("Start the database with `docker start tankwager-mysql`.");
             DatabaseContext::from_url(&url);
```

In `server/src/auth/mod.rs`, `current_uid` keeps its result for now. Replace its `Some(token)` line:

```rust
        Some(token) => {
            let session = blocking(auth, move |pool| session::find_session(pool, &token)).await?;
            Ok(session.map(|session| session.uid))
        }
```

- [ ] **Step 5: Run the tests to verify they pass**

Run: `(cd server && cargo test --locked -- --include-ignored)`
Expected: `28 passed`

- [ ] **Step 6: Commit**

```bash
git add server && git commit -m "feat: link wallets and Google logins to one account"
```

### Task 3: Google endpoints and the wallet rule

**Files:**
- Modify: `server/src/auth/mod.rs`, `server/src/auth/routes.rs` (with tests), `server/src/server.rs`
- Local only: `server/tokens.txt`, the `polyfight_dev` database

**Interfaces:**
- Consumes: everything from Tasks 1 and 2
- Produces: `AuthState.google: Option<Google>`; `current_session(&Arc<AuthState>, &HeaderMap) -> Result<Option<Session>, StatusCode>`; `require_wallet(&Arc<AuthState>, &HeaderMap) -> Result<String, (StatusCode, &'static str)>`. `current_uid` is removed.
- HTTP for the client: `GET /auth/config` returns `{google_client_id}` (nullable); `POST /auth/google/nonce` returns `{nonce}`; `POST /auth/google {token, link}` and `POST /auth/verify {nonce, signature, link}` return the user; the user is `{uid, name, has_wallet, has_google}` everywhere. Refused actions return `401` for guests and `403` for players without a wallet.

- [ ] **Step 1: Write the failing tests**

In `server/src/auth/routes.rs`, replace the test module:

```rust
#[cfg(test)]
mod tests
{
    use super::*;
    use crate::{
        auth::{
            google::tests::{
                google_token,
                test_google,
            },
            random_hex,
            request::require_origin,
            require_wallet,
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
            google: Some(test_google()),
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

    async fn google_login(app: &Router, sub: &str, cookie: &str, link: bool) -> (StatusCode, String, Value)
    {
        let (status, _, body) =
            send(app, "POST", "/auth/google/nonce", ORIGIN, "", json!({})).await;
        assert_eq!(status, StatusCode::OK);
        let token = google_token(sub, body["nonce"].as_str().unwrap());
        let body = json!({ "token": token, "link": link });
        send(app, "POST", "/auth/google", ORIGIN, cookie, body).await
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn google_players_can_link_a_wallet()
    {
        let (app, key, sub) = (app(), random_key(), random_hex::<10>());
        let (status, set_cookie, user) = google_login(&app, &sub, "", false).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((&user["has_wallet"], &user["has_google"]), (&json!(false), &json!(true)));
        let old_cookie = set_cookie.split(';').next().unwrap();

        let mut login = signed_login(&app, &key).await;
        login["link"] = json!(true);
        let (status, set_cookie, linked) =
            send(&app, "POST", "/auth/verify", ORIGIN, old_cookie, login).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!((&linked["uid"], &linked["has_wallet"]), (&user["uid"], &json!(true)));

        // The old session is replaced.
        let cookie = set_cookie.split(';').next().unwrap();
        let (status, ..) = send(&app, "GET", "/auth/me", ORIGIN, old_cookie, json!({})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, ..) = send(&app, "GET", "/auth/me", ORIGIN, cookie, json!({})).await;
        assert_eq!(status, StatusCode::OK);

        let (_, _, later) = google_login(&app, &sub, "", false).await;
        assert_eq!(later["uid"], user["uid"]);
        let (status, ..) = google_login(&app, &random_hex::<10>(), cookie, true).await;
        assert_eq!(status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn google_tokens_work_once_and_linking_needs_a_session()
    {
        let app = app();
        let (_, _, body) = send(&app, "POST", "/auth/google/nonce", ORIGIN, "", json!({})).await;
        let token = google_token("1", body["nonce"].as_str().unwrap());
        for expected in [StatusCode::OK, StatusCode::UNAUTHORIZED] {
            let body = json!({ "token": token });
            let (status, ..) = send(&app, "POST", "/auth/google", ORIGIN, "", body).await;
            assert_eq!(status, expected);
        }

        let (status, set_cookie, _) = google_login(&app, "1", "", true).await;
        assert_eq!((status, set_cookie.as_str()), (StatusCode::UNAUTHORIZED, ""));
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn only_players_with_a_wallet_are_unlocked()
    {
        let auth = Arc::new(AuthState {
            pool: test_pool(),
            origins: Vec::new(),
            secure: false,
            challenges: Default::default(),
            google: None,
        });
        let logins = [
            (Login::Google(random_hex::<10>()), Some(StatusCode::FORBIDDEN)),
            (Login::Wallet(format!("0x{}", random_hex::<20>())), None),
        ];
        let mut headers = HeaderMap::new();
        let guest = require_wallet(&auth, &headers).await;
        assert_eq!(guest.unwrap_err().0, StatusCode::UNAUTHORIZED);
        for (login, refused) in logins {
            let uid = account::log_in(&auth.pool, &login).unwrap();
            let token = session::create_session(&auth.pool, &uid, 60).unwrap();
            headers.insert("cookie", format!("session={token}").parse().unwrap());
            let result = require_wallet(&auth, &headers).await;
            assert_eq!(result.err().map(|(status, _)| status), refused);
        }
    }

    #[tokio::test]
    #[ignore = "needs the local MySQL container"]
    async fn google_login_can_be_turned_off()
    {
        let auth = Arc::new(AuthState {
            pool: test_pool(),
            origins: vec![ORIGIN.to_string()],
            secure: false,
            challenges: Default::default(),
            google: None,
        });
        let app = router().layer(from_fn(require_origin)).layer(Extension(auth));
        let (_, _, config) = send(&app, "GET", "/auth/config", ORIGIN, "", json!({})).await;
        assert_eq!(config, json!({ "google_client_id": null }));
        let (status, ..) = send(&app, "POST", "/auth/google/nonce", ORIGIN, "", json!({})).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `(cd server && cargo test --locked -- --include-ignored)`
Expected: compile errors such as ``unresolved import `crate::auth::require_wallet` ``

- [ ] **Step 3: Add the wallet rule**

```diff
diff --git a/server/src/auth/mod.rs b/server/src/auth/mod.rs
--- a/server/src/auth/mod.rs
+++ b/server/src/auth/mod.rs
@@ -12,4 +12,6 @@ use std::sync::{
 use crate::error;
 use challenge::ChallengeStore;
+use google::Google;
+use session::Session;
 
 pub mod account;
@@ -29,4 +31,6 @@ pub struct AuthState
     pub secure: bool,
     pub challenges: Mutex<ChallengeStore>,
+    /// `None` when Google login is not configured.
+    pub google: Option<Google>,
 }
 
@@ -59,19 +63,30 @@ where
 }
 
-/// The player ID of the request's session, or `None` for guests.
-pub async fn current_uid(
+/// The request's session, or `None` for guests.
+pub async fn current_session(
     auth: &Arc<AuthState>,
     headers: &HeaderMap,
-) -> Result<Option<String>, StatusCode>
+) -> Result<Option<Session>, StatusCode>
 {
     match session::token_from(headers) {
-        Some(token) => {
-            let session = blocking(auth, move |pool| session::find_session(pool, &token)).await?;
-            Ok(session.map(|session| session.uid))
-        }
+        Some(token) => blocking(auth, move |pool| session::find_session(pool, &token)).await,
         None => Ok(None),
     }
 }
 
+/// The player ID of the request's session. Fails unless the player has linked a wallet.
+pub async fn require_wallet(
+    auth: &Arc<AuthState>,
+    headers: &HeaderMap,
+) -> Result<String, (StatusCode, &'static str)>
+{
+    match current_session(auth, headers).await {
+        Ok(Some(session)) if session.has_wallet => Ok(session.uid),
+        Ok(Some(_)) => Err((StatusCode::FORBIDDEN, "Connect a wallet to unlock this.")),
+        Ok(None) => Err((StatusCode::UNAUTHORIZED, "Connect a wallet to unlock this.")),
+        Err(status) => Err((status, "Something went wrong. Please try again.")),
+    }
+}
+
 /// Reads an optional setting from the contents of `tokens.txt`. Empty values count as missing.
 pub fn optional_setting(contents: &str, key: &str) -> Option<String>
```

- [ ] **Step 4: Replace the code above the tests in `routes.rs`**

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
    account::{
        self,
        LinkOutcome,
        Login,
    },
    blocking,
    current_session,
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
    /// Adds the wallet to the current account instead of logging in.
    #[serde(default)]
    link: bool,
}

#[derive(serde::Deserialize)]
struct GoogleRequest
{
    token: String,
    /// Adds the Google login to the current account instead of logging in.
    #[serde(default)]
    link: bool,
}

#[derive(serde::Serialize)]
struct ConfigResponse
{
    google_client_id: Option<String>,
}

#[derive(serde::Serialize)]
struct GoogleNonceResponse
{
    nonce: String,
}

#[derive(serde::Serialize)]
struct UserResponse
{
    uid: String,
    /// `None` until the player registers a name.
    name: Option<String>,
    has_wallet: bool,
    has_google: bool,
}

pub fn router<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/auth/config", get(config))
        .route("/auth/google/nonce", post(google_nonce))
        .route("/auth/google", post(google))
        .route("/auth/nonce", post(nonce))
        .route("/auth/verify", post(verify))
        .route("/auth/me", get(me))
        .route("/auth/logout", post(logout))
}

fn find_user(pool: &Pool, uid: &str) -> mysql::Result<Option<UserResponse>>
{
    let row: Option<(String, Option<String>, bool, bool)> = pool.get_conn()?.exec_first(
        "SELECT a.uid, u.name, a.wallet IS NOT NULL, a.google_id IS NOT NULL
         FROM ACCOUNTS a LEFT JOIN USERS u ON u.id = a.uid WHERE a.uid = :uid",
        params! { "uid" => uid },
    )?;
    Ok(row.map(|(uid, name, has_wallet, has_google)| UserResponse {
        uid,
        name,
        has_wallet,
        has_google,
    }))
}

/// Logs in or links a verified login, and replaces the browser's session.
async fn finish(
    auth: &Arc<AuthState>,
    headers: &HeaderMap,
    login: Login,
    link: bool,
) -> Result<Response, StatusCode>
{
    let old_token = session::token_from(headers);
    let current = match (link, current_session(auth, headers).await?) {
        (true, None) => return Err(StatusCode::UNAUTHORIZED),
        (true, Some(session)) => Some(session.uid),
        (false, _) => None,
    };

    let result = blocking(auth, move |pool| {
        let uid = match current {
            None => account::log_in(pool, &login)?,
            Some(current) => match account::link(pool, &current, &login)? {
                LinkOutcome::Linked(uid) => uid,
                LinkOutcome::Conflict => return Ok(Err(StatusCode::CONFLICT)),
                LinkOutcome::NoAccount => return Ok(Err(StatusCode::UNAUTHORIZED)),
            },
        };
        if let Some(old_token) = old_token {
            session::revoke_session(pool, &old_token)?;
        }
        let token = session::create_session(pool, &uid, SESSION_LIFETIME)?;
        Ok(find_user(pool, &uid)?
            .map(|user| (token, user))
            .ok_or(StatusCode::UNAUTHORIZED))
    })
    .await?;
    let (token, user) = result?;

    let cookie = session::cookie(&token, SESSION_LIFETIME, auth.secure);
    Ok(([(SET_COOKIE, cookie)], Json(user)).into_response())
}

async fn config(Extension(auth): Extension<Arc<AuthState>>) -> Json<ConfigResponse>
{
    Json(ConfigResponse {
        google_client_id: auth.google.as_ref().map(|google| google.client_id.clone()),
    })
}

async fn google_nonce(
    Extension(auth): Extension<Arc<AuthState>>,
) -> Result<Json<GoogleNonceResponse>, StatusCode>
{
    let google = auth.google.as_ref().ok_or(StatusCode::NOT_FOUND)?;
    let nonce = google.nonces.lock().unwrap().issue(Instant::now(), |_| ());
    nonce
        .map(|nonce| Json(GoogleNonceResponse { nonce }))
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)
}

async fn google(
    Extension(auth): Extension<Arc<AuthState>>,
    headers: HeaderMap,
    Json(body): Json<GoogleRequest>,
) -> Result<Response, StatusCode>
{
    let google = auth.google.as_ref().ok_or(StatusCode::NOT_FOUND)?;
    let id = google.log_in(&body.token).await?;
    finish(&auth, &headers, Login::Google(id), body.link).await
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
    headers: HeaderMap,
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

    finish(&auth, &headers, Login::Wallet(signer), body.link).await
}

async fn me(
    Extension(auth): Extension<Arc<AuthState>>,
    headers: HeaderMap,
) -> Result<Json<UserResponse>, StatusCode>
{
    let session = current_session(&auth, &headers)
        .await?
        .ok_or(StatusCode::UNAUTHORIZED)?;
    blocking(&auth, move |pool| find_user(pool, &session.uid))
        .await?
        .map(Json)
        .ok_or(StatusCode::UNAUTHORIZED)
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

- [ ] **Step 5: Apply the rule in `server.rs`**

```diff
diff --git a/server/src/server.rs b/server/src/server.rs
--- a/server/src/server.rs
+++ b/server/src/server.rs
@@ -78,5 +78,10 @@ use crate::{
     auth::{
         self,
-        current_uid,
+        current_session,
+        google::{
+            self,
+            Google,
+        },
+        optional_setting,
         request::{
             client_ip,
@@ -84,4 +89,5 @@ use crate::{
             require_origin,
         },
+        require_wallet,
         session,
         AuthState,
@@ -361,13 +367,7 @@ async fn connect_1v1_client(
     let id = query.0.id;
 
-    let uid = match current_uid(&auth, &headers).await {
-        Ok(Some(uid)) => uid,
-        Ok(None) => {
-            return Response::builder()
-                .status(StatusCode::UNAUTHORIZED)
-                .body("You need to be logged in to play 1v1.".into())
-                .unwrap()
-        }
-        Err(status) => return status.into_response(),
+    let uid = match require_wallet(&auth, &headers).await {
+        Ok(uid) => uid,
+        Err(refusal) => return refusal.into_response(),
     };
 
@@ -391,6 +391,7 @@ async fn connect_scoring_client(
     let id = query.0.id;
 
-    let uid = match current_uid(&auth, &headers).await {
-        Ok(uid) => uid.unwrap_or_default(),
+    let (uid, has_wallet) = match current_session(&auth, &headers).await {
+        Ok(Some(session)) => (session.uid, session.has_wallet),
+        Ok(None) => (String::new(), false),
         Err(status) => return status.into_response(),
     };
@@ -409,4 +410,14 @@ async fn connect_scoring_client(
             let max_player_count = game_server.config.max_players as usize;
 
+            // Sandboxes have a host; the arena does not. Ranked matches check their players below.
+            if game_server.host_uid.is_some() && !has_wallet {
+                let status = if uid.is_empty() {
+                    StatusCode::UNAUTHORIZED
+                } else {
+                    StatusCode::FORBIDDEN
+                };
+                return (status, "Connect a wallet to unlock this.").into_response();
+            }
+
             if game_server.player_count >= max_player_count as u32 {
                 return Response::builder()
@@ -466,4 +477,9 @@ impl Server
         // ws_server.db.drop_database();
 
+        let settings = std::fs::read_to_string("tokens.txt").expect("Unable to read tokens.txt.");
+        let google = optional_setting(&settings, "GOOGLE_CLIENT_ID").map(|client_id| {
+            let test_keys = optional_setting(&settings, "GOOGLE_KEYS_URL").filter(|_| !PRODUCTION);
+            Google::new(client_id, test_keys.unwrap_or(google::KEYS_URL.to_string()))
+        });
         let auth = Arc::new(AuthState {
             pool: ws_server.db.pool.clone(),
@@ -471,4 +487,5 @@ impl Server
             secure: PRODUCTION,
             challenges: Default::default(),
+            google,
         });
         let allowed_origins: Vec<HeaderValue> = auth
@@ -549,19 +566,12 @@ impl Server
                     let private = params.get("private").unwrap_or(&false);
 
-                    let uid = match current_uid(&auth, &headers).await
+                    let uid = match require_wallet(&auth, &headers).await
                     {
-                        Ok(Some(uid)) => uid,
-                        Ok(None) =>
-                        {
-                            return Response::builder()
-                                .status(StatusCode::UNAUTHORIZED)
-                                .body("Guests cannot create sandboxes. Please connect a wallet.".to_string())
-                                .unwrap();
-                        }
-                        Err(status) =>
+                        Ok(uid) => uid,
+                        Err((status, message)) =>
                         {
                             return Response::builder()
                                 .status(status)
-                                .body("Something went wrong. Please try again.".to_string())
+                                .body(message.to_string())
                                 .unwrap();
                         }
@@ -680,19 +690,12 @@ impl Server
                     }
 
-                    let uid = match current_uid(&auth, &headers).await
+                    let uid = match require_wallet(&auth, &headers).await
                     {
-                        Ok(Some(uid)) => uid,
-                        Ok(None) =>
-                        {
-                            return Response::builder()
-                                .status(StatusCode::UNAUTHORIZED)
-                                .body("Please connect a wallet.".to_string())
-                                .unwrap();
-                        }
-                        Err(status) =>
+                        Ok(uid) => uid,
+                        Err((status, message)) =>
                         {
                             return Response::builder()
                                 .status(status)
-                                .body("Something went wrong. Please try again.".to_string())
+                                .body(message.to_string())
                                 .unwrap();
                         }
```

- [ ] **Step 6: Run the tests to verify they pass**

Run: `(cd server && cargo test --locked -- --include-ignored)`
Expected: `32 passed`

- [ ] **Step 7: Reset the local database**

First look at what it holds. Names like `t0123456789` come from the browser tests. Stop and ask if there is anything else.

```bash
docker exec tankwager-mysql mysql -uroot -plocaldev -e 'SELECT name FROM USERS' polyfight_dev
docker exec tankwager-mysql mysql -uroot -plocaldev -e 'DROP TABLE SESSIONS, ACCOUNTS, USERS' polyfight_dev
```

- [ ] **Step 8: Add the test settings**

```bash
printf 'GOOGLE_CLIENT_ID= e2e.apps.googleusercontent.com\nGOOGLE_KEYS_URL= http://127.0.0.1:3999/\n' >> server/tokens.txt
```

- [ ] **Step 9: Commit**

```bash
git add server && git commit -m "feat: add Google login and require a wallet beyond the arena"
```

### Task 4: Google login in the client

**Files:**
- Create: `views/ts/auth/session.ts`, `views/ts/auth/google.ts`
- Modify: `views/ts/auth/wallet.ts`, `views/ts/connection/websocket.ts`, `views/ts/rendering/elements.ts`, `views/public/index.html`, `e2e/wallet.test.mjs`, `.gitignore`, `views/public/client.js` (generated)

**Interfaces:**
- Consumes: the HTTP endpoints from Task 3
- Produces: default export `session` with `google_client_id`, `current_user()`, `has_wallet()`, `finish(path, body)`, `logout()`, `refresh()`, `on_change(callback)`; type `User`; `post(path, body)`; default exports `connect_wallet(): Promise<void>` and `connect_google(): Promise<void>`; button IDs `wallet-button`, `google-button`, `logout-button`

- [ ] **Step 1: Write the browser tests**

Add `e2e/test-key.pem` to `.gitignore`. The tests create this key to stand in for Google's.

Replace `e2e/wallet.test.mjs`:

```js
// Browser tests for wallet and Google login. Needs the server on 8081 and the client on 3000.
import assert from "node:assert/strict";
import { after, before, describe, it } from "node:test";
import { createPrivateKey, createPublicKey, generateKeyPairSync, randomBytes, sign as sign_bytes } from "node:crypto";
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { createServer, request as http_request } from "node:http";
import { Wallet } from "ethers";
import { chromium } from "playwright";

const CLIENT = process.env.CLIENT_URL ?? "http://localhost:3000";
const SERVER = "http://127.0.0.1:8081";
const random_name = () => "t" + randomBytes(5).toString("hex");

const KEY_FILE = new URL("test-key.pem", import.meta.url);
const KEYS_PORT = 3999;

// Stands in for Google's signing key. Kept between runs, because the server caches it.
if (!existsSync(KEY_FILE))
    writeFileSync(KEY_FILE, generateKeyPairSync("rsa", { modulusLength: 2048 }).privateKey.export({ type: "pkcs8", format: "pem" }));
const google_key = createPrivateKey(readFileSync(KEY_FILE));
const google_keys = JSON.stringify({ keys: [{ ...createPublicKey(google_key).export({ format: "jwk" }), kid: "e2e", alg: "RS256", use: "sig" }] });

function google_token(sub, client_id, nonce)
{
    const encode = value => Buffer.from(JSON.stringify(value)).toString("base64url");
    const claims = { iss: "https://accounts.google.com", aud: client_id, sub, nonce, exp: Math.floor(Date.now() / 1000) + 600 };
    const content = encode({ alg: "RS256", kid: "e2e", typ: "JWT" }) + "." + encode(claims);
    return content + "." + sign_bytes("sha256", Buffer.from(content), google_key).toString("base64url");
}

/** Replaces Google's script with a button that signs in as `window.google_sub`. */
const GOOGLE_SCRIPT = `
    let options;
    window.google = { accounts: { id: {
        initialize: value => { options = value; },
        renderButton: parent =>
        {
            const button = document.createElement("button");
            button.id = "fake-google";
            button.textContent = "Continue";
            button.onclick = async () => options.callback({ credential: await window.test_google(options.client_id, options.nonce) });
            parent.append(button);
        }
    } } };`;

let browser;
let keys_server;
// The production client disconnects browsers that announce they are automated.
before(async () =>
{
    keys_server = createServer((_, response) => response.setHeader("Cache-Control", "max-age=3600").end(google_keys)).listen(KEYS_PORT, "127.0.0.1");
    keys_server.on("error", () => {}); // Another test run is already serving the same keys.
    browser = await chromium.launch({ args: ["--disable-blink-features=AutomationControlled"] });
});
after(async () =>
{
    await browser.close();
    keys_server.close();
});

/** Opens the game as a new visitor. `sign` replaces the wallet's signing, and `wallet: null` means no wallet. */
async function open({ wallet = Wallet.createRandom(), sign = message => wallet.signMessage(message), google_sub = randomBytes(8).toString("hex") } = {})
{
    const context = await browser.newContext();
    const page = await context.newPage();
    page.setDefaultTimeout(15_000);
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

    await page.exposeFunction("test_google", (client_id, nonce) => google_token(google_sub, client_id, nonce));
    await page.route("https://accounts.google.com/gsi/client", route =>
        route.fulfill({ contentType: "text/javascript", body: GOOGLE_SCRIPT }));

    await page.goto(CLIENT);
    await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});
    await page.locator("#enter").waitFor();
    return { page, context, log, wallet, google_sub };
}

async function register(page)
{
    const name = random_name();
    await page.fill(".swal2-input", name);
    await page.click(".swal2-confirm");
    await page.getByText("You have successfully registered.").waitFor();
    await page.click(".swal2-confirm");
    await page.getByText(`Play as ${name}`).waitFor();
    return name;
}

async function google_sign_in(page)
{
    await page.click("#google-button");
    await page.click("#fake-google");
    await page.locator("#google-button").waitFor({ state: "hidden" });
}

async function expect_locked(page, selector)
{
    await page.locator(selector).click();
    await page.getByText("Connect a wallet to unlock this.").waitFor();
    await page.click(".swal2-confirm");
    await page.locator(".swal2-container").waitFor({ state: "hidden" });
}

/** The status of an API request or WebSocket handshake made with this browser's cookies. */
async function status_of(context, method, path)
{
    const cookies = (await context.cookies(CLIENT)).map(({ name, value }) => `${name}=${value}`).join("; ");
    const upgrade = { Connection: "Upgrade", Upgrade: "websocket", "Sec-WebSocket-Version": "13", "Sec-WebSocket-Key": randomBytes(16).toString("base64") };
    return new Promise((resolve, reject) =>
    {
        const request = http_request(SERVER + path,
        {
            method,
            headers: { Origin: CLIENT, Cookie: cookies, "Content-Type": "application/json", ...(method === "GET" ? upgrade : {}) }
        });
        request.on("response", response => { response.resume(); resolve(response.statusCode); });
        request.on("upgrade", (response, socket) => { socket.destroy(); resolve(response.statusCode); });
        request.on("error", reject);
        request.end(path === "/register" ? JSON.stringify({ name: random_name() }) : undefined);
    });
}

async function create_sandbox(page, is_private = false)
{
    const created = page.waitForResponse(response => response.url().includes("/create_server"));
    await page.click("#new_server");
    if (is_private) await page.check("#privacy-checkbox", { force: true });
    await page.click(".swal2-confirm");
    const response = await created;
    assert.equal(response.status(), 200);
    const sandbox = await response.json();
    await page.keyboard.press("Escape");
    return sandbox;
}

async function log_in(options)
{
    const session = await open(options);
    await session.page.click("#wallet-button");
    const name = await register(session.page);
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

describe("wallet login", { concurrency: 3 }, () =>
{
    it("lets guests play but not create sandboxes", async () =>
    {
        const { page, log } = await open({ wallet: null });
        await expect_locked(page, "#new_server");
        await expect_locked(page, "[id='1v1']");
        await spawn(page, "guest");

        await page.reload();
        await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});
        await page.click("#wallet-button");
        await page.getByText("No wallet found.").waitFor();

        assert.deepEqual(log.errors, []);
        assert.deepEqual(log.urls.filter(url => /firebase|identitytoolkit|accounts\.google|googletagmanager|google-analytics|scoring.*token=/.test(url)), []);
    });

    it("logs in, survives a reload, creates a sandbox and logs out", async () =>
    {
        const { page, context, log, wallet, name } = await log_in();
        const [cookie] = await context.cookies(CLIENT);
        assert.deepEqual([cookie.name, cookie.httpOnly, cookie.sameSite], ["session", true, "Strict"]);

        await page.reload();
        await page.getByText(`Play as ${name}`).waitFor();
        await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});

        const sandbox = await create_sandbox(page);
        assert.equal(sandbox.host, (await player_info(name)).id);

        await page.click("#logout-button");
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
            assert.ok(await page.locator("#wallet-button").isVisible());
            assert.ok(!await page.locator("#logout-button").isVisible());
        }));
    });

    it("limits players without a wallet to the arena until they link one", async () =>
    {
        const host = await log_in();
        const sandbox = await create_sandbox(host.page);

        const { page, context, log, google_sub, wallet } = await open();
        await google_sign_in(page);
        assert.ok(!await page.locator(".swal2-input").isVisible(), "asked for a name without a wallet");
        await expect_locked(page, "#new_server");
        await expect_locked(page, "[id='1v1']");

        const [arena] = (await (await fetch(`${SERVER}/servers`)).json()).filter(server => !server.host);
        const guest = await browser.newContext();
        const checks =
        [
            ["GET", `/scoring?id=${arena.id}`, 101, 101],
            ["GET", `/scoring?id=${sandbox.id}`, 401, 403],
            ["GET", "/1v1?id=null", 401, 403],
            ["POST", "/create_server?private=false", 401, 403],
            ["POST", "/register", 401, 403]
        ];
        for (const [method, path, as_guest, as_google] of checks)
        {
            assert.equal(await status_of(guest, method, path), as_guest, `guest ${path}`);
            assert.equal(await status_of(context, method, path), as_google, `Google ${path}`);
        }

        // An invite link leads back to the arena.
        await page.goto(`${CLIENT}/#${sandbox.id}?region=nyc`);
        await page.reload();
        await page.getByText("Connect a wallet to unlock this.").waitFor();
        await page.click(".swal2-confirm");
        await page.waitForFunction(id => window.location.hash.startsWith("#" + id), arena.id);
        await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});
        await spawn(page, "google");

        await page.reload();
        await page.locator("#discord-modal-close").click({ timeout: 3_000 }).catch(() => {});
        await page.click("#wallet-button");
        const name = await register(page);
        assert.equal(await status_of(context, "GET", `/scoring?id=${sandbox.id}`), 101);
        assert.deepEqual(log.errors, []);

        // Google alone now reaches the full account from another browser.
        const other = await open({ wallet: null, google_sub });
        await google_sign_in(other.page);
        await other.page.getByText(`Play as ${name}`).waitFor();
        assert.ok(!await other.page.locator("#wallet-button").isVisible());
        assert.equal(await status_of(other.context, "GET", `/scoring?id=${sandbox.id}`), 101);

        const leaks = [...log.bodies, ...other.log.bodies].filter(body => body.includes(google_sub)
            || (body.toLowerCase().includes(wallet.address.toLowerCase()) && !body.includes("wants you to sign in")));
        assert.deepEqual(leaks, []);
    });

    it("links Google to a wallet account and refuses a second one", async () =>
    {
        const first = await log_in();
        await google_sign_in(first.page);
        await first.page.getByText("Your wallet and Google login are now linked.").waitFor();
        await first.page.getByText(`Play as ${first.name}`).waitFor();

        const second = await log_in({ google_sub: first.google_sub });
        await second.page.click("#google-button");
        await second.page.click("#fake-google");
        await second.page.getByText("This login belongs to another account").waitFor();
    });

    it("hides Google login when it is off and explains when its script is blocked", async () =>
    {
        const { page } = await open();
        await page.unroute("https://accounts.google.com/gsi/client");
        await page.route("https://accounts.google.com/gsi/client", route => route.abort());
        await page.click("#google-button");
        await page.getByText("Could not load Google sign-in.").waitFor();

        await page.route("**/auth/config", route => route.fulfill(
        {
            json: { google_client_id: null },
            headers: { "Access-Control-Allow-Origin": CLIENT, "Access-Control-Allow-Credentials": "true" }
        }));
        await page.reload();
        await page.getByText("Play as guest").waitFor();
        await page.waitForTimeout(500);
        assert.ok(!await page.locator("#google-button").isVisible());
        assert.ok(await page.locator("#wallet-button").isVisible());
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

Start both in separate terminals. Check that `serve` prints port 3000, because it silently picks another port when that one is taken.

```bash
(cd server && cargo run --release --locked)
```

```bash
npm run serve
```

Run: `(cd e2e && npm install && npm test)`
Expected: failures, because `#google-button` and `#logout-button` do not exist

- [ ] **Step 3: Add the shared session module**

Create `views/ts/auth/session.ts`:

```ts
import { SERVER_URLS } from "../const/consts";

/** A logged-in player. */
export interface User
{
    uid: string,
    /** Null until the player registers a name, which needs a wallet. */
    name: string | null,
    /** Players without a wallet can only play in the arena. */
    has_wallet: boolean,
    has_google: boolean
}

type Listener = (user: User | null) => void;

const API_URL: string = SERVER_URLS.nyc.replace("wss", "https").replace("ws", "http");

let user: User | null = null;
let listener: Listener = () => {};

export function post(path: string, body: object): Promise<Response>
{
    return fetch(API_URL + path,
    {
        method: "POST",
        credentials: "include",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body)
    });
}

const session =
{
    /** Google's client ID, or null when Google login is turned off. */
    google_client_id: null as string | null,

    /** The logged-in player, or null for guests. */
    current_user: (): User | null => user,

    /** Whether everything beyond the arena is unlocked. */
    has_wallet: (): boolean => user !== null && user.has_wallet,

    /** Sends a verified login. Links it to the current account if the player is logged in. */
    async finish(path: string, body: object): Promise<void>
    {
        const response = await post(path, { ...body, link: user !== null });
        if (response.status === 401) throw new Error("Sign-in expired. Please try again.");
        if (response.status === 409) throw new Error("This login belongs to another account, or your account already has a different one linked.");
        if (!response.ok) throw new Error("Could not log in. Please try again.");
        user = await response.json();
        listener(user);
    },

    async logout(): Promise<void>
    {
        const response = await post("/auth/logout", {});
        if (!response.ok) throw new Error("Could not log out. Please try again.");
        // Guests cannot stay in a sandbox, so go back to the arena.
        window.location.hash = "";
        user = null;
        listener(user);
    },

    /** Loads the settings and the player. Falls back to guest if the server is unreachable. */
    async refresh(): Promise<void>
    {
        let restored: User | null = null;
        try
        {
            const [config, me] = await Promise.all(["/auth/config", "/auth/me"].map(path =>
                fetch(API_URL + path, { credentials: "include" })));
            if (config.ok) session.google_client_id = (await config.json()).google_client_id;
            if (me.ok) restored = await me.json();
        }
        catch (_) {}
        user = restored;
        listener(user);
    },

    /** Sets the function called after every login, link, logout and refresh. */
    on_change(callback: Listener): void
    {
        listener = callback;
    }
};

export default session;
```

- [ ] **Step 4: Add the Google module**

Create `views/ts/auth/google.ts`:

```ts
import session, { post } from "./session";

const SCRIPT_URL: string = "https://accounts.google.com/gsi/client";

let script: Promise<void> | null = null;

/** Loads Google's script the first time it is needed. */
function load_script(): Promise<void>
{
    if (!script)
    {
        script = new Promise((resolve, reject) =>
        {
            const element = document.createElement("script");
            element.src = SCRIPT_URL;
            element.onload = () => resolve();
            element.onerror = () =>
            {
                script = null;
                element.remove();
                reject(new Error("Could not load Google sign-in. You can still connect a wallet."));
            };
            document.head.appendChild(element);
        });
    }
    return script;
}

/** Shows Google's button and logs in with it. Throws an error whose message can be shown to the player. */
export default async function connect_google(): Promise<void>
{
    const [response] = await Promise.all([post("/auth/google/nonce", {}), load_script()]);
    if (!response.ok) throw new Error("Could not start the login. Please try again.");
    const { nonce } = await response.json();

    const token = await new Promise<string | null>(resolve =>
    {
        /** @ts-ignore */
        window.Swal.fire({
            title: "Sign in with Google",
            html: "<div id='google-dialog' style='display: flex; justify-content: center;'></div>",
            showConfirmButton: false,
            showCloseButton: true,
            didOpen: () =>
            {
                /** @ts-ignore */
                const google = window.google.accounts.id;
                google.initialize({
                    client_id: session.google_client_id,
                    nonce,
                    callback: (result: any) =>
                    {
                        resolve(result.credential);
                        /** @ts-ignore */
                        window.Swal.close();
                    }
                });
                google.renderButton(document.getElementById("google-dialog"), { type: "standard", size: "large" });
            }
        }).then(() => resolve(null));
    });
    if (token) await session.finish("/auth/google", { token });
}
```

- [ ] **Step 5: Reduce `wallet.ts` to the wallet**

Replace `views/ts/auth/wallet.ts`:

```ts
import session, { post } from "./session";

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

/** "0x" and 65 bytes. Smart contract wallets return other lengths. */
const SIGNATURE_LENGTH: number = 132;
/** The EIP-1193 error code for a request the player declined. */
const REJECTED: number = 4001;

const wallets: Map<string, AnnouncedWallet> = new Map();

window.addEventListener("eip6963:announceProvider", (event: any) =>
{
    wallets.set(event.detail.info.uuid, event.detail);
});
window.dispatchEvent(new Event("eip6963:requestProvider"));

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

async function sign_in(provider: WalletProvider): Promise<void>
{
    const [address] = await provider.request({ method: "eth_requestAccounts" });

    const challenge = await post("/auth/nonce", { address });
    if (!challenge.ok) throw new Error(await challenge.text() || "Could not start the login.");
    const { nonce, message } = await challenge.json();

    const hex = [...new TextEncoder().encode(message)].map(byte => byte.toString(16).padStart(2, "0")).join("");
    const signature: string = await provider.request({ method: "personal_sign", params: ["0x" + hex, address] });
    if (signature.length !== SIGNATURE_LENGTH) throw new Error("Smart contract wallets are not supported yet.");

    await session.finish("/auth/verify", { nonce, signature });
}

/** Logs in with a browser wallet. Throws an error whose message can be shown to the player. */
export default async function connect_wallet(): Promise<void>
{
    const provider = await choose_provider();
    if (!provider) return;

    try
    {
        await sign_in(provider);
    }
    catch (error: any)
    {
        throw error?.code === REJECTED ? new Error("Sign-in cancelled.") : error;
    }
}
```

- [ ] **Step 6: Update the menu**

```diff
diff --git a/views/public/index.html b/views/public/index.html
--- a/views/public/index.html
+++ b/views/public/index.html
@@ -197,4 +197,10 @@
                             Connect wallet
                         </button>
+                        <button class="play-with stroke" id="google-button" style="display: none; background-color: #A01748; border: 3px solid rgba(0, 0, 0, 0.3);" onmouseover="this.style.boxShadow = '0px 0px 10px #A0174890'" onmouseout="this.style.boxShadow = ''">
+                            Sign in with Google
+                        </button>
+                        <button class="play-with stroke" id="logout-button" style="display: none; background-color: #A01748; border: 3px solid rgba(0, 0, 0, 0.3);" onmouseover="this.style.boxShadow = '0px 0px 10px #A0174890'" onmouseout="this.style.boxShadow = ''">
+                            Log out
+                        </button>
                     </div>
                 </div>
diff --git a/views/ts/connection/websocket.ts b/views/ts/connection/websocket.ts
--- a/views/ts/connection/websocket.ts
+++ b/views/ts/connection/websocket.ts
@@ -1,3 +1,3 @@
-import wallet from "../auth/wallet";
+import session from "../auth/session";
 import Client from "../client";
 import { IS_PROD, PROTIPS, SERVER_URLS } from "../const/consts";
@@ -77,5 +77,5 @@ export default class WebSocketManager
     public get is_host()
     {
-        const uid = wallet.current_user()?.uid;
+        const uid = session.current_user()?.uid;
         return uid && this.current_server?.host == uid;
     }
diff --git a/views/ts/rendering/elements.ts b/views/ts/rendering/elements.ts
--- a/views/ts/rendering/elements.ts
+++ b/views/ts/rendering/elements.ts
@@ -7,5 +7,7 @@ import Vector from "../utils/vector";
 
 import theme from "../const/default_theme";
-import wallet, { User } from "../auth/wallet";
+import connect_google from "../auth/google";
+import session, { User } from "../auth/session";
+import connect_wallet from "../auth/wallet";
 import Colour from "../utils/color";
 import { TANK_DEFS } from "../const/tankdefs";
@@ -34,6 +36,8 @@ export default class Elements
     /** The play button element. */
     public readonly play_button: HTMLButtonElement = document.getElementById("enter")! as HTMLButtonElement;
-    /** The wallet login and logout button. */
+    /** The login buttons. Logged-in players see the ones they have not linked. */
     public readonly wallet_button: HTMLButtonElement = document.getElementById("wallet-button")! as HTMLButtonElement;
+    public readonly google_button: HTMLButtonElement = document.getElementById("google-button")! as HTMLButtonElement;
+    public readonly logout_button: HTMLButtonElement = document.getElementById("logout-button")! as HTMLButtonElement;
     
     /** The clan button element. */
@@ -400,5 +404,5 @@ export default class Elements
             }
             
-            this.play_button.innerText = `Play as ${wallet.current_user()?.name || "guest"}`;
+            this.play_button.innerText = `Play as ${session.current_user()?.name || "guest"}`;
 
             this.scoring.classList.add("selected");
@@ -1410,35 +1414,17 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
         });
 
-        this.wallet_button.addEventListener("click", async () =>
-        {
-            this.wallet_button.disabled = true;
-            try
-            {
-                if (wallet.current_user()) await wallet.logout();
-                else await wallet.connect();
-            }
-            catch (error: any)
-            {
-                /** @ts-ignore */
-                window.Swal.fire({ icon: "error", title: "Error", text: error.message });
-            }
-            this.wallet_button.disabled = false;
-        });
+        this.add_login_action(this.wallet_button, connect_wallet);
+        this.add_login_action(this.google_button, connect_google);
+        this.add_login_action(this.logout_button, session.logout);
 
-        wallet.on_change((user: User | null) =>
+        this.update_account(null);
+        session.on_change((user: User | null) =>
         {
+            this.update_account(user);
             // Reconnects, so the game connection uses the new identity.
             this.reload_servers();
-
-            this.clan_button.classList.remove("disabled");
-            this.new_server.classList.toggle("disabled", !user);
-            this.new_server.onclick = user ? null : this.new_server_on_click.bind(this);
-            this.ranked.onclick = this.ranked_onclick.bind(this, !user);
-            this.wallet_button.innerText = user ? "Log out" : "Connect wallet";
-            this.play_button.innerText = `Play as ${user?.name || "guest"}`;
-
-            if (user && !user.name) this.choose_name();
+            if (user?.has_wallet && !user.name) this.choose_name();
         });
-        wallet.refresh();
+        session.refresh();
 
         this.client.polyfight_canvas.minimap_canvas.addEventListener("click", () =>
@@ -2249,5 +2235,5 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
                         text: "You have successfully registered."
                     });
-                    await wallet.refresh();
+                    await session.refresh();
                 }
             });
@@ -2280,4 +2266,13 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
             {
                 const id = window.location.hash.slice(1).split("?")[0];
+
+                if (!session.has_wallet() && this.client.polyfight_connection.servers.some(server => server.id === id && server.host))
+                {
+                    clearInterval(interval);
+                    this.notify_locked();
+                    window.location.hash = "";
+                    this.reload_servers();
+                    return;
+                }
                 
                 const span = document.createElement("span");
@@ -2307,5 +2302,5 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
                 {
                     /** @ts-ignore */
-                    await window.Swal.fire({ icon: "error", title: "Invalid ID", text: "The ID you entered is invalid, the lobby is full, or you are not allowed to join." });
+                    await window.Swal.fire({ icon: "error", title: "Invalid ID", text: "The ID you entered is invalid, the lobby is full, or you need to connect a wallet to join." });
                     window.location.hash = "";
                     this.servers.removeChild(span);
@@ -2361,4 +2356,5 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
 
                         if (force_id === "PANIC!") return;
+                        if (selected.host && !session.has_wallet()) return this.notify_locked();
     
                         const previously_selected = this.servers.querySelector("#server-entry.selected");
@@ -2386,5 +2382,5 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
                     });
     
-                    if (!already_selected)
+                    if (!already_selected && (!server.host || session.has_wallet()))
                     {
                         already_selected = true;
@@ -2408,5 +2404,5 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
         
         /** @ts-ignore */
-        const fetch_data = window.fetch_data = async (identifier = wallet.current_user()?.uid ?? "") =>
+        const fetch_data = window.fetch_data = async (identifier = session.current_user()?.uid ?? "") =>
         {
             this.stats_leaderboard_categories.innerHTML = "<span class='stroke' style='font-size: 36px;'>Loading, please wait...</span>";
@@ -2416,5 +2412,5 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
                 method: "POST",
                 headers: { "Content-Type": "application/json" },
-                body: JSON.stringify({ identifier, category: identifier == wallet.current_user()?.uid ? "uid" : "name" })
+                body: JSON.stringify({ identifier, category: identifier == session.current_user()?.uid ? "uid" : "name" })
             })
                 .then(r =>
@@ -2711,14 +2707,57 @@ net_replace_color 17 0xC0C0C0	Fallen Bosses, Sleeping Arena Closers
     }
 
-    private new_server_on_click(): void
+    /** Shows what the player has unlocked and which logins they can still add. */
+    private update_account(user: User | null): void
+    {
+        const unlocked = user !== null && user.has_wallet;
+        this.clan_button.classList.remove("disabled");
+        this.new_server.classList.toggle("disabled", !unlocked);
+        this.new_server.onclick = unlocked ? null : this.notify_locked.bind(this);
+        this.ranked.onclick = this.ranked_onclick.bind(this, !unlocked);
+
+        this.wallet_button.style.display = unlocked ? "none" : "";
+        this.google_button.style.display = !session.google_client_id || user?.has_google ? "none" : "";
+        this.logout_button.style.display = user ? "" : "none";
+        this.play_button.innerText = `Play as ${user?.name || "guest"}`;
+    }
+
+    /** Tells players without a wallet why something is unavailable. */
+    private notify_locked(): void
     {
-        this.client.polyfight_canvas.add_notification({ message: "Connect a wallet to create a new server.", r: 255, g: 0, b: 0 });
+        /** @ts-ignore */
+        window.Swal.fire({ icon: "info", title: "Wallet needed", text: "Connect a wallet to unlock this." });
     };
 
+    /** Runs a login action on click, and shows its errors. */
+    private add_login_action(button: HTMLButtonElement, action: () => Promise<void>): void
+    {
+        button.addEventListener("click", async () =>
+        {
+            const before = session.current_user();
+            button.disabled = true;
+            try
+            {
+                await action();
+                const after = session.current_user();
+                if (before && after !== before && after?.has_wallet && after.has_google && after.name)
+                {
+                    /** @ts-ignore */
+                    window.Swal.fire({ icon: "success", title: "Linked", text: "Your wallet and Google login are now linked." });
+                }
+            }
+            catch (error: any)
+            {
+                /** @ts-ignore */
+                window.Swal.fire({ icon: "error", title: "Error", text: error.message });
+            }
+            button.disabled = false;
+        });
+    }
+
     private ranked_onclick(disabled: boolean): void
     {
         if (disabled)
         {
-            this.client.polyfight_canvas.add_notification({ message: "Connect a wallet to play in 1v1 modes.", r: 255, g: 0, b: 0 });
+            this.notify_locked();
         }
         else
```

- [ ] **Step 7: Rebuild and run the tests to verify they pass**

```bash
PROD=false npm run build
```

Expected: `compiled with` warnings only, no `ERROR`

Run: `(cd e2e && npm test)`
Expected: 7 tests pass in about 90 seconds

- [ ] **Step 8: Commit**

```bash
git add -A && git status --short | grep -E 'tokens\.txt|test-key'
```

Expected: no output. Then:

```bash
git commit -m "feat: sign in with Google and link a wallet"
```

### Task 5: Check the production client and update the guide

**Files:**
- Modify: `docs/LOCAL_SETUP.md`

**Interfaces:**
- Consumes: the finished server, client and browser tests
- Produces: Google setup, test and deployment instructions

- [ ] **Step 1: Make a production client in a temporary copy**

```bash
PROD_COPY=$(mktemp -d)
rsync -a --exclude node_modules --exclude .git --exclude server --exclude e2e ./ "$PROD_COPY/"
ln -s "$PWD/node_modules" "$PROD_COPY/node_modules"
sed -i.bak 's/IS_PROD: boolean = false/IS_PROD: boolean = true/' "$PROD_COPY/views/ts/const/consts.ts"
(cd "$PROD_COPY" && PROD=true npm run build)
```

Expected: `OBFUSCATING DONE!`

- [ ] **Step 2: Run the browser tests against it**

Stop the development client, serve the copy on port 3000 instead and check that it printed that port:

```bash
(cd "$PROD_COPY" && npx serve views/public --no-clipboard -l 3000)
```

Run: `(cd e2e && npm test)`
Expected: 7 tests pass

- [ ] **Step 3: Update the guide**

````diff
diff --git a/docs/LOCAL_SETUP.md b/docs/LOCAL_SETUP.md
--- a/docs/LOCAL_SETUP.md
+++ b/docs/LOCAL_SETUP.md
@@ -40,8 +40,9 @@ MYSQL_PASSWORD= localdev
 ALLOWED_ORIGINS= http://localhost:3000,http://127.0.0.1:3000
 PROXY_API_KEY= placeholder
+GOOGLE_CLIENT_ID=
 EOF
 ```
 
-Keep the `KEY= value` format, including the space after `=`. The file is gitignored; never commit real keys. `ALLOWED_ORIGINS` lists the sites players may log in from, separated by commas.
+Keep the `KEY= value` format, including the space after `=`. The file is gitignored; never commit real keys. `ALLOWED_ORIGINS` lists the sites players may log in from, separated by commas. An empty `GOOGLE_CLIENT_ID` hides Google login.
 
 ### 3. Install client dependencies
@@ -83,5 +84,12 @@ The server tests need the MySQL container. They use a separate `polyfight_test`
 ```
 
-The browser tests need the server and client running. They use throwaway wallets and take about 90 seconds, because the 1v1 test waits for a forfeit.
+The browser tests need the server and client running. They use throwaway wallets and take about 90 seconds, because the 1v1 test waits for a forfeit. They also simulate Google with a local test key, so put these lines in `server/tokens.txt` in place of `GOOGLE_CLIENT_ID=` and restart the server first:
+
+```
+GOOGLE_CLIENT_ID= e2e.apps.googleusercontent.com
+GOOGLE_KEYS_URL= http://127.0.0.1:3999/
+```
+
+With these lines, real Google logins do not work. Remove `GOOGLE_KEYS_URL` afterwards. Run one browser test suite at a time; two at once can overload the machine and time out.
 
 ```sh
@@ -109,11 +117,26 @@ Both should return `200`. `/servers` should list one `FFA` server.
 For multiplayer, open a second browser window and join with another name.
 
+### What each login unlocks
+
+| Signed in with | Arena | Sandboxes, 1v1, ELO and a registered name |
+|---|---|---|
+| Nothing, or Google only | Yes | No |
+| A wallet, or Google with a linked wallet | Yes | Yes |
+
 ### Wallet login
 
 1. Install a browser wallet such as MetaMask. An empty account is enough; logging in is free.
 2. Click **Connect wallet**, approve the connection and sign the message.
-3. Choose a player name. The button changes to **Log out**, and **New** can now create a sandbox.
+3. Choose a player name. **Log out** appears, and **New** can now create a sandbox.
 4. Reload the page. You should still be logged in.
 
+### Google login
+
+1. In the [Google Cloud console](https://console.cloud.google.com/auth/clients), create an OAuth client of type **Web application**.
+2. Under **Authorized JavaScript origins**, add `http://localhost` and `http://localhost:3000`. No redirect address or client secret is needed.
+3. Set `GOOGLE_CLIENT_ID` in `server/tokens.txt` to the client ID, remove any `GOOGLE_KEYS_URL` line, and restart the server.
+4. Open <http://localhost:3000> (not `127.0.0.1`), click **Sign in with Google** and use Google's button. **New** and **1v1** stay locked.
+5. Click **Connect wallet**. This links the wallet and unlocks everything. Google alone now signs in to the same account.
+
 To try a 1v1 by hand, log in with a different wallet in a second browser profile.
 
@@ -131,4 +154,7 @@ The escrow and payout features described in the README are not in this repositor
 | Client stays on "Connecting..." | Check that the server is running, you opened `localhost` or `127.0.0.1` (not a LAN address), and the client was rebuilt. |
 | `403` "This origin is not allowed." | Add the exact address in the browser bar (scheme, host and port) to `ALLOWED_ORIGINS` in `server/tokens.txt`, then restart the server. |
+| "Could not fetch Google's keys" in the server log | The server cannot reach `www.googleapis.com`, or `GOOGLE_KEYS_URL` is still set. |
+| Google reports that the origin is not allowed | Add the address to the OAuth client's JavaScript origins. Changes can take a few minutes. |
+| Database errors about the `google_id` column | The local database predates Google login. Run `docker rm -f tankwager-mysql` and start again from step 1. |
 | A script gets `ECONNREFUSED ::1:8081` | The server listens on IPv4 only. Use `127.0.0.1`. |
 
@@ -147,4 +173,5 @@ To delete the local database as well, run `docker rm tankwager-mysql`.
 - Set `PRODUCTION` to `true` in `server/src/utils/config.rs`. It selects the `polyfight_prod` database and restricts login cookies to HTTPS.
 - Set `ALLOWED_ORIGINS` to your site, for example `https://play.example`, with no local addresses.
+- For Google login, set `GOOGLE_CLIENT_ID` and add your site to the OAuth client's JavaScript origins. The server needs outbound access to `www.googleapis.com`.
 - Run the reverse proxy on the same machine and have it set `X-Real-IP` to the client address, replacing any value the client sent. Block port 8081 in the firewall, because the server listens on all interfaces.
 - The server port changed from 8080 to 8081. Update the reverse proxy or change `PORT` back.
````

- [ ] **Step 4: Run the server tests again**

Run: `(cd server && cargo test --locked -- --include-ignored)`
Expected: `32 passed`

- [ ] **Step 5: Turn the test settings off**

```bash
sed -i.bak '/^GOOGLE_KEYS_URL/d; s/^GOOGLE_CLIENT_ID=.*/GOOGLE_CLIENT_ID= /' server/tokens.txt && rm server/tokens.txt.bak
```

- [ ] **Step 6: Commit, then stop the local services**

```bash
git add docs && git commit -m "docs: cover Google login and account linking"
docker stop tankwager-mysql
```

Stop the server and client with Ctrl+C.

- [ ] **Step 7: Try one real Google login**

This needs your own OAuth client ID. Follow "Google login" in `docs/LOCAL_SETUP.md`.
