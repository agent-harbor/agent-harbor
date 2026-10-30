// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The stand-in agents are shell scripts, like the other transparent-capture
// launch harnesses.
#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to their logs

//! The device CA's Keychain access across an upgrade (decision Q108,
//! `specs/Remote-LLM-Proxy-Trust.md` § Keychain access after an upgrade).
//!
//! A fleet Mac's pin bump installs `ah` at a new `/nix/store` path, as a new
//! ad-hoc-signed build. The device CA's key item in the login Keychain is
//! bound to the build that created it, so the new build cannot read it
//! without the user's approval. Before Q108 the local proxy then signed
//! with a per-session CA, which an agent that verifies only against the
//! system trust settings (`agy`) rejects after it has started. Now:
//!
//! - such an agent's launch is refused at once, before it starts, naming the
//!   cause and `ah health fix-proxy-trust`;
//! - any other agent is told, and runs with a per-session CA it trusts
//!   through its environment;
//! - `ah health` reports the problem;
//! - `ah health fix-proxy-trust` at the screen takes one approval and
//!   re-binds the item to the new build, whose launches then use the device
//!   CA without any further dialog; and
//! - only `ah` reads the key: `llm-api-proxy` is handed it.
//!
//! # What is not real, and why
//!
//! - **The Keychain** is the simulated one of `ah-proxy-ca-custody`
//!   (`AH_TEST_PROXY_CA_SIMULATED_KEYCHAIN`, debug builds only), which binds
//!   an item to the creating binary's code identity (its access list and
//!   partition list) as macOS does; Linux has no such store, and a test
//!   never touches a real keychain. It also stands in for macOS in making
//!   `ah` use the device CA at all.
//! - **The two builds** are two copies of the `ah` under test at two
//!   store-like paths, each with one byte appended, so their code identities
//!   differ as two Nix builds' cdhashes do.
//! - **The trust settings** are the scripted `security` of `ah health`'s
//!   test seam (`AH_TEST_PROXY_TRUST_FAKE_MACOS`).
//! - **The agents** are stand-ins. The `agy` one models a Go agent: it
//!   reaches the capture proxy through its `HTTPS_PROXY` and verifies the
//!   provider host's certificate against the device CA alone, as the macOS
//!   trust settings would; when that fails it waits, as a retrying agent
//!   does. The `claude` one verifies against its `NODE_EXTRA_CA_CERTS`, as
//!   Claude Code does. The provider is never reached: only the TLS handshake
//!   with the proxy is checked.
//!
//! Everything else is real: the launcher, its capture wrapper
//! (`llm-api-proxy raw-tls-mitm-launch`), the key hand-off pipe, the repair
//! command and the device CA it creates. Each run's full output is kept in
//! a log whose path is printed on failure.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use ah_proxy_ca_custody::simulated_keychain::{Approval, Outcome, State, simulated_team_signature};
use serde_json::Value;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

const SUITE: &str = "device-ca-key-access";

/// How long a refused launch may take: it must fail before the agent
/// starts, not after a timeout.
const REFUSAL_DEADLINE: Duration = Duration::from_secs(10);

/// How long a launch that runs a stand-in may take (a cold debug `ah`).
const LAUNCH_DEADLINE: Duration = Duration::from_secs(120);

/// A made-up Apple team identifier for the modelled team signatures.
const TEAM: &str = "TEAM000001";

/// The provider host the `agy` stand-in reaches: one of agy's, permitted by
/// the device CA's name constraints.
const AGY_HOST: &str = "daily-cloudcode-pa.googleapis.com";

/// The stand-in agents' common part: `record` the start, try `handshake()`,
/// record the outcome, and on failure wait as a retrying agent does.
const STAND_IN_PY: &str = r#"
import json, os, socket, ssl, sys, time, urllib.parse

out, mode, device_ca = sys.argv[1], sys.argv[2], sys.argv[3]
record = {"started": True, "mode": mode}

def save():
    with open(os.path.join(out, "agent.json"), "w") as f:
        json.dump(record, f)

def system_trust():
    # A Go agent on macOS: through HTTPS_PROXY, verified against the system
    # trust settings, which hold the device CA.
    proxy = urllib.parse.urlsplit(os.environ["HTTPS_PROXY"])
    host = os.environ["STAND_IN_HOST"]
    sock = socket.create_connection((proxy.hostname, proxy.port), timeout=10)
    sock.sendall(("CONNECT %s:443 HTTP/1.1\r\nHost: %s:443\r\n\r\n" % (host, host)).encode())
    answer = b""
    while b"\r\n\r\n" not in answer:
        chunk = sock.recv(4096)
        if not chunk:
            break
        answer += chunk
    record["connect"] = answer.split(b"\r\n", 1)[0].decode("latin-1")
    context = ssl.create_default_context(cafile=device_ca)
    context.wrap_socket(sock, server_hostname=host).close()

def process_trust():
    # Claude Code: ANTHROPIC_BASE_URL, verified against NODE_EXTRA_CA_CERTS.
    url = urllib.parse.urlsplit(os.environ["ANTHROPIC_BASE_URL"])
    context = ssl.create_default_context(cafile=os.environ["NODE_EXTRA_CA_CERTS"])
    with socket.create_connection((url.hostname, url.port), timeout=10) as sock:
        context.wrap_socket(sock, server_hostname="api.anthropic.com").close()

save()
try:
    {"system-trust": system_trust, "process-trust": process_trust}[mode]()
    record["handshake"] = "ok"
except Exception as error:
    record["handshake"] = type(error).__name__ + ": " + str(error)
save()
if record["handshake"] != "ok":
    time.sleep(300)
"#;

/// Which stand-in a launch runs.
#[derive(Clone, Copy)]
enum Agent {
    /// `ah agy`: verifies only against the system trust settings.
    Agy,
    /// `ah claude`: verifies against its process environment.
    Claude,
}

/// One device: its home, state directories and simulated Keychain, and the
/// two builds of `ah`.
struct Device {
    root: tempfile::TempDir,
    proxy: PathBuf,
    shim: PathBuf,
}

/// A failed run keeps its directory (the launches' output, the simulated
/// Keychain, the stand-in's records) and says where.
impl Drop for Device {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let kept = std::mem::replace(
                &mut self.root,
                tempfile::tempdir().expect("a placeholder tempdir"),
            )
            .keep();
            eprintln!("kept the failed run's directory: {}", kept.display());
        }
    }
}

impl Device {
    fn new() -> Self {
        let (proxy, shim) = llm_api_proxy_and_shim();
        let device = Self {
            root: tempfile::tempdir().expect("device tempdir"),
            proxy,
            shim,
        };
        for dir in [device.home(), device.work(), device.root.path().join("run")] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        for git in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.email=q108-fixture",
                "-c",
                "user.name=Q108",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "init",
            ][..],
        ] {
            let status = std::process::Command::new("git")
                .args(git)
                .current_dir(device.work())
                .status()
                .expect("git");
            assert!(status.success(), "git {git:?}");
        }
        device
    }

    /// An invented agy login in the device's home, so a one-shot `ah agy`
    /// is not refused for having none.
    fn agy_login(&self) {
        let dir = self.home().join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&dir).expect("mkdir agy's data root");
        std::fs::write(
            dir.join("antigravity-oauth-token"),
            r#"{"auth_method":"consumer","token":{"access_token":"invented-q108-access","refresh_token":"invented-q108-refresh"}}"#,
        )
        .expect("write the invented agy login");
    }

    fn home(&self) -> PathBuf {
        self.root.path().join("home")
    }

    fn work(&self) -> PathBuf {
        self.root.path().join("work")
    }

    fn keychain(&self) -> PathBuf {
        self.root.path().join("simulated-keychain.json")
    }

    fn device_ca_pem(&self) -> PathBuf {
        self.home().join(".local/state/agent-harbor/llm-proxy/device-ca/ca.pem")
    }

    fn keychain_state(&self) -> State {
        State::load(&self.keychain()).expect("the simulated keychain")
    }

    fn set_approval(&self, approval: Approval) {
        let mut state = self.keychain_state();
        state.approval = approval;
        state.save(&self.keychain()).expect("save the simulated keychain");
    }

    /// A build of `ah` at `store_path` under this device: the `ah` under
    /// test with `marker` appended, so its code identity is its own.
    fn build(&self, store_path: &str, marker: u8) -> PathBuf {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt as _;
        let path = self.root.path().join(store_path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir the build");
        std::fs::copy(env!("CARGO_BIN_EXE_ah"), &path).expect("copy ah");
        let mut file =
            std::fs::OpenOptions::new().append(true).open(&path).expect("open the build");
        file.write_all(&[marker]).expect("mark the build");
        drop(file);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path
    }

    /// A build as [`Self::build`] makes it, signed by the Apple team `TEAM`
    /// (modelled: the simulated Keychain's team signature appended), as
    /// `scripts/sign-macos-cli.sh` installs it.
    fn signed_build(&self, path: &str, marker: u8) -> PathBuf {
        use std::io::Write as _;
        let path = self.build(path, marker);
        let mut file =
            std::fs::OpenOptions::new().append(true).open(&path).expect("open the build");
        file.write_all(&simulated_team_signature(TEAM, "com.agentharbor.ah"))
            .expect("sign the build");
        path
    }

    /// `ah` (`build`) with this device's environment and `args`, waited for
    /// at most `deadline`; the output goes to `log`. Returns the exit code
    /// and stdout, stderr.
    async fn run(
        &self,
        log: &mut FailureLog,
        label: &str,
        build: &Path,
        args: &[&str],
        env: &[(&str, &Path)],
        deadline: Duration,
    ) -> (Option<i32>, String, String, Duration) {
        let home = self.home();
        let mut command = tokio::process::Command::new(build);
        insulate(&mut command);
        command
            .args(args)
            .current_dir(self.work())
            .env("HOME", &home)
            .env(ah_core::AH_TEST_HOME_ENV, &home)
            .env("AH_HOME", home.join(".ah"))
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_RUNTIME_DIR", self.root.path().join("run"))
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("TMUX")
            .env("NO_COLOR", "1")
            .env(ah_proxy_ca_custody::SIMULATED_KEYCHAIN_ENV, self.keychain())
            .env("AH_LLM_API_PROXY_BIN", &self.proxy)
            .env("AH_CMDTRACE_SHIM_PATH", &self.shim)
            .envs(env.iter().copied())
            .stdin(Stdio::null())
            .kill_on_drop(true);
        // To files, so a run that has to be killed still leaves its output.
        let stdout_path = self.root.path().join(format!("{label}.stdout"));
        let stderr_path = self.root.path().join(format!("{label}.stderr"));
        command
            .stdout(std::fs::File::create(&stdout_path).expect("stdout file"))
            .stderr(std::fs::File::create(&stderr_path).expect("stderr file"));
        let started = Instant::now();
        let mut child = command.spawn().expect("spawn ah");
        let status = tokio::time::timeout(deadline, child.wait()).await;
        let elapsed = started.elapsed();
        let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
        let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
        let code = match status {
            Ok(status) => status.expect("wait for ah").code(),
            Err(_) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                log.note(&format!(
                    "[{label}] killed\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}"
                ));
                log.note(&format!(
                    "{label}: still running after {deadline:?}; killed"
                ));
                panic!(
                    "{label}: ah did not finish within {deadline:?} (log {})",
                    log.path().display()
                );
            }
        };
        log.note(&format!(
            "[{label}] status={code:?}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}"
        ));
        log.note(&format!("{label}: took {elapsed:?}"));
        (code, stdout, stderr, elapsed)
    }

    /// The script of `ah health`'s macOS test seam: a session at the Mac's
    /// screen, and the scripted `security`.
    fn fake_macos(&self) -> PathBuf {
        let script = self.root.path().join("fake-macos-trust.json");
        std::fs::write(
            &script,
            r#"{ "session": { "gui_session": true, "console_uid": 501, "user_uid": 501 } }"#,
        )
        .expect("write the trust script");
        script
    }

    /// `ah health fix-proxy-trust --yes` by `build`, at the Mac's screen.
    async fn fix_proxy_trust(
        &self,
        log: &mut FailureLog,
        label: &str,
        build: &Path,
    ) -> Option<i32> {
        let script = self.fake_macos();
        let (code, ..) = self
            .run(
                log,
                label,
                build,
                &["health", "fix-proxy-trust", "--yes"],
                &[("AH_TEST_PROXY_TRUST_FAKE_MACOS", script.as_path())],
                LAUNCH_DEADLINE,
            )
            .await;
        code
    }

    /// The proxy trust entries of `ah health --json` by `build`.
    async fn health(&self, log: &mut FailureLog, label: &str, build: &Path) -> Value {
        let script = self.fake_macos();
        let (code, stdout, ..) = self
            .run(
                log,
                label,
                build,
                &[
                    "health",
                    "--skip-fs",
                    "--skip-browser-profiles",
                    "--supported-agents",
                    "none",
                    "--check-agent-credentials",
                    "skip",
                    "--json",
                ],
                &[("AH_TEST_PROXY_TRUST_FAKE_MACOS", script.as_path())],
                LAUNCH_DEADLINE,
            )
            .await;
        let report: Value = serde_json::from_str(&stdout).unwrap_or_else(|error| {
            panic!("{label} ({code:?}): {error} (log {})", log.path().display())
        });
        report["proxy_trust"].clone()
    }

    /// `ah agy` or `ah claude` by `build`, one-shot, with request capture,
    /// the stand-in recording into its own directory. Returns the exit code,
    /// stderr, the time it took and the stand-in's record, if it started.
    async fn launch(
        &self,
        log: &mut FailureLog,
        label: &str,
        agent: Agent,
        build: &Path,
        deadline: Duration,
    ) -> (Option<i32>, String, Duration, Option<Value>) {
        let dir = self.root.path().join(format!("launch-{label}"));
        let agent_out = dir.join("agent");
        let capture = dir.join("capture");
        for directory in [&agent_out, &capture] {
            std::fs::create_dir_all(directory).expect("mkdir the launch's directories");
        }
        let script = dir.join("stand-in.py");
        std::fs::write(&script, STAND_IN_PY).expect("write the stand-in");
        let (name, version, mode, binary_var, route) = match agent {
            Agent::Agy => (
                "agy",
                "agy 1.4.7 (stand-in)",
                "system-trust",
                "AH_ANTIGRAVITY_BINARY",
                format!("{AGY_HOST}=http://127.0.0.1:9"),
            ),
            Agent::Claude => (
                "claude",
                "2.1.272 (Claude Code)",
                "process-trust",
                "AH_CLAUDE_BINARY",
                "api.anthropic.com=http://127.0.0.1:9".to_string(),
            ),
        };
        let stand_in = dir.join(name);
        ah_test_process_tree::write_executable(
            &stand_in,
            format!(
                "#!/bin/sh\n\
                 case \"$1\" in --version) echo '{version}'; exit 0 ;; esac\n\
                 unset DYLD_INSERT_LIBRARIES LD_PRELOAD NODE_OPTIONS\n\
                 exec python3 {script} {out} {mode} {ca}\n",
                script = shell_words::quote(&script.to_string_lossy()),
                out = shell_words::quote(&agent_out.to_string_lossy()),
                ca = shell_words::quote(&self.device_ca_pem().to_string_lossy()),
            ),
        )
        .expect("write the stand-in");
        let work = self.work();
        let route = PathBuf::from(route);
        let (code, _stdout, stderr, elapsed) = self
            .run(
                log,
                label,
                build,
                &[
                    name,
                    "--no-record",
                    "--no-sandbox",
                    "--working-copy",
                    "in-place",
                    "--fs-snapshots",
                    "disable",
                    "--cwd",
                    &work.to_string_lossy(),
                    "Reply with OK.",
                    "--",
                    "-p",
                ],
                &[
                    (binary_var, stand_in.as_path()),
                    ("AH_REQUEST_CAPTURE", Path::new("1")),
                    // Nothing listens there: the stand-in only completes a
                    // TLS handshake with the proxy, which never reaches the
                    // upstream.
                    ("AH_REQUEST_CAPTURE_ROUTES", route.as_path()),
                    ("AH_REQUEST_CAPTURE_ORIGINS", Path::new("127.0.0.1:443")),
                    ("AH_REQUEST_CAPTURE_OUT_DIR", capture.as_path()),
                    ("ANTHROPIC_API_KEY", Path::new("invented-q108-api-key")),
                    ("STAND_IN_HOST", Path::new(AGY_HOST)),
                ],
                deadline,
            )
            .await;
        let record = std::fs::read_to_string(agent_out.join("agent.json"))
            .ok()
            .map(|text| serde_json::from_str(&text).expect("the stand-in records JSON"));
        (code, stderr, elapsed, record)
    }
}

/// The workspace's `llm-api-proxy` next to `ah`, and the command-trace shim
/// beside it. A missing one is a broken build, not a reason to skip.
fn llm_api_proxy_and_shim() -> (PathBuf, PathBuf) {
    let ah = PathBuf::from(env!("CARGO_BIN_EXE_ah"));
    let proxy = ah.with_file_name("llm-api-proxy");
    assert!(
        proxy.is_file(),
        "no llm-api-proxy next to {}: run the test through `just test-rust-package ah-cli`, \
         whose helper pre-build provides it",
        ah.display()
    );
    let dir = proxy.parent().expect("the proxy's directory");
    let shim = [dir.to_path_buf(), dir.join("deps")]
        .iter()
        .find_map(|candidate| ah_command_trace_proto::shim_artifact::find_in_dir(candidate))
        .unwrap_or_else(|| panic!("no command-trace shim in {}", dir.display()));
    (proxy, shim)
}

/// Remove the ambient Agent Harbor, provider and agent configuration of the
/// test's own environment from `command`.
fn insulate(command: &mut tokio::process::Command) {
    const KEPT: &[&str] = &["AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"];
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else {
            continue;
        };
        let ambient = ["AH_", "_AH_", "ANTHROPIC_", "CLAUDE", "XDG_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
            || name.to_ascii_lowercase().ends_with("_proxy")
            || name == "LLM_API_PROXY";
        if ambient && !KEPT.contains(&name) {
            command.env_remove(name);
        }
    }
}

/// The keychain events of `binary`, as (operation, outcome).
fn events_of(state: &State, binary: &Path) -> Vec<(String, Outcome)> {
    state
        .events_of(binary)
        .into_iter()
        .map(|event| (event.operation.clone(), event.outcome))
        .collect()
}

/// A pin bump across two store paths: build A creates the device CA and
/// launches `agy` through it; build B, at another store path, is refused at
/// once for `agy`, with the cause and the fix and without starting it, and
/// runs `claude` with a per-session CA and a notice; one approval in B's
/// `ah health fix-proxy-trust` re-binds the key, after which B launches
/// `agy` through the device CA with no further dialog. `llm-api-proxy` never
/// touches the Keychain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_build_at_a_new_store_path_fails_fast_then_one_approval_rebinds_the_key() {
    let mut log = FailureLog::new(SUITE, "pin_bump_across_two_store_paths");
    let device = Device::new();
    device.agy_login();
    let build_a = device.build(
        "nix/store/aaaa-agent-harbor-cli-0.6.15/bin/.ah-wrapped",
        b'A',
    );
    let build_b = device.build(
        "nix/store/bbbb-agent-harbor-cli-0.6.16/bin/.ah-wrapped",
        b'B',
    );
    let at = |log: &FailureLog| format!("log {}", log.path().display());

    // ---- build A: the installation creates and trusts the device CA ----
    assert_eq!(
        device.fix_proxy_trust(&mut log, "A-fix-proxy-trust", &build_a).await,
        Some(0),
        "build A's repair ({})",
        at(&log)
    );
    assert!(device.device_ca_pem().is_file(), "the device CA exists");
    let (code, stderr, _, record) =
        device.launch(&mut log, "A-agy", Agent::Agy, &build_a, LAUNCH_DEADLINE).await;
    assert_eq!(code, Some(0), "build A's agy: {stderr} ({})", at(&log));
    let record = record.expect("agy started");
    assert_eq!(
        record["handshake"],
        "ok",
        "signed by the device CA: {record} ({})",
        at(&log)
    );

    // ---- the pin bump: build B's agy is refused at once ----
    let (code, stderr, elapsed, record) = device
        .launch(
            &mut log,
            "B-agy-refused",
            Agent::Agy,
            &build_b,
            REFUSAL_DEADLINE,
        )
        .await;
    assert!(
        record.is_none(),
        "agy must not start: {record:?} ({})",
        at(&log)
    );
    assert_ne!(code, Some(0), "refused ({})", at(&log));
    assert!(elapsed < REFUSAL_DEADLINE, "{elapsed:?}");
    for needle in [
        "verifies TLS only against the macOS system trust settings",
        "refused before the agent starts",
        "may not read the device CA's private key without an approval",
        "ah health fix-proxy-trust",
        "Always Allow",
    ] {
        assert!(
            stderr.contains(needle),
            "{needle:?} in the refusal ({})",
            at(&log)
        );
    }
    let state = device.keychain_state();
    assert_eq!(state.dialogs(), 0, "a launch shows no dialog");
    assert_eq!(
        events_of(&state, &build_b),
        vec![("read".to_string(), Outcome::RefusedWithoutDialog)],
    );

    // ---- build B's claude runs, with a per-session CA and a notice ----
    let (code, stderr, _, record) = device
        .launch(
            &mut log,
            "B-claude",
            Agent::Claude,
            &build_b,
            LAUNCH_DEADLINE,
        )
        .await;
    assert_eq!(code, Some(0), "build B's claude: {stderr} ({})", at(&log));
    assert_eq!(
        record.expect("claude started")["handshake"],
        "ok",
        "({})",
        at(&log)
    );
    for needle in [
        "may not read the device CA's private key without an approval",
        "signs with a per-session CA",
        "ah health fix-proxy-trust",
    ] {
        assert!(
            stderr.contains(needle),
            "{needle:?} in the notice ({})",
            at(&log)
        );
    }

    // ---- `ah health` says so ----
    let checks = device.health(&mut log, "B-health", &build_b).await;
    let local = checks
        .as_array()
        .and_then(|checks| checks.iter().find(|check| check["ca"] == "local"))
        .unwrap_or_else(|| panic!("a local entry in {checks} ({})", at(&log)));
    let problems = local["problems"].to_string();
    for needle in [
        "the key's Keychain access list is not this installation's",
        "cannot read the private key without an approval",
    ] {
        assert!(
            problems.contains(needle),
            "{needle:?} in {problems} ({})",
            at(&log)
        );
    }

    // ---- one approval at the screen re-binds the key to build B ----
    device.set_approval(Approval::Approve);
    assert_eq!(
        device.fix_proxy_trust(&mut log, "B-fix-proxy-trust", &build_b).await,
        Some(0),
        "build B's repair ({})",
        at(&log)
    );
    assert_eq!(device.keychain_state().dialogs(), 1, "one approval");
    for label in ["B-agy-1", "B-agy-2"] {
        let (code, stderr, _, record) =
            device.launch(&mut log, label, Agent::Agy, &build_b, LAUNCH_DEADLINE).await;
        assert_eq!(code, Some(0), "{label}: {stderr} ({})", at(&log));
        let record = record.expect("agy started");
        assert_eq!(
            record["handshake"],
            "ok",
            "{label}: {record} ({})",
            at(&log)
        );
    }
    let state = device.keychain_state();
    assert_eq!(state.dialogs(), 1, "no dialog after the approval");
    assert!(
        events_of(&state, &device.proxy).is_empty(),
        "llm-api-proxy never reads the Keychain: {:?}",
        state.events
    );
}

/// Decision Q108's signing follow-up: the fleet installs team-signed builds
/// (`scripts/sign-macos-cli.sh`). The device CA was created by an ad-hoc
/// build A. The first signed build C is told by `ah health` to re-create the
/// item once; after its one approval, the next signed build D, at another
/// path, launches `agy` through the device CA and `claude` without a notice,
/// `ah health` reports nothing, and no dialog is shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_one_repair_the_next_team_signed_build_needs_no_approval() {
    let mut log = FailureLog::new(SUITE, "team_signed_pin_bumps");
    let device = Device::new();
    device.agy_login();
    let build_a = device.build(
        "nix/store/aaaa-agent-harbor-cli-0.6.16/bin/.ah-wrapped",
        b'A',
    );
    let signed_c = device.signed_build(
        "signed-cli/cccc-agent-harbor-cli-0.6.17/bin/.ah-wrapped",
        b'C',
    );
    let signed_d = device.signed_build(
        "signed-cli/dddd-agent-harbor-cli-0.6.18/bin/.ah-wrapped",
        b'D',
    );
    let at = |log: &FailureLog| format!("log {}", log.path().display());
    let local_problems = |checks: &Value, log: &FailureLog| {
        checks
            .as_array()
            .and_then(|checks| checks.iter().find(|check| check["ca"] == "local"))
            .unwrap_or_else(|| panic!("a local entry in {checks} ({})", at(log)))["problems"]
            .clone()
    };

    // ---- the ad-hoc build A creates the device CA ----
    assert_eq!(
        device.fix_proxy_trust(&mut log, "A-fix-proxy-trust", &build_a).await,
        Some(0),
        "build A's repair ({})",
        at(&log)
    );

    // ---- the first signed build: health says to re-create once ----
    let problems = local_problems(&device.health(&mut log, "C-health", &signed_c).await, &log);
    let text = problems.to_string();
    for needle in [
        "cannot read the private key without an approval",
        "signed by the Apple team TEAM000001",
        "Run `ah health fix-proxy-trust` once",
        "later builds signed by the team read it with no approval",
    ] {
        assert!(text.contains(needle), "{needle:?} in {text} ({})", at(&log));
    }
    device.set_approval(Approval::Approve);
    assert_eq!(
        device.fix_proxy_trust(&mut log, "C-fix-proxy-trust", &signed_c).await,
        Some(0),
        "build C's repair ({})",
        at(&log)
    );
    assert_eq!(device.keychain_state().dialogs(), 1, "the one approval");
    let item = device
        .keychain_state()
        .items
        .into_iter()
        .find(|(account, _)| !account.ends_with(".staged"))
        .expect("the device CA's item")
        .1;
    assert_eq!(item.partitions, vec![format!("teamid:{TEAM}")]);

    // ---- the next pin bump, signed by the same team: nothing asks ----
    device.set_approval(Approval::Deny);
    for label in ["D-agy-1", "D-agy-2"] {
        let (code, stderr, _, record) =
            device.launch(&mut log, label, Agent::Agy, &signed_d, LAUNCH_DEADLINE).await;
        assert_eq!(code, Some(0), "{label}: {stderr} ({})", at(&log));
        let record = record.expect("agy started");
        assert_eq!(
            record["handshake"],
            "ok",
            "{label}: signed by the device CA: {record} ({})",
            at(&log)
        );
    }
    let (code, stderr, _, record) = device
        .launch(
            &mut log,
            "D-claude",
            Agent::Claude,
            &signed_d,
            LAUNCH_DEADLINE,
        )
        .await;
    assert_eq!(code, Some(0), "build D's claude: {stderr} ({})", at(&log));
    assert_eq!(
        record.expect("claude started")["handshake"],
        "ok",
        "({})",
        at(&log)
    );
    assert!(
        !stderr.contains("may not read the device CA's private key"),
        "no notice: {stderr} ({})",
        at(&log)
    );
    // The scripted `security` of the test seam reports no trust setting, so
    // the trust problem stays; nothing about the key may.
    let problems = local_problems(&device.health(&mut log, "D-health", &signed_d).await, &log);
    let key_problems: Vec<&Value> = problems
        .as_array()
        .expect("a list of problems")
        .iter()
        .filter(|problem| {
            let text = problem.to_string();
            text.contains("key") || text.contains("access list") || text.contains("Keychain")
        })
        .collect();
    assert!(
        key_problems.is_empty(),
        "no key problem for build D: {problems} ({})",
        at(&log)
    );
    let state = device.keychain_state();
    assert_eq!(state.dialogs(), 1, "no dialog after the one approval");
    assert!(
        events_of(&state, &signed_d)
            .iter()
            .all(|(operation, outcome)| operation == "read" && *outcome == Outcome::Granted),
        "{:?}",
        events_of(&state, &signed_d)
    );
    assert!(
        events_of(&state, &device.proxy).is_empty(),
        "llm-api-proxy never reads the Keychain: {:?}",
        state.events
    );
}
