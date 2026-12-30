//! Random tokens, token hashes, and document encryption.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use sha2::{Digest, Sha256};

/// A bearer secret: `prefix` + 32 random bytes, base64url. Only its
/// [`hash`] is stored.
pub fn new_token(prefix: &str) -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    token_of(prefix, &bytes)
}

/// The token of these bytes, which are as secret as it is: [`new_token`] with bytes
/// that can be made again.
pub fn token_of(prefix: &str, bytes: &[u8; 32]) -> String {
    format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes))
}

/// Whether `value` has the shape [`new_token`] gives with `prefix`: the
/// prefix and 43 characters of base64url. A token of any other shape was
/// never given out, so it is refused before the database.
pub fn is_token(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|rest| is_base64url(rest, 43))
}

/// Whether `value` is exactly `len` characters of base64url without padding.
pub fn is_base64url(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

pub fn hash(secret: &str) -> Vec<u8> {
    Sha256::digest(secret.as_bytes()).to_vec()
}

/// Whether two hashes are equal, compared in constant time.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

pub fn sha256(bytes: &[u8]) -> Vec<u8> {
    Sha256::digest(bytes).to_vec()
}

/// Lowercase hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Encrypts `plaintext` with AES-256-GCM. `context` (the claim and document
/// ids) is bound as associated data, so a ciphertext cannot be moved to
/// another row. Returns `(nonce, ciphertext)`.
pub fn seal(key: &[u8; 32], context: &[u8], plaintext: &[u8]) -> anyhow::Result<(Vec<u8>, Vec<u8>)> {
    let mut nonce = [0u8; 12];
    rand::rng().fill_bytes(&mut nonce);
    let ciphertext = Aes256Gcm::new(key.into())
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: plaintext, aad: context })
        .map_err(|_| anyhow::anyhow!("document encryption failed"))?;
    Ok((nonce.to_vec(), ciphertext))
}

pub fn open(key: &[u8; 32], context: &[u8], nonce: &[u8], ciphertext: &[u8]) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(nonce.len() == 12, "bad nonce length");
    Aes256Gcm::new(key.into())
        .decrypt(Nonce::from_slice(nonce), Payload { msg: ciphertext, aad: context })
        .map_err(|_| anyhow::anyhow!("document decryption failed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_prefixed_and_unique() {
        let first = new_token("bwa_");
        assert!(first.starts_with("bwa_"));
        assert_eq!(first.len(), 4 + 43);
        assert_ne!(first, new_token("bwa_"));
    }

    #[test]
    fn sealed_documents_open_only_in_their_own_context() {
        let key = [7u8; 32];
        let (nonce, ciphertext) = seal(&key, b"claim-1/doc-1", b"%PDF-1.7").unwrap();
        assert_eq!(open(&key, b"claim-1/doc-1", &nonce, &ciphertext).unwrap(), b"%PDF-1.7");
        assert!(open(&key, b"claim-2/doc-1", &nonce, &ciphertext).is_err());
        assert!(open(&[8u8; 32], b"claim-1/doc-1", &nonce, &ciphertext).is_err());
    }
}
