// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One real Codex turn, recorded by `ah agent record`, through one of the
//! LLM proxy's paths to the scenario LLM mock. Shared by the Halt Discovery
//! end-to-end tests (`codex_overload_prevented_halt.rs`,
//! `llm_traffic_capture_ahr.rs`): what differs between them is the scenario,
//! the proxy's flags and what they read out of the AHR file afterwards.
//!
//! The LLM is the scenario mock (`llm-api-proxy test-server`); Codex, both
//! proxy paths and the recorder are the production code.
#![allow(dead_code)]

use std::{
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::{Duration, Instant},
};

use tokio::process::Command;

use crate::capture_ahr::{ah_path, llm_api_proxy_path, write_command_log};

/// Upper bound on one recorded Codex run.
pub(crate) const RECORD_TIMEOUT: Duration = Duration::from_secs(120);

/// The proxy path Codex's traffic takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProxyPath {
    /// `llm-api-proxy proxy` (request rewriting), Codex on an HTTP-only
    /// Responses provider.
    Rewriting,
    /// `llm-api-proxy proxy`, Codex on a provider that declares
    /// `supports_websockets`: the proxy's Responses-WebSocket handler.
    RewritingWebSocket,
    /// TLS MITM, Codex on an HTTP-only Responses provider.
    MitmHttp,
    /// TLS MITM, Codex's built-in provider over the Responses WebSocket.
    MitmWebSocket,
}

impl ProxyPath {
    pub(crate) fn label(self) -> &'static str {
        match self {
            ProxyPath::Rewriting => "rewriting",
            ProxyPath::RewritingWebSocket => "rewriting-ws",
            ProxyPath::MitmHttp => "mitm-http",
            ProxyPath::MitmWebSocket => "mitm-ws",
        }
    }

    /// Whether the path is the forwarding (request-rewriting) proxy.
    pub(crate) fn is_rewriting(self) -> bool {
        matches!(self, ProxyPath::Rewriting | ProxyPath::RewritingWebSocket)
    }
}

/// The Codex binary under test: `AH_CODEX_BINARY`, or `codex` on `PATH`.
pub(crate) fn codex_bin() -> Option<PathBuf> {
    std::env::var_os("AH_CODEX_BINARY")
        .map(PathBuf::from)
        .or_else(|| which::which("codex").ok())
}

/// Poll `file` until it contains `needle` followed by a port number.
pub(crate) async fn wait_for_port(file: &Path, needle: &str) -> u16 {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(text) = std::fs::read_to_string(file) {
            if let Some(port) = text.split(needle).nth(1).and_then(|rest| {
                rest.trim_start()
                    .split(|c: char| !c.is_ascii_digit())
                    .next()
                    .and_then(|digits| digits.parse().ok())
            }) {
                return port;
            }
        }
        assert!(
            Instant::now() < deadline,
            "{} never reported its port ({needle})",
            file.display()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub(crate) fn spawn_logged(program: &Path, args: &[String], log: &Path) -> tokio::process::Child {
    spawn_logged_with_env(program, args, &[], log)
}

/// [`spawn_logged`] with `env` added to the process's environment.
pub(crate) fn spawn_logged_with_env(
    program: &Path,
    args: &[String],
    env: &[(&str, std::ffi::OsString)],
    log: &Path,
) -> tokio::process::Child {
    let out = std::fs::File::create(log).expect("create process log");
    let err = out.try_clone().expect("clone process log");
    Command::new(program)
        .args(args)
        .envs(env.iter().map(|(name, value)| (*name, value)))
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .kill_on_drop(true)
        .spawn()
        .unwrap_or_else(|error| panic!("spawn {}: {error}", program.display()))
}

/// The mock's request log: one JSON object per answered request (with
/// `--minimize-logs`), its body under `body` and headers under `headers`.
pub(crate) fn upstream_requests(request_log: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(request_log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .collect()
}

/// `/responses` requests the scenario mock answered.
pub(crate) fn count_upstream_requests(request_log: &Path) -> usize {
    upstream_requests(request_log)
        .iter()
        .filter(|entry| {
            entry["type"] == "response"
                && entry["path"].as_str().is_some_and(|path| path.ends_with("/responses"))
        })
        .count()
}

/// A Codex provider at `base_url` that speaks the Responses API over HTTP,
/// or over the Responses WebSocket when `websockets` (a custom provider
/// leaves WebSockets off unless it declares `supports_websockets`).
fn provider_config(base_url: &str, websockets: bool, extra_fields: &[String]) -> Vec<String> {
    let extra: String = extra_fields.iter().map(|field| format!(", {field}")).collect();
    vec![
        "-c".to_string(),
        format!(
            "model_providers.ah={{ name = \"ah\", base_url = \"{base_url}\", \
             env_key = \"OPENAI_API_KEY\", wire_api = \"responses\", \
             supports_websockets = {websockets}{extra} }}"
        ),
        "-c".to_string(),
        "model_provider=\"ah\"".to_string(),
    ]
}

fn codex_exec_args(codex: &Path, provider_config: &[String], prompt: &str) -> Vec<String> {
    let mut args = vec![codex.display().to_string(), "exec".to_string()];
    args.extend(provider_config.iter().cloned());
    args.extend(
        [
            "--skip-git-repo-check",
            "--json",
            "-c",
            "model=gpt-5.1-codex",
        ]
        .map(str::to_string),
    );
    args.push(prompt.to_string());
    args
}

/// Codex's interactive TUI with `prompt` submitted at start, without
/// approvals or a sandbox. The working directory's trust and the disabled
/// update check are in its `config.toml` ([`interactive_codex_config`]).
fn codex_tui_args(codex: &Path, provider_config: &[String], prompt: &str) -> Vec<String> {
    let mut args = vec![codex.display().to_string()];
    args.extend(provider_config.iter().cloned());
    args.extend(
        [
            "-c",
            "model=gpt-5.1-codex",
            "--dangerously-bypass-approvals-and-sandbox",
        ]
        .map(str::to_string),
    );
    args.push(prompt.to_string());
    args
}

/// The interactive TUI's `config.toml`: [`HERMETIC_CODEX_CONFIG`], no
/// start-up update check (it reaches the network and may show a dialog),
/// and `work` trusted, so the TUI opens at its composer and submits the
/// prompt instead of asking whether to trust the folder. Codex shows that
/// question for a `-c projects."<work>".trust_level="trusted"` override
/// (measured on 0.154.0), so the trust is in the file.
fn interactive_codex_config(work: &Path) -> String {
    format!(
        "check_for_update_on_startup = false\n\n{HERMETIC_CODEX_CONFIG}\n\
         [projects.{work:?}]\ntrust_level = \"trusted\"\n",
        work = work.display().to_string()
    )
}

/// [`codex_exec_args`] or [`codex_tui_args`], as `options` asks.
fn codex_args(
    codex: &Path,
    provider_config: &[String],
    prompt: &str,
    options: &CodexRecordOptions,
) -> Vec<String> {
    if options.interactive {
        codex_tui_args(codex, provider_config, prompt)
    } else {
        codex_exec_args(codex, provider_config, prompt)
    }
}

/// Environment a host shell may carry that would steer Codex or its HTTP
/// stack away from the path under test.
const SCRUBBED_ENV: &[&str] = &[
    "OPENAI_BASE_URL",
    "OPENAI_API_BASE",
    "CODEX_API_BASE",
    "OPENAI_API_KEY",
    "CODEX_API_KEY",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "ALL_PROXY",
    "https_proxy",
    "http_proxy",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
    "CODEX_HOME",
    "AH_NOTIFICATION_SOCKET",
    "AH_THIRD_PARTY_GRANT",
];

/// One recorded Codex turn to run.
pub(crate) struct CodexRecordRun {
    /// The proxy path.
    pub(crate) path: ProxyPath,
    /// Prefix of the run's temporary directory (and of its session id).
    pub(crate) name: String,
    /// The scenario the mock plays.
    pub(crate) scenario_yaml: String,
    /// Extra flags for the proxy (`proxy` or `raw-tls-mitm-launch`).
    pub(crate) proxy_args: Vec<String>,
    /// The prompt Codex is given.
    pub(crate) prompt: String,
    /// The key Codex sends (its `OPENAI_API_KEY`). On the rewriting path it
    /// is also the session key the proxy routes on.
    pub(crate) api_key: String,
    /// Files written into Codex's working directory before the run, by name
    /// (`AGENTS.md`, which Codex sends to the model as instructions).
    pub(crate) work_files: Vec<(String, String)>,
}

/// How a run departs from the defaults [`record_codex_through_proxy`] uses.
#[derive(Debug, Clone, Default)]
pub(crate) struct CodexRecordOptions {
    /// Record as `--agent-software codex` with the run's `CODEX_HOME`, which
    /// starts the recorder's watch of Codex's session file and with it the
    /// detection of the end of Codex's turn (its `task_complete`), as
    /// `ah agent start codex` records a session.
    pub(crate) watch_codex_session: bool,
    /// Extra fields of Codex's provider table (`request_max_retries = 0`,
    /// …). On [`ProxyPath::MitmWebSocket`] they replace the built-in
    /// provider, whose settings Codex refuses to override, with a custom one
    /// at the same URL that speaks the Responses WebSocket.
    pub(crate) provider_fields: Vec<String>,
    /// Keep the recorded command running this long after Codex exits, so
    /// the recorder observes the end of Codex's turn (its `task_complete`)
    /// while the session is still alive, as it does in an interactive
    /// session that waits for its next prompt.
    pub(crate) linger_after_codex: Option<Duration>,
    /// Agent Harbor configuration (TOML) for the recorder, written to the
    /// run's directory and passed as `ah --config`, the highest file layer
    /// (`[anti_halting.overload_resume]`, …). `None` passes none.
    pub(crate) ah_config: Option<String>,
    /// Run Codex's interactive TUI instead of `codex exec`: the prompt is
    /// its positional argument, submitted at start, and the TUI stays open
    /// at its composer after the turn, as a person's session does. Codex is
    /// logged in with the run's key (`auth.json`), trusts the working
    /// directory and runs without approvals, so no dialog stands between
    /// the start and the first turn. The recorder serves a session socket
    /// ([`InteractiveSession::session_socket`]). Only
    /// [`record_codex_interactive`] runs such a session, because it never
    /// ends by itself.
    pub(crate) interactive: bool,
    /// Give the session a notification queue: a migrated daemon database in
    /// the run's isolated `AH_HOME`, written directly by the recorder (no
    /// daemon runs, and `AH_DAEMON_PID_FILE` names none, so the developer's
    /// own daemon is never asked). [`class_one_lines`] reads it back.
    pub(crate) notification_queue: bool,
}

/// The daemon database of a run's isolated `AH_HOME`
/// ([`CodexRecordOptions::notification_queue`]).
pub(crate) fn notification_database(dir: &Path) -> PathBuf {
    dir.join(".test-ah-state").join("daemon.sqlite")
}

/// Every line on session `session_id`'s notification queue in the run's
/// database, in order, as `ah agent monitor` reads them.
pub(crate) async fn class_one_lines(
    dir: &Path,
    session_id: &str,
) -> Vec<ah_notification_routing::NotificationEvent> {
    let url = format!("sqlite:{}", notification_database(dir).display());
    let store = ah_notification_routing::NotificationStore::open_at_url(&url)
        .await
        .expect("open the run's notification store");
    ah_notification_routing::AgentEventQueue::new(
        store.pool().clone(),
        ah_notification_routing::AdmissionAllowlist::new(),
    )
    .read_from(
        ah_local_db::DEFAULT_TENANT_ID,
        session_id,
        ah_notification_routing::NO_EVENT_SEEN,
    )
    .await
    .expect("read the session's queue")
}

/// What a run left behind. The directory is kept until the caller removes it
/// ([`Self::cleanup`]), so a failing assertion leaves the logs to read.
pub(crate) struct CodexRecordOutcome {
    pub(crate) dir: PathBuf,
    pub(crate) ahr: PathBuf,
    pub(crate) request_log: PathBuf,
    pub(crate) session_id: String,
    pub(crate) output: Output,
    /// A line naming the path and where the logs are, for assertion messages.
    pub(crate) context: String,
}

impl CodexRecordOutcome {
    pub(crate) fn cleanup(&self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The `config.toml` written into every run's isolated `CODEX_HOME`, which
/// makes the recorded tree hermetic: the LLM endpoint under test is the only
/// thing Codex is allowed to reach.
///
/// `features.plugins = false` is what buys that. With plugins enabled (the
/// built-in default: `codex-rs/features/src/lib.rs`, `Feature::Plugins` is
/// `Stage::Stable` with `default_enabled: true`) Codex starts a
/// `plugins-curated-repo-sync` thread on every `codex exec`, which runs
/// `git ls-remote` and `git fetch --depth 1` against a HARD-CODED
/// `https://github.com/openai/plugins.git`
/// (`codex-rs/core-plugins/src/startup_sync.rs`, `OPENAI_PLUGINS_GIT_URL`).
/// That call is pure startup work — it has nothing to do with the proxy path
/// under test — but `codex exec` does not exit while it runs, the supervisor
/// cannot retire a root that has not exited, and the recorder cannot exit
/// before the supervisor, so a slow or throttled github reply is spent out of
/// these cells' [`RECORD_TIMEOUT`] instead of out of the turn. Measured: it
/// hung twelve cells at the `ls-remote` stage, ~116s after their turn had
/// already finished. See
/// `issues/2026-11-02-the-recorder-wrapped-codex-e2e-cells-time-out-deterministically-under-cargo-nextest-on-macos-with-codex-still-alive-after-task-complete.org`.
///
/// Why this key and not the alternatives, all measured on codex 0.154.0:
/// seeding the snapshot the sync looks for (`.tmp/plugins.sha` plus
/// `.tmp/plugins/.agents/plugins/marketplace.json`) does NOT help, because
/// `sync_openai_plugins_repo_via_git` runs `ls-remote` *before* it compares
/// the local sha, so the network call happens either way; and
/// `CODEX_SANDBOX_NETWORK_DISABLED` / `CODEX_NETWORK_PROXY_ACTIVE` are not
/// read by the sync at all. `features.plugins = false` gates it at the only
/// place it is gated: `PluginManager::maybe_start_curated_repo_sync_for_config`
/// runs only `if config.plugins_enabled`, which is
/// `features.enabled(Feature::Plugins)`.
///
/// This does not weaken what the cells assert. `CODEX_HOME` is a fresh
/// directory per run, so no plugin is installed and the effective plugin set
/// is empty with the feature on or off; the cells assert on the proxy's
/// overload absorption and on the AHR capture of Codex's LLM traffic, neither
/// of which involves a plugin.
const HERMETIC_CODEX_CONFIG: &str = "\
# Written by crates/ah-command-trace-e2e-tests/tests/support/codex_proxy_record.rs.
# Keeps the recorded Codex tree off the network except for the proxy under
# test: `plugins` would otherwise fetch github.com/openai/plugins.git at
# startup and hold the recorder open past the test's own timeout.
[features]
plugins = false
";

/// Fail closed on the hermeticity [`HERMETIC_CODEX_CONFIG`] buys.
///
/// The curated-plugins sync takes its lock before it spawns any git, and the
/// lock file it creates outlives the run
/// (`lock_curated_plugins_startup_sync` → `<CODEX_HOME>/.tmp/plugins.sync.lock`
/// in `codex-rs/core-plugins/src/startup_sync.rs`), so its absence is the
/// cheapest post-hoc witness that the thread never reached the network — it
/// catches a sync that started even if its git call failed fast. The other two
/// names are what the sync leaves when it gets further: `git-XXXXXX` is the
/// `ls-remote` scratch repo the twelve measured hangs were stuck in, and
/// `plugins-clone-*` / `plugins.sha` are the fetch and its result.
///
/// Without this check a future Codex that re-enables the sync (or renames the
/// feature key) would silently restore the 120s hang, and the only symptom
/// would be the bare timeout panic the issue complains about.
fn assert_curated_plugins_sync_never_ran(codex_home: &Path) {
    let tmp = codex_home.join(".tmp");
    let traces: Vec<String> = std::fs::read_dir(&tmp)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            name == "plugins.sync.lock"
                || name == "plugins.sha"
                || name == "plugins"
                || name.starts_with("git-")
                || name.starts_with("plugins-clone-")
        })
        .collect();
    assert!(
        traces.is_empty(),
        "the recorded Codex ran its curated-plugins sync against github.com \
         despite `features.plugins = false`: {traces:?} in {}. The cells are no \
         longer hermetic and will hang on a slow github; see the issue named in \
         HERMETIC_CODEX_CONFIG.",
        tmp.display()
    );
}

/// Run one Codex turn recorded by `ah agent record` through `run.path`.
pub(crate) async fn record_codex_through_proxy(run: CodexRecordRun) -> CodexRecordOutcome {
    record_codex_through_proxy_with(run, CodexRecordOptions::default()).await
}

/// [`record_codex_through_proxy`] with `options`.
pub(crate) async fn record_codex_through_proxy_with(
    run: CodexRecordRun,
    options: CodexRecordOptions,
) -> CodexRecordOutcome {
    assert!(
        !options.interactive,
        "an interactive Codex never exits by itself: use record_codex_interactive"
    );
    let mut launched = launch(run, options).await;
    let output = tokio::time::timeout(RECORD_TIMEOUT, launched.cmd.output())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "recorded Codex run timed out; logs in {}",
                launched.dir.display()
            )
        })
        .expect("run ah agent record");
    launched.finish(output).await
}

/// A running interactive recording, as [`record_codex_interactive`] hands
/// it to the caller's driver.
pub(crate) struct InteractiveSession {
    /// The run's directory (logs, the AHR file, the mock's request log).
    pub(crate) dir: PathBuf,
    /// The AHR file the recorder is writing.
    pub(crate) ahr: PathBuf,
    /// The scenario mock's request log.
    pub(crate) request_log: PathBuf,
    /// The recorder's session socket: `TaskManagerMessage::InjectInput`
    /// frames sent to it are written to Codex's terminal, as a follower's
    /// keystrokes are.
    pub(crate) session_socket: PathBuf,
    /// The recorder's stdout: in `--headless` mode, the agent's terminal
    /// output mirrored.
    pub(crate) screen_log: PathBuf,
}

impl InteractiveSession {
    /// The session events recorded so far, or `None` while the AHR file
    /// cannot be read yet (the recorder writes it as the session runs).
    pub(crate) fn events_so_far(&self) -> Option<Vec<ah_rest_api_contract::types::SessionEvent>> {
        let replay = ah_recorder::replay_ahr_file(&self.ahr).ok()?;
        Some(
            replay
                .events
                .into_iter()
                .filter_map(|event| match event {
                    ah_recorder::AhrEvent::AgentEvent { payload, .. } => {
                        serde_json::from_slice(&payload).ok()
                    }
                    _ => None,
                })
                .collect(),
        )
    }

    /// Send `frames` to the recorder's session socket and wait for it to
    /// acknowledge them (`ah_core::session_control`).
    pub(crate) async fn send(
        &self,
        frames: &[ah_core::task_manager_wire::TaskManagerMessage],
    ) -> ah_core::session_control::SessionControlOutcome {
        let mut stream = tokio::net::UnixStream::connect(&self.session_socket)
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "connect to the session socket {}: {error}",
                    self.session_socket.display()
                )
            });
        ah_core::session_control::send_acknowledged(
            &mut stream,
            frames,
            ah_core::session_control::SESSION_CONTROL_ACK_TIMEOUT,
        )
        .await
        .expect("write to the session socket")
    }
}

/// Record Codex's interactive TUI ([`CodexRecordOptions::interactive`])
/// through `run.path`, run `drive` while it is open, then end the recording
/// with `SIGTERM`, as a person closing the session's terminal ends it.
///
/// `drive` returns when the scenario it plays out is done; it is bounded by
/// [`RECORD_TIMEOUT`] like a non-interactive run, and the recorder's exit
/// after the `SIGTERM` by 30 s.
pub(crate) async fn record_codex_interactive<F>(
    run: CodexRecordRun,
    options: CodexRecordOptions,
    drive: F,
) -> CodexRecordOutcome
where
    F: FnOnce(
        InteractiveSession,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>,
{
    let options = CodexRecordOptions {
        interactive: true,
        ..options
    };
    let mut launched = launch(run, options).await;
    let screen_log = launched.dir.join("screen.log");
    let screen = std::fs::File::create(&screen_log).expect("create the screen log");
    launched
        .cmd
        .stdin(Stdio::null())
        .stdout(screen.try_clone().expect("clone the screen log"))
        .stderr(screen);
    let mut recorder = launched.cmd.spawn().expect("spawn ah agent record");
    let session = InteractiveSession {
        dir: launched.dir.clone(),
        ahr: launched.ahr.clone(),
        request_log: launched.request_log.clone(),
        session_socket: launched.session_socket.clone(),
        screen_log,
    };
    let driven = tokio::time::timeout(RECORD_TIMEOUT, drive(session)).await;
    if let Some(pid) = recorder.id() {
        // The recorder this function spawned, still ours: it has not been
        // reaped, so the pid cannot have been reused. `libc` rather than
        // `nix`, which this crate depends on only on Linux.
        let pid = libc::pid_t::try_from(pid).expect("pid fits pid_t");
        // SAFETY: kill(2) takes plain integers and touches no memory of ours.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
    let status = tokio::time::timeout(Duration::from_secs(30), recorder.wait()).await;
    let status = match status {
        Ok(status) => status.expect("wait for ah agent record"),
        Err(_) => {
            let _ = recorder.kill().await;
            panic!(
                "ah agent record did not exit within 30 s of SIGTERM; logs in {}",
                launched.dir.display()
            );
        }
    };
    if driven.is_err() {
        panic!(
            "the interactive Codex scenario did not finish within {RECORD_TIMEOUT:?}; logs in {}",
            launched.dir.display()
        );
    }
    launched
        .finish(Output {
            status,
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
        .await
}

/// A recording set up and ready to start: the mock and the proxy are
/// running, `cmd` is the `ah agent record` command line.
struct Launched {
    cmd: Command,
    mock: tokio::process::Child,
    forwarding_proxy: Option<tokio::process::Child>,
    dir: PathBuf,
    log_path: PathBuf,
    codex_home: PathBuf,
    ahr: PathBuf,
    request_log: PathBuf,
    session_id: String,
    session_socket: PathBuf,
    path: ProxyPath,
    /// Holds the notification and session sockets' directory until the run
    /// ends.
    _socket_dir: tempfile::TempDir,
}

impl Launched {
    /// Stop the mock and the proxy, check hermeticity, and describe the run.
    async fn finish(mut self, output: Output) -> CodexRecordOutcome {
        write_command_log(&self.log_path, &output);
        if let Some(mut forwarding_proxy) = self.forwarding_proxy.take() {
            let _ = forwarding_proxy.kill().await;
        }
        let _ = self.mock.kill().await;
        assert_curated_plugins_sync_never_ran(&self.codex_home);

        let context = format!(
            "path={}; logs in {} (record log {} bytes)",
            self.path.label(),
            self.dir.display(),
            crate::capture_ahr::file_size(&self.log_path)
        );
        CodexRecordOutcome {
            dir: self.dir,
            ahr: self.ahr,
            request_log: self.request_log,
            session_id: self.session_id,
            output,
            context,
        }
    }
}

/// Start the scenario mock and the proxy for `run` and build the recorder's
/// command line.
async fn launch(run: CodexRecordRun, options: CodexRecordOptions) -> Launched {
    let codex = codex_bin().expect("codex binary (checked by the caller)");
    let ah = ah_path();
    let proxy = llm_api_proxy_path();
    let dir_buf = tempfile::Builder::new()
        .prefix(&format!("{}-{}-", run.name, run.path.label()))
        .tempdir()
        .expect("tempdir")
        .keep();
    let dir = dir_buf.as_path();
    let log_path = dir.join("record.log");
    let codex_home = dir.join("codex-home");
    let work = dir.join("work");
    std::fs::create_dir_all(&codex_home).expect("create CODEX_HOME");
    std::fs::write(codex_home.join("config.toml"), HERMETIC_CODEX_CONFIG)
        .expect("write the hermetic CODEX_HOME config");
    std::fs::create_dir_all(&work).expect("create work dir");
    for (name, content) in &run.work_files {
        std::fs::write(work.join(name), content).expect("write work file");
    }
    if options.interactive {
        std::fs::write(
            codex_home.join("config.toml"),
            interactive_codex_config(&work),
        )
        .expect("write the interactive CODEX_HOME config");
        // The TUI starts at a login screen without a stored login, even with
        // `OPENAI_API_KEY` set; an API-key login is the run's key.
        std::fs::write(
            codex_home.join("auth.json"),
            serde_json::json!({"auth_mode": "apikey", "OPENAI_API_KEY": run.api_key}).to_string(),
        )
        .expect("write Codex's auth.json");
    }

    let scenario_file = dir.join("scenario.yaml");
    std::fs::write(&scenario_file, &run.scenario_yaml).expect("write scenario");
    let request_log = dir.join("upstream-requests.jsonl");
    let mock_log = dir.join("scenario-mock.log");
    let mock = spawn_logged(
        &proxy,
        &[
            "test-server".to_string(),
            "--port".to_string(),
            "0".to_string(),
            "--scenario-file".to_string(),
            scenario_file.display().to_string(),
            "--agent-type".to_string(),
            "codex".to_string(),
            "--request-log".to_string(),
            request_log.display().to_string(),
            // The request log records an answered request only with these.
            "--log-headers".to_string(),
            "--log-body".to_string(),
            "--log-responses".to_string(),
            "--minimize-logs".to_string(),
        ],
        &mock_log,
    );
    let mock_url = format!(
        "http://127.0.0.1:{}",
        wait_for_port(&mock_log, "listening on port").await
    );

    // A Unix socket path is limited to ~104 bytes: keep it short.
    let socket_dir = tempfile::Builder::new().prefix("hd-").tempdir_in("/tmp").expect("socket dir");
    let socket = socket_dir.path().join("n.sock");
    let session_socket = socket_dir.path().join("s.sock");
    let session_id = format!("{}-{}", run.name, run.path.label());

    let mut forwarding_proxy = None;
    let child: Vec<String> = match run.path {
        ProxyPath::Rewriting | ProxyPath::RewritingWebSocket => {
            let proxy_log = dir.join("proxy.log");
            let mut args = vec![
                "proxy".to_string(),
                "--port".to_string(),
                "0".to_string(),
                "--api-key".to_string(),
                "placeholder".to_string(),
                "--notification-socket".to_string(),
                socket.display().to_string(),
            ];
            args.extend(run.proxy_args.iter().cloned());
            // The recorder declares the notification frames it reads to the
            // command it records, and a capture launched inside that command
            // inherits the declaration. This proxy is launched by the test,
            // outside the recorded command, so the test declares for the
            // recorder what it reads on this socket: the absorbed-hold reason
            // (`AH_NOTIFICATION_HOLD_REASON`, Session-Analytics M7 D2) and the
            // overload notices (`AH_NOTIFICATION_OVERLOAD_HOLD`, HD-AREQ6).
            forwarding_proxy = Some(spawn_logged_with_env(
                &proxy,
                &args,
                &[
                    (
                        "AH_NOTIFICATION_HOLD_REASON",
                        socket.clone().into_os_string(),
                    ),
                    (
                        "AH_NOTIFICATION_OVERLOAD_HOLD",
                        socket.clone().into_os_string(),
                    ),
                ],
                &proxy_log,
            ));
            let proxy_port = wait_for_port(&proxy_log, "listening on port").await;
            let prepared = reqwest::Client::builder()
                .no_proxy()
                .build()
                .expect("http client")
                .post(format!("http://127.0.0.1:{proxy_port}/prepare-session"))
                .json(&serde_json::json!({
                    "api_key": run.api_key,
                    "providers": [{
                        "name": "openai",
                        "base_url": format!("{mock_url}/v1"),
                        "headers": {"authorization": "Bearer upstream-placeholder"},
                    }],
                    "model_mappings": [{
                        "source_pattern": "gpt",
                        "provider": "openai",
                        "model": "gpt-5.1-codex",
                    }],
                    "default_provider": "openai",
                    "auto_switch_enabled": false,
                }))
                .send()
                .await
                .expect("prepare-session");
            assert!(
                prepared.status().is_success(),
                "prepare-session: {prepared:?}"
            );
            codex_args(
                &codex,
                &provider_config(
                    &format!("http://127.0.0.1:{proxy_port}/v1"),
                    run.path == ProxyPath::RewritingWebSocket,
                    &options.provider_fields,
                ),
                &run.prompt,
                &options,
            )
        }
        ProxyPath::MitmHttp | ProxyPath::MitmWebSocket => {
            let route = |host: &str| format!("{host}={mock_url},backend={mock_url}");
            let mut args = vec![
                proxy.display().to_string(),
                "raw-tls-mitm-launch".to_string(),
                // Codex reaches the interceptor through HTTPS_PROXY; the
                // redirect origin is required by the flag but matches nothing
                // Codex connects to. On macOS the `Redirector::Native` shim
                // does load into Codex (it is dynamically linked there, unlike
                // the static Linux binary) and its `connect(2)` hook sees every
                // connection, but no rule matches this dummy origin, so the
                // redirection is HTTPS_PROXY's on both platforms. Measured in
                // H5; see specs/Halt-Discovery.md § Provider overload
                // absorption.
                "--origin".to_string(),
                "127.0.0.1:9".to_string(),
                "--out-dir".to_string(),
                dir.join("mitm").display().to_string(),
                "--inject-codex-ca".to_string(),
                "--route".to_string(),
                route("api.openai.com"),
                "--route".to_string(),
                route("chatgpt.com"),
                "--notification-socket".to_string(),
                socket.display().to_string(),
            ];
            args.extend(run.proxy_args.iter().cloned());
            if options.interactive {
                // The TUI refuses to start without a terminal ("stdout is
                // not a terminal"): give it the recorder's PTY.
                args.push("--inherit-child-stdio".to_string());
            }
            for assignment in [
                "HTTPS_PROXY=http://{mitm_addr}",
                "HTTP_PROXY=http://{mitm_addr}",
                "ALL_PROXY=http://{mitm_addr}",
                "https_proxy=http://{mitm_addr}",
                "http_proxy=http://{mitm_addr}",
                "all_proxy=http://{mitm_addr}",
                "NO_PROXY=localhost,127.0.0.1,::1",
                "no_proxy=localhost,127.0.0.1,::1",
            ] {
                args.push("--child-env-template".to_string());
                args.push(assignment.to_string());
            }
            args.push("--".to_string());
            let provider = if run.path == ProxyPath::MitmHttp {
                provider_config("https://api.openai.com/v1", false, &options.provider_fields)
            } else if options.provider_fields.is_empty() {
                Vec::new()
            } else {
                provider_config("https://api.openai.com/v1", true, &options.provider_fields)
            };
            args.extend(codex_args(&codex, &provider, &run.prompt, &options));
            args
        }
    };

    let child: Vec<String> = match options.linger_after_codex {
        None => child,
        Some(linger) => {
            let mut wrapped = vec![
                "sh".to_string(),
                "-c".to_string(),
                format!(
                    "\"$@\"; status=$?; sleep {}; exit $status",
                    linger.as_secs_f64()
                ),
                "sh".to_string(),
            ];
            wrapped.extend(child);
            wrapped
        }
    };
    let ahr = dir.join("session.ahr");
    let mut cmd = Command::new(&ah);
    crate::capture_ahr::clear_enclosing_session_env(&mut cmd);
    if let Some(config) = &options.ah_config {
        let path = dir.join("ah-config.toml");
        std::fs::write(&path, config).expect("write the recorder's ah configuration");
        cmd.arg("--config").arg(path);
    }
    cmd.args(["agent", "record", "--headless", "--out-file"])
        .arg(&ahr)
        .arg("--notification-socket")
        .arg(&socket)
        .args(if options.interactive {
            vec![
                "--session-socket".to_string(),
                session_socket.display().to_string(),
            ]
        } else {
            Vec::new()
        })
        .args(if options.watch_codex_session {
            vec![
                "--agent-software".to_string(),
                "codex".to_string(),
                "--env".to_string(),
                format!("CODEX_HOME={}", codex_home.display()),
            ]
        } else {
            Vec::new()
        })
        .args([
            "--session-id",
            &session_id,
            "--cols",
            "120",
            "--rows",
            "40",
            "--",
        ])
        .args(&child)
        .current_dir(&work)
        .env("AH_TUI_MINIMAL_TERMINAL", "1")
        .env("AH_CMDTRACE_LOG", "0")
        .env("STACKABLE_HOOKS_LOG", "0")
        .kill_on_drop(true);
    for name in SCRUBBED_ENV {
        cmd.env_remove(name);
    }
    cmd.env("CODEX_HOME", &codex_home)
        .env("OPENAI_API_KEY", &run.api_key)
        .env("CODEX_API_KEY", &run.api_key);
    if !run.path.is_rewriting() {
        cmd.env("OPENAI_BASE_URL", "https://api.openai.com/v1");
    }
    std::fs::create_dir_all(dir.join(".test-home")).expect("create isolated test home");
    std::fs::create_dir_all(dir.join(".test-ah-state")).expect("create isolated AH_HOME");
    cmd.env("_AH_TEST_HOME", dir.join(".test-home"))
        .env("AH_HOME", dir.join(".test-ah-state"));
    if options.notification_queue {
        let database = notification_database(dir);
        let url = format!("sqlite:{}", database.display());
        drop(
            ah_local_db::Database::open(&url, &Default::default())
                .await
                .expect("migrate the run's daemon database"),
        );
        drop(
            ah_notification_routing::NotificationStore::open_at_url(&url)
                .await
                .expect("migrate the run's notification schema"),
        );
        cmd.env("AH_DAEMON_DB_PATH", &database)
            .env("AH_DAEMON_PID_FILE", dir.join("no-daemon.pid"))
            .env_remove("AH_TENANT_ID");
    }

    Launched {
        cmd,
        mock,
        forwarding_proxy,
        dir: dir_buf,
        log_path,
        codex_home,
        ahr,
        request_log,
        session_id,
        session_socket,
        path: run.path,
        _socket_dir: socket_dir,
    }
}
