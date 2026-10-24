// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Collection mode of the raw TLS MITM (`specs/Account-Limits-Dashboard.md`
//! § Collectors, "Rank 3, active: the agents' own usage screens", "No model
//! quota"; AL-AREQ11; milestone AL19).
//!
//! The real `TlsMitmProxy` listener (the `raw-tls-mitm-launch` listener) runs
//! in process over real TLS with a collection guard, in front of
//! `ah-cred-test-server`, which counts every call per endpoint. A client that
//! trusts only the MITM's CA plays the agent.
//!
//! # Why a fixture provider
//!
//! Tests must not call real providers: real accounts are forbidden in CI and
//! the point here is to count calls that must never happen. The fixture
//! serves the usage, inference and token endpoints of the real request
//! shapes over loopback HTTP; everything else is real. All credentials are
//! invented.
//!
//! @spec specs/Account-Limits-Dashboard.md

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;

use ah_account_limits::RefusedRequest;
use ah_cred_test_server::usage::ANTHROPIC_OAUTH_TOKEN_CALLS;
use ah_cred_test_server::{AppState, ServerConfig};
use llm_api_proxy::collection_mode::{COLLECTION_REFUSED_FILE, CollectionGuard, read_report};
use llm_api_proxy::mitm::{MitmRoute, TlsMitmConfig, TlsMitmProxy, generate_ca, write_ca_to_dir};
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

/// The invented access token the "agent" presents.
const ACCESS_TOKEN: &str = "invented-oauth-access-al19-0001";

struct Provider {
    url: String,
    state: AppState,
    task: tokio::task::JoinHandle<()>,
}

impl Provider {
    async fn start() -> Self {
        let state = AppState::new(ServerConfig::default());
        let (addr, task) = ah_cred_test_server::serve(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            state.clone(),
        )
        .await
        .expect("serve the fixture provider");
        Self {
            url: format!("http://{addr}"),
            state,
            task,
        }
    }

    fn inference_calls(&self) -> u64 {
        self.state.inference_calls().values().sum()
    }

    fn usage_calls(&self, key: &str) -> u64 {
        self.state.usage_calls().get(key).copied().unwrap_or(0)
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Mitm {
    addr: SocketAddr,
    ca_pem: String,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl Mitm {
    async fn start(
        dir: &Path,
        provider_url: &str,
        hosts: &[&str],
        guard: Option<Arc<CollectionGuard>>,
    ) -> Self {
        let ca = generate_ca("al19-collection-mode-ca").expect("generate the MITM CA");
        let (ca_cert_path, ca_key_path) = write_ca_to_dir(&ca, dir).expect("write the CA");
        let routes = hosts
            .iter()
            .map(|host| {
                (
                    host.to_string(),
                    MitmRoute {
                        upstream_base_url: provider_url.to_string(),
                        custom_backend_base_url: None,
                    },
                )
            })
            .collect();
        let mitm = TlsMitmProxy::bind(TlsMitmConfig {
            listen_addr: "127.0.0.1:0".parse().expect("listen address"),
            ca_cert_path,
            ca_key_path,
            routes,
            upstream_ca_cert_path: None,
            enable_http2: true,
            capture_tx: None,
            event_tx: None,
            request_shield_runtime: None,
            response_rehydrator: None,
            shield_event_tx: None,
            pattern_event_tx: None,
            allowlist: None,
            plaintext_artifacts: None,
            credential_broker: None,
            request_record_tee: None,
            capture_attribution: Default::default(),
            account_cache: Default::default(),
            monitor_bootstrap: None,
            notification_injector: None,
            task_tracker: None,
            collection_mode: guard,
        })
        .await
        .expect("bind the MITM");
        let addr = mitm.local_addr().expect("MITM address");
        Self {
            addr,
            ca_pem: ca.cert_pem.clone(),
            task: tokio::spawn(mitm.run()),
        }
    }

    fn client(&self, hosts: &[&str], http1_only: bool) -> reqwest::Client {
        let mut builder = reqwest::Client::builder()
            .use_rustls_tls()
            .tls_built_in_root_certs(false)
            .add_root_certificate(
                reqwest::Certificate::from_pem(self.ca_pem.as_bytes()).expect("MITM root"),
            );
        for host in hosts {
            builder = builder.resolve(host, self.addr);
        }
        if http1_only {
            builder = builder.http1_only();
        }
        builder.build().expect("client")
    }

    /// Send a raw `CONNECT` for `target` and return the status line.
    async fn connect(&self, target: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(self.addr).await.expect("connect");
        stream
            .write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
            .await
            .expect("write CONNECT");
        let mut buffer = vec![0u8; 256];
        let read = stream.read(&mut buffer).await.expect("read CONNECT answer");
        String::from_utf8_lossy(&buffer[..read])
            .lines()
            .next()
            .unwrap_or("")
            .to_string()
    }
}

impl Drop for Mitm {
    fn drop(&mut self) {
        self.task.abort();
    }
}

const HOSTS: &[&str] = &["api.anthropic.com", "console.anthropic.com", "chatgpt.com"];

/// What the "agent" does: one usage call, one inference request over each
/// HTTP version, one token refresh, one WebSocket upgrade to the Codex
/// Responses route and one `CONNECT` to a host nothing intercepts. Returns
/// the statuses.
async fn agent_session(mitm: &Mitm) -> Vec<(String, u16)> {
    let mut statuses = Vec::new();
    for http1_only in [false, true] {
        let client = mitm.client(HOSTS, http1_only);
        let usage = client
            .get("https://api.anthropic.com/api/oauth/usage?at_wall=1")
            .bearer_auth(ACCESS_TOKEN)
            .send()
            .await
            .expect("usage call");
        statuses.push((format!("usage http1={http1_only}"), usage.status().as_u16()));
        let inference = client
            .post("https://api.anthropic.com/v1/messages?beta=true")
            .bearer_auth(ACCESS_TOKEN)
            .json(&json!({"model": "fixture", "max_tokens": 1,
                "messages": [{"role": "user", "content": "hello"}]}))
            .send()
            .await
            .expect("inference request");
        statuses.push((
            format!("inference http1={http1_only}"),
            inference.status().as_u16(),
        ));
    }
    let client = mitm.client(HOSTS, true);
    let refresh = client
        .post("https://console.anthropic.com/v1/oauth/token")
        .json(&json!({"grant_type": "refresh_token", "refresh_token": "invented-refresh-al19"}))
        .send()
        .await
        .expect("token refresh");
    statuses.push(("refresh".into(), refresh.status().as_u16()));
    let upgrade = client
        .get("https://chatgpt.com/backend-api/codex/responses")
        .bearer_auth(ACCESS_TOKEN)
        .header("connection", "Upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "Zml4dHVyZS1rZXktYWwxOQ==")
        .send()
        .await
        .expect("websocket upgrade");
    statuses.push(("websocket".into(), upgrade.status().as_u16()));
    statuses
}

/// The guard forwards the usage call and refuses the rest locally: the
/// provider's inference and token endpoints count zero calls, and the
/// refusals are reported by host and path template, never with a query.
#[tokio::test]
async fn collection_mode_forwards_only_the_allow_list() {
    let dir = tempfile::tempdir().expect("tempdir");
    let report = dir.path().join(COLLECTION_REFUSED_FILE);
    let provider = Provider::start().await;
    let guard = Arc::new(CollectionGuard::new("claude", Some(report.clone())).expect("guard"));
    let mitm = Mitm::start(dir.path(), &provider.url, HOSTS, Some(guard.clone())).await;

    let statuses = agent_session(&mitm).await;
    let connect = mitm.connect("statsig.anthropic.example:443").await;

    let status = |name: &str| statuses.iter().find(|(n, _)| n == name).map(|(_, s)| *s);
    assert_eq!(status("usage http1=false"), Some(200));
    assert_eq!(status("usage http1=true"), Some(200));
    assert_eq!(status("inference http1=false"), Some(403));
    assert_eq!(status("inference http1=true"), Some(403));
    assert_eq!(status("refresh"), Some(403));
    assert_eq!(status("websocket"), Some(403));
    assert!(connect.contains("403"), "{connect}");

    assert_eq!(
        provider.usage_calls("anthropic"),
        2,
        "the usage call is forwarded"
    );
    assert_eq!(
        provider.inference_calls(),
        0,
        "no inference request reached the provider"
    );
    assert_eq!(
        provider.usage_calls(ANTHROPIC_OAUTH_TOKEN_CALLS),
        0,
        "no token refresh"
    );

    let expected = vec![
        RefusedRequest {
            host: "api.anthropic.com".into(),
            path: "/v1/messages".into(),
            count: 2,
        },
        RefusedRequest {
            host: "chatgpt.com".into(),
            path: "/backend-api/codex/responses".into(),
            count: 1,
        },
        RefusedRequest {
            host: "console.anthropic.com".into(),
            path: "/v1/oauth/token".into(),
            count: 1,
        },
        RefusedRequest {
            host: "statsig.anthropic.example".into(),
            path: "CONNECT".into(),
            count: 1,
        },
    ];
    assert_eq!(guard.refused(), expected);
    assert_eq!(read_report(&report).expect("report"), expected);
    let text = std::fs::read_to_string(&report).expect("report text");
    assert!(!text.contains("beta=true") && !text.contains(ACCESS_TOKEN));
}

/// The falsifying control: the same session without collection mode reaches
/// the inference and token endpoints. It shows that the guard, not the
/// client, holds the counts above at zero.
#[tokio::test]
async fn without_collection_mode_the_same_session_reaches_inference() {
    let dir = tempfile::tempdir().expect("tempdir");
    let provider = Provider::start().await;
    let mitm = Mitm::start(dir.path(), &provider.url, HOSTS, None).await;

    let statuses = agent_session(&mitm).await;
    let status = |name: &str| statuses.iter().find(|(n, _)| n == name).map(|(_, s)| *s);
    assert_eq!(status("inference http1=true"), Some(200));
    assert_eq!(
        provider.inference_calls(),
        2,
        "both inference requests went upstream"
    );
    assert_eq!(
        provider.usage_calls(ANTHROPIC_OAUTH_TOKEN_CALLS),
        1,
        "the refresh went upstream"
    );
    assert!(!dir.path().join(COLLECTION_REFUSED_FILE).exists());
}
