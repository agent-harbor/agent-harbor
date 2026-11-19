// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-server TLS trust anchors for [`crate::RestClient`].
//!
//! A hub that runs its own certificate authority (`tls_mode = "internal-ca"`,
//! One-Click-Cloud-Launchers.md § Automatic TLS Provisioning) has a root no
//! system trust store knows. `ah login --bootstrap-token` pins that root and
//! saves it next to the `[servers.<name>]` catalog entry
//! (`ServerEntry::ca_cert_file`); whoever loads the catalog then registers the
//! file here, keyed by the server's origin, and every [`crate::RestClient`]
//! built for that origin trusts the root *in addition to* the system roots.
//!
//! The registry is process-wide on purpose: the catalog is read in several
//! places (the CLI's server resolution, the daemon's reload, the account-limits
//! workers), while REST clients are built in dozens, usually from nothing more
//! than a URL. Keying by origin lets all of them find the anchor without
//! threading a certificate through every call site. A registered anchor widens
//! trust for exactly one origin, never globally, and a client built for any
//! other origin is unaffected.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{OnceLock, RwLock};

use url::Url;

/// Origin (`scheme://host[:port]`) to the PEM text of the CA certificate(s)
/// trusted for it.
fn registry() -> &'static RwLock<BTreeMap<String, Vec<u8>>> {
    static REGISTRY: OnceLock<RwLock<BTreeMap<String, Vec<u8>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| RwLock::new(BTreeMap::new()))
}

fn origin_of(url: &str) -> Result<String, String> {
    let parsed =
        Url::parse(url.trim()).map_err(|_| "the server address is not a URL".to_string())?;
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err("the server address has no host".to_string());
    }
    Ok(parsed.origin().ascii_serialization())
}

/// Trust the CA certificate(s) in `pem` for HTTPS connections to `url`'s
/// origin, replacing whatever was registered for it. Refuses text that holds
/// no certificate, so a wrong file is reported when registered rather than as
/// a handshake failure later.
pub fn register_server_ca_pem(url: &str, pem: &[u8]) -> Result<(), String> {
    let origin = origin_of(url)?;
    reqwest::Certificate::from_pem_bundle(pem)
        .map_err(|error| format!("the CA certificate is not valid PEM: {error}"))
        .and_then(|certs| {
            if certs.is_empty() {
                Err("the CA certificate file holds no certificate".to_string())
            } else {
                Ok(())
            }
        })?;
    registry()
        .write()
        .map_err(|_| "the server trust registry is poisoned".to_string())?
        .insert(origin, pem.to_vec());
    Ok(())
}

/// [`register_server_ca_pem`] for each of `urls` (a catalog entry's `url` and
/// `fallback_urls`) with the certificate read from `path`.
pub fn register_server_ca_file<'a>(
    urls: impl IntoIterator<Item = &'a str>,
    path: &Path,
) -> Result<(), String> {
    let pem = std::fs::read(path)
        .map_err(|error| format!("cannot read the CA certificate {}: {error}", path.display()))?;
    for url in urls {
        register_server_ca_pem(url, &pem)?;
    }
    Ok(())
}

/// Make the registry agree with one catalog entry: trust `ca_file` for each of
/// the entry's `addresses`, or, when the entry names no CA file, forget any
/// anchor registered for them (an entry edited to drop its CA must stop
/// trusting it). An unreadable or invalid file is logged and leaves the
/// addresses without an anchor, so the connection fails closed at the TLS
/// handshake instead of falling back to trusting anything.
pub fn sync_catalog_entry(addresses: &[&str], ca_file: Option<&Path>) {
    match ca_file {
        Some(path) => {
            if let Err(error) = register_server_ca_file(addresses.iter().copied(), path) {
                tracing::warn!(%error, "ignoring the server's ca_cert_file");
                for address in addresses {
                    unregister_server_ca(address);
                }
            }
        }
        None => {
            for address in addresses {
                unregister_server_ca(address);
            }
        }
    }
}

/// Forget the anchor registered for `url`'s origin (a catalog entry that no
/// longer names a CA file).
pub fn unregister_server_ca(url: &str) {
    if let (Ok(origin), Ok(mut registry)) = (origin_of(url), registry().write()) {
        registry.remove(&origin);
    }
}

/// The anchors registered for `url`'s origin; empty for every other server.
pub(crate) fn anchors_for(url: &Url) -> Vec<reqwest::Certificate> {
    let origin = url.origin().ascii_serialization();
    let Ok(registry) = registry().read() else {
        return Vec::new();
    };
    registry
        .get(&origin)
        .and_then(|pem| reqwest::Certificate::from_pem_bundle(pem).ok())
        .unwrap_or_default()
}

/// Whether a CA is registered for `server`'s origin (see
/// [`register_server_ca_pem`]): such a server needs a client that trusts it,
/// which a client shared by every server does not.
pub fn has_server_ca(server: &str) -> bool {
    Url::parse(server.trim()).is_ok_and(|url| !anchors_for(&url).is_empty())
}

/// A plain [`reqwest::ClientBuilder`] that trusts the anchors registered for
/// `server`'s origin besides the system roots, for callers that talk to a
/// server without going through [`crate::RestClient`] (the session exchange
/// and refresh, the fleet's self-enroll mint). An address that is not a URL
/// gets the builder unchanged.
pub fn client_builder(server: &str) -> reqwest::ClientBuilder {
    let anchors = Url::parse(server.trim()).map(|url| anchors_for(&url)).unwrap_or_default();
    anchors.into_iter().fold(
        reqwest::Client::builder(),
        reqwest::ClientBuilder::add_root_certificate,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_without_a_certificate_is_refused_when_registered() {
        let error =
            register_server_ca_pem("https://203.0.113.50", b"not a certificate").unwrap_err();
        assert!(error.contains("certificate"), "{error}");
        assert!(anchors_for(&Url::parse("https://203.0.113.50").unwrap()).is_empty());
    }

    #[test]
    fn a_missing_file_is_reported_with_its_path() {
        let error =
            register_server_ca_file(["https://203.0.113.51"], Path::new("/nonexistent/ca.crt"))
                .unwrap_err();
        assert!(error.contains("/nonexistent/ca.crt"), "{error}");
    }

    #[test]
    fn a_server_without_a_registered_ca_reports_none() {
        // The positive case (a registered CA) is covered end to end by
        // `login_bootstrap_token_e2e`, which needs a real certificate.
        assert!(!has_server_ca("https://203.0.113.52"));
        assert!(!has_server_ca("hub-name"));
    }

    #[test]
    fn an_address_that_is_not_a_url_is_refused() {
        assert!(register_server_ca_pem("hub-name", b"").is_err());
    }
}
