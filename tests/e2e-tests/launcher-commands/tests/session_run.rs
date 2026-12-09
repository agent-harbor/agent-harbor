// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! `ah session run <SESSION_ID> -- <COMMAND>` runs a command in the session's
//! workspace, with the caller's own rights and not under the agent's sandbox,
//! and exits with the command's status (`specs/CLI/session.md` § "ah session
//! run"; `specs/TUI-PRD.md` § Task Window and Workspace Tools; milestone M2
//! of `milestones/2026-11-17-TUI-Workspace-Tools.milestones.org`). A session
//! this machine does not run is refused as not supported yet, with a non-zero
//! exit.
//!
//! The local and remote cases run on Linux and macOS. The sandbox case is
//! Linux only for now; its documentation says why.
//!
//! ## What runs
//!
//! The real `ah` binary, in an isolated `AH_HOME` with its own local daemon
//! (started by the launch itself, as in production). A local session is made
//! by a real recorded foreground launch, `ah claude … -- -p <prompt>`, whose
//! session the daemon registers with its workspace; `ah session run` then
//! resolves that session the way a user's would. The remote case runs the
//! real REST server in this process, over its own SQLite database, holding a
//! session `ah task create --remote-server` created on it.
//!
//! The fixtures live under Cargo's per-target temporary directory, not under
//! `/tmp`: the agent's sandbox gives the agent a private `/tmp`, so a stand-in
//! agent placed there could not even be started inside it. On macOS they live
//! under the system temporary directory instead, which keeps the private
//! daemon's socket paths within the platform's limit; no macOS case runs its
//! agent in the sandbox.
//!
//! ## The stand-ins (why each is needed)
//!
//! - The `claude` the launch runs is a shell script named by
//!   `AH_CLAUDE_BINARY`, because what is under test is what Agent Harbor
//!   records about the session and how `ah session run` enters it, not what
//!   an agent does; the sandbox case needs an agent that attempts one exact
//!   write and records whether the sandbox let it. It is given a placeholder
//!   key and a dead-end base URL and proxy, so nothing can reach a provider.
//! - The remote case's session is created by `ah task create` with
//!   mock-agent named as the project's ACP agent: the server is started with
//!   read-only dependencies, so the agent is never launched, and the session
//!   exists only on the server, which is what makes it remote here.
//!
//! Nothing in Agent Harbor is mocked: the daemon, the sandbox, the REST
//! server and `ah session run` are the production ones.

use ah_process_output::ReliableOutput;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use launcher_commands_e2e::{apply_env, private_daemon, private_daemon_env, resolve_ah_bin};

/// How long any one invocation may take. A launch starts the fixture's daemon
/// cold, which on a loaded host is most of a minute for a debug build.
const INVOCATION_BUDGET: Duration = Duration::from_secs(240);

/// The prompt every launch passes to the stand-in after `-p`.
const PROMPT: &str = "session run probe";

/// What the stand-in prints, so a launch that ran it is told apart from one
/// refused before it.
const AGENT_ANSWER: &str = "SESSION-RUN-PROBE-5e19";

/// `ah session run <id> -- pwd`, run from a directory that is not the
/// workspace, prints the session's workspace path and exits 0; a command that
/// exits 3 makes `ah session run` exit 3, in both of the command's forms (one
/// shell line, and a program with its arguments).
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @spec specs/CLI/session.md#ah-session-run
#[test]
fn e2e_session_run_local_runs_in_the_workspace() {
    let fixture = Fixture::new("e2e_session_run_local_runs_in_the_workspace");
    let session_id = fixture.launch_session(&["--no-sandbox", "--home-isolation", "host"]);
    let workspace = std::fs::canonicalize(&fixture.repo).expect("canonical workspace");

    // The caller is elsewhere: what `pwd` prints is the command's working
    // directory, not inherited from `ah session run`'s.
    let elsewhere = fixture.root.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).expect("create the caller's directory");

    let pwd = fixture.ah_in(&elsewhere, &["session", "run", &session_id, "--", "pwd"]);
    assert!(
        pwd.status.success(),
        "`ah session run {session_id} -- pwd` succeeds (see {}):\n{}",
        fixture.log_path.display(),
        describe(&pwd)
    );
    let printed = String::from_utf8_lossy(&pwd.stdout).trim().to_string();
    assert_eq!(
        std::fs::canonicalize(&printed).ok(),
        Some(workspace.clone()),
        "the command runs in the session's workspace {} and `pwd` printed {printed:?} (see {})",
        workspace.display(),
        fixture.log_path.display()
    );
    assert_ne!(
        std::fs::canonicalize(&elsewhere).expect("canonical caller directory"),
        workspace,
        "vacuity: the caller's directory is not the workspace"
    );

    // Negative control: the command's own status is the command's exit.
    for command in [vec!["exit 3"], vec!["sh", "-c", "exit 3"]] {
        let mut argv = vec!["session", "run", session_id.as_str(), "--"];
        argv.extend(command.iter().copied());
        let failed = fixture.ah_in(&elsewhere, &argv);
        assert_eq!(
            failed.status.code(),
            Some(3),
            "a command that exits 3 makes `ah session run` exit 3: {command:?} (see {}):\n{}",
            fixture.log_path.display(),
            describe(&failed)
        );
    }
}

/// The agent, launched in the sandbox's static posture, is refused a write to
/// a directory outside its workspace; the same write through `ah session run`
/// on the same session succeeds, because the command runs with the caller's
/// rights and not under the agent's sandbox.
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @spec specs/CLI/session.md#ah-session-run
/// @spec specs/TUI-PRD.md#task-window-and-workspace-tools
///
/// Linux only for now. On macOS the agent that the sandbox's static posture
/// starts is not handed its session id (`AH_SESSION_ID` is not set in its
/// environment), so this fixture cannot find the session it would run the
/// command in. The sandbox refusal itself does happen there ("Operation not
/// permitted"). The defect lies outside `ah session run`, and nothing here
/// works around it: issues/2026-12-07-on-macos-an-agent-launched-in-the-sandbox-is-not-given-its-ah-session-id.org.
#[cfg(target_os = "linux")]
#[test]
fn e2e_session_run_is_not_sandboxed() {
    let fixture = Fixture::new("e2e_session_run_is_not_sandboxed");
    let outside = fixture.root.path().join("outside-the-sandbox");
    std::fs::create_dir_all(&outside).expect("create the directory outside the sandbox");
    let agent_probe = outside.join("agent-probe");
    let user_probe = outside.join("user-probe");
    fixture.set_sandbox_probe(&agent_probe);

    // The sandbox is on by default; the static posture seals everything but
    // the workspace (and the agent's own state) read-only.
    let session_id = fixture.launch_session(&["--sandbox-mode", "static"]);

    // The sandbox would have blocked it: the agent's attempt was refused and
    // left nothing behind. Without this the test could pass vacuously.
    let verdict =
        std::fs::read_to_string(fixture.repo.join("agent-probe-result")).unwrap_or_else(|error| {
            panic!(
                "the sandboxed agent records its attempt in the workspace ({error}; see {})",
                fixture.log_path.display()
            )
        });
    assert_eq!(
        verdict.trim(),
        "denied",
        "the agent's sandbox refuses a write to {} (see {})",
        outside.display(),
        fixture.log_path.display()
    );
    assert!(
        !agent_probe.exists(),
        "the refused write left no file behind"
    );

    let write = format!("echo user > {}", shell_quote(&user_probe.to_string_lossy()));
    let ran = fixture.ah_in(
        fixture.root.path(),
        &["session", "run", &session_id, "--", &write],
    );
    assert!(
        ran.status.success(),
        "the same kind of write through `ah session run` succeeds (see {}):\n{}",
        fixture.log_path.display(),
        describe(&ran)
    );
    assert_eq!(
        std::fs::read_to_string(&user_probe).ok().as_deref(),
        Some("user\n"),
        "the command wrote outside the agent's sandbox (see {})",
        fixture.log_path.display()
    );
}

/// A session this machine does not run but the named server holds is
/// refused as not supported yet, naming M5, with a non-zero exit, and the
/// command is not run anywhere; an id neither knows is a different failure,
/// so the refusal is the remote route and not a lookup miss.
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @spec specs/CLI/session.md#ah-session-run
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_session_run_on_a_remote_session_is_not_supported_yet() {
    let fixture = Fixture::new("e2e_session_run_on_a_remote_session_is_not_supported_yet");
    fixture.use_mock_agent_as_project_agent();
    let server = RestServer::start(fixture.root.path()).await;
    fixture.record(&format!("server {}", server.base_url));

    let session_id = fixture.remote_task(&server.base_url).await;
    // Vacuity: the server holds the session.
    let shown = fixture
        .ah_async(&[
            "session",
            "show",
            "--remote-server",
            &server.base_url,
            &session_id,
        ])
        .await;
    assert!(
        shown.status.success(),
        "the server holds the session (see {}):\n{}",
        fixture.log_path.display(),
        describe(&shown)
    );

    let marker = fixture.root.path().join("remote-marker");
    let touch = format!("touch {}", shell_quote(&marker.to_string_lossy()));
    let refused = fixture
        .ah_async(&[
            "session",
            "run",
            "--remote-server",
            &server.base_url,
            &session_id,
            "--",
            &touch,
        ])
        .await;
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success(),
        "a remote session's command is refused with a non-zero exit (see {}):\n{}",
        fixture.log_path.display(),
        describe(&refused)
    );
    assert!(
        stderr.contains("not supported yet") && stderr.contains("M5"),
        "the refusal says not supported yet and names M5 (see {}):\n{}",
        fixture.log_path.display(),
        describe(&refused)
    );
    assert!(!marker.exists(), "the refused command did not run here");

    // An id neither this machine nor the server knows fails as unknown.
    let unknown = fixture
        .ah_async(&[
            "session",
            "run",
            "--remote-server",
            &server.base_url,
            "no-such-session-5e19",
            "--",
            &touch,
        ])
        .await;
    let unknown_stderr = String::from_utf8_lossy(&unknown.stderr);
    assert!(
        !unknown.status.success()
            && unknown_stderr.contains("No session")
            && !unknown_stderr.contains("not supported yet"),
        "an unknown id is reported as unknown, not as remote (see {}):\n{}",
        fixture.log_path.display(),
        describe(&unknown)
    );
    assert!(!marker.exists(), "nothing ran for the unknown id either");

    server.handle.abort();
}

struct Fixture {
    root: tempfile::TempDir,
    repo: PathBuf,
    ah_home: PathBuf,
    agent_dir: PathBuf,
    log: std::cell::RefCell<std::fs::File>,
    log_path: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        // Not under `/tmp` on Linux: see the module documentation.
        let root = tempfile::Builder::new()
            .prefix("session-run-")
            .tempdir_in(fixture_root_base())
            .expect("tempdir");
        let repo = root.path().join("repo");
        let ah_home = root.path().join("ah-home");
        let agent_dir = root.path().join("agent");
        for dir in [&repo, &ah_home, &agent_dir, &root.path().join("home")] {
            std::fs::create_dir_all(dir).expect("create a fixture directory");
        }
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "fixture@test.invalid"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README.md"), "session run fixture\n").expect("seed");
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);

        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/test-logs/launcher-commands");
        std::fs::create_dir_all(&log_dir).expect("create the test log directory");
        let log_path = log_dir.join(format!("{name}-{}.log", std::process::id()));
        let log = std::fs::File::create(&log_path).expect("create the test log");
        Self {
            root,
            repo,
            ah_home,
            agent_dir,
            log: std::cell::RefCell::new(log),
            log_path,
        }
    }

    /// Where the stand-in notes the session id the launch handed it.
    fn session_id_file(&self) -> PathBuf {
        self.repo.join(".agent-session-id")
    }

    /// The file whose presence tells the stand-in to attempt a write to the
    /// path it holds and record the outcome in the workspace.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))] // only the Linux sandbox case
    fn set_sandbox_probe(&self, target: &Path) {
        std::fs::write(
            self.agent_dir.join("probe-target"),
            target.to_string_lossy().as_bytes(),
        )
        .expect("write the probe target");
    }

    /// Write the stand-in `claude`: it notes the session id the launch hands
    /// it, attempts the probe write when one is set, prints a line and exits
    /// 0. Returns its path.
    fn stand_in(&self) -> PathBuf {
        let script = self.agent_dir.join("claude");
        // In the workspace: under the sandbox's static posture the agent can
        // write nowhere else the test can read.
        let session_file = self.session_id_file();
        let probe_target = self.agent_dir.join("probe-target");
        let result = self.repo.join("agent-probe-result");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 for arg in \"$@\"; do\n\
                 \x20 if [ \"$arg\" = --version ]; then echo '2.1.272 (Claude Code)'; exit 0; fi\n\
                 done\n\
                 printf '%s' \"$AH_SESSION_ID\" > {session}.tmp && mv {session}.tmp {session}\n\
                 if [ -f {probe} ]; then\n\
                 \x20 target=$(cat {probe})\n\
                 \x20 if echo agent > \"$target\" 2>/dev/null; then echo written > {result};\n\
                 \x20 else echo denied > {result}; fi\n\
                 fi\n\
                 echo {AGENT_ANSWER}\n\
                 exit 0\n",
                session = shell_quote(&session_file.to_string_lossy()),
                probe = shell_quote(&probe_target.to_string_lossy()),
                result = shell_quote(&result.to_string_lossy()),
            ),
        )
        .expect("write the stand-in agent");
        let mut permissions = std::fs::metadata(&script).expect("stat").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
        std::fs::set_permissions(&script, permissions).expect("chmod");
        script
    }

    /// Run a recorded foreground `ah claude` launch in the repository, in
    /// place, with `flags`; returns the session id it handed its agent.
    fn launch_session(&self, flags: &[&str]) -> String {
        let script = self.stand_in();
        let mut argv = vec!["claude"];
        argv.extend_from_slice(flags);
        argv.extend([
            "--working-copy",
            "in-place",
            "--fs-snapshots",
            "disable",
            "--",
            "-p",
            PROMPT,
        ]);
        let mut invocation = self.ah_command(&self.repo, &argv);
        invocation
            .env("AH_CLAUDE_BINARY", script)
            .env("ANTHROPIC_API_KEY", "placeholder-not-a-key")
            .env("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("NO_PROXY", "127.0.0.1,localhost");
        let launched = run_within_budget(invocation);
        self.record(&format!("$ ah {}\n{}", argv.join(" "), describe(&launched)));
        assert!(
            launched.status.success() && combined(&launched).contains(AGENT_ANSWER),
            "the launch ran the stand-in agent and succeeded (see {}):\n{}",
            self.log_path.display(),
            describe(&launched)
        );
        std::fs::read_to_string(self.session_id_file())
            .ok()
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| {
                panic!(
                    "the agent was handed its session id (see {})",
                    self.log_path.display()
                )
            })
    }

    /// mock-agent as the project's ACP agent, for `ah task create`, which
    /// accepts only the real agents in `--agent`; on a branch other than
    /// main, which `ah task` refuses to run on.
    fn use_mock_agent_as_project_agent(&self) {
        let scenario = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scenarios/mock-agent/basic_timeline_scenario.yaml");
        std::fs::create_dir_all(self.repo.join(".agents")).expect("create .agents");
        std::fs::write(
            self.repo.join(".agents/config.toml"),
            format!(
                "[[default-agents]]\nmodel = \"default\"\ncount = 1\n\n\
                 [default-agents.agent]\nsoftware = \"Acp\"\nversion = \"latest\"\n\n\
                 [default-agents.acp_stdio_launch_command]\nbinary = \"mock-agent\"\n\
                 args = [\"--scenario\", {:?}]\n",
                scenario.display().to_string()
            ),
        )
        .expect("write the repository configuration");
        git(&self.repo, &["add", "."]);
        git(&self.repo, &["commit", "-qm", "project agent"]);
        git(&self.repo, &["checkout", "-q", "-b", "session-run-work"]);
    }

    /// `ah task create` against the REST server at `base_url`; returns the
    /// session id it created there.
    async fn remote_task(&self, base_url: &str) -> String {
        let output = self
            .ah_async(&[
                "--json",
                "task",
                "create",
                "--remote-server",
                base_url,
                "--working-copy",
                "in-place",
                "--non-interactive",
                "--push-to-remote",
                "false",
                "--prompt",
                PROMPT,
            ])
            .await;
        assert!(
            output.status.success(),
            "the task is created on the server (see {}):\n{}",
            self.log_path.display(),
            describe(&output)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        // Git's own commit line for the task branch precedes the JSON document.
        let json_start = stdout.find('{').unwrap_or(0);
        let created: serde_json::Value = serde_json::from_str(stdout[json_start..].trim())
            .unwrap_or_else(|error| panic!("ah task --json prints JSON ({error}): {stdout}"));
        created
            .get("sessionIds")
            .or_else(|| created.get("session_ids"))
            .and_then(|ids| ids.as_array())
            .and_then(|ids| ids.first())
            .and_then(|id| id.as_str())
            .unwrap_or_else(|| panic!("the created task names its session: {created}"))
            .to_string()
    }

    /// `ah <argv>` in `dir`, isolated from the developer's daemon,
    /// configuration, agent session and provider credentials.
    fn ah_command(&self, dir: &Path, argv: &[&str]) -> Command {
        let mut invocation = Command::new(resolve_ah_bin());
        apply_env(
            &mut invocation,
            &private_daemon_env(self.root.path(), &self.ah_home),
        );
        invocation
            .current_dir(dir)
            .env("XDG_CONFIG_HOME", self.root.path().join("home/.config"))
            .env_remove("AH_PRIORITY")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_SUPERVISOR_SESSION_ID")
            .env_remove("AH_NOTIFY_SESSION_ID")
            .env_remove("AH_PARENT_SESSION_ID")
            .env_remove("AH_TENANT_ID")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .env_remove("AH_TMUX_SOCKET")
            .env_remove("AH_RECORDER_IPC_SOCKET")
            .env_remove("AH_REQUEST_CAPTURE_ACTIVE")
            .env("GIT_AUTHOR_NAME", "fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@test.invalid")
            .env("GIT_COMMITTER_NAME", "fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@test.invalid")
            .args(argv);
        for (key, _) in std::env::vars_os() {
            let key = key.to_string_lossy();
            if key.starts_with("CLAUDE") || key.starts_with("ANTHROPIC") {
                invocation.env_remove(key.as_ref());
            }
        }
        invocation
    }

    /// `ah <argv>` in `dir`, run to completion within the budget and logged.
    fn ah_in(&self, dir: &Path, argv: &[&str]) -> Output {
        let output = run_within_budget(self.ah_command(dir, argv));
        self.record(&format!(
            "$ (cd {}) ah {}\n{}",
            dir.display(),
            argv.join(" "),
            describe(&output)
        ));
        output
    }

    /// [`Self::ah_in`] in the repository, off the async runtime's workers (the
    /// REST server the command talks to runs on them).
    async fn ah_async(&self, argv: &[&str]) -> Output {
        let invocation = self.ah_command(&self.repo, argv);
        let output = tokio::task::spawn_blocking(move || run_within_budget(invocation))
            .await
            .expect("the invocation's waiter");
        self.record(&format!("$ ah {}\n{}", argv.join(" "), describe(&output)));
        output
    }

    fn record(&self, text: &str) {
        use std::io::Write as _;
        let _ = writeln!(self.log.borrow_mut(), "{text}");
    }
}

impl Drop for Fixture {
    /// Stop the daemon the launch started, pass or fail; on failure, point at
    /// the log.
    fn drop(&mut self) {
        if let Some(pid) = private_daemon::stop_private_daemon(&self.ah_home) {
            self.record(&format!("stopped daemon pid {pid}"));
        }
        if std::thread::panicking() {
            use std::io::Write as _;
            let size = std::fs::metadata(&self.log_path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.log_path.display()
            );
        }
    }
}

/// The REST server, in this process, over its own database, with read-only
/// dependencies: it records sessions and executes nothing.
struct RestServer {
    base_url: String,
    handle: tokio::task::JoinHandle<()>,
}

impl RestServer {
    async fn start(dir: &Path) -> Self {
        // A concrete port rather than `:0`: `ah task` submits to the
        // agent-harbor engine, whose launch mints a manager SDK token for the
        // server's own address, so the server must know its port up front.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("reserve a loopback port")
            .port();
        let config = ah_rest_server::ServerConfig {
            bind_addr: format!("127.0.0.1:{port}").parse().expect("loopback address"),
            database_path: dir.join("rest.sqlite").to_string_lossy().to_string(),
            recordings_dir: Some(dir.join("recordings")),
            api_key: None,
            enable_cors: true,
            ..ah_rest_server::ServerConfig::default()
        };
        let deps =
            ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config.clone())
                .await
                .expect("server dependencies");
        let (state, _abort_handles) = deps.into_state_with_abort_handles();
        let server = ah_rest_server::Server::with_state(config, state).await.expect("server");
        let bound = server.bind().await.expect("bind the server");
        let base_url = format!("http://{}", bound.local_addr());
        let handle = tokio::spawn(async move {
            if let Err(error) = bound.serve().await {
                panic!("REST server stopped: {error:#}");
            }
        });
        Self { base_url, handle }
    }
}

/// Where a fixture's temporary root is made: Cargo's per-target temporary
/// directory, outside the private `/tmp` the Linux sandbox gives its agent
/// (see the module documentation).
#[cfg(not(target_os = "macos"))]
fn fixture_root_base() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
}

/// On macOS, the system temporary directory (the test runner's short
/// per-run one). The private daemon's control socket lives under the root,
/// and a Unix-domain socket path is limited to 104 bytes there (`sun_path`,
/// see unix(4)), which a root under a deep target directory exceeds. No
/// macOS case runs its agent in the sandbox, so the root need not avoid a
/// private `/tmp`.
#[cfg(target_os = "macos")]
fn fixture_root_base() -> PathBuf {
    std::env::temp_dir()
}

fn describe(output: &Output) -> String {
    format!(
        "status {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// `value` as one POSIX shell word.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Run `invocation`, killing its whole process group (which it leads, and
/// which this test started) if it outstays the budget.
fn run_within_budget(mut invocation: Command) -> Output {
    use std::os::unix::process::CommandExt as _;
    use std::process::Stdio;

    invocation.process_group(0);
    let mut child = invocation
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ah");
    let pid = child.id();
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let (out_tx, out_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        let _ = out_tx.send(buffer);
    });
    let (err_tx, err_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stderr.read_to_end(&mut buffer);
        let _ = err_tx.send(buffer);
    });

    let deadline = Instant::now() + INVOCATION_BUDGET;
    let status = loop {
        match child.try_wait().expect("wait on ah") {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                // SAFETY: a plain signal to the group this child leads.
                unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
                break child.wait().expect("reap the killed ah");
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    Output {
        status,
        stdout: out_rx.recv().unwrap_or_default(),
        stderr: err_rx.recv().unwrap_or_default(),
    }
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@test.invalid")
        .env("GIT_COMMITTER_NAME", "fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@test.invalid")
        .reliable_output()
        .unwrap_or_else(|error| panic!("git {args:?} in {}: {error}", dir.display()));
    assert!(
        output.status.success(),
        "git {args:?} in {} failed: {}{}",
        dir.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
