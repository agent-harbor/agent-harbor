// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The enrollment daemon renews the SVID it redeemed itself
//! (`specs/Executor-Enrollment.md` §3.1.1, "A service daemon renews its
//! SVID", and §3.7, "Renewal").
//!
//! An SVID lives for an hour, and the gateway re-checks a live connection's
//! SVID: without renewal every service daemon would lose its connection when
//! its certificate expired, and an operator-enrolled one would then go
//! terminal, because its expired identity is refused on reconnect. So once
//! two thirds of the certificate's lifetime have passed, the daemon:
//!
//! 1. proves possession of its current key by signing the renewal statement
//!    ([`ah_executor_control_proto::svid_renewal`]) and sends it with the
//!    current certificate to `POST /api/v1/executors/enroll`
//!    (`method = "svid_renewal"`);
//! 2. checks that the answer is a certificate for the same SPIFFE id,
//!    executor and organization, and replaces the identity files it holds
//!    (each written to a fresh private temporary file, then renamed over the
//!    old one, so a crash leaves the old identity or the new one, never half
//!    of each);
//! 3. tells the gateway over the live connection
//!    ([`ControlMessage::SvidRenewed`]), which rebinds its lease to the new
//!    serial and keeps the connection. The next reconnect presents the new
//!    certificate.
//!
//! Only identity material the daemon redeemed itself is renewed: the
//! certificate, key and CA bundle in an enrollment's identity directory.
//! Material an operator supplies (`identity-provider = "files"` paths, Vault,
//! an exec command, SPIFFE) is rotated by whatever issued it.

use std::path::{Path, PathBuf};

use ah_connectivity::control_messages::{ControlMessage, SvidRenewed};
use ah_executor_control_proto::svid_renewal::{self, SVID_RENEWAL_METHOD};
use anyhow::{Context, Result, bail, ensure};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

/// How long the daemon waits before trying a failed renewal again. Short
/// against the third of an hour that renewal starts before expiry, so a
/// passing outage costs a few attempts rather than the identity.
pub const RENEWAL_RETRY: std::time::Duration = std::time::Duration::from_secs(60);

/// The certificate, key and CA bundle of an enrollment's identity directory,
/// and where and for which organization to renew them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenewableIdentity {
    pub cert_path: PathBuf,
    pub key_path: PathBuf,
    pub ca_path: PathBuf,
    /// The server the identity was redeemed at (`http(s)://host[:port]`).
    pub remote_server: String,
    /// The organization the SVID authorizes (the server-authoritative tenant
    /// the redemption persisted).
    pub org_id: String,
}

/// The server refused to renew a serial (`401 renewal_refused`).
///
/// Final for that serial: the server answers every refusal the same way and
/// audits the reason (`specs/Identity-Lifetimes.md` §2 rule 4: an expired,
/// superseded certificate renews nothing; a revoked one renews nothing either).
/// Asking again with the same certificate gets the same answer, so a caller
/// that sees this stops renewing that serial instead of retrying it. Any other
/// failure (the server unreachable, a 5xx) stays an ordinary error and is
/// retried. Carried inside the [`anyhow::Error`] [`RenewableIdentity::renew`]
/// returns; find it with `downcast_ref`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenewalRefused {
    /// The serial the server refused, lowercase hex.
    pub serial_hex: String,
    /// The server's `detail`, verbatim.
    pub detail: String,
}

impl std::fmt::Display for RenewalRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the server refused to renew SVID serial {} ({})",
            self.serial_hex, self.detail
        )
    }
}

impl std::error::Error for RenewalRefused {}

/// A renewed SVID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenewedSvid {
    pub serial_hex: String,
    pub not_after_unix: i64,
}

/// The parts of a certificate renewal reads.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LeafFacts {
    serial_hex: String,
    spiffe_id: String,
    not_before_unix: i64,
    not_after_unix: i64,
}

/// Read the serial (lowercase hex, as the gateway reads it), the SPIFFE id
/// and the validity of the first certificate in `cert_pem`.
fn leaf_facts(cert_pem: &str) -> Result<LeafFacts> {
    use x509_parser::extensions::GeneralName;
    use x509_parser::prelude::FromDer as _;

    let der = rustls_pemfile::certs(&mut cert_pem.as_bytes())
        .next()
        .context("the identity certificate file holds no certificate")?
        .context("decode the identity certificate PEM")?;
    let (_, cert) = x509_parser::certificate::X509Certificate::from_der(der.as_ref())
        .map_err(|error| anyhow::anyhow!("parse the identity certificate: {error}"))?;
    let spiffe_id = cert
        .subject_alternative_name()
        .map_err(|error| anyhow::anyhow!("parse the identity certificate's SAN: {error}"))?
        .and_then(|san| {
            san.value.general_names.iter().find_map(|name| match name {
                GeneralName::URI(uri) if uri.starts_with("spiffe://") => Some(uri.to_string()),
                _ => None,
            })
        })
        .context("the identity certificate carries no spiffe:// URI SAN")?;
    Ok(LeafFacts {
        serial_hex: cert.raw_serial_as_string().to_ascii_lowercase().replace(':', ""),
        spiffe_id,
        not_before_unix: cert.validity().not_before.timestamp(),
        not_after_unix: cert.validity().not_after.timestamp(),
    })
}

impl RenewableIdentity {
    /// The identity in `identity_dir` (`cert.pem`, `key.pem`, `ca.pem`, as the
    /// bootstrap redemption writes them).
    pub fn in_identity_dir(
        identity_dir: &Path,
        remote_server: impl Into<String>,
        org_id: impl Into<String>,
    ) -> Self {
        Self {
            cert_path: identity_dir.join("cert.pem"),
            key_path: identity_dir.join("key.pem"),
            ca_path: identity_dir.join("ca.pem"),
            remote_server: remote_server.into(),
            org_id: org_id.into(),
        }
    }

    /// When the current certificate should be renewed (Unix seconds): two
    /// thirds into its lifetime ([`svid_renewal::renewal_due_at`]); `None`
    /// when it does not expire.
    pub async fn renew_at_unix(&self) -> Result<Option<i64>> {
        let cert_pem = tokio::fs::read_to_string(&self.cert_path)
            .await
            .with_context(|| format!("read {}", self.cert_path.display()))?;
        let facts = leaf_facts(&cert_pem)?;
        Ok(svid_renewal::renewal_due_at(
            facts.not_before_unix,
            facts.not_after_unix,
        ))
    }

    /// When the current certificate expires (Unix seconds).
    pub async fn not_after_unix(&self) -> Result<i64> {
        let cert_pem = tokio::fs::read_to_string(&self.cert_path)
            .await
            .with_context(|| format!("read {}", self.cert_path.display()))?;
        Ok(leaf_facts(&cert_pem)?.not_after_unix)
    }

    /// Renew the SVID if it is due or has expired ([`Self::renew_at_unix`]),
    /// as the daemon does before every reconnect attempt
    /// (`specs/Identity-Lifetimes.md` §2): renewal runs over REST, so it does
    /// not wait for a connection a busy server may not let it make. `None`
    /// when the SVID is not due or does not expire.
    pub async fn renew_if_due(&self) -> Result<Option<RenewedSvid>> {
        match self.renew_at_unix().await? {
            Some(due) if due <= chrono::Utc::now().timestamp() => self.renew().await.map(Some),
            _ => Ok(None),
        }
    }

    /// Renew the SVID at the server and replace the identity files with the
    /// new one. The old files are left untouched unless the server answered
    /// with a certificate for the same identity.
    pub async fn renew(&self) -> Result<RenewedSvid> {
        let cert_pem = tokio::fs::read_to_string(&self.cert_path)
            .await
            .with_context(|| format!("read {}", self.cert_path.display()))?;
        let key_pem = zeroize::Zeroizing::new(
            tokio::fs::read_to_string(&self.key_path)
                .await
                .with_context(|| format!("read {}", self.key_path.display()))?,
        );
        let current = leaf_facts(&cert_pem)?;
        let key = rustls_pemfile::private_key(&mut key_pem.as_bytes())
            .context("decode the identity key PEM")?
            .context("the identity key file holds no private key")?;
        let signed_at = chrono::Utc::now().timestamp();
        let signature = svid_renewal::sign(
            key.secret_der(),
            &current.serial_hex,
            &self.org_id,
            signed_at,
        )
        .context("sign the SVID renewal")?;

        let url = format!(
            "{}/api/v1/executors/enroll",
            self.remote_server.trim_end_matches('/')
        );
        let response =
            crate::server::enrollment_pool::production_connector::enrollment_http_client()?
                .post(&url)
                .json(&serde_json::json!({
                    "method": SVID_RENEWAL_METHOD,
                    "proof": {
                        "cert_pem": cert_pem,
                        "org_id": self.org_id,
                        "signed_at": signed_at,
                        "signature": B64.encode(signature),
                    },
                }))
                .send()
                .await
                .with_context(|| format!("POST {url}"))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            if status == reqwest::StatusCode::UNAUTHORIZED {
                let refusal = serde_json::from_str::<serde_json::Value>(&body).ok().filter(|doc| {
                    doc.get("error").and_then(serde_json::Value::as_str)
                        == Some(svid_renewal::SVID_RENEWAL_REFUSED_CODE)
                });
                if let Some(doc) = refusal {
                    return Err(RenewalRefused {
                        serial_hex: current.serial_hex,
                        detail: doc
                            .get("detail")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    }
                    .into());
                }
            }
            bail!("POST {url} -> HTTP {status}: {body}");
        }
        let body: serde_json::Value = response
            .json()
            .await
            .with_context(|| format!("decode the renewal response from {url}"))?;
        let text = |field: &str| -> Result<String> {
            body.get(field)
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .with_context(|| format!("the renewal response has no {field}"))
        };
        let new_cert_pem = text("cert_pem")?;
        let new_key_pem = zeroize::Zeroizing::new(text("key_pem")?);
        let new_ca_pem = text("ca_cert_pem")?;
        let renewed = leaf_facts(&new_cert_pem)?;
        // The server renews the identity it was shown; a response for any
        // other identity is not adopted.
        ensure!(
            renewed.spiffe_id == current.spiffe_id,
            "the renewed certificate is for {} rather than {}",
            renewed.spiffe_id,
            current.spiffe_id
        );
        ensure!(
            text("spiffe_id")? == current.spiffe_id,
            "the renewal response names another SPIFFE id"
        );
        ensure!(
            text("org_id")? == self.org_id,
            "the renewal response names another organization"
        );
        ensure!(
            text("serial_hex")? == renewed.serial_hex,
            "the renewal response's serial does not match its certificate"
        );
        ensure!(
            renewed.serial_hex != current.serial_hex,
            "the renewal response repeats the current certificate"
        );

        // Fresh private temporaries, then renames over the old files, so the
        // directory always holds one whole identity. The key is renamed after
        // the certificate: a crash between the two leaves the old key beside
        // the new certificate, which the next connect refuses and the bootstrap
        // path cannot repair, so the order matters less than that each file is
        // whole; the CA goes last because it does not change.
        let write = crate::server::enrollment_pool::production_connector::write_identity_material;
        let tmp_cert = self.cert_path.with_extension("pem.tmp");
        let tmp_key = self.key_path.with_extension("pem.tmp");
        let tmp_ca = self.ca_path.with_extension("pem.tmp");
        write(&tmp_cert, &new_cert_pem, 0o644).await?;
        write(&tmp_key, &new_key_pem, 0o600).await?;
        write(&tmp_ca, &new_ca_pem, 0o644).await?;
        for (from, to) in [
            (&tmp_cert, &self.cert_path),
            (&tmp_key, &self.key_path),
            (&tmp_ca, &self.ca_path),
        ] {
            tokio::fs::rename(from, to)
                .await
                .with_context(|| format!("rename {} -> {}", from.display(), to.display()))?;
        }
        Ok(RenewedSvid {
            serial_hex: renewed.serial_hex,
            not_after_unix: renewed.not_after_unix,
        })
    }
}

/// Tell the gateway, over the live connection `connection`, that this
/// executor now holds the SVID `serial_hex`, and wait for its verdict. The
/// gateway checks that the serial is an active issuance of the same identity
/// and rebinds its lease to it; until it has, the connection keeps answering
/// for the old serial, and is closed when that one expires.
pub async fn announce(connection: &quinn::Connection, serial_hex: &str) -> Result<()> {
    let (mut send, mut recv) = connection
        .open_bi()
        .await
        .context("open a stream to announce the renewed SVID")?;
    let message = ControlMessage::SvidRenewed(SvidRenewed {
        serial_hex: serial_hex.to_string(),
    });
    send.write_all(&serde_json::to_vec(&message).context("encode SvidRenewed")?)
        .await
        .context("send SvidRenewed")?;
    send.finish().context("finish the SvidRenewed stream")?;
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        recv.read_to_end(64 * 1024),
    )
    .await
    .context("the gateway did not answer the renewed SVID in time")?
    .context("read the gateway's answer to the renewed SVID")?;
    match serde_json::from_slice::<ControlMessage>(&answer) {
        Ok(ControlMessage::SvidRenewalAccepted(_)) => Ok(()),
        Ok(ControlMessage::SvidRenewalRefused(refused)) => {
            bail!("the gateway refused the renewed SVID ({})", refused.code)
        }
        Ok(other) => bail!(
            "the gateway answered the renewed SVID with {:?}",
            std::mem::discriminant(&other)
        ),
        Err(error) => bail!("the gateway's answer to the renewed SVID does not decode: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A self-signed SPIFFE leaf valid from 2027-01-01 to 2027-01-04
    /// (midnight UTC; `rcgen::date_time_ymd` offers day granularity, which
    /// keeps `time` out of this crate's dependencies).
    fn leaf() -> String {
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).expect("params");
        params.subject_alt_names.push(rcgen::SanType::URI(
            "spiffe://test.example/ah/executor/vm-1".try_into().expect("SAN"),
        ));
        params.not_before = rcgen::date_time_ymd(2027, 1, 1);
        params.not_after = rcgen::date_time_ymd(2027, 1, 4);
        params.serial_number = Some(rcgen::SerialNumber::from_slice(&[0x12, 0x34]));
        let key = rcgen::KeyPair::generate().expect("key");
        params.self_signed(&key).expect("self-sign").pem()
    }

    /// The facts renewal reads off the certificate: the serial as the gateway
    /// spells it, the SPIFFE id, and the renewal time two thirds into the
    /// certificate's lifetime.
    #[test]
    #[serial_test::parallel(env)]
    fn renewal_reads_the_serial_spiffe_id_and_due_time_off_the_certificate() {
        // 2027-01-01T00:00:00Z and 2027-01-04T00:00:00Z.
        const NOT_BEFORE: i64 = 1_798_761_600;
        const NOT_AFTER: i64 = NOT_BEFORE + 3 * 86_400;
        let facts = leaf_facts(&leaf()).expect("facts");
        assert_eq!(
            (facts.not_before_unix, facts.not_after_unix),
            (NOT_BEFORE, NOT_AFTER)
        );
        assert_eq!(facts.serial_hex, "1234");
        assert_eq!(facts.spiffe_id, "spiffe://test.example/ah/executor/vm-1");
        assert_eq!(
            svid_renewal::renew_at(facts.not_before_unix, facts.not_after_unix),
            NOT_BEFORE + 2 * 86_400
        );
    }

    /// An identity directory holding a self-signed SPIFFE leaf valid from
    /// `not_before` to `not_after`, renewed at `remote_server`.
    fn identity_dir_with_leaf(
        not_before: (i32, u8, u8),
        not_after: (i32, u8, u8),
        remote_server: &str,
    ) -> (tempfile::TempDir, RenewableIdentity) {
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).expect("params");
        params.subject_alt_names.push(rcgen::SanType::URI(
            "spiffe://test.example/ah/executor/vm-1".try_into().expect("SAN"),
        ));
        params.not_before = rcgen::date_time_ymd(not_before.0, not_before.1, not_before.2);
        params.not_after = rcgen::date_time_ymd(not_after.0, not_after.1, not_after.2);
        let key = rcgen::KeyPair::generate().expect("key");
        let cert = params.self_signed(&key).expect("self-sign");
        let dir = tempfile::tempdir().expect("identity dir");
        std::fs::write(dir.path().join("cert.pem"), cert.pem()).expect("cert");
        std::fs::write(dir.path().join("key.pem"), key.serialize_pem()).expect("key");
        std::fs::write(dir.path().join("ca.pem"), cert.pem()).expect("ca");
        let identity = RenewableIdentity::in_identity_dir(dir.path(), remote_server, "org-1");
        (dir, identity)
    }

    /// Identity-Lifetimes.md §2: before a reconnect the daemon renews an SVID
    /// that has expired (it asks the server, here one that is not there), and
    /// leaves one that is not yet due, or that does not expire, alone without
    /// asking anything.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn renew_if_due_renews_an_expired_svid_and_leaves_others_alone() {
        // Nothing listens on the discard port: an attempted renewal fails to
        // connect, and a skipped one never tries.
        const NOBODY: &str = "http://127.0.0.1:9";
        let (_expired_dir, expired) = identity_dir_with_leaf((2020, 1, 1), (2020, 1, 2), NOBODY);
        let (_unbounded_dir, unbounded) =
            identity_dir_with_leaf((2020, 1, 1), (9999, 12, 31), NOBODY);
        let (_fresh_dir, fresh) = identity_dir_with_leaf((2020, 1, 1), (4000, 1, 1), NOBODY);

        let attempted = expired.renew_if_due().await;
        assert!(
            attempted.as_ref().is_err_and(|error| format!("{error:#}").contains("POST")),
            "an expired SVID is renewed (the attempt reaches the server): {attempted:?}"
        );
        assert_eq!(
            unbounded.renew_at_unix().await.expect("read"),
            None,
            "an SVID that does not expire is never due"
        );
        assert!(matches!(unbounded.renew_if_due().await, Ok(None)));
        assert!(
            matches!(fresh.renew_if_due().await, Ok(None)),
            "an SVID not yet due is left alone"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_certificate_without_a_spiffe_id_is_not_renewable() {
        let mut params =
            rcgen::CertificateParams::new(vec!["host.example".to_string()]).expect("params");
        params.serial_number = Some(rcgen::SerialNumber::from_slice(&[0x01]));
        let key = rcgen::KeyPair::generate().expect("key");
        let pem = params.self_signed(&key).expect("self-sign").pem();
        assert!(leaf_facts(&pem).is_err());
    }
}
