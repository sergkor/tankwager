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
