use rand::Rng;

pub mod challenge;
pub mod session;
pub mod signature;

/// `N` cryptographically random bytes, as hex.
pub fn random_hex<const N: usize>() -> String
{
    let mut bytes = [0u8; N];
    rand::thread_rng().fill(&mut bytes[..]);
    hex::encode(bytes)
}
