// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The TLS client configuration every broker uses upstream: the platform's
//! trust store plus the endpoint's `upstream-ca`, certificate and host name
//! verified (rustls never skips either), and for `tls` endpoints the client
//! certificate the credential holds.

use std::path::Path;
use std::sync::Arc;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};

use crate::secret::Secret;

/// A TLS setup failure. Messages never contain key material.
#[derive(Debug, thiserror::Error)]
pub enum TlsSetupError {
    #[error("the upstream CA file could not be read: {0}")]
    CaFile(String),
    #[error("no trust anchor is available for the upstream")]
    NoRoots,
    #[error("the client certificate credential is not a PEM certificate chain and private key")]
    ClientIdentity,
    #[error("the TLS configuration was refused: {0}")]
    Config(String),
    #[error("the upstream host is not a valid TLS server name")]
    ServerName,
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The trust anchors: the platform store and the extra CA, if any.
fn roots(extra_ca: Option<&Path>) -> Result<rustls::RootCertStore, TlsSetupError> {
    let mut roots = rustls::RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    for cert in native.certs {
        // A certificate of the platform store rustls cannot use is skipped,
        // as every rustls client does.
        let _ = roots.add(cert);
    }
    if let Some(path) = extra_ca {
        let pem =
            std::fs::read(path).map_err(|error| TlsSetupError::CaFile(error.kind().to_string()))?;
        let mut reader = pem.as_slice();
        let mut added = 0usize;
        for cert in rustls_pemfile::certs(&mut reader) {
            let cert = cert.map_err(|_| TlsSetupError::CaFile("not a PEM certificate".into()))?;
            roots.add(cert).map_err(|error| TlsSetupError::CaFile(error.to_string()))?;
            added += 1;
        }
        if added == 0 {
            return Err(TlsSetupError::CaFile("no certificate in the file".into()));
        }
    }
    if roots.is_empty() {
        return Err(TlsSetupError::NoRoots);
    }
    Ok(roots)
}

/// A client certificate chain and key from PEM text.
fn client_identity(
    secret: &Secret,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), TlsSetupError> {
    let mut reader = secret.expose();
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut reader)
        .collect::<Result<_, _>>()
        .map_err(|_| TlsSetupError::ClientIdentity)?;
    let mut reader = secret.expose();
    let key = rustls_pemfile::private_key(&mut reader)
        .map_err(|_| TlsSetupError::ClientIdentity)?
        .ok_or(TlsSetupError::ClientIdentity)?;
    if certs.is_empty() {
        return Err(TlsSetupError::ClientIdentity);
    }
    Ok((certs, key))
}

/// A client configuration verifying the server against the trust anchors,
/// with `client_certificate` presented when given, offering `alpn`.
pub(crate) fn client_config(
    extra_ca: Option<&Path>,
    client_certificate: Option<&Secret>,
    alpn: &[&[u8]],
) -> Result<Arc<rustls::ClientConfig>, TlsSetupError> {
    let builder = rustls::ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|error| TlsSetupError::Config(error.to_string()))?
        .with_root_certificates(roots(extra_ca)?);
    let mut config = match client_certificate {
        Some(secret) => {
            let (certs, key) = client_identity(secret)?;
            builder
                .with_client_auth_cert(certs, key)
                .map_err(|_| TlsSetupError::ClientIdentity)?
        }
        None => builder.with_no_client_auth(),
    };
    config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    Ok(Arc::new(config))
}

/// The TLS server name of `host`.
pub(crate) fn server_name(host: &str) -> Result<ServerName<'static>, TlsSetupError> {
    ServerName::try_from(host.to_string()).map_err(|_| TlsSetupError::ServerName)
}
