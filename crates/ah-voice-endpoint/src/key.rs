// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The endpoint's device key (`specs/Voice-Apps.md` § "Pairing and signed
//! requests", step 1).
//!
//! An Ed25519 key made on the endpoint's first start. This module keeps it in
//! a file only the endpoint's user can read (mode 0600 on Unix), the fallback
//! the spec names for a device without a platform key store; a device that
//! has one (Android Keystore, a TPM) keeps it there instead, through its own
//! code. The key never leaves the device: only its public half is sent.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_vault_crypto::sign::{ProvenanceSigner, ProvenanceVerifier};
use zeroize::Zeroize as _;

use crate::{b64, random_bytes};

/// The key file's name in the endpoint's state directory.
pub const KEY_FILE: &str = "endpoint-key";

/// Why the key could not be loaded or made.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("reading or writing {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path} is not an endpoint key (64 hex digits)")]
    Corrupt { path: PathBuf },
    #[error("{path} can be read by other users (mode {mode:o}); it must be 0600")]
    TooOpen { path: PathBuf, mode: u32 },
}

/// The endpoint's signing key.
pub struct EndpointKey {
    signer: ProvenanceSigner,
}

impl EndpointKey {
    /// Load the key from `dir`, or make one and store it there on first
    /// start. A key file other users can read is refused, not repaired: it
    /// may already have leaked, so the endpoint must be paired with a new key.
    pub fn load_or_create(dir: &Path) -> Result<Self, KeyError> {
        let path = dir.join(KEY_FILE);
        let io = |source: std::io::Error| KeyError::Io {
            path: path.clone(),
            source,
        };
        match fs::read_to_string(&path) {
            Ok(mut text) => {
                check_private(&path)?;
                let seed = hex::decode(text.trim()).ok().and_then(|b| <[u8; 32]>::try_from(b).ok());
                text.zeroize();
                let mut seed = seed.ok_or_else(|| KeyError::Corrupt { path: path.clone() })?;
                let signer = ProvenanceSigner::from_seed(seed);
                seed.zeroize();
                Ok(Self { signer })
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir_all(dir).map_err(io)?;
                let mut seed = random_bytes::<32>();
                let mut text = hex::encode(seed);
                write_private(&path, text.as_bytes()).map_err(io)?;
                text.zeroize();
                let signer = ProvenanceSigner::from_seed(seed);
                seed.zeroize();
                Ok(Self { signer })
            }
            Err(e) => Err(io(e)),
        }
    }

    /// The signing key, for [`crate::request::sign`].
    pub fn signer(&self) -> &ProvenanceSigner {
        &self.signer
    }

    /// The public key.
    pub fn verifier(&self) -> ProvenanceVerifier {
        self.signer.verifying_key()
    }

    /// The public key's 32 bytes.
    pub fn public_bytes(&self) -> [u8; 32] {
        self.verifier().to_bytes()
    }

    /// The public key as it is sent: base64url.
    pub fn public_b64(&self) -> String {
        b64(&self.public_bytes())
    }
}

/// Create `path` readable by its owner only, and write `bytes` to it.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Refuse a key file whose group or other bits are set.
fn check_private(path: &Path) -> Result<(), KeyError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(path)
            .map_err(|source| KeyError::Io {
                path: path.to_path_buf(),
                source,
            })?
            .permissions()
            .mode()
            & 0o777;
        if mode & 0o077 != 0 {
            return Err(KeyError::TooOpen {
                path: path.to_path_buf(),
                mode,
            });
        }
    }
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn made_once_then_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let first = EndpointKey::load_or_create(dir.path()).unwrap();
        let again = EndpointKey::load_or_create(dir.path()).unwrap();
        assert_eq!(first.public_bytes(), again.public_bytes());
        let other = tempfile::tempdir().unwrap();
        assert_ne!(
            first.public_bytes(),
            EndpointKey::load_or_create(other.path()).unwrap().public_bytes()
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_file_is_private_and_an_open_one_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        EndpointKey::load_or_create(dir.path()).unwrap();
        let path = dir.path().join(KEY_FILE);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            EndpointKey::load_or_create(dir.path()),
            Err(KeyError::TooOpen { .. })
        ));
    }

    #[test]
    fn a_corrupt_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        write_private(&dir.path().join(KEY_FILE), b"not a key").unwrap();
        assert!(matches!(
            EndpointKey::load_or_create(dir.path()),
            Err(KeyError::Corrupt { .. })
        ));
    }
}
