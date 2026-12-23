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

/// Values waiting to be claimed once, keyed by nonce.
pub struct Pending<T>
{
    entries: HashMap<String, (T, Instant)>,
}

impl<T> Default for Pending<T>
{
    fn default() -> Self
    {
        Pending {
            entries: HashMap::new(),
        }
    }
}

impl<T> Pending<T>
{
    /// Stores the value `create` builds for a new nonce, and returns the nonce.
    /// Returns `None` if too many logins are pending.
    pub fn issue(&mut self, now: Instant, create: impl FnOnce(&str) -> T) -> Option<String>
    {
        if self.entries.len() >= MAX_CHALLENGES {
            self.entries.retain(|_, (_, expires)| *expires > now);
            if self.entries.len() >= MAX_CHALLENGES {
                return None;
            }
        }

        let nonce = random_hex::<16>();
        let value = create(&nonce);
        self.entries
            .insert(nonce.clone(), (value, now + CHALLENGE_LIFETIME));
        Some(nonce)
    }

    /// Removes a value, so each nonce works at most once.
    pub fn consume(&mut self, nonce: &str, now: Instant) -> Option<T>
    {
        self.entries
            .remove(nonce)
            .filter(|(_, expires)| *expires > now)
            .map(|(value, _)| value)
    }
}

/// A sign-in message waiting for its signature.
pub struct Challenge
{
    /// The lowercase address that must have signed the message.
    pub address: String,
    pub message: String,
}

/// Pending wallet sign-in messages.
#[derive(Default)]
pub struct ChallengeStore
{
    pending: Pending<Challenge>,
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
        let domain = origin.split("://").nth(1).unwrap_or(origin);
        let expires_utc = utc + chrono::Duration::seconds(CHALLENGE_LIFETIME.as_secs() as i64);
        let mut text = String::new();
        let nonce = self.pending.issue(now, |nonce| {
            text = format!(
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
            Challenge {
                address: address.to_string(),
                message: text.clone(),
            }
        })?;
        Some((nonce, text))
    }

    /// Removes a challenge, so each nonce works at most once.
    pub fn consume(&mut self, nonce: &str, now: Instant) -> Option<Challenge>
    {
        self.pending.consume(nonce, now)
    }
}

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
