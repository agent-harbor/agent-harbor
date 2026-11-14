// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SVID renewal's proof of possession (`specs/Executor-Enrollment.md` §3.7,
//! "Renewal", and §3.1.1).
//!
//! An enrolled executor renews its SVID at `POST /api/v1/executors/enroll`
//! with `method = "svid_renewal"`. The request is not authenticated by the
//! HTTP layer: what authorizes it is a signature, made with the private key
//! of the SVID being renewed, over a domain-separated statement naming that
//! SVID's serial, its organization and the time of signing. The server
//! verifies the signature with the public key of the certificate the request
//! presents, after checking that the certificate chains to its executor CA.
//!
//! This module is the one definition of that statement, shared by the signer
//! (the enrollment daemon) and the verifier (the enrollment endpoint), so the
//! two cannot drift. The keys are the ones the server issues today: ECDSA
//! P-256 with SHA-256, the signature in its ASN.1 DER form (RFC 3279
//! §2.2.3; <https://www.rfc-editor.org/rfc/rfc3279#section-2.2.3>), the same
//! encoding TLS uses for `ecdsa_secp256r1_sha256`.

use ring::rand::SystemRandom;
use ring::signature::{
    ECDSA_P256_SHA256_ASN1, ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, UnparsedPublicKey,
};

/// The `method` of a renewal at `POST /api/v1/executors/enroll`.
pub const SVID_RENEWAL_METHOD: &str = "svid_renewal";

/// The domain separator that starts every signed renewal statement. A
/// signature over this statement can never be mistaken for a TLS handshake
/// signature or any other use of the same key.
pub const SVID_RENEWAL_DOMAIN: &[u8] = b"agent-harbor/executor-svid-renewal/v1";

/// How far `signed_at` may be from the verifier's clock, in seconds, either
/// way. A proof is also spent on first use, so the window bounds only how
/// long a proof that was never presented stays presentable. What the
/// verifier spends is the statement ([`signing_input`]), not the signature,
/// so a second signature over the same statement (ECDSA signatures are
/// malleable) is a replay; a signer makes one renewal per signing second.
pub const SVID_RENEWAL_FRESHNESS_SECS: i64 = 300;

/// The error code every refused renewal answers with. The reason is logged
/// by the server and never told to the peer.
pub const SVID_RENEWAL_REFUSED_CODE: &str = "renewal_refused";

/// The statement a renewal signs: the domain separator, then the SVID's
/// serial (lowercase hex), its organization and the signing time (Unix
/// seconds, decimal), each preceded by its length as eight big-endian bytes,
/// so no two different triples produce the same statement.
pub fn signing_input(serial_hex: &str, org_id: &str, signed_at_unix: i64) -> Vec<u8> {
    let signed_at = signed_at_unix.to_string();
    let mut input = Vec::with_capacity(
        SVID_RENEWAL_DOMAIN.len() + 24 + serial_hex.len() + org_id.len() + signed_at.len(),
    );
    input.extend_from_slice(SVID_RENEWAL_DOMAIN);
    for part in [serial_hex, org_id, signed_at.as_str()] {
        input.extend_from_slice(&(part.len() as u64).to_be_bytes());
        input.extend_from_slice(part.as_bytes());
    }
    input
}

/// Why a statement could not be signed.
#[derive(Debug, thiserror::Error)]
pub enum RenewalSignError {
    /// The key is not a PKCS#8 ECDSA P-256 key.
    #[error("the SVID key is not a PKCS#8 ECDSA P-256 key: {0}")]
    Key(String),
    /// The signing primitive failed.
    #[error("signing the SVID renewal failed")]
    Sign,
}

/// Sign the renewal statement for `serial_hex` of `org_id` at
/// `signed_at_unix` with the SVID's private key (`pkcs8_der`, the DER of the
/// PEM `PRIVATE KEY` the enrollment response delivered). Returns the
/// signature's ASN.1 DER bytes.
pub fn sign(
    pkcs8_der: &[u8],
    serial_hex: &str,
    org_id: &str,
    signed_at_unix: i64,
) -> Result<Vec<u8>, RenewalSignError> {
    let rng = SystemRandom::new();
    let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8_der, &rng)
        .map_err(|error| RenewalSignError::Key(error.to_string()))?;
    key.sign(&rng, &signing_input(serial_hex, org_id, signed_at_unix))
        .map(|signature| signature.as_ref().to_vec())
        .map_err(|_| RenewalSignError::Sign)
}

/// Whether `signature` is a valid signature of the renewal statement for
/// `serial_hex` of `org_id` at `signed_at_unix`, by the key whose public part
/// is `public_key` (the uncompressed P-256 point: the contents of the
/// certificate's `subjectPublicKey` BIT STRING).
pub fn verify(
    public_key: &[u8],
    serial_hex: &str,
    org_id: &str,
    signed_at_unix: i64,
    signature: &[u8],
) -> bool {
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, public_key)
        .verify(
            &signing_input(serial_hex, org_id, signed_at_unix),
            signature,
        )
        .is_ok()
}

/// Whether `signed_at_unix` is within [`SVID_RENEWAL_FRESHNESS_SECS`] of
/// `now_unix`.
pub fn is_fresh(signed_at_unix: i64, now_unix: i64) -> bool {
    signed_at_unix.abs_diff(now_unix) <= SVID_RENEWAL_FRESHNESS_SECS.unsigned_abs()
}

/// `notAfter` of a certificate that does not expire, `99991231235959Z`: the
/// value RFC 5280 §4.1.2.5 reserves for "no well-defined expiration date".
/// An SVID issued without a configured lifetime carries it
/// (`specs/Identity-Lifetimes.md` §2), and nothing renews it.
pub const UNBOUNDED_NOT_AFTER_UNIX: i64 = 253_402_300_799;

/// The start of the year 9999 (`99990101000000Z`). A certificate whose
/// `notAfter` falls in that year or later is taken not to expire, whatever
/// time of day its issuer wrote: not every issuer writes exactly
/// [`UNBOUNDED_NOT_AFTER_UNIX`].
pub const UNBOUNDED_FROM_UNIX: i64 = 253_370_764_800;

/// When a certificate valid from `not_before_unix` to `not_after_unix` is due
/// for renewal ([`renew_at`]), or `None` when it does not expire
/// ([`UNBOUNDED_FROM_UNIX`]).
pub fn renewal_due_at(not_before_unix: i64, not_after_unix: i64) -> Option<i64> {
    (not_after_unix < UNBOUNDED_FROM_UNIX).then(|| renew_at(not_before_unix, not_after_unix))
}

/// When an SVID valid from `not_before_unix` to `not_after_unix` should be
/// renewed: once two thirds of its lifetime have passed. A third of an
/// hour-long SVID (twenty minutes) leaves room for several retries before
/// it expires.
pub fn renew_at(not_before_unix: i64, not_after_unix: i64) -> i64 {
    let lifetime = not_after_unix.saturating_sub(not_before_unix).max(0);
    not_before_unix.saturating_add(lifetime.saturating_mul(2) / 3)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::KeyPair as _;

    fn key() -> (Vec<u8>, Vec<u8>) {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            .expect("generate a P-256 key");
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng)
            .expect("parse the key");
        (pkcs8.as_ref().to_vec(), pair.public_key().as_ref().to_vec())
    }

    /// A proof verifies for exactly the serial, organization and time it was
    /// made for, and with no other key.
    #[test]
    fn a_proof_verifies_only_for_what_it_names() {
        let (private, public) = key();
        let (_, other_public) = key();
        let signature = sign(&private, "0a0b", "org-1", 1_700_000_000).expect("sign");
        assert!(verify(&public, "0a0b", "org-1", 1_700_000_000, &signature));
        assert!(!verify(&public, "0a0c", "org-1", 1_700_000_000, &signature));
        assert!(!verify(&public, "0a0b", "org-2", 1_700_000_000, &signature));
        assert!(!verify(&public, "0a0b", "org-1", 1_700_000_001, &signature));
        assert!(!verify(
            &other_public,
            "0a0b",
            "org-1",
            1_700_000_000,
            &signature
        ));
    }

    /// The length prefixes keep a part from being shifted into its neighbour.
    #[test]
    fn the_statement_is_unambiguous() {
        assert_ne!(signing_input("ab", "c", 1), signing_input("a", "bc", 1));
        assert!(signing_input("ab", "c", 1).starts_with(SVID_RENEWAL_DOMAIN));
    }

    #[test]
    fn freshness_is_symmetric_and_bounded() {
        assert!(is_fresh(1_000, 1_000 + SVID_RENEWAL_FRESHNESS_SECS));
        assert!(is_fresh(1_000 + SVID_RENEWAL_FRESHNESS_SECS, 1_000));
        assert!(!is_fresh(1_000, 1_001 + SVID_RENEWAL_FRESHNESS_SECS));
    }

    #[test]
    fn a_certificate_that_does_not_expire_is_never_due() {
        assert_eq!(renewal_due_at(0, UNBOUNDED_NOT_AFTER_UNIX), None);
        assert_eq!(renewal_due_at(0, i64::MAX), None);
        assert_eq!(renewal_due_at(0, UNBOUNDED_FROM_UNIX), None);
        assert!(renewal_due_at(0, UNBOUNDED_FROM_UNIX - 1).is_some());
        assert_eq!(renewal_due_at(0, 3_600), Some(2_400));
    }

    #[test]
    fn renewal_is_due_two_thirds_into_the_lifetime() {
        assert_eq!(renew_at(0, 3_600), 2_400);
        assert_eq!(renew_at(100, 100), 100);
        assert_eq!(renew_at(100, 50), 100);
    }
}
