// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server healthcheck` (hidden): the probe of the hub's container image.
//!
//! The image has no shell and no `curl`, so Docker's `HEALTHCHECK` runs this
//! command. It sends `GET /api/v1/healthz` to the local listener and succeeds
//! only on `200` with `{"status":"ok", ...}`; every other outcome is an error
//! that names its reason on one line and carries no token, key or body.
//!
//! The specification is `specs/CLI/server.md` § `ah server healthcheck`
//! (M7 of `milestones/2026-10-22-One-Click-Cloud-Launchers.milestones.org`).
//! Verification is never skipped: with a TLS directory the internal root
//! (`root-ca.crt`) is the only trust anchor, and the certificate must cover the
//! name the probe connects to (`127.0.0.1` and `localhost` for the certificates
//! the hub creates itself, or `--server-name` for a mounted one).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Result, anyhow};
use clap::Args;

/// The probe's REST path.
const HEALTHZ_PATH: &str = "/api/v1/healthz";
/// The environment variables that name the hub's own listener and TLS files.
const REST_HOST_ENV: &str = "AH_REST_HOST";
const REST_PORT_ENV: &str = "AH_REST_PORT";
const TLS_DIR_ENV: &str = "AH_REST_TLS_DIR";

/// Arguments of `ah server healthcheck`.
#[derive(Args, Debug, Clone)]
pub struct HealthcheckArgs {
    /// The listener to probe. Default: `AH_REST_HOST` (an unspecified address
    /// is probed on loopback) and `AH_REST_PORT`, with the scheme `https` when
    /// a TLS directory is set.
    #[arg(long, value_name = "URL")]
    pub url: Option<String>,

    /// The hub's TLS directory: `<DIR>/root-ca.crt` is the only trust anchor.
    /// Without that file the system's roots are used.
    #[arg(long, value_name = "DIR", env = TLS_DIR_ENV)]
    pub tls_dir: Option<PathBuf>,

    /// Verify the certificate for this name, connecting to the listener's own
    /// address (a mounted certificate that does not cover the address).
    #[arg(long, value_name = "NAME")]
    pub server_name: Option<String>,

    /// Seconds to wait for the answer.
    #[arg(long, value_name = "SECONDS", default_value_t = 5)]
    pub timeout: u64,
}

impl HealthcheckArgs {
    /// Probe once. `Ok` is healthy; the error is the one-line reason.
    pub async fn run(self) -> Result<()> {
        // An empty `AH_REST_TLS_DIR` is "not set", not the current directory.
        let tls_dir = self.tls_dir.clone().filter(|dir| !dir.as_os_str().is_empty());
        let url = match &self.url {
            Some(url) => url.clone(),
            None => default_url(
                std::env::var(REST_HOST_ENV).ok().as_deref(),
                std::env::var(REST_PORT_ENV).ok().as_deref(),
                tls_dir.is_some(),
            )?,
        };
        probe(
            &url,
            tls_dir.as_deref(),
            self.server_name.as_deref(),
            Duration::from_secs(self.timeout.max(1)),
        )
        .await
        .map_err(|reason| anyhow!("unhealthy: {reason}"))
    }
}

/// The listener's own URL from its environment.
fn default_url(host: Option<&str>, port: Option<&str>, tls: bool) -> Result<String> {
    let port = port
        .map(str::trim)
        .filter(|port| !port.is_empty())
        .ok_or_else(|| anyhow!("no listener to probe: pass --url or set {REST_PORT_ENV}"))?;
    let port: u16 = port.parse().map_err(|_| anyhow!("{REST_PORT_ENV} is not a port number"))?;
    // An unspecified address is probed on loopback. The IPv6 one by the name
    // `localhost`, which the certificates the hub creates cover and which
    // reaches a dual-stack listener over either family.
    let host = match host.map(str::trim).filter(|host| !host.is_empty()) {
        None => "127.0.0.1".to_string(),
        Some(host) => match host.trim_matches(|c| c == '[' || c == ']').parse::<std::net::IpAddr>()
        {
            Ok(ip) if ip.is_unspecified() && ip.is_ipv4() => "127.0.0.1".to_string(),
            Ok(ip) if ip.is_unspecified() => "localhost".to_string(),
            Ok(ip) if ip.is_ipv6() => format!("[{ip}]"),
            _ => host.to_string(),
        },
    };
    let scheme = if tls { "https" } else { "http" };
    Ok(format!("{scheme}://{host}:{port}"))
}

/// One `GET /api/v1/healthz`. `Err` is the reason on one line.
pub async fn probe(
    url: &str,
    tls_dir: Option<&Path>,
    server_name: Option<&str>,
    timeout: Duration,
) -> std::result::Result<(), String> {
    let mut target = reqwest::Url::parse(url).map_err(|_| "the URL is not valid".to_string())?;
    // The probe talks to the local listener: never through a proxy named in
    // the environment, which would answer for the hub.
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none());
    let hub_root = match tls_dir {
        Some(dir) => {
            let root = dir.join("root-ca.crt");
            match std::fs::read(&root) {
                Ok(pem) => Some((root, pem)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(format!("cannot read {}: {}", root.display(), error.kind()));
                }
            }
        }
        None => None,
    };
    match hub_root {
        // The hub's internal root is the only trust anchor.
        Some((root, pem)) => {
            let certificate = reqwest::Certificate::from_pem(&pem)
                .map_err(|_| format!("{} holds no certificate", root.display()))?;
            builder = builder.tls_built_in_root_certs(false).add_root_certificate(certificate);
        }
        // A mounted certificate: the host's trust store, which an operator's
        // own CA reaches through the image's certificate directory.
        None => {
            builder = builder.tls_built_in_root_certs(false);
            for der in rustls_native_certs::load_native_certs().certs {
                if let Ok(certificate) = reqwest::Certificate::from_der(der.as_ref()) {
                    builder = builder.add_root_certificate(certificate);
                }
            }
        }
    }
    if let Some(name) = server_name {
        let host = target
            .host_str()
            .ok_or_else(|| "the URL has no host".to_string())?
            .trim_matches(|c| c == '[' || c == ']')
            .to_string();
        let port = target
            .port_or_known_default()
            .ok_or_else(|| "the URL has no port".to_string())?;
        let address: SocketAddr = format!(
            "{}:{port}",
            if host.contains(':') {
                format!("[{host}]")
            } else {
                host
            }
        )
        .parse()
        .map_err(|_| "--server-name needs an address in the URL, not a name".to_string())?;
        builder = builder.resolve(name, address);
        target
            .set_host(Some(name))
            .map_err(|_| "--server-name is not a valid host name".to_string())?;
    }
    target.set_path(HEALTHZ_PATH);
    let client = builder.build().map_err(|_| "cannot build the HTTP client".to_string())?;
    let response = client.get(target).send().await.map_err(describe)?;
    let status = response.status();
    if status != reqwest::StatusCode::OK {
        return Err(format!("{HEALTHZ_PATH} answered {}", status.as_u16()));
    }
    let body: serde_json::Value = response
        .json()
        .await
        .map_err(|_| format!("{HEALTHZ_PATH} did not answer JSON"))?;
    if body.get("status").and_then(|status| status.as_str()) == Some("ok") {
        Ok(())
    } else {
        Err(format!("{HEALTHZ_PATH} did not report status ok"))
    }
}

/// A transport error as one line, without the URL (it may carry a token in
/// other uses) and without the body.
fn describe(error: reqwest::Error) -> String {
    if error.is_timeout() {
        return "timed out waiting for the listener".to_string();
    }
    let mut chain = vec![];
    let mut source: Option<&dyn std::error::Error> = std::error::Error::source(&error);
    while let Some(next) = source {
        chain.push(next.to_string());
        source = next.source();
    }
    let detail = chain.join(": ");
    if detail.to_ascii_lowercase().contains("certificate") {
        format!("the certificate is not accepted ({detail})")
    } else if error.is_connect() {
        format!("cannot connect ({detail})")
    } else {
        format!("the request failed ({detail})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn the_default_url_is_the_listeners_own_on_loopback() {
        assert_eq!(
            default_url(None, Some("3001"), false).unwrap(),
            "http://127.0.0.1:3001"
        );
        assert_eq!(
            default_url(Some("0.0.0.0"), Some("8443"), true).unwrap(),
            "https://127.0.0.1:8443"
        );
        assert_eq!(
            default_url(Some("::"), Some("1"), true).unwrap(),
            "https://localhost:1"
        );
        assert_eq!(
            default_url(Some("[::]"), Some("1"), false).unwrap(),
            "http://localhost:1"
        );
        assert_eq!(
            default_url(Some("0"), Some("1"), false).unwrap(),
            "http://0:1"
        );
        assert_eq!(
            default_url(Some("0:0:0:0:0:0:0:0"), Some("1"), false).unwrap(),
            "http://localhost:1"
        );
        assert_eq!(
            default_url(Some("fd00::5"), Some("1"), false).unwrap(),
            "http://[fd00::5]:1"
        );
        assert_eq!(
            default_url(Some("10.1.2.3"), Some("80"), false).unwrap(),
            "http://10.1.2.3:80"
        );
        assert!(default_url(None, None, false).unwrap_err().to_string().contains("--url"));
        assert!(default_url(None, Some("nope"), false).is_err());
    }

    /// A TLS server on a loopback port answering every request `status`/`body`.
    /// A real TLS handshake with the real client: what is checked is how the
    /// probe treats the chain and the answer, not a stub of either.
    async fn serve(dir: &Path, status: &'static str, body: &'static str) -> u16 {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let chain = rustls_pemfile::certs(
            &mut std::fs::read(dir.join("server-chain.crt")).unwrap().as_slice(),
        )
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
        let key = rustls_pemfile::private_key(
            &mut std::fs::read(dir.join("server.key")).unwrap().as_slice(),
        )
        .unwrap()
        .unwrap();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    let mut buffer = [0u8; 2048];
                    let _ = tls.read(&mut buffer).await;
                    let response = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = tls.write_all(response.as_bytes()).await;
                    let _ = tls.shutdown().await;
                });
            }
        });
        port
    }

    fn internal_ca(dir: &Path, sans: &[&str]) {
        let sans: Vec<String> = sans.iter().map(|san| san.to_string()).collect();
        ah_rest_server::tls_internal::ensure_internal_tls(dir, &sans).unwrap();
    }

    const OK: &str = r#"{"status":"ok","timestamp":"2026-11-29T00:00:00Z"}"#;
    const SHORT: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn a_healthy_hub_with_the_internal_root_passes() {
        let tmp = tempfile::tempdir().unwrap();
        internal_ca(tmp.path(), &["127.0.0.1", "localhost"]);
        let port = serve(tmp.path(), "200 OK", OK).await;
        probe(
            &format!("https://127.0.0.1:{port}"),
            Some(tmp.path()),
            None,
            SHORT,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn another_roots_certificate_is_refused_not_skipped() {
        let hub = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        internal_ca(hub.path(), &["127.0.0.1"]);
        internal_ca(other.path(), &["127.0.0.1"]);
        let port = serve(hub.path(), "200 OK", OK).await;
        let reason = probe(
            &format!("https://127.0.0.1:{port}"),
            Some(other.path()),
            None,
            SHORT,
        )
        .await
        .unwrap_err();
        assert!(reason.contains("certificate"), "{reason}");
    }

    #[tokio::test]
    async fn a_certificate_that_does_not_cover_the_address_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        internal_ca(tmp.path(), &["hub.test"]);
        let port = serve(tmp.path(), "200 OK", OK).await;
        let reason = probe(
            &format!("https://127.0.0.1:{port}"),
            Some(tmp.path()),
            None,
            SHORT,
        )
        .await
        .unwrap_err();
        assert!(reason.contains("certificate"), "{reason}");
        // The mounted-certificate form: verify for the name it does cover.
        probe(
            &format!("https://127.0.0.1:{port}"),
            Some(tmp.path()),
            Some("hub.test"),
            SHORT,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_wrong_server_name_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        internal_ca(tmp.path(), &["hub.test"]);
        let port = serve(tmp.path(), "200 OK", OK).await;
        let reason = probe(
            &format!("https://127.0.0.1:{port}"),
            Some(tmp.path()),
            Some("other.test"),
            SHORT,
        )
        .await
        .unwrap_err();
        assert!(reason.contains("certificate"), "{reason}");
    }

    #[tokio::test]
    async fn a_directory_without_a_root_falls_back_to_the_hosts_trust_store() {
        // No root-ca.crt: a certificate of the hub's own CA is not in the
        // host's store, so the probe refuses it rather than trusting it.
        let tmp = tempfile::tempdir().unwrap();
        internal_ca(tmp.path(), &["127.0.0.1"]);
        let port = serve(tmp.path(), "200 OK", OK).await;
        let empty = tempfile::tempdir().unwrap();
        let reason = probe(
            &format!("https://127.0.0.1:{port}"),
            Some(empty.path()),
            None,
            SHORT,
        )
        .await
        .unwrap_err();
        assert!(reason.contains("certificate"), "{reason}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_unreadable_root_is_reported_not_replaced_by_other_roots() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        internal_ca(tmp.path(), &["127.0.0.1"]);
        let root = tmp.path().join("root-ca.crt");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&root).is_ok() {
            return; // running as root: the mode does not bind
        }
        let reason = probe("https://127.0.0.1:1", Some(tmp.path()), None, SHORT).await.unwrap_err();
        assert!(reason.contains("cannot read"), "{reason}");
    }

    #[tokio::test]
    async fn an_unhealthy_answer_names_its_status_and_leaks_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        internal_ca(tmp.path(), &["127.0.0.1"]);
        let port = serve(
            tmp.path(),
            "500 Internal Server Error",
            r#"{"secret":"hunter2"}"#,
        )
        .await;
        let reason = probe(
            &format!("https://127.0.0.1:{port}"),
            Some(tmp.path()),
            None,
            SHORT,
        )
        .await
        .unwrap_err();
        assert!(reason.contains("500"), "{reason}");
        assert!(!reason.contains("hunter2"), "{reason}");
        let port = serve(tmp.path(), "200 OK", r#"{"status":"starting"}"#).await;
        let reason = probe(
            &format!("https://127.0.0.1:{port}"),
            Some(tmp.path()),
            None,
            SHORT,
        )
        .await
        .unwrap_err();
        assert!(reason.contains("status ok"), "{reason}");
        let port = serve(tmp.path(), "200 OK", "not json").await;
        assert!(
            probe(
                &format!("https://127.0.0.1:{port}"),
                Some(tmp.path()),
                None,
                SHORT
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn a_stopped_hub_and_a_silent_one_fail_with_a_reason() {
        // Nothing listens on this port.
        let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = unused.local_addr().unwrap().port();
        drop(unused);
        let reason =
            probe(&format!("http://127.0.0.1:{port}"), None, None, SHORT).await.unwrap_err();
        assert!(reason.contains("cannot connect"), "{reason}");
        // A listener that accepts and never answers.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = silent.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut held = vec![];
            while let Ok((tcp, _)) = silent.accept().await {
                held.push(tcp);
            }
        });
        let reason = probe(
            &format!("http://127.0.0.1:{port}"),
            None,
            None,
            Duration::from_millis(500),
        )
        .await
        .unwrap_err();
        assert!(reason.contains("timed out"), "{reason}");
    }

    #[tokio::test]
    async fn an_unreadable_root_is_a_reason_not_a_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("root-ca.crt"), "not a certificate").unwrap();
        let reason = probe("https://127.0.0.1:1", Some(tmp.path()), None, SHORT).await.unwrap_err();
        assert!(reason.contains("root-ca.crt"), "{reason}");
    }
}
