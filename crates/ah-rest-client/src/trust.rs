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

/// Add `anchors` to `builder`'s roots (besides the system roots, which stay).
/// The one place a certificate list is folded into a reqwest builder.
pub(crate) fn with_anchors(
    builder: reqwest::ClientBuilder,
    anchors: impl IntoIterator<Item = reqwest::Certificate>,
) -> reqwest::ClientBuilder {
    anchors.into_iter().fold(builder, reqwest::ClientBuilder::add_root_certificate)
}

/// THE shared helper for an HTTP client that talks to a configured server:
/// `builder` with the CA registered for `server`'s origin (its catalog
/// `ca_cert_file`, see [`sync_catalog_entry`]) added to the system roots. The
/// builder keeps whatever else the caller configured (timeouts, proxy,
/// redirect policy). A server with no registered CA, or an address that is not
/// a URL, gets the builder unchanged, so nothing is trusted globally.
///
/// Every client of a configured server calls this (or [`client_builder`], its
/// shorthand) instead of loading a CA itself; clients of third parties must
/// not, since the CA widens trust for exactly one origin.
pub fn apply_to(builder: reqwest::ClientBuilder, server: &str) -> reqwest::ClientBuilder {
    let anchors = Url::parse(server.trim()).map(|url| anchors_for(&url)).unwrap_or_default();
    with_anchors(builder, anchors)
}

/// [`apply_to`] on a fresh [`reqwest::Client::builder`], for callers that talk
/// to a server without going through [`crate::RestClient`] (the session
/// exchange and refresh, the fleet's self-enroll mint, the CLI's one-off
/// requests).
pub fn client_builder(server: &str) -> reqwest::ClientBuilder {
    apply_to(reqwest::Client::builder(), server)
}

/// The DER encoding of each CA registered for `server`'s origin, for TLS stacks
/// that are not reqwest (the attach tunnel's WebSocket connector, the
/// session-event stream's rustls 0.21 connector): each adds the bytes to its
/// own root store, whichever rustls version it links. Empty when nothing is
/// registered or the address is not a URL (WebSocket schemes are accepted:
/// `wss://host` has the origin of `https://host`).
pub fn anchor_ders(server: &str) -> Vec<Vec<u8>> {
    let Ok(mut url) = Url::parse(server.trim()) else {
        return Vec::new();
    };
    // `Url::origin` of `wss`/`ws` is the same tuple as `https`/`http`, but its
    // serialization keeps the scheme, so map to the HTTP scheme the registry
    // is keyed by.
    let http_scheme = match url.scheme() {
        "wss" => Some("https"),
        "ws" => Some("http"),
        _ => None,
    };
    if let Some(scheme) = http_scheme {
        // `set_scheme` refuses a change between special and non-special
        // schemes only; ws/wss to http/https are all special.
        let _ = url.set_scheme(scheme);
    }
    let origin = url.origin().ascii_serialization();
    let Ok(registry) = registry().read() else {
        return Vec::new();
    };
    registry.get(&origin).map(|pem| pem_certificates_der(pem)).unwrap_or_default()
}

/// The DER of each `CERTIFICATE` block in `pem` (reqwest 0.12's `Certificate`
/// does not expose its DER, and no other PEM parser is a dependency here).
/// A block that is not valid base64 is skipped; [`register_server_ca_pem`]
/// already refused text reqwest cannot parse.
fn pem_certificates_der(pem: &[u8]) -> Vec<Vec<u8>> {
    use base64::Engine as _;
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let text = String::from_utf8_lossy(pem);
    let mut ders = Vec::new();
    let mut rest = text.as_ref();
    while let Some(start) = rest.find(BEGIN) {
        let body = &rest[start + BEGIN.len()..];
        let Some(end) = body.find(END) else {
            break;
        };
        let encoded: String = body[..end].split_whitespace().collect();
        if let Ok(der) = base64::engine::general_purpose::STANDARD.decode(encoded) {
            ders.push(der);
        }
        rest = &body[end + END.len()..];
    }
    ders
}

/// The platform's root certificates for rustls 0.23, loaded once per process
/// (the load is slow on macOS). An unreadable store leaves the list empty and
/// is logged, so a connection to a server with a registered CA still works.
fn native_roots() -> &'static [rustls::pki_types::CertificateDer<'static>] {
    static ROOTS: OnceLock<Vec<rustls::pki_types::CertificateDer<'static>>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        let loaded = rustls_native_certs::load_native_certs();
        for error in &loaded.errors {
            tracing::warn!(%error, "could not load a platform root certificate");
        }
        loaded.certs
    })
}

/// A rustls 0.23 client configuration that trusts the platform roots plus the
/// CA registered for `server`, for TLS stacks that take a `ClientConfig`
/// (tokio-tungstenite's `Connector::Rustls` for the attach tunnel, `ureq`'s
/// `AgentBuilder::tls_config`). `None` when no CA is registered for the
/// server's origin: the caller then keeps its stack's default, so a server
/// without a `ca_cert_file` is unaffected. `wss://`/`ws://` addresses are
/// accepted as in [`anchor_ders`].
pub fn rustls_client_config(server: &str) -> Option<std::sync::Arc<rustls::ClientConfig>> {
    let anchors = anchor_ders(server);
    if anchors.is_empty() {
        return None;
    }
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(native_roots().iter().cloned());
    for der in anchors {
        if let Err(error) = roots.add(rustls::pki_types::CertificateDer::from(der)) {
            tracing::warn!(%error, "ignoring a registered server CA rustls cannot use");
        }
    }
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .ok()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Some(std::sync::Arc::new(config))
}

#[cfg(feature = "test-tls")]
pub mod test_tls;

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

    // The tests below use a real HTTPS server behind a throwaway CA
    // (`test_tls`; no mock): a client that was given the CA connects, one that
    // was not fails the handshake. Registry keys are per origin and every
    // server listens on its own port, so tests do not affect each other.

    use super::test_tls::TestTlsServer;

    async fn get_status(builder: reqwest::ClientBuilder, url: &str) -> Result<u16, String> {
        let client = builder.no_proxy().build().map_err(|e| e.to_string())?;
        client
            .get(url)
            .send()
            .await
            .map(|r| r.status().as_u16())
            .map_err(|e| format!("{e:?}"))
    }

    #[tokio::test]
    async fn apply_to_trusts_the_registered_ca_for_that_server_only() {
        let trusted = TestTlsServer::start("{}").await;
        let other = TestTlsServer::start("{}").await;
        let dir = tempfile::tempdir().unwrap();

        // Without the catalog's ca_cert_file the handshake is refused.
        let refused = get_status(
            apply_to(reqwest::Client::builder(), &trusted.url),
            &trusted.url,
        )
        .await;
        assert!(
            refused.is_err(),
            "an unregistered CA must not be trusted: {refused:?}"
        );
        assert_eq!(
            trusted.handshakes.load(std::sync::atomic::Ordering::SeqCst),
            0
        );

        trusted.register_catalog_ca(dir.path(), "hub");
        let ok = get_status(
            apply_to(reqwest::Client::builder(), &trusted.url),
            &trusted.url,
        )
        .await;
        assert_eq!(ok, Ok(200));

        // The CA widens trust for its own origin only.
        let still_refused =
            get_status(apply_to(reqwest::Client::builder(), &other.url), &other.url).await;
        assert!(
            still_refused.is_err(),
            "another server stays untrusted: {still_refused:?}"
        );
    }

    #[tokio::test]
    async fn client_builder_is_apply_to_on_a_fresh_builder() {
        let server = TestTlsServer::start("{}").await;
        let dir = tempfile::tempdir().unwrap();
        assert!(get_status(client_builder(&server.url), &server.url).await.is_err());
        server.register_catalog_ca(dir.path(), "hub");
        assert_eq!(
            get_status(client_builder(&server.url), &server.url).await,
            Ok(200)
        );
    }

    #[tokio::test]
    async fn a_catalog_entry_that_drops_its_ca_stops_being_trusted() {
        let server = TestTlsServer::start("{}").await;
        let dir = tempfile::tempdir().unwrap();
        server.register_catalog_ca(dir.path(), "hub");
        sync_catalog_entry(&[server.url.as_str()], None);
        assert!(get_status(client_builder(&server.url), &server.url).await.is_err());
    }

    #[test]
    fn pem_bundles_split_into_one_der_per_certificate() {
        let a = TestTlsServer::pem_for_tests();
        let b = TestTlsServer::pem_for_tests();
        let bundle = format!("{a}\n{b}");
        assert_eq!(pem_certificates_der(bundle.as_bytes()).len(), 2);
        assert!(pem_certificates_der(b"no certificate here").is_empty());
    }

    #[tokio::test]
    async fn anchor_ders_returns_the_registered_roots_for_http_and_websocket_addresses() {
        let server = TestTlsServer::start("{}").await;
        let other = TestTlsServer::start("{}").await;
        let dir = tempfile::tempdir().unwrap();
        assert!(anchor_ders(&server.url).is_empty());
        server.register_catalog_ca(dir.path(), "hub");

        let ders = anchor_ders(&server.url);
        assert_eq!(ders.len(), 1);
        // The DER of the root matches what rcgen issued (PEM body, decoded).
        assert_eq!(ders[0], pem_certificates_der(server.ca_pem.as_bytes())[0]);
        assert!(
            ders[0].starts_with(&[0x30]),
            "a DER certificate is an ASN.1 SEQUENCE"
        );
        // The attach tunnel dials `wss://` at the address the catalog names.
        assert_eq!(anchor_ders(&server.wss_url()), ders);
        assert!(anchor_ders(&other.url).is_empty());
        assert!(anchor_ders("hub-name").is_empty());
    }

    #[tokio::test]
    async fn rustls_client_config_trusts_the_registered_ca_for_that_server_only() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let server = TestTlsServer::start("{}").await;
        let dir = tempfile::tempdir().unwrap();
        assert!(
            rustls_client_config(&server.url).is_none(),
            "no CA, no custom config"
        );
        server.register_catalog_ca(dir.path(), "hub");

        let config = rustls_client_config(&server.wss_url()).expect("config for the wss address");
        let connector = tokio_rustls::TlsConnector::from(config);
        let tcp = tokio::net::TcpStream::connect(server.addr()).await.unwrap();
        let name = rustls::pki_types::ServerName::try_from("127.0.0.1").unwrap();
        let mut tls = connector.connect(name, tcp).await.expect("the registered CA verifies");
        tls.write_all(b"GET / HTTP/1.1\r\nhost: x\r\n\r\n").await.unwrap();
        let mut answer = Vec::new();
        let _ = tls.read_to_end(&mut answer).await;
        assert!(String::from_utf8_lossy(&answer).starts_with("HTTP/1.1 200"));
    }
}
