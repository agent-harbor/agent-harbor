// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The macOS default sandbox's model egress (MACSB-AREQ2,
//! `specs/Sandboxing/Local-Sandboxing-on-macOS.md` § "MACSB-AREQ2").
//!
//! The Linux sandbox gives a network-isolated agent an uplink whose firewall
//! admits only the agent's own model endpoint hosts (EG3,
//! `specs/Sandboxing/Egress-Broker.md` § "Base allowlist"). A Seatbelt profile
//! cannot say that: its network filters accept only `localhost` or `*` as a
//! host ("host must be * or localhost in network address", measured on
//! macOS 26), so a remote host can be admitted only together with every other
//! host on the same port. This module is how the macOS sandbox admits exactly
//! the model hosts anyway:
//!
//! - [`classify_model_endpoints`] splits the launch's model endpoint URLs into
//!   loopback ports, which the profile names directly
//!   (`(allow network-outbound (remote ip "localhost:N"))`), and remote
//!   `host:port` pairs, which it cannot;
//! - [`ModelEgressRelay`] runs in the launching `ah` process, outside the
//!   profile, for the lifetime of the launch. It is an HTTP `CONNECT` proxy on
//!   a loopback port the profile admits, and it opens a tunnel only to one of
//!   the remote pairs, resolving the host on the host side for every tunnel
//!   (so it follows DNS rotation the way EG3's resolver does). Everything
//!   else it refuses with `403`. The workload reaches it through the standard
//!   proxy variables ([`ModelEgressRelay::proxy_env`]): the capture wrapper's
//!   upstream client and an uncaptured agent both honour them.
//!
//! The workload therefore needs neither DNS nor any non-loopback socket for
//! its model traffic, and the profile keeps `(deny network*)` for everything
//! else.

use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The largest `CONNECT` request head the relay reads before refusing it.
const MAX_REQUEST_HEAD: usize = 8 * 1024;

/// How long a client has to send its request head, and the relay to reach
/// the model host. A tunnel that is open has no deadline: a model response
/// may stream for as long as it takes.
const SETUP_DEADLINE: Duration = Duration::from_secs(30);

/// A remote model endpoint the relay may open a tunnel to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEndpoint {
    /// The DNS name or IP literal, lowercased, without brackets or a
    /// trailing dot.
    pub host: String,
    /// The TCP port (the scheme's default when the URL names none).
    pub port: u16,
}

/// A launch's model endpoints, as the macOS profile can and cannot name them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelEndpoints {
    /// Ports of endpoints on the loopback interface, which the profile admits
    /// by port.
    pub loopback_ports: Vec<u16>,
    /// Endpoints anywhere else, which only the relay can admit.
    pub remote: Vec<RemoteEndpoint>,
}

/// Normalise a host for comparison: lowercase, no IPv6 brackets, no
/// trailing dot.
fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// Whether `host` (already normalised) names the loopback interface: a
/// loopback IP literal or `localhost`, which is what Seatbelt's `localhost`
/// filter host matches.
fn is_loopback_host(host: &str) -> bool {
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => host == "localhost",
    }
}

/// Split `urls` (model endpoint base URLs) into loopback ports and remote
/// endpoints, each listed once. A URL that does not parse or names no host
/// or port is skipped: it is not an endpoint anything can connect to.
pub fn classify_model_endpoints<S: AsRef<str>>(urls: &[S]) -> ModelEndpoints {
    let mut endpoints = ModelEndpoints::default();
    for url in urls {
        let Ok(url) = url::Url::parse(url.as_ref().trim()) else {
            continue;
        };
        let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
            continue;
        };
        let host = normalize_host(host);
        if host.is_empty() {
            continue;
        }
        if is_loopback_host(&host) {
            if !endpoints.loopback_ports.contains(&port) {
                endpoints.loopback_ports.push(port);
            }
        } else {
            let endpoint = RemoteEndpoint { host, port };
            if !endpoints.remote.contains(&endpoint) {
                endpoints.remote.push(endpoint);
            }
        }
    }
    endpoints
}

/// The host-side `CONNECT` relay a macOS-sandboxed workload reaches its
/// remote model hosts through (see the module documentation). Dropping it
/// stops accepting; tunnels already open run to their end.
#[derive(Debug)]
pub struct ModelEgressRelay {
    address: SocketAddr,
    accept_loop: tokio::task::JoinHandle<()>,
}

impl ModelEgressRelay {
    /// Bind the relay on a loopback port and start serving tunnels to
    /// `allowed` only. Must be called inside a Tokio runtime.
    ///
    /// # Errors
    ///
    /// Returns the error of binding the loopback listener.
    pub fn start(allowed: Vec<RemoteEndpoint>) -> std::io::Result<Self> {
        Self::start_with(allowed, false)
    }

    /// [`Self::start`], also dialling addresses of this host when
    /// `dial_host_local`: only for the unit tests, whose stand-in for the
    /// model host can only be on loopback.
    fn start_with(allowed: Vec<RemoteEndpoint>, dial_host_local: bool) -> std::io::Result<Self> {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let listener = TcpListener::from_std(listener)?;
        tracing::info!(
            target: "ah::sandbox::network",
            %address,
            allowed = ?allowed_display(&allowed),
            "model egress relay started"
        );
        let allowed = std::sync::Arc::new(allowed);
        let accept_loop = tokio::spawn(async move {
            loop {
                let (client, peer) = match listener.accept().await {
                    Ok(accepted) => accepted,
                    Err(error) => {
                        tracing::warn!(%error, "model egress relay: accept failed");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let allowed = std::sync::Arc::clone(&allowed);
                tokio::spawn(async move {
                    if let Err(error) = serve_tunnel(client, &allowed, dial_host_local).await {
                        tracing::debug!(%peer, %error, "model egress relay: connection ended");
                    }
                });
            }
        });
        Ok(Self {
            address,
            accept_loop,
        })
    }

    /// The loopback port the profile has to admit.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.address.port()
    }

    /// The proxy URL the workload is given.
    #[must_use]
    pub fn proxy_url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// The environment that sends the workload's HTTPS through the relay:
    /// the proxy variables in both spellings, and a `NO_PROXY` that keeps
    /// loopback traffic (the capture wrapper's listener, a loopback model
    /// endpoint) direct, appended to `existing_no_proxy`.
    #[must_use]
    pub fn proxy_env(&self, existing_no_proxy: Option<&str>) -> Vec<(String, String)> {
        let url = self.proxy_url();
        let mut no_proxy: Vec<String> = existing_no_proxy
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_string)
            .collect();
        for loopback in ["localhost", "127.0.0.1", "::1"] {
            if !no_proxy.iter().any(|entry| entry.eq_ignore_ascii_case(loopback)) {
                no_proxy.push(loopback.to_string());
            }
        }
        let no_proxy = no_proxy.join(",");
        vec![
            ("HTTPS_PROXY".to_string(), url.clone()),
            ("https_proxy".to_string(), url.clone()),
            ("ALL_PROXY".to_string(), url.clone()),
            ("all_proxy".to_string(), url),
            ("NO_PROXY".to_string(), no_proxy.clone()),
            ("no_proxy".to_string(), no_proxy),
        ]
    }
}

impl Drop for ModelEgressRelay {
    fn drop(&mut self) {
        self.accept_loop.abort();
    }
}

fn allowed_display(allowed: &[RemoteEndpoint]) -> Vec<String> {
    allowed
        .iter()
        .map(|endpoint| format!("{}:{}", endpoint.host, endpoint.port))
        .collect()
}

/// Parse a `CONNECT` request line's authority (`host:port` or
/// `[v6]:port`).
fn parse_authority(authority: &str) -> Option<(String, u16)> {
    let (host, port) = authority.rsplit_once(':')?;
    let port = port.parse::<u16>().ok().filter(|port| *port != 0)?;
    let host = normalize_host(host);
    (!host.is_empty()).then_some((host, port))
}

/// Serve one client: read its request head, refuse anything but a `CONNECT`
/// to an allowed endpoint, and otherwise splice it to the endpoint.
async fn serve_tunnel(
    mut client: TcpStream,
    allowed: &[RemoteEndpoint],
    dial_host_local: bool,
) -> std::io::Result<()> {
    let mut head = Vec::with_capacity(1024);
    let head_end = tokio::time::timeout(SETUP_DEADLINE, async {
        let mut chunk = [0_u8; 1024];
        loop {
            if let Some(end) = head.windows(4).position(|window| window == b"\r\n\r\n") {
                return Ok::<_, std::io::Error>(Some(end + 4));
            }
            if head.len() >= MAX_REQUEST_HEAD {
                return Ok(None);
            }
            let read = client.read(&mut chunk).await?;
            if read == 0 {
                return Ok(None);
            }
            head.extend_from_slice(&chunk[..read]);
        }
    })
    .await
    .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "request head deadline"))??;
    let Some(head_end) = head_end else {
        return respond(&mut client, "400 Bad Request").await;
    };
    let request_line = String::from_utf8_lossy(&head[..head_end]);
    let mut parts = request_line.lines().next().unwrap_or_default().split_whitespace();
    let (method, authority) = (
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
    );
    if !method.eq_ignore_ascii_case("CONNECT") {
        return respond(&mut client, "405 Method Not Allowed").await;
    }
    let Some((host, port)) = parse_authority(authority) else {
        return respond(&mut client, "400 Bad Request").await;
    };
    if !allowed.iter().any(|endpoint| endpoint.host == host && endpoint.port == port) {
        tracing::warn!(
            target: "ah::sandbox::network",
            %host,
            port,
            allowed = ?allowed_display(allowed),
            "model egress relay refused a destination that is not the agent's model endpoint"
        );
        return respond(&mut client, "403 Forbidden").await;
    }
    let upstream = match tokio::time::timeout(
        SETUP_DEADLINE,
        connect_remote(host.as_str(), port, dial_host_local),
    )
    .await
    {
        Ok(Ok(upstream)) => upstream,
        Ok(Err(error)) => {
            tracing::warn!(%host, port, %error, "model egress relay could not reach the model host");
            return respond(&mut client, "502 Bad Gateway").await;
        }
        Err(_) => return respond(&mut client, "504 Gateway Timeout").await,
    };
    client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
    let mut upstream = upstream;
    // Bytes the client sent after its head (a TLS ClientHello it did not
    // wait to send) belong to the tunnel.
    if head.len() > head_end {
        upstream.write_all(&head[head_end..]).await?;
    }
    tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    Ok(())
}

/// Connect to a remote model endpoint, resolving `host` here, for this
/// tunnel. An address on this host (loopback or unspecified) is never
/// dialled: the relay runs outside the profile, so such an address would be
/// the host's own services, where on Linux the same name resolving to
/// loopback would reach only the sandbox's private interface. A loopback
/// model endpoint is admitted by its port in the profile instead
/// ([`classify_model_endpoints`]).
async fn connect_remote(
    host: &str,
    port: u16,
    dial_host_local: bool,
) -> std::io::Result<TcpStream> {
    let mut last_error = None;
    for address in tokio::net::lookup_host((host, port)).await? {
        if !dial_host_local && (address.ip().is_loopback() || address.ip().is_unspecified()) {
            last_error = Some(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "{host} resolves to {}, an address of this host",
                    address.ip()
                ),
            ));
            continue;
        }
        match TcpStream::connect(address).await {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{host} resolves to no address"),
        )
    }))
}

async fn respond(client: &mut TcpStream, status: &str) -> std::io::Result<()> {
    client
        .write_all(
            format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
    client.shutdown().await
}

#[cfg(test)]
mod tests {
    //! No mocks: a real relay on a real loopback socket, tunnelling to a real
    //! loopback listener standing in for the model host. The tunnel tests
    //! start the relay with `start_with(.., true)`, which lets it dial that
    //! loopback stand-in (the production relay refuses addresses of this
    //! host, as `a_model_host_that_resolves_to_this_host_is_not_dialled`
    //! pins); a test host has no other address the test can rely on.

    use super::*;

    #[test]
    fn endpoints_split_into_loopback_ports_and_remote_hosts() {
        let endpoints = classify_model_endpoints(&[
            "https://api.anthropic.com",
            "https://API.Anthropic.com./v1",
            "http://127.0.0.1:41733/v1",
            "http://localhost:41733",
            "http://[::1]:8080",
            "https://gateway.example:8443/llm",
            "not a url",
            "file:///tmp/x",
        ]);
        assert_eq!(endpoints.loopback_ports, vec![41733, 8080]);
        assert_eq!(
            endpoints.remote,
            vec![
                RemoteEndpoint {
                    host: "api.anthropic.com".to_string(),
                    port: 443
                },
                RemoteEndpoint {
                    host: "gateway.example".to_string(),
                    port: 8443
                },
            ]
        );
    }

    #[test]
    fn proxy_env_keeps_loopback_direct_and_the_callers_exceptions() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let relay = ModelEgressRelay::start(Vec::new()).expect("start");
            let env: std::collections::HashMap<_, _> =
                relay.proxy_env(Some("corp.internal, localhost")).into_iter().collect();
            assert_eq!(env["HTTPS_PROXY"], relay.proxy_url());
            assert_eq!(env["https_proxy"], relay.proxy_url());
            assert_eq!(env["NO_PROXY"], "corp.internal,localhost,127.0.0.1,::1");
            assert_eq!(env["no_proxy"], env["NO_PROXY"]);
        });
    }

    async fn connect_through(relay: &ModelEgressRelay, authority: &str) -> (String, TcpStream) {
        let mut stream = TcpStream::connect(("127.0.0.1", relay.port())).await.expect("connect");
        stream
            .write_all(
                format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes(),
            )
            .await
            .expect("send");
        let mut status = Vec::new();
        let mut byte = [0_u8; 1];
        while !status.ends_with(b"\r\n\r\n") {
            if stream.read(&mut byte).await.expect("read") == 0 {
                break;
            }
            status.push(byte[0]);
        }
        (String::from_utf8_lossy(&status).into_owned(), stream)
    }

    /// MACSB-AREQ2: the relay tunnels to the model endpoint and to nothing
    /// else, which it would reach just as well.
    #[test]
    fn the_relay_tunnels_to_the_model_endpoint_and_refuses_every_other_destination() {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let model = TcpListener::bind("127.0.0.1:0").await.expect("bind model");
            let other = TcpListener::bind("127.0.0.1:0").await.expect("bind other");
            let model_port = model.local_addr().unwrap().port();
            let other_port = other.local_addr().unwrap().port();
            tokio::spawn(async move {
                let (mut stream, _) = model.accept().await.expect("accept");
                let mut buffer = [0_u8; 4];
                stream.read_exact(&mut buffer).await.expect("read");
                assert_eq!(&buffer, b"ping");
                stream.write_all(b"pong").await.expect("write");
            });
            let relay = ModelEgressRelay::start_with(
                vec![RemoteEndpoint {
                    host: "localhost".to_string(),
                    port: model_port,
                }],
                true,
            )
            .expect("start");

            let (status, mut tunnel) =
                connect_through(&relay, &format!("LocalHost.:{model_port}")).await;
            assert!(status.starts_with("HTTP/1.1 200"), "{status}");
            tunnel.write_all(b"ping").await.expect("tunnel write");
            let mut answer = [0_u8; 4];
            tunnel.read_exact(&mut answer).await.expect("tunnel read");
            assert_eq!(&answer, b"pong");

            let (status, _) = connect_through(&relay, &format!("localhost:{other_port}")).await;
            assert!(status.starts_with("HTTP/1.1 403"), "{status}");
            let (status, _) = connect_through(&relay, &format!("127.0.0.1:{model_port}")).await;
            assert!(
                status.starts_with("HTTP/1.1 403"),
                "the allowlist names hosts, not what they resolve to: {status}"
            );

            let mut plain = TcpStream::connect(("127.0.0.1", relay.port())).await.unwrap();
            plain
                .write_all(
                    format!("GET http://localhost:{model_port}/ HTTP/1.1\r\n\r\n").as_bytes(),
                )
                .await
                .unwrap();
            let mut response = String::new();
            plain.read_to_string(&mut response).await.unwrap();
            assert!(response.starts_with("HTTP/1.1 405"), "{response}");
        });
    }

    /// The production relay never dials an address of this host: a model
    /// host name that resolves to loopback is refused, not tunnelled to a
    /// host service on that port.
    #[test]
    fn a_model_host_that_resolves_to_this_host_is_not_dialled() {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let host_service = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let port = host_service.local_addr().unwrap().port();
            let relay = ModelEgressRelay::start(vec![RemoteEndpoint {
                host: "localhost".to_string(),
                port,
            }])
            .expect("start");
            let (status, _) = connect_through(&relay, &format!("localhost:{port}")).await;
            assert!(status.starts_with("HTTP/1.1 502"), "{status}");
            let accepted =
                tokio::time::timeout(Duration::from_millis(200), host_service.accept()).await;
            assert!(accepted.is_err(), "the host service was never connected to");
        });
    }
}
