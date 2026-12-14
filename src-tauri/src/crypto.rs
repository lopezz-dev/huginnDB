//! Sealing a secret at rest: AES-256-GCM under a 256-bit key, with the nonce
//! and ciphertext as base64 so they can sit in a JSON file.
//!
//! The app lock's vault (`crate::vault::file`) and the VPN profile store
//! (`crate::vpn::store`) both seal with these, so there is one implementation
//! of the cipher to review. Each caller binds its ciphertexts to where they
//! belong through the associated data (`aad`): a blob pasted from another
//! record, or another file, fails to open instead of opening something else.
//!
//! Errors are plain text without a file name; the caller knows which file it
//! read and wraps them in its own error.

use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Key as AesKey, Nonce,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use rand::{rngs::OsRng, RngCore};
use zeroize::Zeroizing;

/// `N` bytes from the operating system's random source.
pub fn random<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    OsRng.fill_bytes(&mut out);
    out
}

/// A new random key, wiped when dropped.
pub fn new_key() -> Zeroizing<[u8; 32]> {
    Zeroizing::new(random::<32>())
}

/// `value` decoded from base64, or why not.
pub fn decode(field: &str, value: &str) -> Result<Vec<u8>, String> {
    B64.decode(value)
        .map_err(|e| format!("{field} is not base64: {e}"))
}

pub fn encode(bytes: &[u8]) -> String {
    B64.encode(bytes)
}

/// Seals `plaintext` under `key`, bound to `aad`. Returns `(nonce,
/// ciphertext)` in base64. A fresh random nonce every time.
pub fn seal(key: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> Result<(String, String), String> {
    let nonce = random::<12>();
    let ciphertext = Aes256Gcm::new(AesKey::<Aes256Gcm>::from_slice(key))
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| "encryption failed".to_string())?;
    Ok((B64.encode(nonce), B64.encode(ciphertext)))
}

/// Opens what [`seal`] produced. `Ok(None)` when the tag does not verify: the
/// wrong key, the wrong `aad`, or a tampered blob, which cannot be told apart
/// by design. `Err` when the stored fields are malformed.
pub fn open(
    key: &[u8; 32],
    aad: &[u8],
    nonce: &str,
    ciphertext: &str,
) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
    let nonce = decode("nonce", nonce)?;
    if nonce.len() != 12 {
        return Err("a nonce is not 12 bytes".into());
    }
    let ciphertext = decode("ciphertext", ciphertext)?;
    Ok(Aes256Gcm::new(AesKey::<Aes256Gcm>::from_slice(key))
        .decrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: &ciphertext,
                aad,
            },
        )
        .ok()
        .map(Zeroizing::new))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_sealed_opens_with_the_same_key_and_aad_only() {
        let key = new_key();
        let (nonce, ct) = seal(&key, b"here", b"secret").unwrap();
        assert_eq!(
            open(&key, b"here", &nonce, &ct)
                .unwrap()
                .as_deref()
                .map(Vec::as_slice),
            Some(&b"secret"[..])
        );
        assert!(open(&key, b"elsewhere", &nonce, &ct).unwrap().is_none());
        assert!(open(&new_key(), b"here", &nonce, &ct).unwrap().is_none());
    }

    #[test]
    fn two_seals_of_the_same_text_differ() {
        let key = new_key();
        assert_ne!(
            seal(&key, b"a", b"x").unwrap(),
            seal(&key, b"a", b"x").unwrap()
        );
    }

    #[test]
    fn malformed_fields_are_an_error_not_a_wrong_key() {
        let key = new_key();
        assert!(open(&key, b"a", "not base64!", "AAAA").is_err());
        assert!(open(&key, b"a", &encode(&[0; 4]), "AAAA").is_err());
    }
}
