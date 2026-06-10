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
}
