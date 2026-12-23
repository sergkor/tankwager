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
