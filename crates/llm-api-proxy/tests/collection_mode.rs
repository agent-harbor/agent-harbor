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

/// Send Codex's usage GET with its Luna Reserve opt-in, over HTTP/2 and
/// HTTP/1.1, as the Codex TUI's `/status` does (it sets
/// `supports_luna_reserve`), and return whether the fixture provider received
/// the opt-in on each request (`None` when the request did not reach it).
async fn codex_usage_with_the_opt_in(mitm: &Mitm, provider: &Provider) -> Vec<Option<bool>> {
    use ah_account_limits::screens::CODEX_LUNA_RESERVE_HEADER;
    use ah_cred_test_server::usage::UsageFixture;

    let mut received = Vec::new();
    for http1_only in [false, true] {
        let before = provider.usage_calls("chatgpt");
        let response = mitm
            .client(HOSTS, http1_only)
            .get("https://chatgpt.com/backend-api/wham/usage")
            .bearer_auth(ACCESS_TOKEN)
            .header("chatgpt-account-id", "account-fixture-al27-0002")
            .header("X-OpenAI-Codex-Luna-Reserve", "1")
            .send()
            .await
            .expect("usage call");
        assert_eq!(response.status(), 200, "http1={http1_only}");
        received.push((provider.usage_calls("chatgpt") > before).then(|| {
            let headers = provider
                .state
                .usage_request_headers(UsageFixture::Chatgpt)
                .expect("the fixture recorded the call");
            // The other account-bound header still goes out unchanged.
            assert!(
                headers.iter().any(|header| header.name == "chatgpt-account-id"
                    && header.value.as_deref() == Some("account-fixture-al27-0002")),
                "{headers:?}"
            );
            headers.iter().any(|header| header.name == CODEX_LUNA_RESERVE_HEADER)
        }));
    }
    received
}

/// AL27 (issue 2026-10-26, the Codex `/status` route): collection mode strips
/// Codex's Luna Reserve opt-in from the usage GET the driven agent sends, on
/// both HTTP versions, so a passive collection never opts the account in
/// (`MAS-INV22`). The falsifying control: the same requests through the same
/// MITM setup without collection mode, an agent's ordinary session, reach
/// the provider with the agent's own header unchanged.
#[tokio::test]
async fn collection_mode_strips_the_reserve_opt_in_and_an_ordinary_session_keeps_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let provider = Provider::start().await;
    let guard = Arc::new(CollectionGuard::new("codex", None).expect("guard"));
    let collection = Mitm::start(dir.path(), &provider.url, HOSTS, Some(guard.clone())).await;
    assert_eq!(
        codex_usage_with_the_opt_in(&collection, &provider).await,
        vec![Some(false), Some(false)],
        "the usage GET is forwarded without the opt-in"
    );
    assert!(guard.refused().is_empty(), "the GET itself is allowed");
    drop(collection);

    let ordinary_dir = tempfile::tempdir().expect("tempdir");
    let ordinary = Mitm::start(ordinary_dir.path(), &provider.url, HOSTS, None).await;
    assert_eq!(
        codex_usage_with_the_opt_in(&ordinary, &provider).await,
        vec![Some(true), Some(true)],
        "outside collection mode the agent's own header passes"
    );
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

/// The stand-in agent of the egress test: it ignores the proxy variables and
/// dials `direct` itself, as a client library that does not honour
/// `HTTPS_PROXY` (or a provider address the redirector does not know) would,
/// then a non-loopback address (`far`), then the collection listener named
/// in `HTTPS_PROXY`, and writes what each dial did.
///
/// Linux and macOS only, as the egress test that runs it is.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const DIRECT_DIAL_AGENT_PY: &str = r#"
import os, socket, sys
direct_host, direct_port = sys.argv[2].rsplit(":", 1)
far_host, far_port = sys.argv[3].rsplit(":", 1)
def dial(host, port, timeout):
    try:
        socket.create_connection((host, int(port)), timeout=timeout).close()
        return "connected"
    except OSError as error:
        return "refused:%d" % (error.errno or 0)
proxy = os.environ.get("HTTPS_PROXY", "").split("://", 1)[-1]
proxy_host, proxy_port = proxy.rsplit(":", 1)
result = "direct=%s far=%s listener=%s" % (
    dial(direct_host, direct_port, 5),
    dial(far_host, far_port, 2),
    dial(proxy_host, proxy_port, 5),
)
with open(sys.argv[1] + ".tmp", "w") as f:
    f.write(result)
os.rename(sys.argv[1] + ".tmp", sys.argv[1])
"#;

/// A non-loopback address nothing answers on (TEST-NET-2, RFC 5737; not the
/// redirector's origin, which the redirector would send to the listener):
/// a dial to it under the confinement is refused at once; unconfined it
/// times out or is unreachable.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const FAR_ADDRESS: &str = "198.51.100.1:443";

/// The errno a confined dial fails with: Landlock refuses a connect with
/// `EACCES`, a Seatbelt profile with `EPERM` (milestone AL19c).
#[cfg(target_os = "linux")]
const CONFINED_ERRNO: i32 = libc::EACCES;
#[cfg(target_os = "macos")]
const CONFINED_ERRNO: i32 = libc::EPERM;

/// Run the real `raw-tls-mitm-launch` with the direct-dial stand-in, in
/// collection mode or not, and return what its dials did.
#[cfg(any(target_os = "linux", target_os = "macos"))]
async fn direct_dial_through_the_launcher(
    dir: &Path,
    collection: bool,
    direct: SocketAddr,
) -> String {
    let script = dir.join("direct-dial-agent.py");
    std::fs::write(&script, DIRECT_DIAL_AGENT_PY).expect("write the stand-in agent");
    let marker = dir.join("dialled");
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir)
        .env("RUST_LOG", "off")
        .arg("raw-tls-mitm-launch")
        // A connect-redirect origin is required; it is a TEST-NET address
        // nothing dials.
        .args(["--origin", "192.0.2.1:443"])
        .arg("--out-dir")
        .arg(dir.join("capture"))
        .args(["--route", "api.anthropic.com=http://127.0.0.1:9"])
        .args(["--child-env-template", "HTTPS_PROXY=http://{mitm_addr}"]);
    if collection {
        command.args(["--collection-mode", "claude"]);
    }
    command
        .arg("--")
        .arg("python3")
        .arg(&script)
        .arg(&marker)
        .arg(direct.to_string())
        .arg(FAR_ADDRESS)
        .stdout(std::fs::File::create(dir.join("proxy.stdout")).expect("stdout file"))
        .stderr(std::fs::File::create(dir.join("proxy.stderr")).expect("stderr file"))
        .kill_on_drop(true);
    let status = tokio::time::timeout(std::time::Duration::from_secs(60), command.status())
        .await
        .expect("the launch ends")
        .expect("run raw-tls-mitm-launch");
    std::fs::read_to_string(&marker).unwrap_or_else(|_| {
        panic!(
            "the stand-in agent wrote nothing ({status}); proxy stderr: {}",
            std::fs::read_to_string(dir.join("proxy.stderr")).unwrap_or_default()
        )
    })
}

/// Collection mode confines the agent's TCP egress to the listener (AL19
/// review on Linux, AL19c on macOS): an agent that ignores `HTTPS_PROXY` and
/// dials a loopback host directly, or a non-loopback address, is refused by
/// the kernel (Landlock's `EACCES`, Seatbelt's `EPERM`) and the loopback
/// host sees no connection, while the agent still reaches the listener. The
/// falsifying control is the same launch without collection mode, whose
/// direct dial connects and whose non-loopback dial fails some other way.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn collection_mode_confines_the_agents_direct_egress_to_the_listener() {
    if !llm_api_proxy::collection_mode::egress_confinement_available() {
        // The launcher refuses collection mode on such a host, so there is
        // no confinement to observe; recorded as a skip, never a pass.
        ci_skip_tracker::record_skipped_test(
            "collection_mode_confines_the_agents_direct_egress_to_the_listener",
            "the host cannot confine egress (no Landlock network rights, ABI 4, or no \
             /usr/bin/sandbox-exec)",
        );
        return;
    }
    let direct = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("bind the direct-dial target");
    let direct_addr = direct.local_addr().expect("direct-dial address");
    let confined_refusal = format!("refused:{CONFINED_ERRNO}");

    let control = tempfile::tempdir().expect("tempdir");
    let dialled = direct_dial_through_the_launcher(control.path(), false, direct_addr).await;
    let far = |dialled: &str| {
        dialled
            .split(' ')
            .find_map(|part| part.strip_prefix("far="))
            .unwrap_or_default()
            .to_string()
    };
    assert!(
        dialled.starts_with("direct=connected far=") && dialled.ends_with(" listener=connected"),
        "control: {dialled}"
    );
    assert_ne!(far(&dialled), confined_refusal, "control: {dialled}");
    tokio::time::timeout(std::time::Duration::from_secs(5), direct.accept())
        .await
        .expect("the control's direct dial arrived")
        .expect("accept the control's dial");

    let confined = tempfile::tempdir().expect("tempdir");
    let dialled = direct_dial_through_the_launcher(confined.path(), true, direct_addr).await;
    assert_eq!(
        dialled,
        format!("direct={confined_refusal} far={confined_refusal} listener=connected"),
        "only the listener is reachable"
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(500), direct.accept())
            .await
            .is_err(),
        "the directly dialled host saw no connection"
    );
}
