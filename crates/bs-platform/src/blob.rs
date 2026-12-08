use std::path::Path;

use chacha20poly1305::{ChaCha20Poly1305, Key, KeyInit, Nonce, aead::Aead};
use zeroize::Zeroizing;

use crate::PlatformError;

pub trait BlobProtector: Send + Sync {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, PlatformError>;
    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, PlatformError>;
}

pub struct PlatformBlobProtector;

impl PlatformBlobProtector {
    pub fn for_data_root(data_root: &Path) -> Box<dyn BlobProtector> {
        #[cfg(target_os = "windows")]
        let protector = crate::win::DpapiBlobProtector;
        #[cfg(target_os = "linux")]
        let protector = SystemBlobProtector::new(data_root, crate::linux::vault_key);
        #[cfg(target_os = "macos")]
        let protector = SystemBlobProtector::new(data_root, crate::macos::vault_key);
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        let protector = UnsupportedBlobProtector;
        let _ = data_root;
        Box::new(protector)
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
struct UnsupportedBlobProtector;

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
impl BlobProtector for UnsupportedBlobProtector {
    fn protect(&self, _plaintext: &[u8]) -> Result<Vec<u8>, PlatformError> {
        Err(PlatformError::Unsupported("secret vault"))
    }

    fn unprotect(&self, _ciphertext: &[u8]) -> Result<Vec<u8>, PlatformError> {
        Err(PlatformError::Unsupported("secret vault"))
    }
}

pub(crate) type VaultKey = Zeroizing<[u8; 32]>;

pub(crate) fn random_key() -> Result<VaultKey, PlatformError> {
    let mut key = Zeroizing::new([0; 32]);
    getrandom::fill(&mut *key).map_err(|_| PlatformError::SecretProtectionFailed)?;
    Ok(key)
}

/// An ephemeral test protector. Keep the instance to read the blobs it writes.
pub struct MemoryBlobProtector {
    key: VaultKey,
}

impl MemoryBlobProtector {
    pub fn new() -> Result<Self, PlatformError> {
        Ok(Self { key: random_key()? })
    }

    pub fn from_key(key: [u8; 32]) -> Self {
        Self {
            key: Zeroizing::new(key),
        }
    }
}

impl BlobProtector for MemoryBlobProtector {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, PlatformError> {
        encrypt(&self.key, plaintext)
    }

    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, PlatformError> {
        decrypt(&self.key, ciphertext)
    }
}

const NONCE_BYTES: usize = 12;

fn encrypt(key: &VaultKey, plaintext: &[u8]) -> Result<Vec<u8>, PlatformError> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(&**key));
    let mut nonce = [0; NONCE_BYTES];
    getrandom::fill(&mut nonce).map_err(|_| PlatformError::SecretProtectionFailed)?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), plaintext)
        .map_err(|_| PlatformError::SecretProtectionFailed)?;
    let mut blob = Vec::with_capacity(NONCE_BYTES + ciphertext.len());
    blob.extend_from_slice(&nonce);
    blob.extend_from_slice(&ciphertext);
    Ok(blob)
}

fn decrypt(key: &VaultKey, blob: &[u8]) -> Result<Vec<u8>, PlatformError> {
    let (nonce, ciphertext) = blob
        .split_at_checked(NONCE_BYTES)
        .ok_or(PlatformError::SecretProtectionFailed)?;
    ChaCha20Poly1305::new(Key::from_slice(&**key))
        .decrypt(Nonce::from_slice(nonce), ciphertext)
        .map_err(|_| PlatformError::SecretProtectionFailed)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
type KeyLoader = fn(&str, bool) -> Result<VaultKey, PlatformError>;

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct SystemBlobProtector {
    scope: String,
    load_key: KeyLoader,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl SystemBlobProtector {
    fn new(data_root: &Path, load_key: KeyLoader) -> Self {
        use sha2::{Digest, Sha256};

        Self {
            scope: format!(
                "{:x}",
                Sha256::digest(data_root.as_os_str().as_encoded_bytes())
            ),
            load_key,
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl BlobProtector for SystemBlobProtector {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, PlatformError> {
        // Keep discovery and first creation in one local critical section. The file-backed
        // store also serializes writers sharing a data root across processes.
        static KEY_CREATION: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let guard = KEY_CREATION
            .lock()
            .map_err(|_| PlatformError::SecretProtectionFailed)?;
        let key = (self.load_key)(&self.scope, true)?;
        drop(guard);
        encrypt(&key, plaintext)
    }

    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, PlatformError> {
        decrypt(&(self.load_key)(&self.scope, false)?, ciphertext)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn read_key(bytes: Zeroizing<Vec<u8>>) -> Result<VaultKey, PlatformError> {
    if bytes.len() != 32 {
        return Err(PlatformError::SecretProtectionFailed);
    }
    let mut key = Zeroizing::new([0; 32]);
    key.copy_from_slice(&bytes);
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_blob_authenticates_nonce_and_ciphertext() {
        let protector = MemoryBlobProtector::new().unwrap();
        let mut encrypted = protector.protect(b"test credentials").unwrap();
        assert_ne!(encrypted, b"test credentials");
        assert_ne!(encrypted, protector.protect(b"test credentials").unwrap());
        assert_eq!(
            protector.unprotect(&encrypted).unwrap(),
            b"test credentials"
        );
        assert!(
            MemoryBlobProtector::new()
                .unwrap()
                .unprotect(&encrypted)
                .is_err()
        );
        encrypted[0] ^= 1;
        assert!(protector.unprotect(&encrypted).is_err());
        assert!(protector.unprotect(b"short").is_err());
    }
}
