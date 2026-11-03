// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The test guard on the remote LLM proxy's own outbound calls.
//!
//! `llm-api-proxy serve-remote` calls providers itself, not only on a
//! device's behalf: it refreshes held logins and agy's Google logins
//! ([`crate::held::RefreshEndpoints`]), exchanges Cursor API keys
//! ([`crate::cursor_login`]), fetches issuers' discovery documents, and
//! forwards devices' requests. A test points each of those hosts at a
//! simulated provider with `--route HOST=URL`; a host the test forgot to
//! route (or a route the proxy failed to apply to one of its clients) would
//! present a fake test credential to the real provider.
//!
//! With [`LOOPBACK_ONLY_ENV`] set to `1`, every client built through
//! [`guard`] resolves only `localhost` (and `*.localhost`, RFC 6761 § 6.3)
//! and refuses every other name before any packet is sent. URLs naming an
//! IP address are not resolved at all (hyper connects to them directly),
//! so a `--route` to `https://127.0.0.1:PORT` keeps working while
//! `https://api2.cursor.sh` fails closed with an error naming the host and
//! this guard. Real providers are only ever reached by name, so the guard
//! holds for every proxy-side call without listing the hosts.
//!
//! The switch only ever refuses, so it is honoured in every build; the test
//! harnesses that start `serve-remote` always set it.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

/// Set to `1` to make the proxy's outbound clients refuse every host name
/// but `localhost` (tests).
pub const LOOPBACK_ONLY_ENV: &str = "AH_TEST_PROXY_OUTBOUND_LOOPBACK_ONLY";

/// Whether [`LOOPBACK_ONLY_ENV`] is set to `1` in this process.
pub fn loopback_only() -> bool {
    std::env::var(LOOPBACK_ONLY_ENV).is_ok_and(|value| value.trim() == "1")
}

/// Whether `name` is a loopback name the guard resolves.
fn is_loopback_name(name: &str) -> bool {
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    name == "localhost" || name.ends_with(".localhost")
}

/// The resolver of a guarded client: loopback names only.
#[derive(Debug, Clone, Copy, Default)]
struct LoopbackOnlyResolver;

impl reqwest::dns::Resolve for LoopbackOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            if is_loopback_name(&host) {
                let addrs: reqwest::dns::Addrs = Box::new(
                    [
                        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                        SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
                    ]
                    .into_iter(),
                );
                return Ok(addrs);
            }
            tracing::error!(
                host = %host,
                guard = LOOPBACK_ONLY_ENV,
                "refused an outbound call to a host that is not routed to a local simulator"
            );
            Err(format!(
                "{LOOPBACK_ONLY_ENV}: refused to resolve {host}; route it to a local simulator \
                 with --route {host}=URL"
            )
            .into())
        })
    }
}

/// `builder` with the loopback-only resolver when [`loopback_only`] holds,
/// else unchanged.
pub fn guard(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    guard_if(builder, loopback_only())
}

/// `builder` with the loopback-only resolver when `enabled`.
pub fn guard_if(builder: reqwest::ClientBuilder, enabled: bool) -> reqwest::ClientBuilder {
    if enabled {
        builder.dns_resolver(Arc::new(LoopbackOnlyResolver))
    } else {
        builder
    }
}

#[cfg(test)]
mod tests {
    //! No mocks: a real client against a real loopback listener.

    use super::*;

    #[test]
    fn loopback_names_are_recognised() {
        for name in ["localhost", "LOCALHOST.", "sim.localhost"] {
            assert!(is_loopback_name(name), "{name}");
        }
        for name in ["api2.cursor.sh", "localhost.example.com", "notlocalhost"] {
            assert!(!is_loopback_name(name), "{name}");
        }
    }

    /// A guarded client reaches an IP-literal and a `localhost` URL, and
    /// refuses a provider's name without connecting anywhere.
    #[tokio::test]
    async fn a_guarded_client_reaches_only_loopback() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buffer = [0_u8; 1024];
                let _ = stream.read(&mut buffer).await;
                let _ =
                    stream.write_all(b"HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n").await;
            }
        });
        let client = guard_if(reqwest::Client::builder().no_proxy(), true).build().expect("client");
        for url in [
            format!("http://127.0.0.1:{port}/"),
            format!("http://localhost:{port}/"),
        ] {
            let status = client.get(&url).send().await.expect(&url).status();
            assert_eq!(status.as_u16(), 204, "{url}");
        }
        let error = client
            .get("https://api2.cursor.sh/auth/exchange_user_api_key")
            .send()
            .await
            .expect_err("a provider name is refused");
        let chain = {
            let mut text = error.to_string();
            let mut source = std::error::Error::source(&error);
            while let Some(cause) = source {
                text.push_str(&format!(": {cause}"));
                source = cause.source();
            }
            text
        };
        assert!(
            chain.contains(LOOPBACK_ONLY_ENV) && chain.contains("api2.cursor.sh"),
            "{chain}"
        );
    }
}
