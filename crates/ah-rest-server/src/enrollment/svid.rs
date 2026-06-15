// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Direct in-process SVID issuance (M13).
//!
//! The M13 deliverable lists "SPIRE workload-registration helper OR
//! direct cert-issuance path". This module implements the latter:
//! the server holds an in-memory self-signed CA, and on successful
//! enrollment it mints a leaf X.509 cert whose SAN URI is the
//! enrolled VM's SPIFFE ID.
//!
//! TODO (future milestone): add a SPIRE workload-registration path
//! behind a `ServerConfig::enrollment::spire_registration_socket`
//! option. Operators running SPIRE will prefer that path so SVIDs
//! flow through the same trust chain as the rest of their fleet.

use std::sync::{Arc, Mutex};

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

/// In-memory CA used to mint SVIDs. The CA keypair lives only in
/// process memory for M13 (fresh on every process start). A
/// follow-up milestone will load it from disk per `ServerConfig`.
pub struct SvidIssuer {
    ca_cert: Arc<Certificate>,
    ca_key: Arc<KeyPair>,
    /// Pre-encoded CA cert PEM — emitted on every issuance so the
    /// daemon can populate its trust bundle.
    ca_cert_pem: String,
    /// Counter used to make leaf serials unique within this process.
    next_serial: Mutex<u64>,
}

impl SvidIssuer {
    pub fn new_self_signed_ca(common_name: &str) -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new())
            .expect("rcgen CertificateParams::new should not fail with empty SAN list");
        params.distinguished_name = DistinguishedName::new();
        params.distinguished_name.push(DnType::CommonName, common_name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![
            KeyUsagePurpose::KeyCertSign,
            KeyUsagePurpose::CrlSign,
            KeyUsagePurpose::DigitalSignature,
        ];

        let key = KeyPair::generate().expect("generate CA key");
        let cert = params.self_signed(&key).expect("self-sign CA");
        let ca_cert_pem = cert.pem();
        Self {
            ca_cert: Arc::new(cert),
            ca_key: Arc::new(key),
            ca_cert_pem,
            next_serial: Mutex::new(1),
        }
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
            next_serial: Mutex::new(1),
        })
    }

    /// Issue a leaf SVID with the given SPIFFE-URI SAN, valid for
    /// `ttl_secs` seconds from now.
    pub fn issue_leaf(
        &self,
        spiffe_id: &str,
        dns_names: &[String],
        ttl_secs: i64,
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

        // Reserve a unique serial.
        let serial: u64 = {
            let mut guard = self
                .next_serial
                .lock()
                .map_err(|e| anyhow::anyhow!("svid serial mutex poisoned: {e}"))?;
            let s = *guard;
            *guard = guard.wrapping_add(1);
            s
        };
        params.serial_number = Some(rcgen::SerialNumber::from_slice(&serial.to_be_bytes()));

        let now = OffsetDateTime::now_utc();
        let not_after = now + time::Duration::seconds(ttl_secs);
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
        let serial_hex = format!("{:016x}", serial);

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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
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
    fn issued_serials_are_unique() {
        let issuer = SvidIssuer::new_self_signed_ca("test ca");
        let a = issuer.issue_leaf("spiffe://ah.local/a", &[], 60).expect("a");
        let b = issuer.issue_leaf("spiffe://ah.local/b", &[], 60).expect("b");
        assert_ne!(a.serial_hex, b.serial_hex);
    }

    #[test]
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
}
