// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah task --priority` reaches the REST session, and `ah session priority`
//! changes it (`specs/Inbox-Prioritization.md`, Session Priority → Surfaces;
//! milestone M0 of `milestones/2026-10-14-Inbox-Prioritization`).
//!
//! The real `ah` binary runs against a real REST server bound to a loopback
//! port over its own SQLite database. The server is started with read-only
//! dependencies, so it records the task's session and executes nothing:
//! mock-agent, which the repository's `default-agents` names as an ACP agent,
//! stands in for the LLM-driven agent and is never launched, because the
//! property under test is what the CLI sends and the server stores, not what
//! an agent does. Nothing in Agent Harbor is mocked.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::{SessionEvent, SessionPriority};
use ah_rest_server::models::SessionStore;
use launcher_commands_e2e::{apply_env, private_daemon, private_daemon_env, resolve_ah_bin};

/// How long one `ah` invocation may take.
const INVOCATION_BUDGET: Duration = Duration::from_secs(120);

/// A per-test log file whose path is printed only when the test fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/test-logs/launcher-commands");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        use std::io::Write as _;
        writeln!(self.file, "{}", line.as_ref()).expect("write the test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            use std::io::Write as _;
            let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// The REST server, in this process, with its session store kept so the test
/// can read the durable timeline.
struct Server {
    base_url: String,
    store: Arc<dyn SessionStore>,
    handle: tokio::task::JoinHandle<()>,
}

impl Server {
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
        let store = Arc::clone(&state.session_store);
        let server = ah_rest_server::Server::with_state(config, state).await.expect("server");
        let bound = server.bind().await.expect("bind the server");
        let base_url = format!("http://{}", bound.local_addr());
        let handle = tokio::spawn(async move {
            if let Err(error) = bound.serve().await {
                panic!("REST server stopped: {error:#}");
            }
        });
        Self {
            base_url,
            store,
            handle,
        }
    }

    /// The priority the server reports for `session`, over REST.
    async fn priority(&self, session: &str) -> String {
        let response = reqwest::Client::new()
            .get(format!("{}/api/v1/sessions/{session}", self.base_url))
            .send()
            .await
            .expect("GET the session");
        assert!(
            response.status().is_success(),
            "GET {session}: {}",
            response.status()
        );
        let body: serde_json::Value =
            serde_json::from_str(&response.text().await.expect("body")).expect("JSON session");
        body["priority"].as_str().expect("sessions carry a priority").to_string()
    }

    /// The `priority_changed` events on the session's durable timeline.
    async fn priority_events(&self, session: &str) -> Vec<(SessionPriority, SessionPriority)> {
        self.store
            .get_session_events(session)
            .await
            .expect("read the timeline")
            .into_iter()
            .filter_map(|event| match event {
                SessionEvent::PriorityChanged(changed) => Some((changed.from, changed.to)),
                _ => None,
            })
            .collect()
    }
}

/// A git repository with one commit, and a home that keeps the developer's
/// own configuration out of the run.
struct Workspace {
    root: tempfile::TempDir,
    repo: PathBuf,
    home: PathBuf,
}

impl Workspace {
    fn new() -> Self {
        let root = tempfile::TempDir::new().expect("tempdir");
        let repo = root.path().join("repo");
        let home = root.path().join("home");
        std::fs::create_dir_all(&repo).expect("create the repo");
        std::fs::create_dir_all(&home).expect("create the home");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "fixture@test.invalid"],
            &["config", "user.name", "Fixture"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(&repo, args);
        }
        std::fs::write(repo.join("README.md"), "priority fixture\n").expect("seed the repo");
        // The agent is mock-agent, selected the way a project selects any ACP
        // agent: through `default-agents`. (`ah task create` accepts only the
        // real agent names in `--agent`; the hidden `mock` agent is
        // `ah agent start`'s.)
        let scenario = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../scenarios/mock-agent/basic_timeline_scenario.yaml");
        std::fs::create_dir_all(repo.join(".agents")).expect("create .agents");
        std::fs::write(
            repo.join(".agents/config.toml"),
            format!(
                "[[default-agents]]\nmodel = \"default\"\ncount = 1\n\n\
                 [default-agents.agent]\nsoftware = \"Acp\"\nversion = \"latest\"\n\n\
                 [default-agents.acp_stdio_launch_command]\nbinary = \"mock-agent\"\n\
                 args = [\"--scenario\", {:?}]\n",
                scenario.display().to_string()
            ),
        )
        .expect("write the repository configuration");
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);
        // `ah task` refuses to run on the main branch.
        git(&repo, &["checkout", "-q", "-b", "priority-work"]);
        Self { root, repo, home }
    }

    /// The `AH_HOME` every `ah` invocation of this workspace runs with.
    fn ah_home(&self) -> PathBuf {
        self.root.path().join("ah-home")
    }

    /// Run `ah <argv>` in the repository. `AH_PRIORITY` is removed unless
    /// `priority_env` sets it, so the developer's environment cannot decide
    /// what the test observes.
    async fn ah(&self, log: &mut TestLog, argv: &[&str], priority_env: Option<&str>) -> String {
        let mut command = tokio::process::Command::new(resolve_ah_bin());
        // Should a command start the local daemon, it is this workspace's own,
        // and `Drop` stops it. The settings below override these defaults.
        apply_env(
            command.as_std_mut(),
            &private_daemon_env(self.root.path(), &self.ah_home()),
        );
        command
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("AH_HOME", self.ah_home())
            .env("AH_DAEMON_DB_PATH", self.ah_home().join("daemon.sqlite"))
            .env_remove("AH_PRIORITY")
            .env_remove("AH_API_BASE_URL")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("IN_AGENT_SHELL")
            .env("GIT_AUTHOR_NAME", "fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@test.invalid")
            .env("GIT_COMMITTER_NAME", "fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@test.invalid")
            .args(argv)
            .kill_on_drop(true);
        if let Some(level) = priority_env {
            command.env("AH_PRIORITY", level);
        }
        log.record(format!(
            "$ AH_PRIORITY={priority_env:?} ah {}",
            argv.join(" ")
        ));
        let output = tokio::time::timeout(INVOCATION_BUDGET, command.output())
            .await
            .expect("ah finishes within its budget")
            .expect("run ah");
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).to_string();
        log.record(format!(
            "status {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        ));
        assert!(
            output.status.success(),
            "ah {argv:?} failed ({}):\n{stdout}\n{stderr}",
            output.status
        );
        stdout
    }

    /// `ah task create` against `server` with mock-agent (from
    /// `default-agents`); returns the session id.
    async fn task(
        &self,
        log: &mut TestLog,
        server: &Server,
        flag: Option<&str>,
        priority_env: Option<&str>,
    ) -> String {
        let mut argv = vec![
            "--json",
            "task",
            "create",
            "--remote-server",
            server.base_url.as_str(),
            "--working-copy",
            "in-place",
            "--non-interactive",
            // The fixture has no remote to push the task branch to.
            "--push-to-remote",
            "false",
            "--prompt",
            "priority probe",
        ];
        if let Some(level) = flag {
            argv.extend(["--priority", level]);
        }
        let stdout = self.ah(log, &argv, priority_env).await;
        // Git's own commit line for the task branch precedes the JSON document.
        let json_start = stdout.find('{').unwrap_or(0);
        let created: serde_json::Value = serde_json::from_str(stdout[json_start..].trim())
            .unwrap_or_else(|error| panic!("ah task --json prints JSON ({error}): {stdout}"));
        let sessions = created
            .get("sessionIds")
            .or_else(|| created.get("session_ids"))
            .and_then(|ids| ids.as_array())
            .unwrap_or_else(|| panic!("the created task names its sessions: {created}"));
        sessions
            .first()
            .and_then(|id| id.as_str())
            .unwrap_or_else(|| panic!("a task has a session: {created}"))
            .to_string()
    }
}

impl Drop for Workspace {
    /// Stop a local daemon an invocation started, pass or fail.
    fn drop(&mut self) {
        private_daemon::stop_private_daemon(&self.ah_home());
    }
}

fn git(dir: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .reliable_output()
        .unwrap_or_else(|error| panic!("git {args:?}: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// `ah task --priority high` with mock-agent against a real REST server:
/// the session reads high over REST; `ah session priority <id> low` changes it
/// and emits `PriorityChanged`; with no flag and `AH_PRIORITY=low` in the
/// environment the session is low.
///
/// @tag inbox-prioritization
/// @tag e2e
/// @spec specs/Inbox-Prioritization.md#surfaces
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_cli_task_priority_reaches_rest_session() {
    // The in-process server's log goes to the test's captured output, which
    // nextest prints only for a failing test.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn,ah_rest_server=info")),
        )
        .with_test_writer()
        .try_init();
    let mut log = TestLog::new("e2e_cli_task_priority_reaches_rest_session");
    let workspace = Workspace::new();
    let server = Server::start(workspace.root.path()).await;
    log.record(format!("server {}", server.base_url));

    // The flag reaches the session.
    let flagged = workspace.task(&mut log, &server, Some("high"), None).await;
    assert_eq!(server.priority(&flagged).await, "high");
    assert!(
        server.priority_events(&flagged).await.is_empty(),
        "a level set at creation is not a change"
    );

    // `ah session priority` changes it and records the change.
    let printed = workspace
        .ah(
            &mut log,
            &[
                "session",
                "priority",
                flagged.as_str(),
                "low",
                "--remote-server",
                server.base_url.as_str(),
            ],
            None,
        )
        .await;
    assert!(
        printed.contains("low"),
        "the command reports the new level: {printed}"
    );
    assert_eq!(server.priority(&flagged).await, "low");
    assert_eq!(
        server.priority_events(&flagged).await,
        vec![(SessionPriority::High, SessionPriority::Low)],
        "exactly one PriorityChanged, from high to low"
    );

    // No flag: the environment layer decides.
    let from_env = workspace.task(&mut log, &server, None, Some("low")).await;
    assert_eq!(server.priority(&from_env).await, "low");

    // Control: no flag and no environment is the default, so the two cases
    // above are the flag and the variable at work and not a coincidence.
    let unset = workspace.task(&mut log, &server, None, None).await;
    assert_eq!(server.priority(&unset).await, "normal");

    server.handle.abort();
}
