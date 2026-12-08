//! Persistent Ed25519 home identity key (`packages/core/src/machine/identity.ts`).

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use oc_storage::Database;
use rand::RngCore;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use serde_json::Value;
use thiserror::Error;

const KV_KEY: &str = "machine.home-key";
pub const SEED_BYTES: usize = 32;
pub const KEY_BYTES: usize = 32;
pub const SIGNATURE_BYTES: usize = 64;

#[derive(Debug, Error)]
#[error("Cannot use the home key at {}: {reason}. Every paired machine trusts this key, so it is never replaced.", file.display())]
pub struct InvalidKey {
    pub file: PathBuf,
    pub reason: String,
}

#[derive(Clone)]
pub struct IdentityKey {
    pub seed: [u8; SEED_BYTES],
    pub public_key: [u8; KEY_BYTES],
}

impl std::fmt::Debug for IdentityKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityKey")
            .field("public_key", &STANDARD.encode(self.public_key))
            .finish()
    }
}

impl IdentityKey {
    pub fn from_seed(seed: [u8; SEED_BYTES]) -> Result<Self, String> {
        let kp = Ed25519KeyPair::from_seed_unchecked(&seed)
            .map_err(|e| format!("invalid ed25519 seed: {e:?}"))?;
        let mut public_key = [0u8; KEY_BYTES];
        public_key.copy_from_slice(kp.public_key().as_ref());
        Ok(Self { seed, public_key })
    }

    pub fn generate() -> Self {
        let mut seed = [0u8; SEED_BYTES];
        rand::rng().fill_bytes(&mut seed);
        Self::from_seed(seed).expect("valid random seed")
    }

    pub fn sign(&self, bytes: &[u8]) -> [u8; SIGNATURE_BYTES] {
        let kp = Ed25519KeyPair::from_seed_unchecked(&self.seed).expect("valid stored seed");
        let sig = kp.sign(bytes);
        let mut out = [0u8; SIGNATURE_BYTES];
        out.copy_from_slice(sig.as_ref());
        out
    }
}

pub fn verify(public_key: &[u8], bytes: &[u8], signature: &[u8]) -> bool {
    if public_key.len() != KEY_BYTES || signature.len() != SIGNATURE_BYTES {
        return false;
    }
    UnparsedPublicKey::new(&ED25519, public_key)
        .verify(bytes, signature)
        .is_ok()
}

pub fn load_or_create_home_key(data_dir: &Path, db: &Database) -> Result<IdentityKey, InvalidKey> {
    let file = data_dir.join("machine").join("home-key");
    let invalid = |reason: String| InvalidKey {
        file: file.clone(),
        reason,
    };

    let seed_bytes = match std::fs::read(&file) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = file.parent() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    let mut builder = std::fs::DirBuilder::new();
                    builder.recursive(true).mode(0o700);
                    builder
                        .create(parent)
                        .map_err(|e| invalid(format!("could not create directory: {e}")))?;
                }
                #[cfg(not(unix))]
                {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| invalid(format!("could not create directory: {e}")))?;
                }
            }
            let generated = IdentityKey::generate().seed;
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&file) {
                Ok(mut fh) => {
                    fh.write_all(&generated)
                        .map_err(|e| invalid(format!("could not be written: {e}")))?;
                    generated.to_vec()
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => std::fs::read(&file)
                    .map_err(|re| invalid(format!("could not be read: {re}")))?,
                Err(e) => return Err(invalid(format!("could not be created: {e}"))),
            }
        }
        Err(err) => return Err(invalid(format!("could not be read: {err}"))),
    };

    if seed_bytes.len() != SEED_BYTES {
        return Err(invalid(format!(
            "expected {SEED_BYTES} bytes, got {}",
            seed_bytes.len()
        )));
    }
    let mut seed = [0u8; SEED_BYTES];
    seed.copy_from_slice(&seed_bytes);
    let key = IdentityKey::from_seed(seed).map_err(invalid)?;

    let b64 = STANDARD.encode(key.public_key);
    let existing = db
        .kv_get(KV_KEY)
        .ok()
        .flatten()
        .and_then(|v| v.as_str().map(str::to_owned));
    if let Some(prev) = existing
        && prev != b64
    {
        return Err(invalid(
            "does not match the key stored in KV; restore the matching key or clear KV".to_string(),
        ));
    }
    let _ = db.kv_set(KV_KEY, &Value::String(b64));
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ed25519_sign_and_verify_roundtrip() {
        let key = IdentityKey::generate();
        let msg = b"opencode-link-v1/home:test";
        let sig = key.sign(msg);
        assert!(verify(&key.public_key, msg, &sig));
        assert!(!verify(&key.public_key, b"other", &sig));
        assert!(!verify(&[0u8; 31], msg, &sig));
        assert!(!verify(&key.public_key, msg, &[0u8; 63]));
    }

    #[test]
    fn home_key_persists_and_verifies_against_kv() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("db.sqlite"), dir.path()).unwrap();
        let k1 = load_or_create_home_key(dir.path(), &db).unwrap();
        let k2 = load_or_create_home_key(dir.path(), &db).unwrap();
        assert_eq!(k1.public_key, k2.public_key);

        let wrong_file = dir.path().join("machine").join("home-key");
        std::fs::write(&wrong_file, [9u8; 32]).unwrap();
        let err = load_or_create_home_key(dir.path(), &db).unwrap_err();
        assert!(err.to_string().contains("does not match"));
    }
}
