// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print progress (Logging Guidelines).
#![allow(clippy::disallowed_methods)]
#![cfg(unix)]
// The real-grok check is Linux-only (its network-namespace gate reads
// `/proc`), which leaves some helpers unused on macOS.
#![cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]

//! grok's session-service and tokenizer requests on a held SuperGrok login
//! (`specs/LLM-Request-Capture.md` § Remote proxy service, "Path allowlist";
//! decision Q100; `specs/3rd-Party-Agents/Grok-Build.md` § Remote LLM proxy
//! requests).
//!
//! grok 1.0.52 and 1.0.70, with their product telemetry on (as a real
//! SuperGrok account's settings turn it on), report each session to xAI's
//! session service on `cli-chat-proxy.grok.com`
//! (`POST /v1/sessions/<id>/signals`, `POST /v1/sessions/<id>/turn-deltas`)
//! and count the tokens of their context with xAI's tokenizer
//! (`POST api.x.ai/v1/tokenize-text`). The proxy refused all three, and a
//! macOS device's `grok -p` hung until it was killed.
//!
//! - `grok_session_service_and_tokenizer_requests_carry_the_held_login`:
//!   through one real `serve-remote` holding a `grok login`, the three
//!   requests are forwarded with the held access token (never the device's
//!   placeholder), and requests outside the allowlist on the same hosts
//!   (another session-service path, another method, the account's API keys)
//!   are still refused and reach nothing.
//! - `a_refused_request_is_answered_at_once_on_http1_and_http2`: a refused
//!   request is answered `403 remote_proxy_path_refused` at once, with a
//!   body that names the refused request, and its stream ends: on HTTP/1.1
//!   the connection is closed after the answer, and on HTTP/2 the answer
//!   arrives while the request's body is still unsent and larger than the
//!   flow-control window the proxy grants.
//! - `real_grok_with_telemetry_completes_its_turn_on_a_held_login`
//!   (**gated**): the real grok CLI (`AH_GROK_BINARY`, else `PATH`; 1.0 or
//!   newer), launched behind the real device relay with its telemetry on,
//!   completes `grok -p` well within a bound, and its session-service and
//!   tokenizer requests reach the simulated provider with the held login.
//!   It runs only with `AH_TEST_REQUIRE_REAL_AGENTS=1`, inside a network
//!   namespace that has only a loopback interface, which it checks
//!   (`unshare -rn sh -c 'ip link set lo up && exec unshare -U
//!   --map-user=$(id -u) --map-group=$(id -g) -- <test command>'`); its
//!   `HOME`, XDG directories and `GROK_HOME` are temporary and checked
//!   before the launch.
//!
//! # Mocks
//!
//! - **Rotating provider simulator** (`support/rotating_provider.rs`): xAI's
//!   hosts (`cli-chat-proxy.grok.com`, `api.x.ai`, `auth.x.ai`). It records
//!   every request with the access token's generation, so the assertions
//!   are taken outside the code under test. Justification: no test may
//!   present a token to a real provider.
//!
//! Every token, key and account here is a fake test value.

use ah_process_output::ReliableOutput;
#[path = "support/rotating_provider.rs"]
mod rotating_provider;
#[path = "support/remote_proxy.rs"]
mod support;

use ah_credentials::held_placeholder::PlaceholderDescriptor;
use rotating_provider::{RotatingProviderSim, SIM_ANSWER_TEXT, Style};
use serde_json::{Value, json};
use support::*;

/// The vault device id of the simulated proxy host.
const THIS_DEVICE: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
/// The device's placeholder credential.
const PLACEHOLDER: &str = "ah-proxy-managed";
/// The `grok login` the proxy host holds.
const HELD_GROK: &str = "held-grok";
const PATH_REFUSED: &str = "remote_proxy_path_refused";
/// A grok session id, as grok 1.0.70 names its sessions (UUID v7).
const GROK_SESSION: &str = "01a184c4-c250-7291-9b42-11061bcafda7";
/// Set to `1` to run the real-grok check (and fail, rather than skip, when
/// grok or the network namespace is missing).
const REQUIRE_REAL_AGENTS_ENV: &str = "AH_TEST_REQUIRE_REAL_AGENTS";
/// How long the real `grok -p` may take. A turn on the simulator completes
/// in seconds; the defect ran into the fleet matrix's 300-second kill.
const REAL_GROK_BOUND: Duration = Duration::from_secs(90);

/// One request the simulator's APIs received: its method, path,
/// `authorization` header and the access token's generation, when the token
/// is one the simulator issued.
type Received = (String, String, String, Option<(usize, usize)>);

/// One proxy host holding [`HELD_GROK`], routed to the simulator.
struct Host {
    work: tempfile::TempDir,
    sim: RotatingProviderSim,
    _setup: ProxySetup,
    proxy: ProxyProcess,
    ca_pem: String,
    /// The held login's current access token when the host started.
    access_token: String,
}

impl Host {
    async fn start(log: &mut TestLog, run: &str) -> Self {
        let work = tempfile::tempdir().expect("tempdir");
        let sim = RotatingProviderSim::start(work.path(), Duration::from_secs(3600)).await;
        let mut setup = ProxySetup::bare(work.path());
        setup.routes.extend(sim.route_args());
        setup.upstream_ca = Some(sim.ca_path.clone());
        let vault = setup.credentials_dir.join("vault");
        std::fs::create_dir_all(&vault).expect("vault dir");
        std::fs::write(
            vault.join("this-device.json"),
            json!({ "version": 1, "id": THIS_DEVICE }).to_string(),
        )
        .expect("this-device.json");
        let issued = sim.new_login(Style::Grok);
        let agent = ah_credentials::AgentSoftware::Grok;
        setup.add_account(agent, HELD_GROK, issued.grok_auth_json()).await;
        let config = ah_credentials::CredentialsConfig {
            storage_path: Some(setup.credentials_dir.clone()),
            ..Default::default()
        };
        let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
        let entry = registry
            .accounts
            .iter_mut()
            .find(|account| account.name == HELD_GROK && account.agent == agent)
            .expect("entry");
        entry.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
        entry.holder = Some(ah_credentials::HolderRecord::new(THIS_DEVICE, ""));
        ah_credentials::storage::save_registry(&config, &registry)
            .await
            .expect("save registry");
        let proxy = setup.start(log, run).await;
        let ca_pem = setup.ca_pem();
        Self {
            work,
            sim,
            _setup: setup,
            proxy,
            ca_pem,
            access_token: issued.access_token,
        }
    }

    /// Open a grok capture session on [`HELD_GROK`]: its id and its
    /// placeholder descriptor.
    async fn open(&self, log: &mut TestLog, ah_session: &str) -> (String, PlaceholderDescriptor) {
        let response = open_capture_session(
            self.proxy.addr(),
            &self.ca_pem,
            VALID_TOKEN,
            &json!({ "ah_session_id": ah_session, "agent": "grok", "account": HELD_GROK }),
        )
        .await;
        if response.status != 201 {
            log.fail(format!(
                "grok capture session: {} {}",
                response.status,
                response.body_text()
            ));
        }
        let issued: Value = serde_json::from_slice(&response.body).expect("201 JSON");
        let descriptor: PlaceholderDescriptor =
            serde_json::from_value(issued["placeholder"].clone()).expect("placeholder");
        (
            issued["capture_session_id"].as_str().expect("id").to_string(),
            descriptor,
        )
    }

    /// `method target` with `body` to `host` through a new tunnel of
    /// `session`, presenting the placeholder bearer as grok does.
    async fn send(
        &self,
        session: &str,
        host: &str,
        method: &str,
        target: &str,
        body: &str,
    ) -> HttpResponse {
        let request = format!(
            "{method} {target} HTTP/1.1\r\nHost: {host}\r\ncontent-type: application/json\r\n\
             authorization: Bearer {PLACEHOLDER}\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        let (status, head, tunnel) = connect_tunnel(
            self.proxy.addr(),
            &self.ca_pem,
            &format!("{host}:443"),
            Some(&basic(session, VALID_TOKEN)),
        )
        .await;
        assert_eq!(status, 200, "CONNECT {host}: {head}");
        let mut inner = tunnel_tls(tunnel.expect("tunnel"), &self.ca_pem, host)
            .await
            .expect("tunnel TLS");
        exchange(&mut inner, request.as_bytes()).await
    }

    /// The `(method, path, authorization, generation)` of every request the
    /// simulator's APIs received.
    fn received(&self) -> Vec<Received> {
        self.sim
            .inferences()
            .into_iter()
            .map(|record| {
                (
                    record.method,
                    record.path,
                    record.authorization,
                    record.generation,
                )
            })
            .collect()
    }
}

/// The requests grok 1.0.70 (and 1.0.52) sends with its telemetry on that the
/// allowlist gained (decision Q100): `(host, method, path, body)`.
fn session_service_requests() -> Vec<(&'static str, &'static str, String, &'static str)> {
    vec![
        (
            "cli-chat-proxy.grok.com",
            "POST",
            format!("/v1/sessions/{GROK_SESSION}/signals"),
            r#"{"clientType":"agent","totalTurns":0,"userMessageCount":0}"#,
        ),
        (
            "cli-chat-proxy.grok.com",
            "POST",
            format!("/v1/sessions/{GROK_SESSION}/turn-deltas"),
            r#"{"clientType":"agent","turnNumber":1,"deltaToolCalls":0}"#,
        ),
        (
            "api.x.ai",
            "POST",
            "/v1/tokenize-text".to_string(),
            r#"{"text":"You are Grok.","model":"grok-build"}"#,
        ),
    ]
}

/// Decision Q100: grok's session-service reports and its tokenizer calls are
/// forwarded with the held SuperGrok login, never the placeholder; the
/// requests the allowlist does not name on the same hosts are still refused
/// before anything reaches the provider.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn grok_session_service_and_tokenizer_requests_carry_the_held_login() {
    let mut log = TestLog::new("grok_session_service_and_tokenizer_requests_carry_the_held_login");
    let host = Host::start(&mut log, "grok-session-service").await;
    let (session, _) = host.open(&mut log, "ses-grok-session-service").await;

    for (origin, method, path, body) in session_service_requests() {
        let before = host.received().len();
        let answer = host.send(&session, origin, method, &path, body).await;
        let received = host.received();
        log.check(
            answer.status == 200,
            format!(
                "{method} {origin}{path} is forwarded ({} {})",
                answer.status,
                answer.body_text()
            ),
        );
        let forwarded = received.get(before);
        log.check(
            received.len() == before + 1
                && forwarded.is_some_and(|(seen_method, seen_path, authorization, generation)| {
                    seen_method == method
                        && *seen_path == path
                        && *authorization == format!("Bearer {}", host.access_token)
                        && generation.is_some()
                }),
            format!(
                "{method} {origin}{path} reached the provider once, with the held login's access \
                 token: {:?}",
                received.get(before).map(|(m, p, _, g)| (m, p, g))
            ),
        );
    }

    // Still refused: a session-service path grok 1.0.70 does not send for a
    // session, another method on an added path, a deeper path under it, a
    // path that only ends like an added one, and the xAI key paths.
    let refused: &[(&str, &str, String)] = &[
        (
            "cli-chat-proxy.grok.com",
            "GET",
            format!("/v1/sessions/{GROK_SESSION}/signals"),
        ),
        (
            "cli-chat-proxy.grok.com",
            "DELETE",
            format!("/v1/sessions/{GROK_SESSION}"),
        ),
        (
            "cli-chat-proxy.grok.com",
            "POST",
            format!("/v1/sessions/{GROK_SESSION}/share"),
        ),
        (
            "cli-chat-proxy.grok.com",
            "POST",
            format!("/v1/sessions/{GROK_SESSION}/signals/extra"),
        ),
        (
            "cli-chat-proxy.grok.com",
            "POST",
            "/v1/sessions/signals".to_string(),
        ),
        (
            "cli-chat-proxy.grok.com",
            "POST",
            format!("/v1/sessions/{GROK_SESSION}/../../api-key"),
        ),
        ("api.x.ai", "GET", "/v1/tokenize-text".to_string()),
        ("api.x.ai", "POST", "/v1/api-key".to_string()),
        ("api.x.ai", "POST", "/v1/tokenize-text/batch".to_string()),
        ("cli-chat-proxy.grok.com", "POST", "/v1/api-key".to_string()),
    ];
    for (origin, method, path) in refused {
        let before = host.received().len();
        let answer = host.send(&session, origin, method, path, "{}").await;
        let code = serde_json::from_slice::<Value>(&answer.body)
            .ok()
            .and_then(|body| body["error"].as_str().map(str::to_string));
        log.check(
            answer.status == 403 && code.as_deref() == Some(PATH_REFUSED),
            format!(
                "{method} {origin}{path} is refused with {PATH_REFUSED} ({} {})",
                answer.status,
                answer.body_text()
            ),
        );
        log.check(
            host.received().len() == before,
            format!("{method} {origin}{path}: nothing reached the provider"),
        );
    }

    log.check(
        host.received()
            .iter()
            .all(|(_, _, authorization, _)| !authorization.contains(PLACEHOLDER)),
        "the placeholder never reached the provider",
    );
    let output = host.proxy.output();
    log.check(
        !output.contains(&host.access_token),
        "the proxy log holds no access token",
    );
}

/// Read one HTTP/1.1 response from `stream` until the peer closes it; the
/// raw bytes, or `None` when it did not close within `bound`.
async fn read_until_closed<S>(stream: &mut S, bound: Duration) -> Option<Vec<u8>>
where
    S: AsyncRead + Unpin,
{
    let mut raw = Vec::new();
    let mut buffer = [0u8; 8192];
    timeout(bound, async {
        loop {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => raw.extend_from_slice(&buffer[..read]),
            }
        }
    })
    .await
    .ok()?;
    Some(raw)
}

/// A refused request fails fast on both protocols the proxy serves: the
/// definite `403 remote_proxy_path_refused` (which grok treats as fatal: it
/// ends `grok -p` with "API error (status 403 Forbidden)" at once, measured
/// with grok 1.0.70) arrives at once, its body names the request, and its
/// stream ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_request_is_answered_at_once_on_http1_and_http2() {
    const PROMPT: Duration = Duration::from_secs(5);
    let mut log = TestLog::new("a_refused_request_is_answered_at_once_on_http1_and_http2");
    let host = Host::start(&mut log, "refused-fast").await;
    let (session, _) = host.open(&mut log, "ses-grok-refused-fast").await;
    let origin = "cli-chat-proxy.grok.com";
    let refused_path = format!("/v1/sessions/{GROK_SESSION}/share");
    let before = host.received().len();

    // HTTP/1.1, keep-alive asked for: the answer is complete and the
    // connection closed after it.
    let (status, head, tunnel) = connect_tunnel(
        host.proxy.addr(),
        &host.ca_pem,
        &format!("{origin}:443"),
        Some(&basic(&session, VALID_TOKEN)),
    )
    .await;
    assert_eq!(status, 200, "CONNECT {origin}: {head}");
    let mut inner = tunnel_tls(tunnel.expect("tunnel"), &host.ca_pem, origin)
        .await
        .expect("tunnel TLS");
    let request = format!(
        "POST {refused_path} HTTP/1.1\r\nHost: {origin}\r\nconnection: keep-alive\r\n\
         content-type: application/json\r\nauthorization: Bearer {PLACEHOLDER}\r\n\
         content-length: 2\r\n\r\n{{}}"
    );
    let started = std::time::Instant::now();
    inner.write_all(request.as_bytes()).await.expect("write request");
    let raw = read_until_closed(&mut inner, PROMPT).await;
    let elapsed = started.elapsed();
    log.check(
        raw.is_some(),
        format!("HTTP/1.1: the proxy closed the connection after its answer ({elapsed:?})"),
    );
    let answer = parse_response(&raw.unwrap_or_default());
    let body: Value = serde_json::from_slice(&answer.body).unwrap_or(Value::Null);
    log.check(
        answer.status == 403 && body["error"] == PATH_REFUSED,
        format!(
            "HTTP/1.1: 403 {PATH_REFUSED} ({} {})",
            answer.status,
            answer.body_text()
        ),
    );
    let http1_body = body;

    // HTTP/2: the request's body is larger than the stream's initial
    // flow-control window (64 KiB) and still being sent; the answer must
    // not wait for it.
    let config = client_config_with_alpn(&host.ca_pem, b"h2");
    let (status, head, tunnel) = connect_tunnel(
        host.proxy.addr(),
        &host.ca_pem,
        &format!("{origin}:443"),
        Some(&basic(&session, VALID_TOKEN)),
    )
    .await;
    assert_eq!(status, 200, "CONNECT {origin}: {head}");
    let tls = TlsConnector::from(config)
        .connect(
            ServerName::try_from(origin.to_string()).expect("server name"),
            tunnel.expect("tunnel"),
        )
        .await
        .expect("tunnel TLS (h2)");
    assert_eq!(
        tls.get_ref().1.alpn_protocol(),
        Some(&b"h2"[..]),
        "h2 negotiated"
    );
    let (mut client, connection) = h2::client::handshake(tls).await.expect("h2 handshake");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let request = http::Request::builder()
        .method("POST")
        .uri(format!("https://{origin}{refused_path}"))
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {PLACEHOLDER}"))
        .body(())
        .expect("h2 request");
    let started = std::time::Instant::now();
    let (response, mut send) = client.send_request(request, false).expect("send h2 request");
    let large = bytes::Bytes::from(vec![b' '; 256 * 1024]);
    // Queue more than the window; the proxy's answer must arrive without the
    // body being read.
    send.reserve_capacity(large.len());
    send.send_data(large, false).expect("queue h2 body");
    let response = timeout(PROMPT, response).await;
    let elapsed = started.elapsed();
    let Ok(Ok(response)) = response else {
        log.fail(format!(
            "HTTP/2: no answer to the refused request within {PROMPT:?} ({response:?})"
        ));
    };
    let status = response.status().as_u16();
    let mut body = response.into_body();
    let mut text = Vec::new();
    let ended = timeout(PROMPT, async {
        while let Some(chunk) = body.data().await {
            let Ok(chunk) = chunk else { break };
            let _ = body.flow_control().release_capacity(chunk.len());
            text.extend_from_slice(&chunk);
        }
    })
    .await
    .is_ok();
    // The client gives up the rest of its body, as an HTTP/2 client does
    // once the answer is complete (RFC 9113 §8.1), and closes.
    send.send_reset(h2::Reason::CANCEL);
    drop(send);
    drop(client);
    let body: Value = serde_json::from_slice(&text).unwrap_or(Value::Null);
    log.check(
        status == 403 && body["error"] == PATH_REFUSED && ended,
        format!("HTTP/2: 403 {PATH_REFUSED}, its stream ended, in {elapsed:?} ({status} {body})"),
    );
    log.check(
        host.received().len() == before,
        "nothing of the refused requests reached the provider",
    );
    // The body names the refused request, so the agent's error (and the
    // launch's diagnostic) says which request the proxy would not serve.
    for (protocol, body) in [("HTTP/1.1", &http1_body), ("HTTP/2", &body)] {
        log.check(
            body["host"] == origin && body["method"] == "POST" && body["path"] == refused_path,
            format!("{protocol}: the body names the refused request: {body}"),
        );
    }
    let output = host.proxy.output();
    log.check(
        output.contains(PATH_REFUSED) && output.contains(&refused_path),
        "the proxy log names the refused request",
    );
}

// ---------------------------------------------------------------------------
// The real grok CLI (gated)
// ---------------------------------------------------------------------------

/// The network interfaces this process's network namespace has
/// (`/proc/self/net/dev`).
fn network_interfaces() -> Vec<String> {
    std::fs::read_to_string("/proc/self/net/dev")
        .unwrap_or_default()
        .lines()
        .skip(2)
        .filter_map(|line| line.split(':').next().map(|name| name.trim().to_string()))
        .collect()
}

/// The real grok and its version when the check is to run here (see the
/// module documentation); `None` after recording a skip.
fn gated_real_grok() -> Option<(PathBuf, String)> {
    let test = ci_skip_tracker::current_test_name();
    let required = std::env::var(REQUIRE_REAL_AGENTS_ENV).as_deref() == Ok("1");
    let skip = |reason: String| {
        assert!(!required, "{REQUIRE_REAL_AGENTS_ENV}=1 but {reason}");
        println!("SKIPPED {test}: {reason}. Set {REQUIRE_REAL_AGENTS_ENV}=1 to run it.");
        ci_skip_tracker::record_skipped_test(&test, &reason);
        None
    };
    if !required {
        return skip(
            "the real-grok check runs only on request, in an isolated network namespace"
                .to_string(),
        );
    }
    let interfaces = network_interfaces();
    if interfaces != ["lo"] {
        return skip(format!(
            "this network namespace has {interfaces:?}, not only `lo` (run inside `unshare -rn sh \
             -c 'ip link set lo up && exec unshare -U --map-user=$(id -u) --map-group=$(id -g) \
             -- …'`)"
        ));
    }
    let binary = match std::env::var_os("AH_GROK_BINARY").filter(|value| !value.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => match which::which("grok") {
            Ok(path) => path,
            Err(_) => return skip("`grok` is not on PATH and AH_GROK_BINARY is unset".into()),
        },
    };
    // Even `grok --version` writes to its home (`active_sessions.json`, the
    // bundled docs), so it runs in a temporary one, never the caller's.
    let probe_home = tempfile::tempdir().expect("version probe home");
    let version = std::process::Command::new(&binary)
        .arg("--version")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", probe_home.path())
        .env("GROK_HOME", probe_home.path().join(".grok"))
        .env("XDG_CONFIG_HOME", probe_home.path().join(".config"))
        .env("XDG_DATA_HOME", probe_home.path().join(".local/share"))
        .env("XDG_CACHE_HOME", probe_home.path().join(".cache"))
        .env("XDG_STATE_HOME", probe_home.path().join(".local/state"))
        .env("TMPDIR", probe_home.path())
        .env("GROK_DISABLE_AUTOUPDATER", "1")
        .current_dir(probe_home.path())
        .stdin(Stdio::null())
        .reliable_output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default();
    let major = version
        .split_whitespace()
        .find_map(|word| word.split('.').next().and_then(|major| major.parse::<u64>().ok()));
    if major.is_none_or(|major| major < 1) {
        return skip(format!(
            "the grok at {} reports {version:?}; this check needs grok 1.0 or newer",
            binary.display()
        ));
    }
    Some((binary, version))
}

/// The real grok CLI, behind the real device relay (`llm-api-proxy
/// raw-tls-mitm-launch --remote-proxy …`, as `ah agent start` builds it for
/// grok: the curl CA bundle and `GROK_EXTRA_CA_BUNDLE`), with its telemetry
/// on, runs `grok -p` on the held login: the turn completes within
/// [`REAL_GROK_BOUND`], nothing is refused, its session-service reports
/// reach the provider with the held access token, and no placeholder does.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_grok_with_telemetry_completes_its_turn_on_a_held_login() {
    let Some((grok, version)) = gated_real_grok() else {
        return;
    };
    let mut log = TestLog::new("real_grok_with_telemetry_completes_its_turn_on_a_held_login");
    log.line(format!("grok: {} ({version})", grok.display()));
    let host = Host::start(&mut log, "real-grok").await;
    let (session, descriptor) = host.open(&mut log, "ses-real-grok").await;

    // The device: a temporary home holding the placeholder login where a
    // remote-mode launch puts it (`GROK_HOME/auth.json`).
    let home = tempfile::tempdir().expect("home");
    let grok_home = home.path().join(".grok");
    std::fs::create_dir_all(&grok_home).expect("GROK_HOME");
    std::fs::write(
        grok_home.join(descriptor.native_login_file()),
        descriptor.native_login(chrono::Utc::now()).to_string(),
    )
    .expect("placeholder auth.json");
    let work = home.path().join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    // A project's instructions, as large as a real repository's: grok
    // tokenizes them for its context snapshot, so that request's body is
    // larger than an HTTP/2 stream's initial flow-control window (64 KiB).
    let rule = "Write careful, well-tested code and explain the reasoning behind each change.\n";
    std::fs::write(work.join("AGENTS.md"), rule.repeat(2000)).expect("AGENTS.md");
    let homes: Vec<(&str, PathBuf)> = vec![
        ("HOME", home.path().to_path_buf()),
        ("XDG_CONFIG_HOME", home.path().join(".config")),
        ("XDG_DATA_HOME", home.path().join(".local/share")),
        ("XDG_CACHE_HOME", home.path().join(".cache")),
        ("XDG_STATE_HOME", home.path().join(".local/state")),
        ("GROK_HOME", grok_home.clone()),
        ("TMPDIR", home.path().join("tmp")),
    ];
    let temp_root = std::env::temp_dir();
    for (name, path) in &homes {
        std::fs::create_dir_all(path).expect("home dir");
        log.check(
            path.starts_with(home.path()) && path.starts_with(&temp_root),
            format!("{name} is temporary: {}", path.display()),
        );
    }

    let out = host.work.path().join("relay-out");
    std::fs::create_dir_all(&out).expect("relay out dir");
    let ca = out.join("verified-proxy-ca.pem");
    std::fs::write(&ca, &host.ca_pem).expect("CA copy");
    let fifo = llm_api_proxy::remote::relay::create_credential_fifo_with_shim_key(
        &out,
        &session,
        VALID_TOKEN,
        None,
    )
    .expect("credential FIFO");
    let port = host.proxy.addr().port();
    let mut command = tokio::process::Command::new(proxy_binary());
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .envs(homes.iter().map(|(name, path)| (*name, path.as_os_str())))
        .env("RUST_LOG", "info")
        // Anything grok would reach outside the proxy is refused by the
        // relay (and logged), so nothing leaves the namespace's loopback.
        .env(
            llm_api_proxy::remote::relay::REFUSE_LOCAL_TUNNELS_TEST_ENV,
            "1",
        )
        .env("GROK_DISABLE_AUTOUPDATER", "1")
        // What a real SuperGrok account's settings turn on: the session
        // reports and the context snapshot (decision Q100).
        .env("GROK_TELEMETRY_ENABLED", "1")
        .env("GROK_EXTRA_CA_BUNDLE", &ca)
        .args(["raw-tls-mitm-launch", "--out-dir"])
        .arg(&out)
        .arg("--inherit-child-stdio")
        .args(["--remote-proxy", &format!("https://{PUBLIC_NAME}:{port}")])
        .arg("--remote-proxy-ca")
        .arg(&ca)
        .args(["--remote-proxy-ca-sha256", &host.proxy.ca_sha256])
        .arg("--remote-proxy-credential-fifo")
        .arg(&fifo)
        .args(["--remote-proxy-dial", &host.proxy.addr().to_string()])
        // `TrustEnvFlags::for_agent(Grok)`, as `ah agent start` passes.
        .arg("--inject-curl-ca")
        .arg("--")
        .arg(&grok)
        .args(["-p", "Reply with one short sentence.", "--always-approve"])
        .current_dir(&work)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let started = std::time::Instant::now();
    let child = command.spawn().expect("spawn the relay launch");
    let output = timeout(REAL_GROK_BOUND, child.wait_with_output()).await;
    let elapsed = started.elapsed();
    let Ok(output) = output else {
        log.line(format!("provider received: {:?}", host.received()));
        log.line(format!("proxy output:\n{}", host.proxy.output()));
        log.fail(format!(
            "grok -p did not finish within {REAL_GROK_BOUND:?} (the defect: a refused request \
             left it hanging)"
        ));
    };
    let output = output.expect("wait for the relay launch");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let received = host.received();
    log.line(format!(
        "grok run: {} in {elapsed:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    ));
    log.line(format!(
        "provider received: {:?}",
        received.iter().map(|(m, p, _, g)| format!("{m} {p} {g:?}")).collect::<Vec<_>>()
    ));
    let proxy_output = host.proxy.output();
    log.check(
        output.status.success() && stdout.contains(SIM_ANSWER_TEXT),
        format!("grok completed its turn ({}, {elapsed:?})", output.status),
    );
    log.check(
        !proxy_output.contains(PATH_REFUSED),
        "the proxy refused none of grok's requests",
    );
    let held = |(_, _, authorization, generation): &Received| {
        *authorization == format!("Bearer {}", host.access_token) && generation.is_some()
    };
    log.check(
        received.iter().any(|request| request.1.ends_with("/signals") && held(request)),
        "grok's session report reached the provider with the held login",
    );
    log.check(
        received.iter().any(|request| request.1 == "/v1/tokenize-text" && held(request)),
        "grok's context snapshot reached xAI's tokenizer with the held login",
    );
    log.check(
        received
            .iter()
            .all(|(_, _, authorization, _)| !authorization.contains(PLACEHOLDER)),
        "the placeholder never reached the provider",
    );
    let issued = host.sim.issued_tokens();
    log.check(
        !issued
            .iter()
            .any(|token| stdout.contains(token.as_str()) || stderr.contains(token.as_str())),
        "no token the provider issued is in grok's output",
    );
}
