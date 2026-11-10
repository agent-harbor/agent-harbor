// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Direct SVID issuance (M13, hosted M7-BYO1).
//!
//! The M13 deliverable lists "SPIRE workload-registration helper OR
//! direct cert-issuance path". This module implements the latter:
//! local/test server holds an in-memory self-signed CA, while hosted replicas
//! load the same deployment-managed CA certificate and key. On successful
//! enrollment either mode mints a leaf X.509 cert whose SAN URI is the enrolled
//! VM's SPIFFE ID.
//!
//! TODO (future milestone): add a SPIRE workload-registration path
//! behind a `ServerConfig::enrollment::spire_registration_socket`
//! option. Operators running SPIRE will prefer that path so SVIDs
//! flow through the same trust chain as the rest of their fleet.

use std::sync::Arc;

use ah_executor_control_proto::svid_renewal::UNBOUNDED_NOT_AFTER_UNIX;
use anyhow::{Context, Result};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use rcgen::{
    BasicConstraints, Certificate, CertificateParams, DistinguishedName, DnType,
    ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose, SanType,
};
use time::OffsetDateTime;

/// One issued SVID, returned to the in-VM enroller in the
/// `POST /api/v1/executors/enroll` response.
#[derive(Debug, Clone)]
pub struct IssuedSvid {
    /// Leaf cert (PEM).
    pub cert_pem: String,
    /// Leaf cert (DER) — surfaced so tests can parse SAN URIs without
    /// re-encoding.
    pub cert_der: Vec<u8>,
    /// Private key for the leaf cert (PEM). The enrollment daemon
    /// writes this to its identity-provider's filesystem path.
    pub key_pem: String,
    /// CA root cert (PEM). The daemon imports this into its trust
    /// bundle so it can verify peer SVIDs from sibling executors.
    pub ca_cert_pem: String,
    /// Serial number of the issued cert (lowercase hex, no `:`s).
    /// Surfaced so the server's mTLS rotation handler can recognize
    /// the cert as one of ours.
    pub serial_hex: String,
    /// `notAfter` as a unix timestamp — used by the daemon to schedule
    /// rotation and by tests to assert the cert's TTL.
    pub not_after_unix: i64,
}

/// CA used to mint SVIDs. The parsed keypair lives only in process memory;
/// hosted startup loads it from deployment-managed PEM files, while tests and
/// local single-user startup may generate it ephemerally.
pub struct SvidIssuer {
    ca_cert: Arc<Certificate>,
    ca_key: Arc<KeyPair>,
    /// Pre-encoded CA cert PEM — emitted on every issuance so the
    /// daemon can populate its trust bundle.
    ca_cert_pem: String,
}

impl SvidIssuer {
    pub fn new_self_signed_ca(common_name: &str) -> Self {
        let key = KeyPair::generate().expect("generate CA key");
        Self::self_signed_ca_with_key(common_name, key).expect("self-sign CA")
    }

    /// Build a self-signed CA certificate around an existing CA key.
    ///
    /// Used by [`Self::new_self_signed_ca`] with a fresh key, and by the
    /// durable-identity loader ([`super::persistent`]) to re-derive a lost CA
    /// certificate from a persisted key: the subject and public key are what
    /// a verifier matches an issued leaf against, so a certificate re-derived
    /// with the same common name keeps every previously issued SVID valid.
    pub(crate) fn self_signed_ca_with_key(common_name: &str, key: KeyPair) -> Result<Self> {
        let mut params = CertificateParams::new(Vec::<String>::new())
            .context("rcgen CertificateParams::new for CA")?;
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, common_name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];

        let cert = params.self_signed(&key).context("self-sign CA")?;
        let ca_cert_pem = cert.pem();
        Ok(Self {
            ca_cert: Arc::new(cert),
            ca_key: Arc::new(key),
            ca_cert_pem,
        })
    }

    /// PEM of the CA certificate this issuer signs with.
    pub fn ca_cert_pem(&self) -> &str {
        &self.ca_cert_pem
    }

    /// PEM of the CA private key, for the durable-identity writer only.
    ///
    /// Crate-private on purpose: the key never leaves the process except
    /// through [`super::persistent`], which writes it to a `0600` file.
    pub(crate) fn ca_key_pem(&self) -> zeroize::Zeroizing<String> {
        zeroize::Zeroizing::new(self.ca_key.serialize_pem())
    }

    /// SC22 D2: construct an issuer that signs leaf SVIDs from an
    /// operator-supplied CA cert + key.
    ///
    /// Used when `ah server start --server-identity files` is invoked
    /// with `--server-ca-cert` / `--server-ca-key`: the REST stack
    /// (`/api/v1/executors/enroll`) hands out leaf SVIDs chained to
    /// THIS CA, and the fleet QUIC listener's own leaf cert also
    /// chains to it — so the in-VM enrollment daemon's SVID
    /// successfully validates against the QUIC server's cert and
    /// vice-versa, without operator-managed PEM rotation between the
    /// two subsystems.
    ///
    /// `ca_cert_pem` and `ca_key_pem` are the in-memory contents of
    /// the PEM files; the caller is responsible for reading them off
    /// disk (so this constructor is unit-testable without filesystem
    /// I/O).
    pub fn from_pem_materials(ca_cert_pem: &str, ca_key_pem: &str) -> Result<Self> {
        // rcgen's `CertificateParams::from_ca_cert_pem` reconstructs
        // the CA parameters from a PEM cert; combined with the
        // parsed keypair we can re-sign new leafs against the same
        // CA serial space.
        let ca_params = CertificateParams::from_ca_cert_pem(ca_cert_pem)
            .context("parse operator CA cert PEM")?;
        let ca_key = KeyPair::from_pem(ca_key_pem).context("parse operator CA key PEM")?;

        // `from_ca_cert_pem` parses certificate metadata independently of the
        // private key. Without this explicit binding check, a typo that pairs
        // one CA certificate with another CA's key would let the service boot
        // and mint leafs that no configured gateway trust bundle accepts.
        let ca_cert_der = rustls_pemfile::certs(&mut ca_cert_pem.as_bytes())
            .next()
            .transpose()
            .context("decode operator CA cert PEM")?
            .context("operator CA cert PEM contains no certificate")?;
        let (_, parsed_ca) = x509_parser::parse_x509_certificate(ca_cert_der.as_ref())
            .map_err(|error| anyhow::anyhow!("parse operator CA certificate DER: {error}"))?;
        let key_spki = ca_key.public_key_der();
        anyhow::ensure!(
            parsed_ca.subject_pki.raw == key_spki.as_slice(),
            "operator CA certificate does not match private key"
        );

        let ca_cert = ca_params
            .self_signed(&ca_key)
            .context("reconstruct operator CA certificate from PEM")?;
        // Re-emit the cert PEM so downstream consumers always see a
        // canonical form (rcgen re-serializes its parsed view; this
        // matters when the operator's PEM came from a different CA
        // generator with cosmetic differences such as line wrapping).
        let ca_cert_pem_canonical = ca_cert.pem();
        Ok(Self {
            ca_cert: Arc::new(ca_cert),
            ca_key: Arc::new(ca_key),
            ca_cert_pem: ca_cert_pem_canonical,
        })
    }

    /// Issue a leaf SVID with the given SPIFFE-URI SAN, valid for
    /// `ttl_secs` seconds from now, and never past
    /// [`UNBOUNDED_NOT_AFTER_UNIX`]: a lifetime reaching that far (`i64::MAX`
    /// included) issues a certificate that does not expire
    /// (`specs/Identity-Lifetimes.md` §2).
    pub fn issue_leaf(
        &self,
        spiffe_id: &str,
        dns_names: &[String],
        ttl_secs: i64,
    ) -> Result<IssuedSvid> {
        self.issue_leaf_from_random(
            spiffe_id,
            dns_names,
            ttl_secs,
            *uuid::Uuid::new_v4().as_bytes(),
        )
    }

    /// [`Self::issue_leaf`] with the random serial material supplied, so the
    /// serial encoding can be pinned for every possible leading byte.
    fn issue_leaf_from_random(
        &self,
        spiffe_id: &str,
        dns_names: &[String],
        ttl_secs: i64,
        random: [u8; 16],
    ) -> Result<IssuedSvid> {
        let mut params = CertificateParams::new(dns_names.to_vec())
            .context("rcgen CertificateParams::new for leaf")?;
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyEncipherment,
        ];
        // Executor SVIDs are client-auth-shaped — they connect TO the
        // access point — but the same SVID is presented for both
        // server-auth and client-auth on the QUIC channel. Set both.
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ClientAuth,
            ExtendedKeyUsagePurpose::ServerAuth,
        ];
        params.subject_alt_names.push(SanType::URI(
            spiffe_id
                .to_string()
                .try_into()
                .map_err(|e| anyhow::anyhow!("invalid SPIFFE URI '{}': {}", spiffe_id, e))?,
        ));

        // Use a random 128-bit serial. A process-local counter restarts at one
        // on every replica/process and therefore collides immediately when a
        // shared hosted CA is loaded by more than one enrollment replica. UUID
        // bytes are positive once the high bit is cleared and remain unique
        // across replicas without coordinating on application memory.
        //
        // The first octet is also kept NON-ZERO (0x01..=0x7f). rcgen encodes
        // the serial as a minimal DER INTEGER (X.690 §8.3.2), which drops a
        // redundant leading zero octet, so a zero first octet put a shorter
        // serial in the certificate than the 16 octets `serial_hex` records.
        // The access point identifies a presented SVID by the certificate's
        // serial, so that issuance row never matched it: the Hello-time
        // revocation lookup missed it and the gateway lease never joined
        // `issued_svids` (the executor connected but could not be placed).
        // With 0x01..=0x7f first, the encoding is exactly these 16 octets.
        let mut serial = random;
        serial[0] = (serial[0] & 0x7f).max(1);
        params.serial_number = Some(rcgen::SerialNumber::from_slice(&serial));

        let now = OffsetDateTime::now_utc();
        let unbounded = OffsetDateTime::from_unix_timestamp(UNBOUNDED_NOT_AFTER_UNIX)
            .context("the unbounded notAfter is a valid time")?;
        let not_after = now
            .checked_add(time::Duration::seconds(ttl_secs))
            .map_or(unbounded, |at| at.min(unbounded));
        let not_after_unix = not_after.unix_timestamp();
        params.not_before = now;
        params.not_after = not_after;

        let leaf_key = KeyPair::generate().context("generate leaf key")?;
        let cert = params
            .signed_by(&leaf_key, &self.ca_cert, &self.ca_key)
            .context("sign leaf cert")?;

        let cert_pem = cert.pem();
        let cert_der = cert.der().to_vec();
        let key_pem = leaf_key.serialize_pem();
        let serial_hex = serial.iter().map(|byte| format!("{byte:02x}")).collect();

        Ok(IssuedSvid {
            cert_pem,
            cert_der,
            key_pem,
            ca_cert_pem: self.ca_cert_pem.clone(),
            serial_hex,
            not_after_unix,
        })
    }

    /// Base64-encoded DER for the CA root cert — used in OpenAPI
    /// examples and admin tooling.
    #[allow(dead_code)]
    pub fn ca_cert_der_b64(&self) -> String {
        B64.encode(self.ca_cert.der())
    }

    /// Raw DER for the CA root cert. Used by integration tests that
    /// need to wire the same CA into both ends of a mTLS handshake.
    pub fn ca_cert_der(&self) -> Vec<u8> {
        self.ca_cert.der().to_vec()
    }

    #[cfg(test)]
    pub(crate) fn pem_materials_for_test(&self) -> (String, String) {
        (self.ca_cert_pem.clone(), self.ca_key.serialize_pem())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn issue_leaf_produces_cert_with_spiffe_san() {
        let issuer = SvidIssuer::new_self_signed_ca("test ca");
        let svid = issuer
            .issue_leaf("spiffe://ah.local/ah/executor/vm-1", &[], 3600)
            .expect("issue");

        assert!(!svid.cert_pem.is_empty());
        assert!(!svid.cert_der.is_empty());
        assert!(svid.key_pem.contains("PRIVATE KEY"));
        assert!(svid.ca_cert_pem.contains("CERTIFICATE"));

        // Parse the DER and confirm the SAN URI.
        use x509_parser::prelude::*;
        let (_, parsed) = X509Certificate::from_der(&svid.cert_der).expect("parse cert");
        let san = parsed.subject_alternative_name().expect("read SAN").expect("SAN present");
        let has_spiffe = san.value.general_names.iter().any(|name| {
            matches!(
                name,
                GeneralName::URI(uri) if *uri == "spiffe://ah.local/ah/executor/vm-1"
            )
        });
        assert!(has_spiffe, "SVID SAN should include the SPIFFE ID");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn issued_serials_are_unique() {
        let issuer = SvidIssuer::new_self_signed_ca("test ca");
        let a = issuer.issue_leaf("spiffe://ah.local/a", &[], 60).expect("a");
        let b = issuer.issue_leaf("spiffe://ah.local/b", &[], 60).expect("b");
        assert_ne!(a.serial_hex, b.serial_hex);
        assert_eq!(a.serial_hex.len(), 32);
    }

    /// The recorded `serial_hex` is exactly the serial the access point reads
    /// off the presented certificate (`access_point::ExecutorCertIdentity`:
    /// the DER serial's content octets, lowercase hex, no separators), for
    /// every leading byte of the random material.
    ///
    /// Regression: a random serial whose first byte cleared to zero and whose
    /// second byte was below 0x80 (1 in 256 issuances) was recorded with its
    /// leading `00` while the certificate carries the minimal DER integer
    /// without it, so the issuance row never matched the presented
    /// certificate. On SQLite the Hello-time revocation
    /// lookup then treated the SVID as out-of-band and let it through, and the
    /// gateway lease never joined `issued_svids`, so the executor connected
    /// but could never be listed or placed (found by Self-Hosted-Fleet M4's
    /// `test_single_user_executor_placement`).
    #[test]
    #[serial_test::parallel(env)]
    fn recorded_serial_matches_the_certificate_for_every_leading_byte() {
        use x509_parser::prelude::*;
        let issuer = SvidIssuer::new_self_signed_ca("test ca");
        // A second octet below 0x80 makes a zero first octet redundant in the
        // minimal DER INTEGER (X.690 §8.3.2), which is the encoding that drops
        // it; a second zero octet drops two.
        let mut cases: Vec<[u8; 16]> = [0x00u8, 0x01, 0x7f, 0x80, 0xff]
            .into_iter()
            .map(|leading| {
                let mut random = [0x52u8; 16];
                random[0] = leading;
                random
            })
            .collect();
        cases.push([0u8; 16]);
        let mut two_zeros = [0x52u8; 16];
        two_zeros[0] = 0;
        two_zeros[1] = 0;
        cases.push(two_zeros);
        for random in cases {
            let leading = random[0];
            let svid = issuer
                .issue_leaf_from_random("spiffe://ah.local/serial", &[], 60, random)
                .expect("issue");
            let (_, parsed) = X509Certificate::from_der(&svid.cert_der).expect("parse cert");
            let presented = parsed.raw_serial_as_string().to_ascii_lowercase().replace(':', "");
            assert_eq!(
                svid.serial_hex, presented,
                "leading random byte {leading:#04x}: recorded serial must equal the presented one"
            );
            assert_eq!(
                svid.serial_hex.len(),
                32,
                "a 128-bit serial is always 16 octets"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn issued_serials_are_unique_across_replicas_sharing_one_ca() {
        let donor = SvidIssuer::new_self_signed_ca("shared hosted ca");
        let cert = donor.ca_cert_pem.clone();
        let key = donor.ca_key.serialize_pem();
        let replica_a = SvidIssuer::from_pem_materials(&cert, &key).expect("replica a issuer");
        let replica_b = SvidIssuer::from_pem_materials(&cert, &key).expect("replica b issuer");

        let a = replica_a.issue_leaf("spiffe://example.test/a", &[], 60).expect("a");
        let b = replica_b.issue_leaf("spiffe://example.test/b", &[], 60).expect("b");
        assert_ne!(a.serial_hex, b.serial_hex);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_lifetime_past_the_unbounded_time_issues_a_certificate_that_does_not_expire() {
        let issuer = SvidIssuer::new_self_signed_ca("Unbounded Test CA");
        for ttl in [i64::MAX, UNBOUNDED_NOT_AFTER_UNIX] {
            let svid = issuer.issue_leaf("spiffe://ah.local/x", &[], ttl).expect("issue");
            assert_eq!(svid.not_after_unix, UNBOUNDED_NOT_AFTER_UNIX);
            let (_, cert) = x509_parser::parse_x509_certificate(&svid.cert_der).expect("parse");
            assert_eq!(
                cert.validity().not_after.timestamp(),
                UNBOUNDED_NOT_AFTER_UNIX
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn issued_cert_not_after_is_within_ttl_window() {
        let issuer = SvidIssuer::new_self_signed_ca("test ca");
        let svid = issuer.issue_leaf("spiffe://ah.local/x", &[], 3600).expect("issue");
        let now = chrono::Utc::now().timestamp();
        assert!(svid.not_after_unix > now);
        assert!(svid.not_after_unix <= now + 3600 + 30); // tolerate small skew
    }

    /// SC22 D2: `from_pem_materials` reconstructs an issuer that
    /// signs leafs chaining back to the supplied CA. Two issuers
    /// constructed from the SAME PEMs sign leafs with the SAME CA
    /// public key, so the REST `/enroll` endpoint and the fleet QUIC
    /// leaf cert (both anchoring to the issuer) share a trust root.
    #[test]
    #[serial_test::parallel(env)]
    fn from_pem_materials_round_trips_ca_identity() {
        use rustls_pemfile::certs;
        use x509_parser::prelude::*;

        // Use a freshly-minted self-signed CA as our "operator-
        // supplied" materials. This stands in for an operator running
        // `openssl req -x509 -newkey rsa:4096 -keyout ca.key -out ca.pem`.
        let donor = SvidIssuer::new_self_signed_ca("Operator CA");
        let donor_cert_pem = donor.ca_cert_pem.clone();
        // We don't expose the CA private key out of `SvidIssuer` for
        // safety reasons; serialise it via rcgen directly for the
        // test fixture.
        let donor_key_pem = donor.ca_key.serialize_pem();

        let rebuilt = SvidIssuer::from_pem_materials(&donor_cert_pem, &donor_key_pem)
            .expect("reconstruct issuer from PEMs");

        // Issue a leaf from the rebuilt issuer and confirm the
        // emitted CA cert PEM still references the same CA (the
        // `ca_cert_pem` field on `IssuedSvid` is what downstream
        // consumers stash into their trust bundles).
        let svid = rebuilt.issue_leaf("spiffe://ah.local/x", &[], 60).expect("issue");

        // Parse both CA certs and confirm they share the same
        // SubjectPublicKeyInfo — that's the load-bearing invariant
        // for "chains to the same CA". Comparing the full DER would
        // be too strict (rcgen re-serialises Identifying fields).
        let donor_der: Vec<u8> = certs(&mut donor_cert_pem.as_bytes())
            .next()
            .expect("donor PEM has at least one cert")
            .expect("donor PEM decode")
            .as_ref()
            .to_vec();
        let rebuilt_der: Vec<u8> = certs(&mut svid.ca_cert_pem.as_bytes())
            .next()
            .expect("rebuilt PEM has at least one cert")
            .expect("rebuilt PEM decode")
            .as_ref()
            .to_vec();
        let (_, donor_x) = X509Certificate::from_der(&donor_der).expect("donor X509");
        let (_, rebuilt_x) = X509Certificate::from_der(&rebuilt_der).expect("rebuilt X509");
        assert_eq!(
            donor_x.subject_pki.subject_public_key.data,
            rebuilt_x.subject_pki.subject_public_key.data,
            "rebuilt issuer must emit the same CA public key"
        );
    }

    /// SC22 D2: garbage in → clean error out (no panics on malformed
    /// PEM).
    #[test]
    #[serial_test::parallel(env)]
    fn from_pem_materials_rejects_malformed_input() {
        let res = SvidIssuer::from_pem_materials("not a pem", "also not a pem");
        let err = match res {
            Ok(_) => panic!("expected error on malformed PEM"),
            Err(e) => e,
        };
        let msg = format!("{err:#}");
        assert!(
            msg.contains("CA") || msg.to_lowercase().contains("parse"),
            "expected a parse-CA-cert error, got: {msg}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn from_pem_materials_rejects_mismatched_certificate_and_key() {
        let certificate_donor = SvidIssuer::new_self_signed_ca("certificate donor");
        let key_donor = SvidIssuer::new_self_signed_ca("key donor");

        let error = SvidIssuer::from_pem_materials(
            &certificate_donor.ca_cert_pem,
            &key_donor.ca_key.serialize_pem(),
        )
        .err()
        .expect("mismatched operator CA material must fail closed");

        assert!(
            format!("{error:#}").contains("does not match private key"),
            "startup error should identify the mismatched CA material"
        );
    }
}
