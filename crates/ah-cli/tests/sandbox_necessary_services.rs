// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The necessary services of a session in the Linux local sandbox
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §7, "Necessary
//! services"): its upstream LLM and the REST server are reachable from inside
//! the sandbox, each as exactly that service, and nothing else of the host's
//! loopback is.
//!
//! One cell, measured from inside a real sandbox (user, mount, PID and network
//! namespaces, a slirp4netns uplink restricted by the deny-by-default egress
//! allowlist, as an `ah agent start` launch has by default), configured with
//! the launcher's own functions:
//!
//! - **The upstream LLM.** A capture route whose upstream is on the host's
//!   loopback (`api.anthropic.com=http://127.0.0.1:<port>`, a local LLM proxy
//!   or a test's scenario server) is rewritten by
//!   `sandbox_capture_route_access`, and its port named as a host-loopback
//!   exception. A request to the rewritten upstream reaches the host service.
//! - **The REST server.** `sandbox_daemon_session_access` and
//!   `sandbox_sdk_base_url` give the session the real REST application's
//!   token-only session listener as `AH_SDK_BASE_URL`. An unauthenticated
//!   `GET …/sdk` there is refused (`401`); the same request with the session's
//!   own session-launch SDK token, minted by the production function, is
//!   answered (`200`).
//! - **What stays closed.** The REST server's main port, which serves its
//!   other routes without authentication (checked from the host as the
//!   control), and an unrelated host-loopback service are not reachable.
//!
//! A second cell measures the session's telemetry
//! (`specs/OpenTelemetry-Observability-Export.md` § "Exporter Lifecycle",
//! "Telemetry from inside a sandbox"): the configured OTLP collector, on the
//! host's loopback, is **not** a necessary service. The capture wrapper's
//! exporter, installed inside the sandbox from the environment
//! `carry_session_telemetry` gives it exactly as `llm-api-proxy
//! raw-tls-mitm-launch` installs it (`ProxyTelemetry::install_from_env_or_log`),
//! exports its LLM span to the session listener's telemetry ingest,
//! authenticated as the session, and the REST server forwards it to the
//! session's own collector (an organization database layer names it), with
//! the session's trace context and `ah.session_id`. From the same sandbox an
//! unauthenticated ingest call is refused (`401`) and the collector's port is
//! unreachable, at the slirp host address and at the sandbox's loopback.
//!
//! The sandbox runs in a child process (this binary run again, the ignored
//! [`necessary_services_sandbox_child`] and [`telemetry_relay_sandbox_child`]):
//! the parent holds the REST server's runtime threads, and the sandbox is
//! entered from a single-threaded process, as `ah agent start` enters it. The
//! telemetry cell's sandboxed workload is this binary once more
//! ([`telemetry_relay_exporter_child`]), standing in for the wrapper process.
//!
//! **Mocks, and why.** The upstream LLM is a plain loopback HTTP responder:
//! what is measured is that the sandbox reaches a host-loopback service at a
//! route's port, not anything a provider says. The collector is
//! `ah_otel::test_support::OtlpHttpReceiver`, an in-process OTLP/HTTP
//! receiver: what is asserted is what a collector receives. The span is
//! emitted by the capture wrapper's own telemetry type rather than by a whole
//! `raw-tls-mitm-launch` run, because the export path, not the MITM, is what
//! is measured; the M5 verification (`ah-rest-server`'s `verification`) runs
//! the whole wrapper. Everything else is real: the REST application and its
//! session listener, the token issuer, the session store and configuration
//! resolution, the exporters, the sandbox and its slirp uplink and nftables
//! rules.

#![cfg(target_os = "linux")]

#[path = "../../sandbox-core/tests/support/scratch_user_env.rs"]
mod scratch_user_env;

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use ah_process_output::ReliableOutput;
use ah_rest_server::data_auth::{SESSION_TOKEN_ENV, SESSION_URL_ENV};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};

/// The child's name, for re-running this binary.
const CHILD: &str = "necessary_services_sandbox_child";
/// What the stand-in upstream answers, so the probe knows it reached it.
const UPSTREAM_MARKER: &str = "necessary-services-upstream";

/// Environment of the child (all set by the parent).
const ENV_WRAPPER_ARGS: &str = "NS_TEST_WRAPPER_ARGS";
const ENV_LAUNCH_SDK_BASE_URL: &str = "NS_TEST_LAUNCH_SDK_BASE_URL";
const ENV_SDK_TOKEN: &str = "NS_TEST_SDK_TOKEN";
const ENV_MAIN_PORT: &str = "NS_TEST_MAIN_PORT";
const ENV_OTHER_PORT: &str = "NS_TEST_OTHER_PORT";
const ENV_OUT: &str = "NS_TEST_OUT";

/// The separator of [`ENV_WRAPPER_ARGS`] (a unit separator: no argument
/// contains it).
const ARG_SEPARATOR: char = '\u{1f}';

/// The probe the sandboxed workload runs. Each line of its report is
/// `name=value`.
const PROBE: &str = r#"
import os, socket, urllib.request, urllib.error
out = open(os.environ["NS_TEST_OUT"], "w")
def report(name, value):
    out.write(name + "=" + str(value) + "\n"); out.flush()
direct = urllib.request.build_opener(urllib.request.ProxyHandler({}))
def get(url, headers=None):
    try:
        with direct.open(urllib.request.Request(url, headers=headers or {}), timeout=10) as r:
            return r.status, r.read().decode(errors="replace")
    except urllib.error.HTTPError as e:
        return e.code, ""
    except OSError as e:
        return "failed", type(e).__name__
upstream = os.environ["NS_TEST_UPSTREAM"]
status, body = get(upstream.rstrip("/") + "/v1/messages")
report("upstream", "%s:%s" % (status, body.strip()))
base = os.environ.get("AH_SDK_BASE_URL", "")
report("sdk-base-url", base)
if base:
    report("sdk-unauthenticated", get(base.rstrip("/") + "/sdk")[0])
    report("sdk-authenticated", get(base.rstrip("/") + "/sdk",
        {"authorization": "AhSdkToken " + os.environ["NS_TEST_SDK_TOKEN"]})[0])
def connect(port):
    s = socket.socket(); s.settimeout(5)
    try:
        s.connect((os.environ["NS_TEST_SLIRP_HOST"], int(port))); return "ok"
    except OSError:
        return "failed"
report("main-port", connect(os.environ["NS_TEST_MAIN_PORT"]))
report("other-port", connect(os.environ["NS_TEST_OTHER_PORT"]))
"#;

/// The sandboxed half: configure the sandbox exactly as `ah agent start`
/// does for these services, and run [`PROBE`] in it.
#[test]
#[ignore = "subprocess entrypoint of the necessary-services test"]
fn necessary_services_sandbox_child() {
    use ah_cli::agent::start::{
        sandbox_capture_route_access, sandbox_daemon_session_access, sandbox_sdk_base_url,
    };
    use sandbox_core::{NamespaceConfig, ProcessConfig, ProcessManager};

    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is set"));
    let out = PathBuf::from(var(ENV_OUT));
    let scratch = out.parent().expect("the report's directory").to_path_buf();

    let mut wrapper_args: Vec<String> =
        var(ENV_WRAPPER_ARGS).split(ARG_SEPARATOR).map(str::to_string).collect();
    let daemon_access = sandbox_daemon_session_access(
        std::env::var(SESSION_TOKEN_ENV).ok().as_deref(),
        std::env::var(SESSION_URL_ENV).ok().as_deref(),
        true,
    );
    let mut ports = sandbox_capture_route_access(&mut wrapper_args, true);
    ports.extend(daemon_access.host_loopback_port);
    let sandbox_session_url = daemon_access
        .env
        .iter()
        .find(|(key, _)| key == SESSION_URL_ENV)
        .map(|(_, value)| value.clone());
    let sdk_base_url = sandbox_sdk_base_url(
        std::env::var(ENV_LAUNCH_SDK_BASE_URL).ok().as_deref(),
        sandbox_session_url.as_deref(),
    );
    // The upstream the capture wrapper dials for `api.anthropic.com`, as its
    // `--route` now names it.
    let upstream = wrapper_args
        .iter()
        .find_map(|arg| arg.strip_prefix("api.anthropic.com="))
        .expect("the anthropic route")
        .to_string();

    let mut env: Vec<(String, String)> = daemon_access.env.clone();
    env.extend(sdk_base_url.map(|url| ("AH_SDK_BASE_URL".to_string(), url)));
    for (name, value) in [
        ("NS_TEST_UPSTREAM", upstream),
        ("NS_TEST_SDK_TOKEN", var(ENV_SDK_TOKEN)),
        ("NS_TEST_MAIN_PORT", var(ENV_MAIN_PORT)),
        ("NS_TEST_OTHER_PORT", var(ENV_OTHER_PORT)),
        ("NS_TEST_OUT", out.to_string_lossy().into_owned()),
        (
            "NS_TEST_SLIRP_HOST",
            sandbox_core::SLIRP_HOST_ADDR.to_string(),
        ),
    ] {
        env.push((name.to_string(), value));
    }

    let scratch_str = scratch.to_string_lossy().into_owned();
    let config = ProcessConfig {
        command: vec!["python3".to_string(), "-c".to_string(), PROBE.to_string()],
        working_dir: Some(scratch_str.clone()),
        env,
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: true,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        // The default posture of a launch: the deny-by-default allowlist,
        // naming only the agent's model host (unreachable here).
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec!["llm.example.invalid".to_string()],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };
    let filesystem = sandbox_fs::FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts: vec![(scratch_str.clone(), scratch_str.clone())],
        working_dir: Some(scratch_str),
        overlay_paths: Vec::new(),
        blacklist_paths: Vec::new(),
        session_state_dir: None,
        static_mode: false,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    };
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let namespaces = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: Some(format!("{uid} {uid} 1")),
        gid_map: Some(format!("{gid} {gid} 1")),
    };
    ProcessManager::with_config(config)
        .with_namespace_config(namespaces)
        .with_filesystem_config(filesystem)
        .with_host_loopback_ports(ports)
        .exec_as_pid1()
        .expect("the sandboxed probe runs");
}

/// A loopback HTTP responder standing in for the upstream LLM: it answers
/// every request `200` with [`UPSTREAM_MARKER`].
fn start_upstream() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind the upstream");
    let port = listener.local_addr().expect("upstream address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|n| n == 1) {
                head.push(byte[0]);
            }
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: {}\r\n\
                 connection: close\r\n\r\n{UPSTREAM_MARKER}",
                UPSTREAM_MARKER.len()
            );
        }
    });
    port
}

/// The REST server (the real application, with its token-only session
/// listener), and what the test needs of it.
struct RestServer {
    main_url: String,
    session_url: String,
    sdk_tokens: Arc<ah_rest_server::sdk_auth::SdkTokenIssuer>,
    db: Arc<ah_local_db::Database>,
    sessions: Arc<dyn ah_rest_server::models::SessionStore>,
}

async fn start_rest_server(dir: &Path) -> RestServer {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("address"),
        database_path: dir.join("rest.sqlite").to_string_lossy().into_owned(),
        recordings_dir: Some(dir.join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("dependencies");
    let (state, _aborts) = deps.into_state_with_abort_handles();
    let sdk_tokens = Arc::clone(&state.sdk_tokens);
    let db = Arc::clone(&state.db);
    let sessions = Arc::clone(&state.session_store);
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let main_url = format!("http://{}", bound.local_addr());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("session listener");
    let session_url = ah_rest_server::data_auth::session_listener_url(
        listener.local_addr().expect("session listener address"),
    );
    let bound = bound.with_session_listener(listener);
    tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let http = reqwest::Client::builder().no_proxy().build().expect("client");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !http
        .get(format!("{main_url}/api/v1/healthz"))
        .send()
        .await
        .is_ok_and(|response| response.status().is_success())
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the REST server never became healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    RestServer {
        main_url,
        session_url,
        sdk_tokens,
        db,
        sessions,
    }
}

/// A sandboxed session reaches its upstream LLM at a capture route on the
/// host's loopback and the REST server as its session listener,
/// authenticated as the session; the main REST port and an unrelated
/// host-loopback port stay unreachable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sandboxed_session_reaches_its_upstream_llm_and_rest_server_and_nothing_else() {
    let scratch = tempfile::Builder::new()
        .prefix("ns")
        .tempdir_in(scratch_user_env::fixture_base())
        .expect("scratch directory");
    let rest = start_rest_server(scratch.path()).await;
    let upstream_port = start_upstream();
    let other = TcpListener::bind("127.0.0.1:0").expect("bind the unrelated host service");
    let other_port = other.local_addr().expect("address").port();
    let main_port = url::Url::parse(&rest.main_url).expect("main URL").port().expect("port");

    // The session: a live task, the session-launch SDK environment a manager
    // launch is given (its `AH_SDK_BASE_URL` names the main port), and the
    // session's capability token.
    let task_id = format!("ns-task-{}", uuid::Uuid::new_v4().simple());
    let session_id = format!("ns-session-{}", uuid::Uuid::new_v4().simple());
    ah_local_db::TaskStore::for_database(rest.db.as_ref(), &ah_local_db::TenantContext::default())
        .create(&ah_local_db::CreateTaskParams {
            id: Some(ah_local_db::TaskId(task_id.clone())),
            prompt: "necessary services fixture task".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .expect("create the task");
    let sdk_env: BTreeMap<String, String> =
        ah_rest_server::sdk_auth::manager_sdk_environment_for_session_launch(
            &rest.sdk_tokens,
            &task_id,
            None,
            &session_id,
            &format!("{}/api/v1", rest.main_url),
        )
        .expect("the session-launch SDK environment")
        .into_iter()
        .collect();
    let session_token = rest
        .sdk_tokens
        .mint_session_capability_token(&session_id, &[])
        .expect("session token");

    // Controls, from the host: the main port answers without any credential
    // (which is why a sandbox must never reach it), and the session listener
    // answers the SDK token.
    let http = reqwest::Client::builder().no_proxy().build().expect("client");
    let main_answer = http
        .get(format!("{}/api/v1/sessions", rest.main_url))
        .send()
        .await
        .expect("main port");
    assert_eq!(
        main_answer.status(),
        200,
        "the main port serves without a credential"
    );
    let listener_answer = http
        .get(format!("{}/sdk", rest.session_url))
        .header(
            "authorization",
            format!("AhSdkToken {}", sdk_env["AH_SDK_TOKEN"]),
        )
        .send()
        .await
        .expect("session listener");
    assert_eq!(
        listener_answer.status(),
        200,
        "the session listener serves the SDK token"
    );

    // The capture wrapper's arguments, as `ah agent start` hands them to the
    // sandbox: the route to the host-loopback upstream, and the agent after
    // the wrapper's `--`.
    let wrapper_args = [
        "llm-api-proxy".to_string(),
        "raw-tls-mitm-launch".to_string(),
        "--route".to_string(),
        format!("api.anthropic.com=http://127.0.0.1:{upstream_port}"),
        "--".to_string(),
        "agent".to_string(),
    ]
    .join(&ARG_SEPARATOR.to_string());
    let out = scratch.path().join("report.txt");
    let output = Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", CHILD, "--ignored", "--nocapture"])
        .env(ENV_WRAPPER_ARGS, wrapper_args)
        .env(ENV_LAUNCH_SDK_BASE_URL, &sdk_env["AH_SDK_BASE_URL"])
        .env(ENV_SDK_TOKEN, &sdk_env["AH_SDK_TOKEN"])
        .env(ENV_MAIN_PORT, main_port.to_string())
        .env(ENV_OTHER_PORT, other_port.to_string())
        .env(ENV_OUT, &out)
        .env(SESSION_TOKEN_ENV, &session_token)
        .env(SESSION_URL_ENV, &rest.session_url)
        .reliable_output()
        .expect("run the sandboxed child");
    let report = std::fs::read_to_string(&out).unwrap_or_default();
    let context = format!(
        "report:\n{report}\nchild stdout:\n{}\nchild stderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "the sandboxed child failed; {context}"
    );
    let value = |name: &str| {
        report
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{name}=")))
            .map(str::to_string)
    };

    assert_eq!(
        value("upstream").as_deref(),
        Some(format!("200:{UPSTREAM_MARKER}").as_str()),
        "the capture route's host-loopback upstream is reachable; {context}"
    );
    let listener_port = url::Url::parse(&rest.session_url).expect("listener URL").port();
    assert_eq!(
        value("sdk-base-url"),
        Some(format!(
            "http://{}:{}/api/v1",
            sandbox_core::SLIRP_HOST_ADDR,
            listener_port.expect("listener port")
        )),
        "the session's REST server is its session listener; {context}"
    );
    assert_eq!(
        value("sdk-unauthenticated").as_deref(),
        Some("401"),
        "an unauthenticated call is refused; {context}"
    );
    assert_eq!(
        value("sdk-authenticated").as_deref(),
        Some("200"),
        "the call authenticated as the session is answered; {context}"
    );
    assert_eq!(
        value("main-port").as_deref(),
        Some("failed"),
        "the main REST port stays unreachable; {context}"
    );
    assert_eq!(
        value("other-port").as_deref(),
        Some("failed"),
        "an unrelated host-loopback port stays unreachable; {context}"
    );
    drop(other);
}

/// The telemetry cell's child name.
const TELEMETRY_CHILD: &str = "telemetry_relay_sandbox_child";
/// The telemetry cell's sandboxed workload.
const EXPORTER_CHILD: &str = "telemetry_relay_exporter_child";
/// Environment of the telemetry children (set by the parent, and by the
/// sandboxing child for the workload).
const ENV_COLLECTOR_PORT: &str = "NS_TEST_COLLECTOR_PORT";
const ENV_INGEST: &str = "NS_TEST_INGEST";
const ENV_SLIRP_HOST: &str = "NS_TEST_SLIRP_HOST";
/// The LLM span the workload emits, as the wrapper names a chat request.
const LLM_SPAN: &str = "chat claude-sonnet-4-5";

/// The telemetry cell's sandboxing half: give the sandbox the daemon access
/// and the telemetry environment exactly as `ah agent start` does
/// (`sandbox_daemon_session_access`, `carry_session_telemetry` over this
/// process's environment), and run [`telemetry_relay_exporter_child`] in it.
#[test]
#[ignore = "subprocess entrypoint of the telemetry relay test"]
fn telemetry_relay_sandbox_child() {
    use ah_cli::agent::necessary_services::{carry_session_telemetry, sandbox_telemetry_relay};
    use ah_cli::agent::start::sandbox_daemon_session_access;
    use sandbox_core::{NamespaceConfig, ProcessConfig, ProcessManager};

    let _user_env = scratch_user_env::ScratchUserEnv::new();
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is set"));
    let out = PathBuf::from(var(ENV_OUT));
    let scratch = out.parent().expect("the report's directory").to_path_buf();

    let daemon_access = sandbox_daemon_session_access(
        std::env::var(SESSION_TOKEN_ENV).ok().as_deref(),
        std::env::var(SESSION_URL_ENV).ok().as_deref(),
        true,
    );
    let ports: Vec<u16> = daemon_access.host_loopback_port.into_iter().collect();
    let sandbox_session_url = daemon_access
        .env
        .iter()
        .find(|(key, _)| key == SESSION_URL_ENV)
        .map(|(_, value)| value.clone());
    let mut env: Vec<(String, String)> = daemon_access.env.clone();
    carry_session_telemetry(&mut env, sandbox_session_url.as_deref(), |name| {
        std::env::var(name).ok()
    });
    // The ingest the relay names, for the unauthenticated probe: computed
    // here, not read back from the environment the launch gave.
    let ingest = sandbox_telemetry_relay(sandbox_session_url.as_deref())
        .expect("a sandbox with a session listener has a relay");
    for (name, value) in [
        (ENV_INGEST, ingest),
        (ENV_COLLECTOR_PORT, var(ENV_COLLECTOR_PORT)),
        (ENV_OUT, out.to_string_lossy().into_owned()),
        (ENV_SLIRP_HOST, sandbox_core::SLIRP_HOST_ADDR.to_string()),
        ("PATH", var("PATH")),
    ] {
        env.push((name.to_string(), value));
    }

    let scratch_str = scratch.to_string_lossy().into_owned();
    let exe = std::env::current_exe().expect("this test binary");
    let config = ProcessConfig {
        command: vec![
            exe.to_string_lossy().into_owned(),
            "--exact".to_string(),
            EXPORTER_CHILD.to_string(),
            "--ignored".to_string(),
            "--nocapture".to_string(),
        ],
        working_dir: Some(scratch_str.clone()),
        env,
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: true,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        // The default posture of a launch: the deny-by-default allowlist,
        // naming only the agent's model host (unreachable here).
        egress_allowlist_ips: vec![],
        egress_allowlist_hosts: vec!["llm.example.invalid".to_string()],
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: None,
    };
    let filesystem = sandbox_fs::FilesystemConfig {
        readonly_paths: Vec::new(),
        bind_mounts: vec![(scratch_str.clone(), scratch_str.clone())],
        working_dir: Some(scratch_str),
        overlay_paths: Vec::new(),
        blacklist_paths: Vec::new(),
        session_state_dir: None,
        static_mode: false,
        ipc_endpoint_dirs: Vec::new(),
        readonly_bind_mounts: Vec::new(),
        hidden_paths: Vec::new(),
    };
    let uid = nix::unistd::getuid().as_raw();
    let gid = nix::unistd::getgid().as_raw();
    let namespaces = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: true,
        ipc_ns: true,
        net_ns: true,
        time_ns: false,
        uid_map: Some(format!("{uid} {uid} 1")),
        gid_map: Some(format!("{gid} {gid} 1")),
    };
    ProcessManager::with_config(config)
        .with_namespace_config(namespaces)
        .with_filesystem_config(filesystem)
        .with_host_loopback_ports(ports)
        .exec_as_pid1()
        .expect("the sandboxed exporter runs");
}

/// The telemetry cell's workload, inside the sandbox: the capture wrapper's
/// exporter, installed from the environment as `raw-tls-mitm-launch`
/// installs it, emits one LLM span under the session's trace context and
/// flushes; then an unauthenticated ingest call and the collector's port are
/// probed. Each result is a `name=value` line of the report.
#[tokio::test]
#[ignore = "subprocess entrypoint of the telemetry relay test (inside the sandbox)"]
async fn telemetry_relay_exporter_child() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is set"));
    let mut out = std::fs::File::create(var(ENV_OUT)).expect("the report");
    let mut report = |name: &str, value: String| {
        writeln!(out, "{name}={value}").expect("write the report");
        out.flush().expect("flush the report");
    };

    let telemetry = llm_api_proxy::otel::ProxyTelemetry::install_from_env_or_log(
        llm_api_proxy::secret_shielding::telemetry_shield(None),
        llm_api_proxy::otel::RecorderTurn::default(),
    );
    report("exporter", telemetry.is_some().to_string());
    if let Some(telemetry) = &telemetry {
        report(
            "exporter-endpoint",
            telemetry.emitter().pipeline().settings().endpoint.clone(),
        );
        let parent = telemetry.parent_for(std::iter::empty());
        let span = telemetry.start_llm_span(parent.as_ref(), "chat", Some("claude-sonnet-4-5"));
        telemetry.emit(span);
        telemetry.flush(Duration::from_secs(15)).await;
        let stats = telemetry.emitter().pipeline().stats();
        report("exported", stats.exported_spans.to_string());
        report(
            "dropped",
            stats.dropped_total(ah_otel::Signal::Spans).to_string(),
        );
    }

    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .expect("client");
    let unauthenticated = http
        .post(format!("{}/v1/traces", var(ENV_INGEST)))
        .header("content-type", ah_otel::relay::PROTOBUF_CONTENT_TYPE)
        .body(Vec::new())
        .send()
        .await
        .map(|response| response.status().as_u16().to_string())
        .unwrap_or_else(|error| format!("failed: {error}"));
    report("ingest-unauthenticated", unauthenticated);

    let port: u16 = var(ENV_COLLECTOR_PORT).parse().expect("the collector's port");
    let connect = |host: &str| {
        let address: std::net::SocketAddr = format!("{host}:{port}").parse().expect("address");
        match std::net::TcpStream::connect_timeout(&address, Duration::from_secs(5)) {
            Ok(_) => "ok".to_string(),
            Err(_) => "failed".to_string(),
        }
    };
    report("collector-slirp", connect(&var(ENV_SLIRP_HOST)));
    report("collector-loopback", connect("127.0.0.1"));
}

/// A capture wrapper's LLM span leaves the sandbox only through the session
/// listener: it reaches the session's collector on the host's loopback,
/// attributed to the session and in its trace, while the collector itself
/// stays unreachable from the sandbox and the ingest refuses an
/// unauthenticated call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sandboxed_capture_wrappers_llm_span_reaches_the_collector_only_through_the_session_listener()
 {
    let scratch = tempfile::Builder::new()
        .prefix("nt")
        .tempdir_in(scratch_user_env::fixture_base())
        .expect("scratch directory");
    let collector = ah_otel::test_support::OtlpHttpReceiver::start().await;
    let collector_port = url::Url::parse(collector.endpoint())
        .expect("collector URL")
        .port()
        .expect("port");
    let rest = start_rest_server(scratch.path()).await;

    // The session's own configuration names the collector: its
    // organization's database layer, a trusted layer for export settings.
    let table = serde_json::json!({
        "enabled": true,
        "endpoint": collector.endpoint(),
        "scheduled_delay_ms": 100,
    });
    ah_local_db::ConfigFragmentsStore::for_database(rest.db.as_ref())
        .upsert_fragment(
            ah_local_db::DEFAULT_TENANT_ID,
            &ah_local_db::NewConfigFragment {
                scope: ah_local_db::FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "telemetry".to_string(),
                document: serde_json::json!({ "telemetry": { "otel": table.clone() } }),
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await
        .expect("write the organization's telemetry layer");

    // The session, in the server's own store, and its capability token.
    let workspace = scratch.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let request: ah_rest_api_contract::CreateTaskRequest =
        serde_json::from_value(serde_json::json!({
            "prompt": "telemetry relay fixture task",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "workspace_path": workspace.to_string_lossy(),
            "working_copy_mode": "in_place",
            "agents": [{ "type": "claude", "version": "latest", "count": 1, "settings": { "model": "sonnet" } }],
            "output": { "format": "text", "flavor": "native" },
        }))
        .expect("a task request");
    let session_id = rest
        .sessions
        .create_session(&request)
        .await
        .expect("create the session")
        .pop()
        .expect("a session id");
    let session_token = rest
        .sdk_tokens
        .mint_session_capability_token(&session_id, &[])
        .expect("session token");
    // The session's trace context, as the executor derives it.
    let session_context = ah_otel::SessionTraceIds::derive(&session_id, &session_id).session;

    // Control, from the host: the ingest refuses a call without the session's
    // token on the main port too.
    let http = reqwest::Client::builder().no_proxy().build().expect("client");
    let main_ingest = http
        .post(format!(
            "{}{}/v1/traces",
            rest.main_url,
            ah_rest_server::data_auth::SESSION_TELEMETRY_INGEST_PATH
        ))
        .header("content-type", ah_otel::relay::PROTOBUF_CONTENT_TYPE)
        .body(Vec::new())
        .send()
        .await
        .expect("main port");
    assert_eq!(
        main_ingest.status(),
        401,
        "the main port's ingest needs the session's token"
    );

    let out = scratch.path().join("report.txt");
    let output = Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", TELEMETRY_CHILD, "--ignored", "--nocapture"])
        .env(ENV_OUT, &out)
        .env(ENV_COLLECTOR_PORT, collector_port.to_string())
        .env(SESSION_TOKEN_ENV, &session_token)
        .env(SESSION_URL_ENV, &rest.session_url)
        // What the launch inherits from its recorder: the session's table
        // (naming the collector, which the sandbox cannot reach) and trace
        // context.
        .env(ah_otel::TELEMETRY_OTEL_ENV, table.to_string())
        .env(
            ah_otel::trace_context::AH_TRACEPARENT_ENV,
            session_context.to_traceparent(),
        )
        .env_remove(ah_otel::relay::TELEMETRY_RELAY_ENV)
        .reliable_output()
        .expect("run the sandboxed child");
    let report = std::fs::read_to_string(&out).unwrap_or_default();
    let context = format!(
        "report:\n{report}\nchild stdout:\n{}\nchild stderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "the sandboxed child failed; {context}"
    );
    let value = |name: &str| {
        report
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{name}=")))
            .map(str::to_string)
    };

    // The span reached the collector, through the listener.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let span = loop {
        if let Some(span) = collector.spans().into_iter().find(|span| span.name == LLM_SPAN) {
            break span;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the wrapper's LLM span never reached the collector; {context}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(
        value("exporter").as_deref(),
        Some("true"),
        "the wrapper's exporter installs inside the sandbox; {context}"
    );
    let listener_port = url::Url::parse(&rest.session_url)
        .expect("listener URL")
        .port()
        .expect("listener port");
    assert_eq!(
        value("exporter-endpoint"),
        Some(format!(
            "http://{}:{listener_port}{}",
            sandbox_core::SLIRP_HOST_ADDR,
            ah_rest_server::data_auth::SESSION_TELEMETRY_INGEST_PATH
        )),
        "the wrapper exports to the session listener's ingest; {context}"
    );
    assert_eq!(value("exported").as_deref(), Some("1"), "{context}");
    assert_eq!(
        span.trace_id,
        session_context.trace_id.to_bytes().to_vec(),
        "the span stays in the session's trace"
    );
    assert_eq!(
        span.parent_span_id,
        session_context.span_id.to_bytes().to_vec(),
        "the span keeps its parent"
    );
    assert_eq!(
        ah_otel::test_support::span_string_attribute(&span, "ah.session_id"),
        Some(session_id.as_str()),
        "the span is attributed to the authenticated session"
    );
    for headers in collector.trace_request_headers() {
        let authorization = headers.get("authorization").and_then(|v| v.to_str().ok());
        assert!(
            !authorization.is_some_and(|value| value.contains(&session_token)),
            "the session's token never reaches the collector"
        );
    }
    assert!(
        !collector
            .raw_trace_bodies()
            .iter()
            .any(|body| body.windows(session_token.len()).any(|w| w == session_token.as_bytes())),
        "the session's token is in no exported body"
    );

    // What stays closed.
    assert_eq!(
        value("ingest-unauthenticated").as_deref(),
        Some("401"),
        "an unauthenticated ingest call is refused; {context}"
    );
    assert_eq!(
        value("collector-slirp").as_deref(),
        Some("failed"),
        "the collector's port is not opened to the sandbox; {context}"
    );
    assert_eq!(
        value("collector-loopback").as_deref(),
        Some("failed"),
        "the collector is not on the sandbox's own loopback; {context}"
    );
}
