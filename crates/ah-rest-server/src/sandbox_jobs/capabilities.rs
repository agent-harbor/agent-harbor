// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Signed capability manifest (spec § Capability manifest).
//!
//! The server holds an Ed25519 key; the manifest JSON is serialized once and
//! the signature covers exactly those bytes, which are shipped base64url
//! encoded in `payload`. Verifiers therefore never need JSON
//! canonicalization. Signature scheme: RFC 8032 Ed25519
//! (<https://www.rfc-editor.org/rfc/rfc8032>); encoding: RFC 4648 §5
//! base64url without padding.

use std::path::Path;

use ah_rest_api_contract::sandbox_jobs::{CapabilityManifest, SignedCapabilityManifest};
use anyhow::{Context, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use ed25519_dalek::{Signature, Signer as _, SigningKey, Verifier as _, VerifyingKey};
use sha2::{Digest as _, Sha256};

/// Holds the capability signing key.
#[derive(Clone)]
pub struct CapabilitySigner {
    key: SigningKey,
}

impl std::fmt::Debug for CapabilitySigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapabilitySigner").field("key_id", &self.key_id()).finish()
    }
}

impl CapabilitySigner {
    /// Wrap an existing key.
    pub fn from_key(key: SigningKey) -> Self {
        Self { key }
    }

    /// Load the 32-byte seed at `path`, generating it (mode 0600) on first use.
    pub fn load_or_generate(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let seed: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
                    anyhow::anyhow!(
                        "capability signing key {} must be exactly 32 bytes",
                        path.display()
                    )
                })?;
                Ok(Self::from_key(SigningKey::from_bytes(&seed)))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let key = SigningKey::generate(&mut rand::rngs::OsRng);
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                write_secret(path, &key.to_bytes())?;
                Ok(Self::from_key(key))
            }
            Err(e) => Err(e).with_context(|| format!("reading capability key {}", path.display())),
        }
    }

    /// The verifying key.
    pub fn verifying_key(&self) -> VerifyingKey {
        self.key.verifying_key()
    }

    /// `ahcap-` + first 16 hex chars of SHA-256(public key).
    pub fn key_id(&self) -> String {
        key_id_for(&self.verifying_key())
    }

    /// Server id derived from the key: stable for the life of the state dir.
    pub fn server_id(&self) -> String {
        let digest = Sha256::digest(self.verifying_key().as_bytes());
        format!("ahsrv-{}", &hex::encode(digest)[..16])
    }

    /// Sign a manifest.
    pub fn sign(&self, manifest: &CapabilityManifest) -> Result<SignedCapabilityManifest> {
        let bytes = serde_json::to_vec(manifest).context("serializing capability manifest")?;
        let signature = self.key.sign(&bytes);
        Ok(SignedCapabilityManifest {
            payload: B64.encode(&bytes),
            signature: B64.encode(signature.to_bytes()),
            alg: "Ed25519".into(),
            key_id: self.key_id(),
            public_key: B64.encode(self.verifying_key().as_bytes()),
            manifest: manifest.clone(),
        })
    }
}

/// Key id for a verifying key.
pub fn key_id_for(key: &VerifyingKey) -> String {
    let digest = Sha256::digest(key.as_bytes());
    format!("ahcap-{}", &hex::encode(digest)[..16])
}

/// Verify a signed manifest against a **pinned** key and return the manifest
/// decoded from the signed bytes. Rejects a wrong algorithm, a key-id
/// mismatch, a bad signature, and an expired manifest.
pub fn verify_signed_manifest(
    signed: &SignedCapabilityManifest,
    pinned: &VerifyingKey,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<CapabilityManifest> {
    if signed.alg != "Ed25519" {
        bail!("unsupported capability manifest algorithm '{}'", signed.alg);
    }
    if signed.key_id != key_id_for(pinned) {
        bail!(
            "capability manifest signed by unexpected key {}",
            signed.key_id
        );
    }
    let payload = B64.decode(&signed.payload).context("payload is not base64url")?;
    let sig_bytes: [u8; 64] = B64
        .decode(&signed.signature)
        .context("signature is not base64url")?
        .try_into()
        .map_err(|_| anyhow::anyhow!("signature must be 64 bytes"))?;
    pinned
        .verify(&payload, &Signature::from_bytes(&sig_bytes))
        .context("capability manifest signature does not verify")?;
    let manifest: CapabilityManifest =
        serde_json::from_slice(&payload).context("signed payload is not a manifest")?;
    if manifest.expires_at <= now {
        bail!("capability manifest expired at {}", manifest.expires_at);
    }
    Ok(manifest)
}

fn write_secret(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(path)
        .with_context(|| format!("creating capability key {}", path.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}
