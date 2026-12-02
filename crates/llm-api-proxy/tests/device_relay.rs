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

use ah_process_output::ReliableOutput;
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
    let launch = relay_command(
        work,
        proxy,
        port,
        ca_path,
        capture_session_id,
        token,
        probe_args,
        &[],
    );
    finish_relay(launch.spawn(), log).await
}

/// A relay launch that is built but not started ([`relay_command`]).
struct RelayCommand {
    command: Command,
    report_path: PathBuf,
    agent_dirs: Vec<PathBuf>,
    fifo: PathBuf,
}

/// A relay launch running in the background ([`RelayCommand::spawn`]).
struct RunningRelay {
    output: tokio::task::JoinHandle<std::io::Result<std::process::Output>>,
    report_path: PathBuf,
    agent_dirs: Vec<PathBuf>,
    fifo: PathBuf,
}

impl RelayCommand {
    /// Start the relay; [`finish_relay`] waits for it to exit.
    fn spawn(self) -> RunningRelay {
        let RelayCommand {
            mut command,
            report_path,
            agent_dirs,
            fifo,
        } = self;
        let output = tokio::task::spawn_blocking(move || {
            let output = command.reliable_output();
            drop(command);
            output
        });
        RunningRelay {
            output,
            report_path,
            agent_dirs,
            fifo,
        }
    }
}

/// The `raw-tls-mitm-launch --remote-proxy` command [`run_relay_on_port`]
/// runs, with `relay_args` before the `--`.
#[allow(clippy::too_many_arguments)]
fn relay_command(
    work: &Path,
    proxy: &ProxyProcess,
    port: u16,
    ca_path: &Path,
    capture_session_id: &str,
    token: &str,
    probe_args: &[String],
    relay_args: &[std::ffi::OsString],
) -> RelayCommand {
    let report_path = work.join("agent-home").join("probe-report.json");
    relay_command_for_agent(
        work,
        proxy,
        port,
        ca_path,
        capture_session_id,
        token,
        relay_args,
        |fifo| {
            let mut agent: Vec<std::ffi::OsString> = vec![
                env!("CARGO_BIN_EXE_remote-proxy-probe-agent").into(),
                "--report".into(),
                report_path.clone().into(),
                "--check-path".into(),
                fifo.into(),
            ];
            agent.extend(probe_args.iter().map(Into::into));
            agent
        },
    )
}

/// [`relay_command`] with the agent's argv built by `agent` from the
/// credential FIFO's path, in place of the probe agent.
#[allow(clippy::too_many_arguments)]
fn relay_command_for_agent(
    work: &Path,
    proxy: &ProxyProcess,
    port: u16,
    ca_path: &Path,
    capture_session_id: &str,
    token: &str,
    relay_args: &[std::ffi::OsString],
    agent: impl FnOnce(&Path) -> Vec<std::ffi::OsString>,
) -> RelayCommand {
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
        .args(relay_args)
        .arg("--")
        .args(agent(&fifo))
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
    RelayCommand {
        command,
        report_path,
        agent_dirs: vec![home, cwd, out_dir],
        fifo,
    }
}

/// Wait for a relay launch to exit, and read the probe's report.
async fn finish_relay(running: RunningRelay, log: &mut TestLog) -> RelayRun {
    let RunningRelay {
        output,
        report_path,
        agent_dirs,
        fifo,
    } = running;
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
        agent_dirs,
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

/// The `/tmp` cleaner leaves a running launch's CA copy alone (issue
/// `2026-11-30-the-tmp-cleaner-deletes-a-live-sessions-proxy-ca-file-ten-days-after-its-launch`).
/// The agent is a shell script. It ages the file its `NODE_EXTRA_CA_CERTS`
/// names, and that file's directory, to 30 days old. Then it runs the real
/// `systemd-tmpfiles --clean` with a ten-day rule over the whole scratch
/// tree, and records whether the file survived. A 30-day-old file in a
/// sibling directory nobody holds is the control: the cleaner removes it, so
/// it did run. Linux only, and only where `systemd-tmpfiles` is installed;
/// `capture_dir`'s unit tests cover the lock itself everywhere.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tmp_cleaner_leaves_a_running_launchs_ca_copy_alone() {
    let mut log = TestLog::new("the_tmp_cleaner_leaves_a_running_launchs_ca_copy_alone");
    let Some(tmpfiles) = systemd_tmpfiles() else {
        log.line("systemd-tmpfiles is not installed here; capture_dir's lock tests cover this");
        return;
    };
    let work = tempfile::tempdir().expect("tempdir");
    let results = tempfile::tempdir().expect("tempdir");
    let provider = ProviderSim::start(work.path()).await;
    let (_setup, proxy, ca_path, session) =
        proxy_with_session(work.path(), &provider, &mut log).await;

    // The control: as old as the aged CA copy, in a directory no launch holds.
    let control = work.path().join("unheld-launch").join("remote-proxy-ca.pem");
    std::fs::create_dir_all(control.parent().expect("parent")).expect("mkdir");
    std::fs::write(&control, "stale").expect("write");
    let month_ago = std::time::SystemTime::now() - Duration::from_secs(30 * 86_400);
    for path in [&control, &control.parent().expect("parent").to_path_buf()] {
        std::fs::File::open(path).expect("open").set_modified(month_ago).expect("age");
    }
    // Modification times alone: the script cannot set a change time back.
    let rules = results.path().join("rules.conf");
    std::fs::write(
        &rules,
        format!("d {} - - - mM:10d\n", work.path().display()),
    )
    .expect("rules");
    let verdict = results.path().join("verdict");
    let script = r#"ca="$NODE_EXTRA_CA_CERTS"
[ -n "$ca" ] || { echo no-ca-variable > "$3"; exit 0; }
touch -m -d '30 days ago' "$ca" "$(dirname "$ca")"
"$1" --clean "$2" || { echo cleaner-failed > "$3"; exit 0; }
if [ -e "$ca" ]; then echo "kept $ca"; else echo "gone $ca"; fi > "$3"
if [ -e "$4" ]; then echo control-kept; else echo control-gone; fi >> "$3""#;
    let launch = relay_command_for_agent(
        work.path(),
        &proxy,
        proxy.addr().port(),
        &ca_path,
        &session,
        VALID_TOKEN,
        &[],
        |_fifo| {
            vec![
                "sh".into(),
                "-c".into(),
                script.into(),
                "sh".into(),
                tmpfiles.clone().into(),
                rules.clone().into(),
                verdict.clone().into(),
                control.clone().into(),
            ]
        },
    );
    let run = finish_relay(launch.spawn(), &mut log).await;
    log.check(
        run.status.success(),
        format!("the launch exited 0: {}", run.output),
    );

    let verdict = std::fs::read_to_string(&verdict).unwrap_or_default();
    log.line(format!("verdict: {verdict}"));
    log.check(
        verdict.lines().any(|line| line == "control-gone"),
        format!("vacuity guard: the cleaner removed the unheld 30-day-old file: {verdict:?}"),
    );
    let out_dir = work.path().join("relay-out");
    let expected = out_dir.join(relay::REMOTE_CA_FILE_NAME);
    log.check(
        verdict.lines().next() == Some(format!("kept {}", expected.display()).as_str()),
        format!(
            "the agent's NODE_EXTRA_CA_CERTS is the launch's CA copy, and it survived the \
             cleaner while the launch ran: {verdict:?}"
        ),
    );
}

/// `systemd-tmpfiles` on `PATH`, else where NixOS and other distributions
/// install it.
#[cfg(target_os = "linux")]
fn systemd_tmpfiles() -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default();
    on_path
        .into_iter()
        .chain(["/run/current-system/sw/bin", "/usr/bin", "/bin"].map(PathBuf::from))
        .map(|dir| dir.join("systemd-tmpfiles"))
        .find(|candidate| candidate.is_file())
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

/// Wait until `path` exists, or fail the test after [`STEP_TIMEOUT`].
async fn wait_for_file(path: &Path, what: &str, log: &mut TestLog) {
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    while !path.exists() {
        if tokio::time::Instant::now() > deadline {
            log.fail(format!("{what}: {} did not appear", path.display()));
        }
        sleep(Duration::from_millis(20)).await;
    }
}

/// Steps 1-3 of the closed-capture-session scenarios, run.
struct ClosedMidSession {
    setup: ProxySetup,
    proxy: ProxyProcess,
    /// The launch's session, which the proxy closed.
    first: String,
    running: RunningRelay,
    release: PathBuf,
}

/// Steps 1-3 of the scenario of
/// [`device_relay_reopens_a_capture_session_the_proxy_closed_mid_session`]:
/// a proxy allowing one capture session per device, session A opened with
/// the launch's request, the relay (handed `relay_request` as its
/// capture-session request) and the held agent started on A, and A closed
/// by the proxy while the agent runs. The agent sends its two requests once
/// [`ClosedMidSession::release`] exists.
async fn closed_mid_session(
    work: &Path,
    provider: &ProviderSim,
    relay_request: &Value,
    log: &mut TestLog,
) -> ClosedMidSession {
    let mut setup = ProxySetup::new(work).await.with_provider(provider);
    // One session per device, so step 3 can close the relay's session.
    setup
        .extra_args
        .extend(["--capture-sessions-per-device".to_string(), "1".to_string()]);
    let proxy = setup.start(log, "reopen").await;
    let ca_path = setup.state_dir.join("ca.pem");
    let ca_pem = setup.ca_pem();

    // ---- 1. the launch's capture session, opened as `ah` opens it ----
    let opened = open_capture_session(proxy.addr(), &ca_pem, VALID_TOKEN, &launch_request()).await;
    log.check(
        opened.status == 201,
        format!("capture session A opened: {}", opened.body_text()),
    );
    let first = capture_session_id(&opened);
    let request_file = work.join("capture-session-request.json");
    // Written as `ah` writes it.
    let replay = relay::CaptureSessionReplay::new(relay_request, None)
        .and_then(|replay| replay.to_file_bytes())
        .expect("the capture-session replay");
    std::fs::write(&request_file, replay).expect("write the replay");

    // ---- 2. the relay and the agent, held before its first request ----
    let ready = work.join("probe-ready");
    let release = work.join("probe-release");
    let probe_args = [
        "--ready-file".to_string(),
        ready.display().to_string(),
        "--wait-for".to_string(),
        release.display().to_string(),
        "--extra-request".to_string(),
        "POST:/v1/messages".to_string(),
    ];
    let running = relay_command(
        work,
        &proxy,
        proxy.addr().port(),
        &ca_path,
        &first,
        VALID_TOKEN,
        &probe_args,
        &[
            "--remote-proxy-capture-session-request".into(),
            request_file.into(),
        ],
    )
    .spawn();
    wait_for_file(&ready, "the agent started", log).await;

    // ---- 3. the proxy closes A while the agent runs ----
    let other = open_capture_session(
        proxy.addr(),
        &ca_pem,
        VALID_TOKEN,
        &serde_json::json!({ "ah_session_id": "another-launch", "agent": "claude" }),
    )
    .await;
    log.check(
        other.status == 201,
        format!("the second session opened: {}", other.body_text()),
    );
    log.check(
        setup
            .state_dir
            .join("capture-sessions")
            .join(&first)
            .join("session.closed.json")
            .exists(),
        "the proxy closed session A",
    );
    ClosedMidSession {
        setup,
        proxy,
        first,
        running,
        release,
    }
}

/// The capture-session request of the scenario's launch.
fn launch_request() -> Value {
    serde_json::json!({ "ah_session_id": "relay-reopen-session", "agent": "claude" })
}

/// Regression for the fleet incident of 2026-11-06: the remote proxy closed
/// the capture sessions of running relays (its device-token revalidation
/// failed and closed every session of the token), and each relay kept
/// presenting the closed session, so every later `CONNECT` was answered
/// `403` `remote_proxy_capture_session_expired` and the agent saw only
/// `ERR_PROXY_TUNNEL` until it was restarted.
///
/// Scenario, in order, with the real `serve-remote`, the real relay and the
/// probe agent as its child:
///
/// 1. the proxy allows one capture session per device, and `ah`'s side
///    (this test) opens session A for the launch, as `ah` does;
/// 2. the relay starts on A, and the agent starts and waits;
/// 3. the proxy closes A while the agent runs: the same device opens
///    another session, which evicts A (`session.closed.json`), the same
///    closing path revalidation takes;
/// 4. the agent sends its provider request and then a second one, each on
///    a `CONNECT` of its own.
///
/// Expected: both requests are served. The relay re-registers once (one
/// `capture_session_reopened` line in its tunnel log, naming A and the new
/// session B), retries the refused tunnel under B, and opens the second
/// tunnel under B without asking again; B is the same AH session and
/// agent as A. Before LRC-AREQ5 the relay answered both `403`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_relay_reopens_a_capture_session_the_proxy_closed_mid_session() {
    let mut log =
        TestLog::new("device_relay_reopens_a_capture_session_the_proxy_closed_mid_session");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let ClosedMidSession {
        setup,
        proxy: _proxy,
        first,
        running,
        release,
    } = closed_mid_session(work.path(), &provider, &launch_request(), &mut log).await;
    let sessions_dir = setup.state_dir.join("capture-sessions");

    // ---- 4. the agent's requests, after the close ----
    std::fs::write(&release, b"go").expect("release the agent");
    let run = finish_relay(running, &mut log).await;
    log.check(
        run.report["request"]["status"] == 200,
        format!(
            "the agent's first request after the close was served: {}",
            run.report["request"]
        ),
    );
    log.check(
        run.report["extra_requests"][0]["status"] == 200,
        format!(
            "its next request was served too: {}",
            run.report["extra_requests"]
        ),
    );
    for _ in 0..2 {
        let seen = provider.next_request(&mut log).await;
        log.check(
            seen.header_values("x-api-key") == vec![HOST_CLAUDE_KEY.to_string()],
            "the provider saw the proxy host's key",
        );
    }

    // The re-registration: once, recorded, and bound like A.
    let out_dir = work.path().join("relay-out");
    let lines = tunnel_log(&out_dir);
    log.line(format!("tunnel log: {lines:?}"));
    let reopened: Vec<&Value> = lines
        .iter()
        .filter(|line| line["outcome"] == "capture_session_reopened")
        .collect();
    log.check(
        reopened.len() == 1,
        format!("the relay re-registered exactly once: {reopened:?}"),
    );
    let reopened = reopened[0];
    log.check(
        reopened["previous_capture_session_id"] == first.as_str()
            && reopened["code"] == "remote_proxy_capture_session_expired"
            && reopened["status"] == 201,
        format!("the line names A and the refusal that triggered it: {reopened}"),
    );
    let second = reopened["capture_session_id"].as_str().unwrap_or_default().to_string();
    log.check(
        !second.is_empty() && second != first,
        format!("the line names the new session B: {second}"),
    );
    let record: Value = serde_json::from_str(
        &std::fs::read_to_string(sessions_dir.join(&second).join("session.json"))
            .unwrap_or_default(),
    )
    .unwrap_or(Value::Null);
    log.check(
        record["ah_session_id"] == "relay-reopen-session" && record["agent"] == "claude",
        format!("B is the same AH session and agent as A: {record}"),
    );
    log.check(
        served_requests(&setup, &second) == 2 && served_requests(&setup, &first) == 0,
        "both requests were served under B, none under A",
    );
    log.check(
        lines
            .iter()
            .filter(|line| line["target"] == "api.anthropic.com:443" && line["status"] == 200)
            .count()
            == 2,
        "the tunnel log names both provider tunnels as opened",
    );
    log.check(
        !lines.iter().any(|line| {
            line["code"] == "remote_proxy_capture_session_expired" && line["outcome"] == "refused"
        }),
        "no refusal reached the agent",
    );

    // Secret hygiene: the re-registration put the token nowhere the agent
    // can read, and not in the relay's output.
    for file in files_under(&run.agent_dirs) {
        let text = std::fs::read(&file).unwrap_or_default();
        log.check(
            !String::from_utf8_lossy(&text).contains(VALID_TOKEN),
            format!("{} does not hold the device token", file.display()),
        );
    }
    log.check(
        !run.output.contains(VALID_TOKEN),
        "the relay's output does not hold the device token",
    );
}

/// The bounds of LRC-AREQ5 (`specs/LLM-Request-Capture.md`): when the proxy
/// refuses the relay's capture-session request, every tunnel refused until
/// the relay's next request gets that refusal (decision Q118: here
/// `remote_proxy_account_not_found`, which names why no session opens,
/// rather than the closed session's `remote_proxy_capture_session_expired`),
/// and the relay sends no second request within
/// `relay::CAPTURE_SESSION_REOPEN_INTERVAL` however many tunnels are refused.
///
/// The scenario of
/// [`device_relay_reopens_a_capture_session_the_proxy_closed_mid_session`],
/// with a relay whose capture-session request names an account the proxy
/// host does not have (`403` `remote_proxy_account_not_found`), the same
/// answer the proxy gives a request it will never serve.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_relay_passes_the_refusal_on_when_no_new_capture_session_opens() {
    let mut log =
        TestLog::new("device_relay_passes_the_refusal_on_when_no_new_capture_session_opens");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let unservable = serde_json::json!({
        "ah_session_id": "relay-reopen-session",
        "agent": "claude",
        "account": "no-such-account",
    });
    let scenario = closed_mid_session(work.path(), &provider, &unservable, &mut log).await;
    std::fs::write(&scenario.release, b"go").expect("release the agent");
    let run = finish_relay(scenario.running, &mut log).await;

    for (what, attempt) in [
        ("first", &run.report["attempts"][0]),
        ("second", &run.report["extra_requests"][0]),
    ] {
        let text = attempt.to_string();
        log.check(
            text.contains("403"),
            format!("the agent's {what} request got the proxy's 403: {attempt}"),
        );
    }
    log.check(provider.drain().is_empty(), "nothing reached the provider");
    let lines = tunnel_log(&work.path().join("relay-out"));
    log.line(format!("tunnel log: {lines:?}"));
    let requests: Vec<&Value> = lines
        .iter()
        .filter(|line| {
            line["outcome"]
                .as_str()
                .is_some_and(|outcome| outcome.starts_with("capture_session_reopen"))
        })
        .collect();
    log.check(
        requests.len() == 1
            && requests[0]["outcome"] == "capture_session_reopen_failed"
            && requests[0]["status"] == 403
            && requests[0]["previous_capture_session_id"] == scenario.first.as_str()
            && requests[0]["capture_session_id"].is_null()
            && requests[0]["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("remote_proxy_account_not_found")),
        format!("one capture-session request, recorded as refused: {requests:?}"),
    );
    log.check(
        lines
            .iter()
            .filter(|line| {
                line["target"] == "api.anthropic.com:443"
                    && line["outcome"] == "refused"
                    && line["status"] == 403
                    && line["code"] == "remote_proxy_account_not_found"
            })
            .count()
            == 2
            && !lines.iter().any(|line| {
                line["outcome"] == "refused"
                    && line["code"] == "remote_proxy_capture_session_expired"
            }),
        "both tunnels are logged with the refusal of the relay's request (Q118)",
    );
    let sessions = std::fs::read_dir(scenario.setup.state_dir.join("capture-sessions"))
        .map(|entries| entries.count())
        .unwrap_or(0);
    log.check(
        sessions == 2,
        format!(
            "the proxy issued no session to the relay (A and the evicting one only): {sessions}"
        ),
    );

    // A new launch while the proxy holds this device's closed session (the
    // state of 2026-11-07, when fresh `ai --ah-lite` launches were reported
    // to hang): its capture session is issued at once, and its agent is
    // served.
    let started = std::time::Instant::now();
    let fresh = open_capture_session(
        scenario.proxy.addr(),
        &scenario.setup.ca_pem(),
        VALID_TOKEN,
        &launch_request(),
    )
    .await;
    log.check(
        fresh.status == 201 && started.elapsed() < Duration::from_secs(5),
        format!(
            "a new launch's capture session is issued in {:?}: {} {}",
            started.elapsed(),
            fresh.status,
            fresh.body_text()
        ),
    );
    let relaunch = work.path().join("relaunch");
    std::fs::create_dir_all(&relaunch).expect("relaunch dir");
    let run = run_relay(
        &relaunch,
        &scenario.proxy,
        &scenario.setup.state_dir.join("ca.pem"),
        &capture_session_id(&fresh),
        VALID_TOKEN,
        &[],
        &mut log,
    )
    .await;
    log.check(
        run.report["request"]["status"] == 200,
        format!(
            "the new launch's agent is served: {}",
            run.report["request"]
        ),
    );
}

/// One provider request through the relay at `relay`, on a `CONNECT` of its
/// own, as an agent sends it: the `CONNECT`'s status, and the provider's
/// answer when the tunnel opened.
async fn request_through_relay(relay: SocketAddr, ca_pem: &str) -> (u16, Option<u16>) {
    let mut stream = TcpStream::connect(relay).await.expect("connect to the relay");
    let connect =
        format!("CONNECT {PROVIDER_HOST}:443 HTTP/1.1\r\nHost: {PROVIDER_HOST}:443\r\n\r\n");
    stream.write_all(connect.as_bytes()).await.expect("send CONNECT");
    let mut head = Vec::new();
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") && head.len() < 16 * 1024 {
        match timeout(STEP_TIMEOUT, stream.read(&mut byte)).await {
            Ok(Ok(1)) => head.push(byte[0]),
            _ => break,
        }
    }
    let status = String::from_utf8_lossy(&head)
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    if status != 200 {
        return (status, None);
    }
    let mut tls = tunnel_tls(stream, ca_pem, PROVIDER_HOST).await.expect("TLS in the tunnel");
    let response = exchange(&mut tls, intercepted_post("{}").as_bytes()).await;
    (status, Some(response.status))
}

/// LRC-AREQ5's single flight and the traffic report across a replacement,
/// with the relay in process (`DeviceRelay`, as `ah` runs a guest's) in
/// front of the real `serve-remote`:
///
/// 1. one request is served under session A;
/// 2. the proxy closes A (the same device opens another session past the
///    cap of one);
/// 3. five tunnels are opened at once: all five are served, under one new
///    session B, after one capture-session request;
/// 4. the relay's traffic report (the reporter the relay runs for the
///    recorder) delivers A's one record as A's final batch, declares B, and
///    delivers B's five records.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn device_relay_opens_one_new_session_for_tunnels_refused_together() {
    use ah_rest_api_contract::llm_traffic_sources::TrafficSourceEvent;
    use llm_api_proxy::notification_socket::ExpectedEventRequest;
    use llm_api_proxy::remote::relay::{
        CaptureSessionReplay, DeviceRelay, RelayCredential, RelayTarget,
    };
    use llm_api_proxy::remote::traffic_report::TrafficReporter;

    let mut log = TestLog::new("device_relay_opens_one_new_session_for_tunnels_refused_together");
    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let mut setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    setup
        .extra_args
        .extend(["--capture-sessions-per-device".to_string(), "1".to_string()]);
    let proxy = setup.start(&mut log, "single-flight").await;
    let ca_pem = setup.ca_pem();
    let opened = open_capture_session(proxy.addr(), &ca_pem, VALID_TOKEN, &launch_request()).await;
    log.check(opened.status == 201, "capture session A opened");
    let first = capture_session_id(&opened);

    let credential = RelayCredential::new(first.clone(), VALID_TOKEN.to_string())
        .expect("credential")
        .with_capture_session_replay(
            CaptureSessionReplay::new(&launch_request(), None).expect("replay"),
        );
    let url = ah_config_types::llm_proxy::LlmProxyUrl::parse(&format!(
        "https://{PUBLIC_NAME}:{}",
        proxy.addr().port()
    ))
    .expect("proxy URL");
    let relay = DeviceRelay::bind(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        RelayTarget {
            url,
            ca_pem: ca_pem.clone(),
            credential,
            dial: None,
        },
        &[] as &[&str],
    )
    .await
    .expect("bind the relay");
    let relay_log = relay.tunnel_log();
    relay_log
        .open_file(&work.path().join(llm_api_proxy::remote::relay_log::TUNNEL_LOG_FILE_NAME))
        .expect("tunnel log file");
    let reader = relay.capture_records_reader().expect("records reader");
    let relay_addr = relay.local_addr().expect("relay address");
    let _relay = relay.spawn().expect("serve the relay");

    // ---- 1. served under A ----
    log.check(
        request_through_relay(relay_addr, &ca_pem).await == (200, Some(200)),
        "the first request is served under A",
    );
    provider.next_request(&mut log).await;

    // ---- 2. the proxy closes A ----
    let other = open_capture_session(
        proxy.addr(),
        &ca_pem,
        VALID_TOKEN,
        &serde_json::json!({ "ah_session_id": "another-launch", "agent": "claude" }),
    )
    .await;
    log.check(other.status == 201, "the evicting session opened");

    // ---- 3. five tunnels at once ----
    let answers =
        futures::future::join_all((0..5).map(|_| request_through_relay(relay_addr, &ca_pem))).await;
    log.check(
        answers.iter().all(|answer| *answer == (200, Some(200))),
        format!("all five tunnels were served: {answers:?}"),
    );
    let lines = tunnel_log(work.path());
    let reopened: Vec<&Value> = lines
        .iter()
        .filter(|line| line["outcome"] == "capture_session_reopened")
        .collect();
    log.check(
        reopened.len() == 1 && reopened[0]["previous_capture_session_id"] == first.as_str(),
        format!("one capture-session request served all five: {lines:?}"),
    );
    let second = reopened[0]["capture_session_id"].as_str().unwrap_or_default().to_string();
    log.check(
        served_requests(&setup, &first) == 1 && served_requests(&setup, &second) == 5,
        "one request under A, five under B",
    );

    // ---- 4. the traffic report follows A to B ----
    let (tx, mut rx) = tokio::sync::broadcast::channel(256);
    let mut reporter = TrafficReporter::new(
        tx,
        Some(reader),
        std::sync::Arc::clone(&relay_log),
        first.clone(),
        format!("https://{PUBLIC_NAME}:{}", proxy.addr().port()),
    );
    reporter.report(true).await;
    let mut events = Vec::new();
    while let Ok(ExpectedEventRequest::TrafficSourceRecords(data)) = rx.try_recv() {
        let event = TrafficSourceEvent::event_from_wire(&data.kind, &data.payload, None, 0)
            .unwrap_or_else(|| log.fail("an undecodable traffic record"));
        events.push(TrafficSourceEvent::from_event(&event).expect("decodes"));
    }
    log.line(format!("traffic records: {events:?}"));
    let records_of = |id: &str| -> (usize, bool) {
        let batches: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                TrafficSourceEvent::ProxyRequests(batch) if batch.capture_session_id == id => {
                    Some(batch)
                }
                _ => None,
            })
            .collect();
        (
            batches.iter().map(|batch| batch.records.len()).sum(),
            batches.last().is_some_and(|batch| batch.is_final),
        )
    };
    log.check(
        records_of(&first) == (1, true),
        format!("A's one record, in a final batch: {:?}", records_of(&first)),
    );
    log.check(
        records_of(&second) == (5, true),
        format!("B's five records: {:?}", records_of(&second)),
    );
    log.check(
        events.iter().any(|event| matches!(
            event,
            TrafficSourceEvent::Sources(declaration)
                if declaration.proxy_capture.as_ref().is_some_and(|proxy| proxy.capture_session_id == second)
        )),
        "B is declared as a proxy capture source",
    );
}

/// On Linux and macOS a stop sent to the device relay reaches the agent, as it
/// does for the local launch: a launch that shares the agent's terminal
/// (`--inherit-child-stdio`) must look to its caller like the uncaptured
/// launch, in which the agent replaces the launcher, so a session stop ends
/// the agent (`specs/LLM-Request-Capture.md` § "When capture runs").
///
/// The agent is a shell that traps `SIGTERM`, notes it in a file and exits 0.
/// The test sends `SIGTERM` to the relay's PID only. The relay must pass it
/// on, wait for the agent, and exit with the agent's code; and the agent must
/// not outlive it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn device_relay_passes_a_stop_on_to_the_agent_and_exits_with_its_code() {
    let mut log =
        TestLog::new("device_relay_passes_a_stop_on_to_the_agent_and_exits_with_its_code");
    let work = tempfile::tempdir().expect("tempdir");
    let provider = ProviderSim::start(work.path()).await;
    let (_setup, proxy, ca_path, session) =
        proxy_with_session(work.path(), &provider, &mut log).await;

    let ready = work.path().join("agent.pid");
    let stopped = work.path().join("agent-got-sigterm");
    let script = format!(
        "trap 'touch {stopped}; exit 0' TERM; echo $$ > {ready}.tmp; mv {ready}.tmp {ready}; \
         while :; do sleep 0.05; done",
        stopped = stopped.display(),
        ready = ready.display(),
    );
    let RelayCommand { mut command, .. } = relay_command_for_agent(
        work.path(),
        &proxy,
        proxy.addr().port(),
        &ca_path,
        &session,
        VALID_TOKEN,
        &["--inherit-child-stdio".into()],
        |_| vec!["sh".into(), "-c".into(), script.into()],
    );
    // The relay that shares the agent's terminal logs to a file: keep it in
    // the test's directory, not the user's standard log. Its stdio, which the
    // agent shares, goes to files rather than pipes: an agent left behind
    // would hold a pipe open, and reading it to the end would never return.
    let stdout_path = work.path().join("relay.stdout");
    let stderr_path = work.path().join("relay.stderr");
    command
        .env(ah_logging::AH_LOG_FILE_ENV, work.path().join("relay.log"))
        .stdout(std::fs::File::create(&stdout_path).expect("stdout file"))
        .stderr(std::fs::File::create(&stderr_path).expect("stderr file"));
    let mut relay = command.spawn().expect("start the relay");
    let relay_pid = relay.id() as libc::pid_t;

    // The agent is running and has its trap set.
    let deadline = std::time::Instant::now() + RELAY_DEADLINE;
    let agent_pid: libc::pid_t = loop {
        if let Some(pid) =
            std::fs::read_to_string(&ready).ok().and_then(|text| text.trim().parse().ok())
        {
            break pid;
        }
        if std::time::Instant::now() > deadline {
            // Nothing is left running: an agent started meanwhile dies with
            // the relay (its parent-death signal).
            let _ = relay.kill();
            let _ = relay.wait();
            log.fail("the agent never started");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    log.line(format!("relay {relay_pid}, agent {agent_pid}"));

    // SAFETY: a plain signal to the relay this test started.
    unsafe { libc::kill(relay_pid, libc::SIGTERM) };
    // Polled rather than waited for on a blocking thread, so a relay that
    // never exits fails the test at the deadline instead of holding the
    // runtime's shutdown.
    let status = loop {
        if let Some(status) = relay.try_wait().expect("poll the relay") {
            break status;
        }
        if std::time::Instant::now() > deadline {
            // SAFETY: the agent and the relay this test started, by PID.
            unsafe {
                libc::kill(agent_pid, libc::SIGKILL);
                libc::kill(relay_pid, libc::SIGKILL);
            }
            let _ = relay.wait();
            log.fail("the relay did not exit after SIGTERM");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    log.line(format!(
        "relay exited {status}; stdout:\n{}\nstderr:\n{}",
        std::fs::read_to_string(&stdout_path).unwrap_or_default(),
        std::fs::read_to_string(&stderr_path).unwrap_or_default(),
    ));

    // Whatever the outcome, no agent is left behind by this test. An agent
    // that died with the relay is re-parented and reaped; give that a moment
    // (on Linux a zombie does not count; macOS has no /proc to tell one).
    let probe_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let agent_alive = loop {
        // SAFETY: `kill(pid, 0)` only probes; the PID is the agent's own report.
        let alive = unsafe { libc::kill(agent_pid, 0) } == 0
            && (cfg!(not(target_os = "linux"))
                || std::fs::read_to_string(format!("/proc/{agent_pid}/stat"))
                    .is_ok_and(|stat| !stat.contains(") Z ")));
        if !alive || std::time::Instant::now() > probe_deadline {
            break alive;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    if agent_alive {
        // SAFETY: the agent this test started, by the PID it reported.
        unsafe { libc::kill(agent_pid, libc::SIGKILL) };
    }

    log.check(
        stopped.exists(),
        "the agent received the SIGTERM sent to the relay",
    );
    log.check(
        status.code() == Some(0),
        format!("the relay waited for the agent and exited with its code 0: {status}"),
    );
    log.check(!agent_alive, "the agent did not outlive the relay");
}
