//! Authenticated encryption for LAN sync traffic.
//! Both machines derive the same key from the sync passphrase; anything that does not
//! decrypt is rejected, so the passphrase doubles as the pairing secret.

use anyhow::{anyhow, Result};
use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};

const SALT: &[u8] = b"claude-switch/lan-sync/v1";
const ROUNDS: u32 = 200_000;

#[derive(Clone)]
pub struct SyncKey(ChaCha20Poly1305);

impl SyncKey {
    pub fn derive(passphrase: &str) -> SyncKey {
        let mut key = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<sha2::Sha256>(passphrase.as_bytes(), SALT, ROUNDS, &mut key);
        SyncKey(ChaCha20Poly1305::new(Key::from_slice(&key)))
    }

    pub fn seal(&self, plain: &[u8]) -> Result<Vec<u8>> {
        let nonce = ChaCha20Poly1305::generate_nonce(&mut OsRng);
        let mut out = nonce.to_vec();
        out.extend(self.0.encrypt(&nonce, plain).map_err(|_| anyhow!("encrypt failed"))?);
        Ok(out)
    }

    pub fn open(&self, sealed: &[u8]) -> Result<Vec<u8>> {
        if sealed.len() < 12 + 16 {
            return Err(anyhow!("message too short"));
        }
        let (nonce, ct) = sealed.split_at(12);
        self.0
            .decrypt(Nonce::from_slice(nonce), ct)
            .map_err(|_| anyhow!("wrong sync passphrase or corrupted message"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seal_open() {
        let a = SyncKey::derive("correct horse");
        let b = SyncKey::derive("correct horse");
        let c = SyncKey::derive("wrong");
        let m = a.seal(b"hello").unwrap();
        assert_eq!(b.open(&m).unwrap(), b"hello");
        assert!(c.open(&m).is_err());
    }
}
