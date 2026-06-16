// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TOTP authenticator over a stricter-tier vault seed store.
//!
//! Implements **RFC 6238** (<https://www.rfc-editor.org/rfc/rfc6238>), which
//! builds on the HOTP construction of **RFC 4226**
//! (<https://www.rfc-editor.org/rfc/rfc4226>):
//!
//! ```text
//! T  = floor((now - T0) / period)         (the 8-byte big-endian moving factor)
//! H  = HMAC-Hash(seed, T)                  (Hash = SHA-1 default; SHA-256/512 allowed)
//! O  = H[len(H)-1] & 0x0f                  (dynamic-truncation offset, RFC 4226 §5.3)
//! P  = (H[O..O+4] as u32) & 0x7fffffff     (31-bit dynamic binary code)
//! code = P mod 10^digits                   (zero-padded to `digits` digits)
//! ```
//!
//! The seed is sealed (under a per-secret DEK wrapped to the collection's KEK)
//! in a **separate stricter-tier collection** ([`TwoFactorSeedStore`]); every
//! `satisfy` call decrypts it and is therefore audited.

use crate::audit::{AuditEvent, AuditSink};
use crate::error::AuthenticatorError;
use crate::factor::{
    AuthenticatorService, FactorChallenge, FactorKind, FactorProvenance, FactorResponse,
};
use ah_vault_crypto::SymmetricKey;
use ah_vault_crypto::envelope::{generate_dek, open_secret, seal_secret, unwrap_dek, wrap_dek};
use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use data_encoding::BASE32_NOPAD;
use hmac::{Hmac, Mac};
use std::collections::HashMap;
use std::sync::Mutex;
use uuid::Uuid;
use zeroize::Zeroizing;

const PROVIDER_ID: &str = "totp-vault";

/// Hash family used by the HOTP HMAC. RFC 6238 §1.2 permits SHA-1 (the HOTP
/// default), SHA-256, and SHA-512.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TotpAlgorithm {
    /// HMAC-SHA-1 — the RFC 4226 / RFC 6238 default.
    #[default]
    Sha1,
    /// HMAC-SHA-256.
    Sha256,
    /// HMAC-SHA-512.
    Sha512,
}

/// Configurable TOTP parameters (RFC 6238). Defaults match the ubiquitous
/// authenticator-app profile: SHA-1, 6 digits, 30-second period, T0 = Unix
/// epoch.
#[derive(Debug, Clone, Copy)]
pub struct TotpParams {
    /// HMAC hash family.
    pub algorithm: TotpAlgorithm,
    /// Number of decimal digits in the code (6, 7, or 8 are typical).
    pub digits: u32,
    /// Time step in seconds (`X` in RFC 6238).
    pub period: u64,
    /// Epoch start `T0` as a Unix timestamp (almost always 0).
    pub t0: i64,
}

impl Default for TotpParams {
    fn default() -> Self {
        Self {
            algorithm: TotpAlgorithm::Sha1,
            digits: 6,
            period: 30,
            t0: 0,
        }
    }
}

impl TotpParams {
    /// The moving factor `T = floor((unix_secs - T0) / period)`.
    fn counter(&self, unix_secs: i64) -> u64 {
        let elapsed = unix_secs.saturating_sub(self.t0);
        if elapsed < 0 {
            0
        } else {
            (elapsed as u64) / self.period
        }
    }

    /// Wall-clock instant at which the step containing `unix_secs` ends — used
    /// to set [`FactorProvenance::valid_until`] so the produced code is
    /// time-bound.
    fn step_end(&self, unix_secs: i64) -> Option<DateTime<Utc>> {
        let counter = self.counter(unix_secs);
        // End of the current step = T0 + (counter + 1) * period, minus 1s
        // (inclusive upper bound of the step).
        let end = self
            .t0
            .checked_add(((counter + 1).checked_mul(self.period)?) as i64)?
            .checked_sub(1)?;
        Utc.timestamp_opt(end, 0).single()
    }
}

/// Compute the HOTP/TOTP code for `seed` at `counter` with `params`.
///
/// `seed` is the raw (already Base32-decoded) shared secret. Returns the
/// zero-padded decimal string of `params.digits` length.
fn hotp_code(params: &TotpParams, seed: &[u8], counter: u64) -> String {
    let msg = counter.to_be_bytes();
    let digest: Vec<u8> = match params.algorithm {
        TotpAlgorithm::Sha1 => {
            let mut mac = <Hmac<sha1::Sha1> as Mac>::new_from_slice(seed)
                .expect("HMAC accepts any key length");
            mac.update(&msg);
            mac.finalize().into_bytes().to_vec()
        }
        TotpAlgorithm::Sha256 => {
            let mut mac = <Hmac<sha2::Sha256> as Mac>::new_from_slice(seed)
                .expect("HMAC accepts any key length");
            mac.update(&msg);
            mac.finalize().into_bytes().to_vec()
        }
        TotpAlgorithm::Sha512 => {
            let mut mac = <Hmac<sha2::Sha512> as Mac>::new_from_slice(seed)
                .expect("HMAC accepts any key length");
            mac.update(&msg);
            mac.finalize().into_bytes().to_vec()
        }
    };

    // RFC 4226 §5.3 dynamic truncation.
    let offset = (digest[digest.len() - 1] & 0x0f) as usize;
    let bin_code = (u32::from(digest[offset] & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);

    let modulo = 10u32.pow(params.digits);
    let code = bin_code % modulo;
    format!("{code:0width$}", width = params.digits as usize)
}

/// A stricter-tier store of sealed TOTP seeds, keyed by account.
///
/// Each seed is sealed exactly like a vault credential object: a fresh per-seed
/// DEK seals the seed, the DEK is wrapped under the collection KEK. The KEK
/// represents the 2FA collection's (hardware-bindable) unlock key — distinct
/// from the general credential collection's key, giving the tighter recipient
/// set the design calls for.
pub struct TwoFactorSeedStore {
    /// The 2FA collection's key-encryption key. In production this is unwrapped
    /// from a hardware-bound unlock path; here it is whatever the caller
    /// supplies.
    kek: SymmetricKey,
    /// account -> wrapped DEK + sealed seed (both opaque ciphertext).
    sealed: Mutex<HashMap<String, SealedSeed>>,
}

struct SealedSeed {
    wrapped_dek: Vec<u8>,
    sealed_seed: Vec<u8>,
}

impl TwoFactorSeedStore {
    /// Create an empty store backed by the collection `kek`.
    pub fn new(kek: SymmetricKey) -> Self {
        Self {
            kek,
            sealed: Mutex::new(HashMap::new()),
        }
    }

    /// Enroll a raw seed for `account`, sealing it under a fresh DEK wrapped to
    /// the collection KEK. `seed` is consumed and zeroized by the caller's
    /// `Zeroizing` wrapper; we never retain plaintext.
    pub fn enroll_raw(
        &self,
        account: impl Into<String>,
        seed: &[u8],
    ) -> Result<(), AuthenticatorError> {
        let dek = generate_dek();
        let sealed_seed = seal_secret(&dek, seed)?;
        let wrapped_dek = wrap_dek(&self.kek, &dek)?;
        self.sealed.lock().expect("seed store poisoned").insert(
            account.into(),
            SealedSeed {
                wrapped_dek,
                sealed_seed,
            },
        );
        Ok(())
    }

    /// Enroll a seed supplied as a Base32 (RFC 4648, no padding) string — the
    /// `secret` field of an `otpauth://` key URI. Whitespace and case are
    /// normalized.
    pub fn enroll_base32(
        &self,
        account: impl Into<String>,
        base32_seed: &str,
    ) -> Result<(), AuthenticatorError> {
        let raw = decode_base32_seed(base32_seed)?;
        self.enroll_raw(account, &raw)
    }

    /// Decrypt the secret for `account` (a TOTP seed or a passkey handle). The
    /// returned bytes are wrapped in [`Zeroizing`] so they are wiped after the
    /// caller derives a code / assertion.
    ///
    /// This is the single decryption point for the stricter-tier collection;
    /// every authenticator that calls it MUST emit an [`AuditEvent`] for the
    /// read (the providers in this crate do, immediately after a successful
    /// call). The method deliberately does not audit on its own, so the audit
    /// dimension (provider, response id) is supplied by the caller that owns
    /// the [`AuditSink`].
    pub fn decrypt_secret(&self, account: &str) -> Result<Zeroizing<Vec<u8>>, AuthenticatorError> {
        let guard = self.sealed.lock().expect("seed store poisoned");
        let entry = guard
            .get(account)
            .ok_or_else(|| AuthenticatorError::SecretNotFound(account.to_string()))?;
        let dek = unwrap_dek(&self.kek, &entry.wrapped_dek)?;
        let seed = open_secret(&dek, &entry.sealed_seed)?;
        Ok(Zeroizing::new(seed))
    }
}

/// Decode a Base32 (RFC 4648, no padding) TOTP seed, tolerating lowercase,
/// spaces, and trailing `=` padding (which some sites include).
fn decode_base32_seed(s: &str) -> Result<Zeroizing<Vec<u8>>, AuthenticatorError> {
    let cleaned: String = s
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '=')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let raw = BASE32_NOPAD
        .decode(cleaned.as_bytes())
        .map_err(|_| AuthenticatorError::MalformedSeed)?;
    Ok(Zeroizing::new(raw))
}

/// The TOTP authenticator: reads a stricter-tier seed, derives an RFC 6238
/// code, and audits the decryption.
pub struct TotpVaultAuthenticator<A: AuditSink> {
    store: TwoFactorSeedStore,
    params: TotpParams,
    audit: A,
    capabilities: Vec<FactorKind>,
}

impl<A: AuditSink> TotpVaultAuthenticator<A> {
    /// Build a TOTP authenticator over `store` with `params`, auditing through
    /// `audit`.
    pub fn new(store: TwoFactorSeedStore, params: TotpParams, audit: A) -> Self {
        Self {
            store,
            params,
            audit,
            capabilities: vec![FactorKind::Totp],
        }
    }

    /// Borrow the seed store (e.g. to enroll seeds).
    pub fn store(&self) -> &TwoFactorSeedStore {
        &self.store
    }

    /// Borrow the audit sink (e.g. to inspect recorded events in tests).
    pub fn audit_sink(&self) -> &A {
        &self.audit
    }

    /// Produce the code for `account` at the given Unix second. Decrypts the
    /// seed, emits exactly one audit event, and returns the single-use
    /// response. Factored out of [`AuthenticatorService::satisfy`] so tests can
    /// pin the clock to RFC 6238's published vectors.
    pub fn satisfy_at(
        &self,
        account: &str,
        unix_secs: i64,
    ) -> Result<FactorResponse, AuthenticatorError> {
        if account.is_empty() {
            return Err(AuthenticatorError::InvalidChallenge("empty account"));
        }

        let response_id = Uuid::now_v7();

        // --- the single decryption point -------------------------------------
        let seed = self.store.decrypt_secret(account)?;
        // MANDATORY AUDIT: every decryption of a 2FA secret emits one event.
        // Emitted immediately after the decryption succeeds and before the seed
        // is used, with only non-secret dimensions.
        self.audit.record(AuditEvent::secret_decrypted(
            PROVIDER_ID,
            FactorKind::Totp,
            account,
            response_id,
        ));

        let counter = self.params.counter(unix_secs);
        let code = hotp_code(&self.params, &seed, counter);
        // `seed` (Zeroizing) is dropped here and wiped.
        drop(seed);

        let provenance = FactorProvenance {
            provider: PROVIDER_ID.to_string(),
            kind: FactorKind::Totp,
            response_id,
            issued_at: Utc.timestamp_opt(unix_secs, 0).single().unwrap_or_else(Utc::now),
            valid_until: self.params.step_end(unix_secs),
        };
        Ok(FactorResponse::new(code, provenance))
    }
}

#[async_trait]
impl<A: AuditSink> AuthenticatorService for TotpVaultAuthenticator<A> {
    fn provider_id(&self) -> &str {
        PROVIDER_ID
    }

    fn capabilities(&self) -> &[FactorKind] {
        &self.capabilities
    }

    async fn satisfy(
        &self,
        challenge: &FactorChallenge,
    ) -> Result<FactorResponse, AuthenticatorError> {
        if challenge.kind != FactorKind::Totp {
            return Err(AuthenticatorError::UnsupportedFactor {
                requested: challenge.kind,
                available: self.capabilities.clone(),
            });
        }
        let now = Utc::now().timestamp();
        self.satisfy_at(&challenge.account, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 6238 Appendix B publishes test vectors keyed by the ASCII seed
    /// `"12345678901234567890"` (SHA-1). That ASCII string Base32-encodes to
    /// `GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ` — the seed named in the M10 spec.
    /// We verify both that the Base32 decodes to the ASCII secret and that the
    /// 8-digit codes match the published table.
    const RFC6238_BASE32: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

    #[test]
    fn base32_seed_decodes_to_rfc6238_ascii_secret() {
        let raw = decode_base32_seed(RFC6238_BASE32).expect("decode");
        assert_eq!(&raw[..], b"12345678901234567890");
    }

    /// RFC 6238 Appendix B, SHA-1 column, 8 digits, T0=0, period=30.
    /// (time_secs, expected 8-digit TOTP).
    #[test]
    fn rfc6238_appendix_b_sha1_vectors() {
        let params = TotpParams {
            algorithm: TotpAlgorithm::Sha1,
            digits: 8,
            period: 30,
            t0: 0,
        };
        let raw = decode_base32_seed(RFC6238_BASE32).expect("decode");
        let cases: &[(i64, &str)] = &[
            (59, "94287082"),
            (1111111109, "07081804"),
            (1111111111, "14050471"),
            (1234567890, "89005924"),
            (2000000000, "69279037"),
            (20000000000, "65353130"),
        ];
        for (t, expected) in cases {
            let counter = params.counter(*t);
            let code = hotp_code(&params, &raw, counter);
            assert_eq!(&code, expected, "RFC 6238 SHA-1 vector at t={t}");
        }
    }
}
