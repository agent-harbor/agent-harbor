// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS20 acceptance test `test_client_rejects_unlisted_measurement`.
//!
//! Against a mock attestation backend, the client releases its share for a
//! listed measurement and refuses an unlisted one.
//!
//! ## Mock justification ("Mocks must be justified")
//!
//! The only mock here is [`MockTee`], the attestation backend. It stands in for
//! the SEV-SNP / TDX hardware root of trust, which CI does not have (the
//! milestone's `allowed_mocks`: "The ReproOS mock attestation backend stands in
//! for SEV-SNP/TDX hardware, which CI does not have."). The mock produces
//! evidence of exactly the shape a real quote has — a launch measurement, the
//! client's freshness nonce echoed back, and a signature over both by the TEE
//! attestation key — and signs it with a *real* Ed25519 key through the real
//! `ah_vault_crypto::sign` path. Everything the test actually exercises — the
//! nonce freshness check, the signature verification, the measurement-allowlist
//! check and the share-release decision — is the genuine
//! `AttestationClient::release_share` logic. Nothing but the hardware boundary
//! is mocked.

use ah_remote_holder::attestation::{
    ATTESTATION_LABEL, ATTESTATION_NONCE_LEN, AttestationBackend, AttestationClient,
    AttestationRefusal, Evidence, MeasurementAllowlist, ShareRelease, evidence_context,
};
use ah_remote_holder::error::Result;
use ah_vault_crypto::sign::ProvenanceSigner;

/// A mock confidential-VM attestation backend (see the module header).
struct MockTee {
    /// The TEE's attestation signing key.
    signer: ProvenanceSigner,
    /// The measurement this VM reports.
    measurement: Vec<u8>,
}

impl AttestationBackend for MockTee {
    fn attest(&self, nonce: &[u8; ATTESTATION_NONCE_LEN]) -> Result<Evidence> {
        // A real quote binds the client nonce; the mock echoes it and signs
        // (measurement, nonce) under the attestation key, exactly as the
        // client verifies.
        let context = evidence_context(&self.measurement, nonce);
        let signature = self.signer.sign_context(ATTESTATION_LABEL, &context);
        Ok(Evidence {
            measurement: self.measurement.clone(),
            nonce: *nonce,
            signature,
        })
    }
}

#[test]
fn test_client_rejects_unlisted_measurement() {
    // The client's local share (invented fixture; never printed).
    let local_share = vec![0x11u8; 33];

    // The trusted TEE attestation key and the published measurement log.
    let tee_key = ProvenanceSigner::generate();
    let listed_measurement = vec![0xABu8; 48]; // e.g. a 48-byte SEV-SNP measurement
    let allowlist =
        MeasurementAllowlist::new(tee_key.verifying_key(), vec![listed_measurement.clone()]);

    // --- Positive branch: a LISTED measurement releases the share ---------
    let listed_backend = MockTee {
        signer: tee_key.clone_signer(),
        measurement: listed_measurement.clone(),
    };
    let release = AttestationClient::release_share(&allowlist, &listed_backend, &local_share)
        .expect("backend produced evidence");
    match &release {
        ShareRelease::Released(share) => {
            assert_eq!(
                share, &local_share,
                "a listed measurement releases the share"
            );
        }
        ShareRelease::Refused(reason) => {
            panic!("a listed measurement must release the share, refused: {reason:?}")
        }
    }
    assert_eq!(release.released(), Some(local_share.as_slice()));

    // --- Negative branch: an UNLISTED measurement refuses the share -------
    let unlisted_backend = MockTee {
        signer: tee_key.clone_signer(),
        measurement: vec![0xCDu8; 48], // not on the allowlist
    };
    let refused = AttestationClient::release_share(&allowlist, &unlisted_backend, &local_share)
        .expect("backend produced evidence");
    assert_eq!(
        refused,
        ShareRelease::Refused(AttestationRefusal::UnlistedMeasurement),
        "an unlisted measurement must be refused"
    );
    // The share is NOT released / used on refusal.
    assert!(refused.is_refused());
    assert_eq!(
        refused.released(),
        None,
        "no share bytes may be produced when the measurement is refused"
    );

    // --- Extra negative control: a LISTED measurement but signed by an
    // UNTRUSTED key is refused (proves the client verifies the signature, not
    // just the measurement string). The share is still not released.
    let rogue_backend = MockTee {
        signer: ProvenanceSigner::generate(), // a key the allowlist does not trust
        measurement: listed_measurement.clone(),
    };
    let rogue = AttestationClient::release_share(&allowlist, &rogue_backend, &local_share)
        .expect("backend produced evidence");
    assert_eq!(
        rogue,
        ShareRelease::Refused(AttestationRefusal::BadSignature),
        "evidence signed by an untrusted key must be refused"
    );
    assert_eq!(rogue.released(), None);
}
