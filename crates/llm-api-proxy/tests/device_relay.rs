// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device relay (`llm-api-proxy raw-tls-mitm-launch --remote-proxy ...`;
//! `specs/Remote-LLM-Proxy-Launch.md` § Client side, decisions Q6, Q8 and Q15 of
//! milestone M5 in `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`).
//!
//! Each test runs three real processes on `127.0.0.1` ports: the real
//! `llm-api-proxy serve-remote` (its own state directory and CA, a temporary
//! `ah-credentials` registry holding the fake proxy-host key), the real
//! `llm-api-proxy raw-tls-mitm-launch --remote-proxy` relay, and the
//! `remote-proxy-probe-agent` binary as the relay's child. The device
//! credential reaches the relay exactly as `ah` passes it: on a named pipe
//! filled by the production helper (`relay::create_credential_fifo`) and
//! drained by the relay. What the agent was given is read from the
//! probe's own report; what reached the provider from the provider; what the
//! proxy served from its per-session capture log. None of these is the relay
//! reporting on itself.
//!
//! # Mocks
//!
//! - **Simulated provider.** A loopback HTTPS server (throwaway CA,
//!   `localhost` leaf) that `serve-remote` routes `api.anthropic.com` to and
//!   that records every request it receives. Justification: external
//!   determinism, no metered or credentialed calls to a real provider.
//! - **Probe agent.** `remote-proxy-probe-agent` instead of a real agent CLI:
//!   it reports its environment, argv, files and its ancestors'
//!   `/proc/<ppid>/{cmdline,environ}`, which a real CLI cannot. Justification:
//!   the property under test is what the agent process can see, and a real
//!   CLI would need a real provider.
//! - **Static device-token verifier.** The proxy verifies the throwaway
//!   device token against its static token file (`--device-tokens`); the
//!   server-introspection verifier is covered in M3 and end to end in
//!   `crates/ah-cli/tests/remote_llm_proxy_e2e.rs`.
//! - **Loopback echo target.** A loopback listener outside the route table
//!   stands in for an arbitrary non-provider host. Justification:
//!   blast-radius containment (no external network).
//!
//! Every key and token here is a fake test value.

#![cfg(unix)]

#[path = "support/remote_proxy.rs"]
mod support;

use llm_api_proxy::remote::relay;
use serde_json::Value;
use support::*;

const PLACEHOLDER: &str = "ah-proxy-managed";
const RELAY_DEADLINE: Duration = Duration::from_secs(120);

/// A loopback target outside the route table that answers `pong:<line>` to
/// the first line it reads and counts accepted connections.
struct EchoTarget {
    addr: SocketAddr,
    accepted: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for EchoTarget {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl EchoTarget {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind echo target");
        let addr = listener.local_addr().expect("echo target addr");
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = accepted.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut line = Vec::new();
                    let mut byte = [0_u8; 1];
                    while !line.ends_with(b"\n") && line.len() < 256 {
                        match stream.read(&mut byte).await {
                            Ok(1) => line.push(byte[0]),
                            _ => return,
                        }
                    }
                    let reply = format!("pong:{}", String::from_utf8_lossy(&line).trim());
                    let _ = stream.write_all(reply.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self {
            addr,
            accepted,
            task,
        }
    }
}

/// One relay launch with the probe as its child.
struct RelayRun {
    status: std::process::ExitStatus,
    report: Value,
    /// Directories the agent can read: its home, its working directory and
    /// the launch's output directory.
    agent_dirs: Vec<PathBuf>,
    output: String,
    /// The credential FIFO the relay was given.
    fifo: PathBuf,
}

/// Run `raw-tls-mitm-launch --remote-proxy` against `proxy` with the probe as
/// its child, passing `capture_session_id:token` on a credential pipe.
async fn run_relay(
    work: &Path,
    proxy: &ProxyProcess,
    ca_path: &Path,
    capture_session_id: &str,
    token: &str,
    probe_args: &[String],
    log: &mut TestLog,
) -> RelayRun {
    run_relay_on_port(
        work,
        proxy,
        proxy.addr().port(),
        ca_path,
        capture_session_id,
        token,
        probe_args,
        log,
    )
    .await
}

/// [`run_relay`] with the relay's proxy URL naming `port` instead of the
/// proxy's own (a forwarder in front of it).
#[allow(clippy::too_many_arguments)]
async fn run_relay_on_port(
    work: &Path,
    proxy: &ProxyProcess,
    port: u16,
    ca_path: &Path,
    capture_session_id: &str,
    token: &str,
    probe_args: &[String],
    log: &mut TestLog,
) -> RelayRun {
    let home = work.join("agent-home");
    let cwd = work.join("agent-cwd");
    let out_dir = work.join("relay-out");
    for dir in [&home, &cwd] {
        std::fs::create_dir_all(dir).expect("create agent dir");
    }
    let report_path = home.join("probe-report.json");
    let fifo = relay::create_credential_fifo(&out_dir, capture_session_id, token)
        .expect("credential FIFO");
    let mut command = Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
    command
        .arg("raw-tls-mitm-launch")
        .arg("--out-dir")
        .arg(&out_dir)
        .arg("--remote-proxy")
        .arg(format!("https://{PUBLIC_NAME}:{port}"))
        .arg("--remote-proxy-ca")
        .arg(ca_path)
        .args(["--remote-proxy-ca-sha256", &proxy.ca_sha256])
        .arg("--remote-proxy-credential-fifo")
        .arg(&fifo)
        .args(["--inject-node-extra-ca", "--inject-curl-ca"])
        .arg("--")
        .arg(env!("CARGO_BIN_EXE_remote-proxy-probe-agent"))
        .arg("--report")
        .arg(&report_path)
        .arg("--check-path")
        .arg(&fifo)
        .args(probe_args)
        .current_dir(&cwd)
        .env("HOME", &home)
        // What `ah` leaves the agent: the placeholder, never a real key.
        .env("ANTHROPIC_API_KEY", PLACEHOLDER)
        .env("RUST_LOG", "debug");
    for name in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NODE_EXTRA_CA_CERTS",
        "SSL_CERT_FILE",
        "CURL_CA_BUNDLE",
    ] {
        command.env_remove(name);
    }
    command.stdin(Stdio::null());
    let output = tokio::task::spawn_blocking(move || {
        let output = command.output();
        drop(command);
        output
    });
    let output = timeout(RELAY_DEADLINE, output)
        .await
        .unwrap_or_else(|_| log.fail("the relay launch did not finish"))
        .expect("join")
        .expect("run the relay");
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    log.line(format!("relay exited {}; output:\n{text}", output.status));
    let report = std::fs::read_to_string(&report_path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or(Value::Null);
    log.line(format!("probe report: {report}"));
    RelayRun {
        status: output.status,
        report,
        agent_dirs: vec![home, cwd, out_dir],
        output: text,
        fifo,
    }
}

/// Every regular file under `dirs`, recursively.
fn files_under(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack: Vec<PathBuf> = dirs.to_vec();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(path),
                Ok(kind) if kind.is_file() => files.push(path),
                _ => {}
            }
        }
    }
    files
}

/// The capture session's `requests.jsonl` line count: one line per request
/// the proxy served under that session (and so under its token).
fn served_requests(setup: &ProxySetup, capture_session_id: &str) -> usize {
    std::fs::read_to_string(
        setup
            .state_dir
            .join("capture-sessions")
            .join(capture_session_id)
            .join("requests.jsonl"),
    )
    .map(|text| text.lines().filter(|line| !line.trim().is_empty()).count())
    .unwrap_or(0)
}

/// Start the proxy with the simulated provider and open a Claude capture
/// session for [`VALID_TOKEN`].
async fn proxy_with_session(
    work: &Path,
    provider: &ProviderSim,
    log: &mut TestLog,
) -> (ProxySetup, ProxyProcess, PathBuf, String) {
    let setup = ProxySetup::new(work).await.with_provider(provider);
    let proxy = setup.start(log, "relay").await;
    let ca_path = setup.state_dir.join("ca.pem");
    let response = open_capture_session(
        proxy.addr(),
        &setup.ca_pem(),
        VALID_TOKEN,
        &serde_json::json!({ "ah_session_id": "relay-test-session", "agent": "claude" }),
    )
    .await;
    log.check(
        response.status == 201,
        format!("capture session opened: {}", response.body_text()),
    );
    let id = capture_session_id(&response);
    (setup, proxy, ca_path, id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_relay_keeps_token_out_of_child_env_argv_and_files() {
    let mut log = TestLog::new("device_relay_keeps_token_out_of_child_env_argv_and_files");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let (setup, proxy, ca_path, session) =
        proxy_with_session(work.path(), &provider, &mut log).await;

    let run = run_relay(
        work.path(),
        &proxy,
        &ca_path,
        &session,
        VALID_TOKEN,
        &[],
        &mut log,
    )
    .await;

    // ---- vacuity guard: the agent really went through the relay ----
    log.check(
        run.report["request"]["status"] == 200,
        format!(
            "the probe's provider request succeeded: {}",
            run.report["request"]
        ),
    );
    log.check(
        run.report["request"]["body"]
            .as_str()
            .is_some_and(|body| body.contains(PROVIDER_BODY)),
        "the probe received the simulated provider's body",
    );
    log.check(
        run.status.success(),
        "the relay exits with the probe's success",
    );
    let seen = provider.next_request(&mut log).await;
    log.check(
        seen.header_values("x-api-key") == vec![HOST_CLAUDE_KEY.to_string()],
        format!(
            "the provider saw only the proxy-host key: {:?}",
            seen.header_values("x-api-key")
        ),
    );
    log.check(provider.accepted() == 1, "exactly one provider connection");
    // The remote proxy served the request under the capture session bound to
    // the token: the token reached it.
    log.check(
        served_requests(&setup, &session) == 1,
        "the proxy's capture log holds the one request served under the token",
    );

    // ---- the token is nowhere the agent can read ----
    let env = run.report["env"].as_object().cloned().unwrap_or_default();
    log.check(!env.is_empty(), "the probe reported its environment");
    for (name, value) in &env {
        let value = value.as_str().unwrap_or_default();
        log.check(
            !value.contains(VALID_TOKEN) && !value.contains(&session),
            format!("environment variable {name} carries no credential"),
        );
    }
    let https_proxy = env.get("HTTPS_PROXY").and_then(Value::as_str).unwrap_or_default();
    log.check(
        https_proxy.starts_with("http://127.0.0.1:") && !https_proxy.contains('@'),
        format!("HTTPS_PROXY names the loopback relay without credentials: {https_proxy}"),
    );
    let argv = run.report["argv"].to_string();
    log.check(
        !argv.contains(VALID_TOKEN) && !argv.contains(&session),
        "the probe's argv carries no credential",
    );
    if cfg!(target_os = "linux") {
        // What any process of the same user reads from /proc of the relay
        // and of every other ancestor of the agent.
        let ancestors = run.report["ancestors"].as_array().cloned().unwrap_or_default();
        let relay = ancestors.iter().find(|ancestor| {
            let cmdline = ancestor["cmdline"].to_string();
            cmdline.contains("raw-tls-mitm-launch") && cmdline.contains("--remote-proxy")
        });
        log.check(
            relay.is_some_and(|relay| relay["environ"].to_string().contains("ANTHROPIC_API_KEY")),
            "the probe read the relay's command line and environment from /proc",
        );
        for ancestor in &ancestors {
            let text = format!("{}{}", ancestor["cmdline"], ancestor["environ"]);
            log.check(
                !text.contains(VALID_TOKEN) && !text.contains(&session),
                format!(
                    "ancestor {} carries no credential in its /proc cmdline or environ",
                    ancestor["pid"]
                ),
            );
        }
    }
    let files = files_under(&run.agent_dirs);
    log.line(format!("scanned files: {files:?}"));
    log.check(
        files.iter().any(|file| file.ends_with("probe-report.json"))
            && files.iter().any(|file| file.ends_with("launcher.json")),
        "the scan covered the probe's report and the relay's artifacts",
    );
    for file in &files {
        let bytes = std::fs::read(file).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        log.check(
            !text.contains(VALID_TOKEN) && !text.contains(&session),
            format!("{} carries no credential", file.display()),
        );
    }
    log.check(
        run.report["paths"][run.fifo.display().to_string()] == false
            && !run.fifo.exists()
            && !run.fifo.parent().is_some_and(Path::exists),
        "the credential FIFO was already unlinked while the agent ran, and its directory is gone",
    );
    log.check(
        !run.output.contains(VALID_TOKEN),
        "the relay's output carries no token",
    );
    log.check(
        !proxy.output().contains(VALID_TOKEN),
        "the proxy's output carries no token",
    );

    // ---- negative control: the placeholder does reach the agent ----
    log.check(
        env.get("ANTHROPIC_API_KEY").and_then(Value::as_str) == Some(PLACEHOLDER),
        "the placeholder key is present in the child environment",
    );
    log.check(
        !seen.head.contains(PLACEHOLDER),
        "the placeholder never reached the provider",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_relay_tunnels_non_provider_connect_locally() {
    let mut log = TestLog::new("device_relay_tunnels_non_provider_connect_locally");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let target = EchoTarget::start().await;
    let (setup, proxy, ca_path, session) =
        proxy_with_session(work.path(), &provider, &mut log).await;

    let run = run_relay(
        work.path(),
        &proxy,
        &ca_path,
        &session,
        VALID_TOKEN,
        &["--tunnel-target".to_string(), target.addr.to_string()],
        &mut log,
    )
    .await;

    // ---- vacuity guard: data round-trips through the tunnel ----
    let tunnel = &run.report["tunnel"];
    log.check(
        tunnel["status_line"].as_str().is_some_and(|line| line.contains(" 200 ")),
        format!("the relay answered the non-provider CONNECT 200: {tunnel}"),
    );
    log.check(
        tunnel["received"] == "pong:ping",
        format!("the target's answer to the probe's line came back: {tunnel}"),
    );
    log.check(
        target.accepted.load(Ordering::SeqCst) == 1,
        "the target accepted exactly one connection",
    );

    // ---- the remote proxy saw no request for it ----
    log.check(
        served_requests(&setup, &session) == 1,
        "the proxy served only the provider request under the session",
    );
    log.check(
        !proxy.output().contains(&target.addr.to_string()),
        "the proxy's log never names the non-provider target",
    );

    // ---- negative control: a provider-host CONNECT goes to the remote proxy ----
    log.check(
        run.report["request"]["status"] == 200,
        format!("the provider request was served: {}", run.report["request"]),
    );
    let seen = provider.next_request(&mut log).await;
    log.check(
        seen.header_values("x-api-key") == vec![HOST_CLAUDE_KEY.to_string()],
        "the provider request carried the injected key, so it went through the remote proxy",
    );
}

/// The relay's tunnel log (decision Q104) of the run whose output directory
/// is `out_dir`: one JSON object per request the relay answered.
fn tunnel_log(out_dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(out_dir.join(llm_api_proxy::remote::relay_log::TUNNEL_LOG_FILE_NAME))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect()
}

/// A loopback `host:port` nothing listens on: a target the device cannot
/// reach, as a sandboxed relay cannot reach any non-provider host.
async fn closed_loopback_target() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(listener);
    addr
}

/// Decision Q104: every request the device relay refuses is logged on the
/// relay, with its target, route and reason: a `CONNECT` it cannot open
/// from the device (`remote_relay_tunnel_failed`) and a refusal it relays
/// from the remote proxy (the proxy's own code). The log is a file in the
/// launch's directory, the relay names each refusal on its stderr once the
/// agent has exited, and the proxy logs the refusal it answered too. Before
/// Q104 neither refusal left a line anywhere but the relay's stderr (the
/// agent's terminal), and the local one none at all: Claude Code reported
/// both only as `ERR_PROXY_TUNNEL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_relay_logs_every_refused_tunnel_with_its_host_and_reason() {
    let mut log = TestLog::new("device_relay_logs_every_refused_tunnel_with_its_host_and_reason");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let (_setup, proxy, ca_path, session) =
        proxy_with_session(work.path(), &provider, &mut log).await;
    let unreachable = closed_loopback_target().await;

    // ---- a target the device cannot reach ----
    let first = work.path().join("unreachable-target");
    std::fs::create_dir_all(&first).expect("dir");
    let run = run_relay(
        &first,
        &proxy,
        &ca_path,
        &session,
        VALID_TOKEN,
        &["--tunnel-target".to_string(), unreachable.to_string()],
        &mut log,
    )
    .await;
    log.check(
        run.report["tunnel"]["status_line"]
            .as_str()
            .is_some_and(|line| line.contains(" 502 ")),
        format!(
            "the relay refused the unreachable target 502: {}",
            run.report["tunnel"]
        ),
    );
    log.check(
        run.report["request"]["status"] == 200,
        format!("the provider request was served: {}", run.report["request"]),
    );
    let seen = provider.next_request(&mut log).await;
    log.check(
        seen.header_values("x-api-key") == vec![HOST_CLAUDE_KEY.to_string()],
        "the provider request carried the proxy host's key",
    );
    let out_dir = first.join("relay-out");
    let lines = tunnel_log(&out_dir);
    log.line(format!("tunnel log: {lines:?}"));
    let target = unreachable.to_string();
    log.check(
        lines.iter().any(|line| {
            line["method"] == "CONNECT"
                && line["target"] == target.as_str()
                && line["host"] == "127.0.0.1"
                && line["route"] == "device"
                && line["outcome"] == "refused"
                && line["status"] == 502
                && line["code"] == "remote_relay_tunnel_failed"
                && line["detail"].as_str().is_some_and(|detail| !detail.is_empty())
        }),
        "the tunnel log names the refused target, its route and its reason",
    );
    log.check(
        lines.iter().any(|line| {
            line["target"] == "api.anthropic.com:443"
                && line["route"] == "remote_proxy"
                && line["outcome"] == "tunnelled"
                && line["status"] == 200
        }),
        "the tunnel log names the provider tunnel too, as opened",
    );
    log.check(
        run.output.contains(&format!(
            "device relay: refused 1 request(s) the agent made: 127.0.0.1: 1 \
             remote_relay_tunnel_failed (Connection refused (ECONNREFUSED)); every tunnel is \
             logged in {}",
            out_dir.join(llm_api_proxy::remote::relay_log::TUNNEL_LOG_FILE_NAME).display()
        )),
        "once the agent exits, the relay names the refusal and the log on its stderr",
    );
    let log_text = std::fs::read_to_string(
        out_dir.join(llm_api_proxy::remote::relay_log::TUNNEL_LOG_FILE_NAME),
    )
    .unwrap_or_default();
    log.check(
        !log_text.contains(VALID_TOKEN) && !log_text.contains(&session),
        "the tunnel log carries neither the device token nor the capture session",
    );

    // ---- a refusal the remote proxy answers ----
    let second = work.path().join("unknown-session");
    std::fs::create_dir_all(&second).expect("dir");
    let bogus_session = "0190f1d2-3a4b-7c5d-8e6f-0123456789ab";
    let run = run_relay(
        &second,
        &proxy,
        &ca_path,
        bogus_session,
        VALID_TOKEN,
        &[],
        &mut log,
    )
    .await;
    log.check(
        run.report["request"]["status"] != 200,
        format!(
            "the provider request was refused: {}",
            run.report["request"]
        ),
    );
    let lines = tunnel_log(&second.join("relay-out"));
    log.line(format!("tunnel log: {lines:?}"));
    log.check(
        lines.iter().any(|line| {
            line["target"] == "api.anthropic.com:443"
                && line["route"] == "remote_proxy"
                && line["outcome"] == "refused"
                && line["status"] == 403
                && line["code"] == "remote_proxy_capture_session_rejected"
        }),
        "the relay logs the proxy's refusal with the proxy's code",
    );
    log.check(
        run.output
            .contains("api.anthropic.com: 1 remote_proxy_capture_session_rejected;"),
        "the relay names the proxy's refusal on its stderr",
    );
    log.check(
        proxy.output().contains("refused a request naming an unusable capture session"),
        "the proxy logs the refusal it answered",
    );
}

/// A TCP forwarder to the proxy on a port that refuses connections until
/// `delay` after the relay has written `launcher.json` (it is listening, and
/// its agent is starting), the way a proxy host's port refuses while its
/// listener restarts or the device's network reconnects.
struct LateForwarder {
    port: u16,
    accepted: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for LateForwarder {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl LateForwarder {
    async fn start(proxy: SocketAddr, launcher_json: PathBuf, delay: Duration) -> Self {
        let port = closed_loopback_target().await.port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = accepted.clone();
        let task = tokio::spawn(async move {
            while !launcher_json.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tokio::time::sleep(delay).await;
            let listener =
                TcpListener::bind(("127.0.0.1", port)).await.expect("bind the forwarder's port");
            while let Ok((mut device, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    if let Ok(mut upstream) = tokio::net::TcpStream::connect(proxy).await {
                        let _ = tokio::io::copy_bidirectional(&mut device, &mut upstream).await;
                    }
                });
            }
        });
        Self {
            port,
            accepted,
            task,
        }
    }
}

/// Decision Q112: a proxy whose port refuses connections for a moment while
/// the agent runs does not cost the agent its request. The relay's tunnel is
/// repeated within its own budget (250 ms, 500 ms, 1 s, 2 s) and opens once
/// the port answers, about a second after the relay started. Before Q112
/// the relay answered the agent's `CONNECT` `502`
/// (`remote_relay_proxy_unreachable`) on the first refused connection,
/// which Claude Code reports as `ERR_PROXY_TUNNEL`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_relay_rides_out_a_proxy_listener_that_is_down_for_a_moment() {
    let mut log = TestLog::new("device_relay_rides_out_a_proxy_listener_that_is_down_for_a_moment");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let (setup, proxy, ca_path, session) =
        proxy_with_session(work.path(), &provider, &mut log).await;
    let forwarder = LateForwarder::start(
        proxy.addr(),
        work.path().join("relay-out").join("launcher.json"),
        Duration::from_secs(1),
    )
    .await;

    let run = run_relay_on_port(
        work.path(),
        &proxy,
        forwarder.port,
        &ca_path,
        &session,
        VALID_TOKEN,
        &[],
        &mut log,
    )
    .await;

    log.check(
        run.report["request"]["status"] == 200,
        format!(
            "the probe's provider request was served once the port answered: {}",
            run.report["request"]
        ),
    );
    log.check(
        run.status.success(),
        "the relay exits with the probe's success",
    );
    // ---- vacuity guards: the request crossed the forwarder, after refusals ----
    log.check(
        forwarder.accepted.load(Ordering::SeqCst) >= 1,
        "the relay reached the proxy through the late forwarder",
    );
    log.check(
        run.output.contains("transient connection failure; retrying"),
        "the relay's first dials were refused and repeated",
    );
    let seen = provider.next_request(&mut log).await;
    log.check(
        seen.header_values("x-api-key") == vec![HOST_CLAUDE_KEY.to_string()],
        "the provider request carried the proxy host's key",
    );
    log.check(
        served_requests(&setup, &session) == 1,
        "the proxy served the request under the capture session",
    );
    let lines = tunnel_log(&work.path().join("relay-out"));
    log.line(format!("tunnel log: {lines:?}"));
    log.check(
        lines.iter().any(|line| {
            line["target"] == "api.anthropic.com:443"
                && line["route"] == "remote_proxy"
                && line["outcome"] == "tunnelled"
                && line["status"] == 200
        }),
        "the tunnel log records the provider tunnel as opened",
    );
    log.check(
        !lines.iter().any(|line| line["outcome"] == "refused"),
        "the tunnel log records no refusal",
    );
}

/// Decision Q104: the claude.ai connector requests Claude Code 2.1.312 makes
/// on a subscription login (`POST /api/artifacts/mcp`, `GET
/// /mcp-registry/v0/servers`, `GET /api/frame/contract/latest`) are served
/// through the relay and the proxy with the proxy host's credential, each on
/// a `CONNECT` of its own, while a neighbouring path is still refused and
/// logged with its host, method and path. Before Q104 the three were refused
/// `remote_proxy_path_refused`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_relay_serves_claude_subscription_connector_requests() {
    let mut log = TestLog::new("device_relay_serves_claude_subscription_connector_requests");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let (_setup, proxy, ca_path, session) =
        proxy_with_session(work.path(), &provider, &mut log).await;
    let served = [
        ("POST", "/api/artifacts/mcp"),
        ("GET", "/mcp-registry/v0/servers"),
        ("GET", "/api/frame/contract/latest"),
    ];
    let mut args: Vec<String> = Vec::new();
    for (method, path) in served.iter().chain([&("POST", "/api/artifacts/other")]) {
        args.push("--extra-request".to_string());
        args.push(format!("{method}:{path}"));
    }
    let run = run_relay(
        work.path(),
        &proxy,
        &ca_path,
        &session,
        VALID_TOKEN,
        &args,
        &mut log,
    )
    .await;
    log.check(
        run.report["request"]["status"] == 200,
        format!("/v1/messages was served: {}", run.report["request"]),
    );
    let extra = run.report["extra_requests"].as_array().cloned().unwrap_or_default();
    log.check(
        extra.len() == 4,
        format!("four connector requests were sent: {extra:?}"),
    );
    for (index, (method, path)) in served.iter().enumerate() {
        log.check(
            extra.get(index).is_some_and(|answer| {
                answer["method"] == *method && answer["path"] == *path && answer["status"] == 200
            }),
            format!("{method} {path} was served: {:?}", extra.get(index)),
        );
    }
    let refused = extra.get(3).cloned().unwrap_or_default();
    let body: Value =
        serde_json::from_str(refused["body"].as_str().unwrap_or_default()).unwrap_or_default();
    log.check(
        refused["status"] == 403
            && body["error"] == "remote_proxy_path_refused"
            && body["path"] == "/api/artifacts/other",
        format!("a neighbouring path is refused: {refused}"),
    );
    // What reached the provider: the inference request and the three
    // connector requests, each with the proxy host's credential.
    let mut targets = Vec::new();
    for _ in 0..4 {
        let seen = provider.next_request(&mut log).await;
        log.check(
            seen.header_values("x-api-key") == vec![HOST_CLAUDE_KEY.to_string()],
            format!("{} carried the proxy host's key", seen.request_line()),
        );
        targets.push(format!(
            "{} {}",
            seen.request_line().split_whitespace().next().unwrap_or_default(),
            seen.target()
        ));
    }
    sleep(Duration::from_millis(200)).await;
    let late: Vec<String> =
        provider.drain().iter().map(|seen| seen.request_line().to_string()).collect();
    log.check(
        late.is_empty(),
        format!("nothing else reached the provider: {late:?}"),
    );
    targets.sort();
    let mut expected: Vec<String> = served
        .iter()
        .map(|(method, path)| format!("{method} {path}"))
        .chain(["POST /v1/messages".to_string()])
        .collect();
    expected.sort();
    log.check(targets == expected, format!("the provider saw {targets:?}"));
    log.check(
        plain(&proxy.output()).lines().any(|line| {
            line.contains("path=/api/artifacts/other")
                && line.contains("method=POST")
                && line.contains("host=api.anthropic.com")
                && line.contains("remote_proxy_path_refused")
        }),
        "the proxy logs the refused path with its code",
    );
    let lines = tunnel_log(&work.path().join("relay-out"));
    log.check(
        lines
            .iter()
            .filter(|line| line["target"] == "api.anthropic.com:443" && line["status"] == 200)
            .count()
            == 5,
        format!("each request had a tunnel of its own, all opened: {lines:?}"),
    );
}

/// `text` without ANSI SGR sequences (the proxy's log is coloured).
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}
