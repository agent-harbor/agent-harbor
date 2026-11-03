// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Client-side attestation verification for an AgentHarborOS confidential-VM
//! holder (deliverable 4: design and proof of concept).
//!
//! `specs/Sensitive-Data-Sources.md` § "Remote key holders": when the holder is
//! a confidential VM (SEV-SNP / TDX), the client verifies the VM's attestation
//! evidence against a **published measurement log** before it releases its own
//! share into a reconstruction with the holder. If the VM's measurement is not
//! on the allowlist, the client refuses and never releases its share.
//!
//! This module is the *client half* of that PoC. The evidence a real TEE
//! produces (an SEV-SNP attestation report or a TDX quote) is modelled as an
//! [`Evidence`] carrying the launch measurement, the client's freshness nonce,
//! and an Ed25519 signature over both by the TEE's attestation key — the same
//! shape as a real quote (measurement + nonce + signature chain), with the
//! hardware root of trust reduced to one Ed25519 key. An [`AttestationBackend`]
//! supplies evidence; the real backend talks to the TEE, and a mock backend
//! (justified in the test) stands in for hardware CI does not have.
//!
//! The client:
//! 1. mints a fresh nonce and asks the backend to attest to it;
//! 2. checks the evidence echoes that nonce (freshness / anti-replay);
//! 3. verifies the attestation signature with the key the allowlist trusts;
//! 4. checks the measurement is on the allowlist.
//!
//! Only if all four pass does it release the share. A failure at any step
//! returns [`ShareRelease::Refused`] and the share is not produced.

use crate::error::Result;
use ah_vault_crypto::sign::ProvenanceVerifier;

/// Length of the client's freshness nonce.
pub const ATTESTATION_NONCE_LEN: usize = 32;

/// The signature label for attestation evidence (see
/// [`ah_vault_crypto::sign`]'s `sign_context`).
pub const ATTESTATION_LABEL: &[u8] = b"AH/holder/attestation/v1";

/// A confidential-VM launch measurement (opaque bytes; e.g. a 48-byte SEV-SNP
/// measurement or a TDX MRTD).
pub type Measurement = Vec<u8>;

/// Attestation evidence from a holder VM: the launch measurement, the client's
/// freshness nonce echoed back, and the TEE attestation key's signature over
/// the two (see [`evidence_context`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Evidence {
    /// The VM's launch measurement.
    pub measurement: Measurement,
    /// The client's nonce, echoed to prove freshness.
    pub nonce: [u8; ATTESTATION_NONCE_LEN],
    /// The TEE attestation key's signature over `(measurement, nonce)`.
    pub signature: [u8; 64],
}

/// The canonical, length-prefixed message the attestation key signs: the
/// measurement, then the nonce. Length prefixes keep the boundary unambiguous.
pub fn evidence_context(measurement: &[u8], nonce: &[u8; ATTESTATION_NONCE_LEN]) -> Vec<u8> {
    let mut ctx = Vec::with_capacity(8 + measurement.len() + 8 + nonce.len());
    ctx.extend_from_slice(&(measurement.len() as u64).to_be_bytes());
    ctx.extend_from_slice(measurement);
    ctx.extend_from_slice(&(nonce.len() as u64).to_be_bytes());
    ctx.extend_from_slice(nonce);
    ctx
}

/// Source of attestation evidence. The real implementation talks to the TEE;
/// the test supplies a mock that CI can run without SEV-SNP/TDX hardware.
pub trait AttestationBackend {
    /// Produce evidence that echoes `nonce`. May fail if the backend cannot
    /// reach the TEE.
    fn attest(&self, nonce: &[u8; ATTESTATION_NONCE_LEN]) -> Result<Evidence>;
}

/// The published measurement log: the set of measurements the client trusts,
/// plus the attestation key that must have signed the evidence. A measurement
/// not on this list is refused.
pub struct MeasurementAllowlist {
    allowed: Vec<Measurement>,
    attestation_key: ProvenanceVerifier,
}

impl MeasurementAllowlist {
    /// Build an allowlist from the trusted attestation key and the listed
    /// measurements.
    pub fn new(attestation_key: ProvenanceVerifier, allowed: Vec<Measurement>) -> Self {
        Self {
            allowed,
            attestation_key,
        }
    }

    /// Whether `measurement` is on the allowlist.
    pub fn contains(&self, measurement: &[u8]) -> bool {
        self.allowed.iter().any(|m| m.as_slice() == measurement)
    }

    /// The trusted attestation verifier.
    pub fn attestation_key(&self) -> &ProvenanceVerifier {
        &self.attestation_key
    }
}

/// Why the client refused to release its share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttestationRefusal {
    /// The evidence did not echo the nonce the client minted (stale or replayed
    /// evidence).
    NonceMismatch,
    /// The attestation signature did not verify under the trusted key.
    BadSignature,
    /// The measurement is not on the published allowlist.
    UnlistedMeasurement,
}

/// The outcome of an attestation check: either the share is released, or it is
/// refused and no share bytes are produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareRelease {
    /// Attestation passed; the local share is released for reconstruction.
    Released(Vec<u8>),
    /// Attestation failed; the share was not released.
    Refused(AttestationRefusal),
}

impl ShareRelease {
    /// The released share bytes, or `None` if the share was refused.
    pub fn released(&self) -> Option<&[u8]> {
        match self {
            Self::Released(share) => Some(share),
            Self::Refused(_) => None,
        }
    }

    /// Whether the share was refused.
    pub fn is_refused(&self) -> bool {
        matches!(self, Self::Refused(_))
    }
}

/// The client's attestation verifier. Pure logic over a [`MeasurementAllowlist`]
/// and an [`AttestationBackend`]; it holds no secret of its own.
pub struct AttestationClient;

impl AttestationClient {
    /// Mint a fresh nonce, obtain evidence, verify it against `allowlist`, and
    /// release `local_share` only if the measurement is listed and the evidence
    /// is a fresh, correctly signed quote for it. On any failure the share is
    /// not released.
    ///
    /// An error is returned only if the backend itself fails or the OS random
    /// source fails; a measurement/signature/nonce rejection is a normal
    /// [`ShareRelease::Refused`], not an error.
    pub fn release_share(
        allowlist: &MeasurementAllowlist,
        backend: &dyn AttestationBackend,
        local_share: &[u8],
    ) -> Result<ShareRelease> {
        let mut nonce = [0u8; ATTESTATION_NONCE_LEN];
        getrandom::fill(&mut nonce)?;
        let evidence = backend.attest(&nonce)?;

        // Freshness: the evidence must answer this nonce, not a replayed one.
        if evidence.nonce != nonce {
            return Ok(ShareRelease::Refused(AttestationRefusal::NonceMismatch));
        }

        // Authenticity: the trusted attestation key must have signed it.
        let context = evidence_context(&evidence.measurement, &evidence.nonce);
        if allowlist
            .attestation_key()
            .verify_context(ATTESTATION_LABEL, &context, &evidence.signature)
            .is_err()
        {
            return Ok(ShareRelease::Refused(AttestationRefusal::BadSignature));
        }

        // Authorisation: the measurement must be on the published allowlist.
        // This is the gate deliverable 4 names: an unlisted measurement is
        // refused and the share is never released.
        if !allowlist.contains(&evidence.measurement) {
            return Ok(ShareRelease::Refused(
                AttestationRefusal::UnlistedMeasurement,
            ));
        }

        Ok(ShareRelease::Released(local_share.to_vec()))
    }
}
