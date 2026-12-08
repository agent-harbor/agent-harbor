// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The IAM Roles Anywhere `CreateSession` exchange: a certificate and key
//! become a short-lived role session, with no AWS secret key anywhere.
//!
//! Roles Anywhere signs requests with a variant of SigV4 whose key is the
//! certificate's private key instead of an HMAC secret
//! (<https://docs.aws.amazon.com/rolesanywhere/latest/userguide/authentication-sign-process.html>):
//!
//! - the algorithm name is `AWS4-X509-RSA-SHA256` or `AWS4-X509-ECDSA-SHA256`;
//! - the request carries the base64 DER certificate in `X-Amz-X509`;
//! - the credential is the certificate's **decimal serial number** plus the
//!   usual `<date>/<region>/rolesanywhere/aws4_request` scope;
//! - the signature is the private key's signature, in hex, over the same
//!   string to sign SigV4 builds (the canonical request's SHA-256 hex, with
//!   the algorithm name, date and scope).
//!
//! The request is `POST /sessions` with a JSON body naming the trust anchor,
//! profile and role ARNs and the session duration
//! (<https://docs.aws.amazon.com/rolesanywhere/latest/userguide/authentication-create-session.html>).
//! `CreateSession` takes **no session policy and no session name**: the
//! resolver therefore narrows and names the session with a second,
//! role-chained `AssumeRole` ([`crate::aws_session`]).

use std::time::Duration;

use base64::Engine as _;
use chrono::{DateTime, Utc};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, RSA_PKCS1_SHA256, RsaKeyPair};
use sha2::{Digest, Sha256};

use crate::aws_provisioner::Secret;

const ALGORITHM_RSA: &str = "AWS4-X509-RSA-SHA256";
const ALGORITHM_ECDSA: &str = "AWS4-X509-ECDSA-SHA256";
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// A certificate with its signing key, ready to sign `CreateSession`.
pub struct X509Identity {
    cert_der: Vec<u8>,
    serial_decimal: String,
    key: SigningKey,
}

enum SigningKey {
    Rsa(RsaKeyPair),
    Ecdsa(EcdsaKeyPair),
}

impl std::fmt::Debug for X509Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("X509Identity")
            .field("serial", &self.serial_decimal)
            .field("key", &"<redacted>")
            .finish()
    }
}

/// Why an exchange failed. Never carries the private key.
#[derive(Debug, thiserror::Error)]
pub enum RolesAnywhereError {
    /// The certificate or key could not be used.
    #[error("certificate or key: {0}")]
    Material(String),
    /// The service refused or the call failed.
    #[error("CreateSession: {0}")]
    Call(String),
}

impl X509Identity {
    /// Load a PEM certificate and its PEM private key (PKCS#8 of any
    /// supported type, or PKCS#1 `RSA PRIVATE KEY`). ECDSA keys must be
    /// P-256, the curve `AWS4-X509-ECDSA-SHA256` signs with.
    pub fn from_pem(
        certificate_pem: &str,
        private_key_pem: &Secret,
    ) -> Result<Self, RolesAnywhereError> {
        let cert_der = pem_block(certificate_pem, "CERTIFICATE")
            .ok_or_else(|| RolesAnywhereError::Material("no PEM CERTIFICATE block".into()))?;
        let serial = certificate_serial(&cert_der).ok_or_else(|| {
            RolesAnywhereError::Material("the certificate's serial number could not be read".into())
        })?;
        let key_text = private_key_pem.expose();
        let rng = SystemRandom::new();
        let key = if let Some(der) = pem_block(key_text, "PRIVATE KEY") {
            // PKCS#8: RSA, else ECDSA P-256.
            if let Ok(rsa) = RsaKeyPair::from_pkcs8(&der) {
                SigningKey::Rsa(rsa)
            } else {
                let ecdsa = EcdsaKeyPair::from_pkcs8(
                    &ring::signature::ECDSA_P256_SHA256_ASN1_SIGNING,
                    &der,
                    &rng,
                )
                .map_err(|_| {
                    RolesAnywhereError::Material(
                        "the PKCS#8 private key is neither an RSA nor an ECDSA P-256 key".into(),
                    )
                })?;
                SigningKey::Ecdsa(ecdsa)
            }
        } else if let Some(der) = pem_block(key_text, "RSA PRIVATE KEY") {
            SigningKey::Rsa(RsaKeyPair::from_der(&der).map_err(|_| {
                RolesAnywhereError::Material("the PKCS#1 RSA private key is invalid".into())
            })?)
        } else if key_text.contains("EC PRIVATE KEY") {
            return Err(RolesAnywhereError::Material(
                "SEC1 `EC PRIVATE KEY` is not supported; convert it to PKCS#8 \
                 (`openssl pkcs8 -topk8 -nocrypt`)"
                    .into(),
            ));
        } else {
            return Err(RolesAnywhereError::Material(
                "no PEM private key block".into(),
            ));
        };
        Ok(Self {
            cert_der,
            serial_decimal: serial,
            key,
        })
    }

    /// The certificate's serial number in decimal, the credential id Roles
    /// Anywhere expects.
    pub fn serial(&self) -> &str {
        &self.serial_decimal
    }

    fn algorithm(&self) -> &'static str {
        match self.key {
            SigningKey::Rsa(_) => ALGORITHM_RSA,
            SigningKey::Ecdsa(_) => ALGORITHM_ECDSA,
        }
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, RolesAnywhereError> {
        let rng = SystemRandom::new();
        match &self.key {
            SigningKey::Rsa(key) => {
                let mut sig = vec![0u8; key.public().modulus_len()];
                key.sign(&RSA_PKCS1_SHA256, &rng, message, &mut sig)
                    .map_err(|_| RolesAnywhereError::Material("RSA signing failed".into()))?;
                Ok(sig)
            }
            SigningKey::Ecdsa(key) => key
                .sign(&rng, message)
                .map(|s| s.as_ref().to_vec())
                .map_err(|_| RolesAnywhereError::Material("ECDSA signing failed".into())),
        }
    }
}

/// What to exchange.
pub struct CreateSessionRequest<'a> {
    /// The service endpoint (`https://rolesanywhere.<region>.amazonaws.com`).
    pub endpoint: &'a str,
    /// The region.
    pub region: &'a str,
    /// The trust anchor the certificate chains to.
    pub trust_anchor_arn: &'a str,
    /// The Roles Anywhere profile.
    pub profile_arn: &'a str,
    /// The role to assume.
    pub role_arn: &'a str,
    /// Session length in seconds.
    pub duration_seconds: u32,
}

/// The temporary credentials a `CreateSession` returns.
pub struct SessionCredentials {
    /// Access key id.
    pub access_key_id: String,
    /// Secret access key.
    pub secret_access_key: String,
    /// Session token.
    pub session_token: String,
    /// Expiry.
    pub expiration: DateTime<Utc>,
}

/// The signed pieces of one request, separated from the HTTP call so a test
/// can recompute and verify the signature.
pub struct SignedCreateSession {
    /// The JSON body.
    pub body: String,
    /// `X-Amz-Date`.
    pub amz_date: String,
    /// `X-Amz-X509`.
    pub x509_header: String,
    /// `Authorization`.
    pub authorization: String,
    /// The `Host` header value signed.
    pub host: String,
}

/// Build and sign a `CreateSession` request at `time`.
pub fn sign_create_session(
    identity: &X509Identity,
    req: &CreateSessionRequest<'_>,
    time: DateTime<Utc>,
) -> Result<SignedCreateSession, RolesAnywhereError> {
    let parsed = url::Url::parse(req.endpoint)
        .map_err(|e| RolesAnywhereError::Call(format!("endpoint `{}`: {e}", req.endpoint)))?;
    let host = match (parsed.host_str(), parsed.port()) {
        (Some(h), Some(p)) => format!("{h}:{p}"),
        (Some(h), None) => h.to_string(),
        (None, _) => {
            return Err(RolesAnywhereError::Call(format!(
                "endpoint `{}` has no host",
                req.endpoint
            )));
        }
    };
    let body = serde_json::json!({
        "trustAnchorArn": req.trust_anchor_arn,
        "profileArn": req.profile_arn,
        "roleArn": req.role_arn,
        "durationSeconds": req.duration_seconds,
    })
    .to_string();
    let amz_date = time.format("%Y%m%dT%H%M%SZ").to_string();
    let date = time.format("%Y%m%d").to_string();
    let x509_header = base64::engine::general_purpose::STANDARD.encode(&identity.cert_der);
    let signed_headers = "content-type;host;x-amz-date;x-amz-x509";
    let canonical = format!(
        "POST\n/sessions\n\ncontent-type:application/json\nhost:{host}\nx-amz-date:{amz_date}\n\
         x-amz-x509:{x509_header}\n\n{signed_headers}\n{}",
        hex::encode(Sha256::digest(body.as_bytes()))
    );
    let scope = format!("{date}/{}/rolesanywhere/aws4_request", req.region);
    let string_to_sign = format!(
        "{}\n{amz_date}\n{scope}\n{}",
        identity.algorithm(),
        hex::encode(Sha256::digest(canonical.as_bytes()))
    );
    let signature = hex::encode(identity.sign(string_to_sign.as_bytes())?);
    let authorization = format!(
        "{} Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        identity.algorithm(),
        identity.serial_decimal
    );
    Ok(SignedCreateSession {
        body,
        amz_date,
        x509_header,
        authorization,
        host,
    })
}

/// Exchange the certificate for a role session.
pub fn create_session(
    identity: &X509Identity,
    req: &CreateSessionRequest<'_>,
) -> Result<SessionCredentials, RolesAnywhereError> {
    let signed = sign_create_session(identity, req, Utc::now())?;
    let url = format!("{}/sessions", req.endpoint.trim_end_matches('/'));
    let (status, text) = std::thread::scope(|scope| {
        scope
            .spawn(|| -> Result<(u16, String), String> {
                let client = reqwest::blocking::Client::builder()
                    .timeout(CALL_TIMEOUT)
                    .build()
                    .map_err(|e| e.to_string())?;
                let resp = client
                    .post(&url)
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .header("X-Amz-Date", &signed.amz_date)
                    .header("X-Amz-X509", &signed.x509_header)
                    .header(reqwest::header::AUTHORIZATION, &signed.authorization)
                    .body(signed.body.clone())
                    .send()
                    .map_err(|e| e.to_string())?;
                let status = resp.status().as_u16();
                Ok((status, resp.text().map_err(|e| e.to_string())?))
            })
            .join()
            .map_err(|_| "the request thread panicked".to_string())
            .and_then(|r| r)
    })
    .map_err(RolesAnywhereError::Call)?;
    if !(200..300).contains(&status) {
        // The service's JSON error: `{"message": …}` and an error type.
        let message = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("message").and_then(|m| m.as_str()).map(str::to_string))
            .unwrap_or_else(|| text.chars().take(200).collect());
        return Err(RolesAnywhereError::Call(format!(
            "HTTP {status}: {message}"
        )));
    }
    parse_session(&text)
}

fn parse_session(text: &str) -> Result<SessionCredentials, RolesAnywhereError> {
    let bad = |m: &str| RolesAnywhereError::Call(format!("the response {m}"));
    let doc: serde_json::Value = serde_json::from_str(text).map_err(|_| bad("is not JSON"))?;
    let creds = doc
        .pointer("/credentialSet/0/credentials")
        .ok_or_else(|| bad("has no credentialSet[0].credentials"))?;
    let field = |name: &str| {
        creds
            .get(name)
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| bad(&format!("has no credentials.{name}")))
    };
    let expiration = field("expiration")?;
    Ok(SessionCredentials {
        access_key_id: field("accessKeyId")?,
        secret_access_key: field("secretAccessKey")?,
        session_token: field("sessionToken")?,
        expiration: DateTime::parse_from_rfc3339(&expiration)
            .map_err(|_| bad("has an expiration that is not RFC 3339"))?
            .with_timezone(&Utc),
    })
}

// ---------------------------------------------------------------------------
// PEM and DER
// ---------------------------------------------------------------------------

/// The DER of the first PEM block labelled exactly `label`.
fn pem_block(text: &str, label: &str) -> Option<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let start = text.find(&begin)? + begin.len();
    let stop = text[start..].find(&end)? + start;
    let body: String = text[start..stop].split_whitespace().collect();
    base64::engine::general_purpose::STANDARD.decode(body).ok()
}

/// One DER element: its tag, its content and what follows it.
fn der_element(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = bytes.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let len = rest[..n].iter().fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
        (len, &rest[n..])
    };
    (rest.len() >= len).then(|| (tag, &rest[..len], &rest[len..]))
}

/// The serial number of an X.509 certificate (RFC 5280 section 4.1) in
/// decimal: `Certificate ::= SEQUENCE { tbsCertificate SEQUENCE { [0]
/// version OPTIONAL, serialNumber INTEGER, … }, … }`.
fn certificate_serial(cert_der: &[u8]) -> Option<String> {
    let (tag, cert, _) = der_element(cert_der)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, tbs, _) = der_element(cert)?;
    if tag != 0x30 {
        return None;
    }
    let (mut tag, mut content, mut rest) = der_element(tbs)?;
    if tag == 0xA0 {
        (tag, content, rest) = der_element(rest)?;
    }
    let _ = rest;
    if tag != 0x02 {
        return None;
    }
    Some(be_bytes_to_decimal(content))
}

/// A big-endian unsigned integer in decimal (repeated division by ten).
fn be_bytes_to_decimal(bytes: &[u8]) -> String {
    let mut digits: Vec<u8> = bytes.iter().copied().skip_while(|b| *b == 0).collect();
    if digits.is_empty() {
        return "0".to_string();
    }
    let mut out = Vec::new();
    while !digits.is_empty() {
        let mut remainder = 0u32;
        let mut quotient = Vec::with_capacity(digits.len());
        for b in &digits {
            let acc = (remainder << 8) | u32::from(*b);
            let q = (acc / 10) as u8;
            remainder = acc % 10;
            if !(quotient.is_empty() && q == 0) {
                quotient.push(q);
            }
        }
        out.push(b'0' + remainder as u8);
        digits = quotient;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_conversion_matches_known_values() {
        assert_eq!(be_bytes_to_decimal(&[0x00]), "0");
        assert_eq!(be_bytes_to_decimal(&[0x01, 0x00]), "256");
        assert_eq!(be_bytes_to_decimal(&[0x00, 0xff, 0xff]), "65535");
        // 2^64
        assert_eq!(
            be_bytes_to_decimal(&[1, 0, 0, 0, 0, 0, 0, 0, 0]),
            "18446744073709551616"
        );
    }

    #[test]
    fn der_lengths_short_and_long_form() {
        assert_eq!(
            der_element(&[0x02, 0x01, 0x07, 0xAA]),
            Some((0x02, &[0x07][..], &[0xAA][..]))
        );
        let mut long = vec![0x04, 0x81, 0x80];
        long.extend(std::iter::repeat_n(1u8, 128));
        let (tag, content, rest) = der_element(&long).unwrap();
        assert_eq!((tag, content.len(), rest.len()), (0x04, 128, 0));
        // Truncated content is refused, not read past.
        assert!(der_element(&[0x04, 0x05, 1, 2]).is_none());
    }
}
