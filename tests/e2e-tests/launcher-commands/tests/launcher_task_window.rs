// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! A task's window runs only the session TUI (`specs/TUI-PRD.md` § Task
//! Window and Workspace Tools, TWT-AREQ1; milestone M0 of
//! `milestones/2026-11-17-TUI-Workspace-Tools.milestones.org`).
//!
//! `ah task create` on the local task manager opens one window per task in
//! the enclosing tmux server. That window must hold exactly one pane — the
//! session's, marked `@ah_attach_session=<session id>` — and no shell or
//! editor pane beside it, whether or not the user has configured
//! `tui-user-shell` (the deprecated alias of `workspace-tools.terminal`,
//! `specs/Configuration.md` § `[workspace-tools]`). A shell is a workspace
//! tool opened on demand (TWT-AREQ2), never part of the launch layout.
//!
//! ## What runs
//!
//! The real `ah` binary, in an isolated `AH_HOME` with its own local daemon
//! (started by the launch itself, as in production), against a fixture git
//! repository, and real tmux on a private server (`tmux -L <unique>`, through
//! the production `TMUX_TEST_SOCKET` seam; `TMUX` is unset, so the launch
//! cannot reach the developer's server). The window's panes and their
//! options are read back from that server, the way a user's tmux sees them.
//!
//! ## The one stand-in
//!
//! The agent is the workspace's `mock-agent`, a scenario-driven ACP agent,
//! named as the project's ACP agent in `.agents/config.toml`
//! `default-agents`. It stands in for an LLM-driven agent because what is
//! observed is the multiplexer layout the launch creates, not what an agent
//! does, and a real agent would need a provider (none may be called here) and
//! credentials. Nothing in Agent Harbor is mocked. Each case has its own tmux
//! server and daemon, both stopped by the fixture's `Drop` (the server by
//! `kill-server` on its own socket, the daemon by the pid it published).

use ah_process_output::ReliableOutput;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use launcher_commands_e2e::{private_daemon, resolve_ah_bin};

/// How long one `ah` invocation may take.
const INVOCATION_BUDGET: Duration = Duration::from_secs(240);

/// How long the launched pane may take to carry its session marker.
const MARKER_BUDGET: Duration = Duration::from_secs(60);

/// The prompt the task sends, and the one mock-agent's scenario answers.
const PROMPT: &str = "task window probe";

/// The tmux pane user option that names the session a pane shows
/// (`ah_tui_multiplexer::ATTACH_SESSION_MARKER`, stored by tmux as a pane
/// user option; `specs/Terminal-Multiplexers/tmux.md` § Creating a Task
/// Window).
const ATTACH_MARKER: &str = "@ah_attach_session";

/// The shell `tui-user-shell` names in the configured case: a command no
/// other process in the window runs, so a pane started from it is told apart
/// by its start command.
const CONFIGURED_SHELL: &str = "sh -i";

/// `ah task` under a private tmux server opens one window for the task, and
/// that window has exactly one pane: the session's, marked
/// `@ah_attach_session` with the task's session id, running no shell or
/// editor. Checked with `tui-user-shell` unset and set in the user
/// configuration layer: configuring a shell does not add a pane to the
/// launch.
///
/// @tag tui-workspace-tools
/// @tag e2e
/// @spec specs/TUI-PRD.md#twt-areq1
#[test]
fn e2e_task_window_has_only_the_session_pane() {
    for configured_shell in [None, Some(CONFIGURED_SHELL)] {
        let case = match configured_shell {
            None => "tui-user-shell-unset",
            Some(_) => "tui-user-shell-set",
        };
        let fixture = Fixture::new(&format!("e2e_task_window_has_only_the_session_pane-{case}"));
        if let Some(shell) = configured_shell {
            fixture.configure_tui_user_shell(shell);
        }
        fixture.assert_task_window_has_only_the_session_pane(configured_shell);
    }
}

/// One pane of the task window, as tmux describes it.
#[derive(Debug)]
struct PaneFacts {
    id: String,
    start_command: String,
    current_command: String,
}

struct Fixture {
    root: tempfile::TempDir,
    repo: PathBuf,
    ah_home: PathBuf,
    path: std::ffi::OsString,
    log: std::cell::RefCell<std::fs::File>,
    log_path: PathBuf,
    /// This fixture's private tmux server (`TMUX_TEST_SOCKET`), where the
    /// task opens its window; killed on drop.
    tmux_socket: String,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = tempfile::TempDir::new().expect("tempdir");
        let repo = root.path().join("repo");
        let ah_home = root.path().join("ah-home");
        for dir in [&repo, &ah_home, &root.path().join("sockets")] {
            std::fs::create_dir_all(dir).expect("create a fixture directory");
        }

        // A missing mock-agent fails the test rather than skipping it: passing
        // without having launched anything is what this test rules out.
        let mock_agent = ah_test_paths::find_executable("mock-agent").unwrap_or_else(|| {
            panic!(
                "this test launches the workspace's `mock-agent`; build it first \
                 (`cargo build -p mock-agent`)"
            )
        });
        // The agent answers and ends; the pane stays (`remain-on-exit`), so
        // the layout is read the same whether or not the agent is still
        // running.
        let scenario = root.path().join("answer-the-probe.yaml");
        std::fs::write(
            &scenario,
            format!(
                "name: answer_the_task_window_probe\n\
                 timeline:\n\
                 \x20 - userInputs:\n\
                 \x20     - relativeTime: 0\n\
                 \x20       input: '{PROMPT}'\n\
                 \x20 - llmResponse:\n\
                 \x20     - assistant:\n\
                 \x20         - content: TASK-WINDOW-PROBE-ANSWERED\n\
                 \x20           relativeTime: 10\n"
            ),
        )
        .expect("write the scenario");

        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "fixture@test.invalid"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("subject.txt"), "the subject\n").expect("seed");
        // mock-agent is the project's ACP agent (`ah task create` accepts
        // only the real agents in `--agent`).
        std::fs::create_dir_all(repo.join(".agents")).expect("create .agents");
        std::fs::write(
            repo.join(".agents/config.toml"),
            format!(
                "[[default-agents]]\nmodel = \"default\"\ncount = 1\n\n\
                 [default-agents.agent]\nsoftware = \"Acp\"\nversion = \"latest\"\n\n\
                 [default-agents.acp_stdio_launch_command]\nbinary = {:?}\n\
                 args = [\"--scenario\", {:?}]\n",
                mock_agent.display().to_string(),
                scenario.display().to_string()
            ),
        )
        .expect("write the repository configuration");
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);
        // `ah task create` refuses to run on the main branch.
        git(&repo, &["checkout", "-q", "-b", "task-window-work"]);

        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../target/test-logs/launcher-commands");
        std::fs::create_dir_all(&log_dir).expect("create the test log directory");
        let log_path = log_dir.join(format!("{name}-{}.log", std::process::id()));
        let log = std::fs::File::create(&log_path).expect("create the test log");

        Self {
            repo,
            ah_home,
            path: std::env::var_os("PATH").unwrap_or_default(),
            log: std::cell::RefCell::new(log),
            log_path,
            tmux_socket: format!("ah-task-window-{}-{}", std::process::id(), unique_suffix()),
            root,
        }
    }

    /// Set `tui-user-shell` in the user configuration layer
    /// (`$AH_HOME/config.toml`), where a user would set it.
    fn configure_tui_user_shell(&self, shell: &str) {
        let config = format!("tui-user-shell = {shell:?}\n");
        std::fs::write(self.ah_home.join("config.toml"), &config)
            .expect("write the user configuration");
        self.record(&format!("user configuration:\n{config}"));

        // The configured case is only a case if the launch's environment
        // reads that layer: `ah config show` under the same environment as
        // the launch must report the value, from the user layer.
        let shown = run_within_budget(self.ah_command(&[
            "config",
            "show",
            "--show-origin",
            "tui-user-shell",
        ]));
        self.record(&format!(
            "$ ah config show --show-origin tui-user-shell\n{}",
            describe(&shown)
        ));
        let expected = format!("tui-user-shell={shell:?} (from user)");
        assert!(
            shown.status.success() && String::from_utf8_lossy(&shown.stdout).contains(&expected),
            "the launch's environment reads tui-user-shell from the user layer \
             (expected {expected:?}; see {}):\n{}",
            self.log_path.display(),
            describe(&shown)
        );
    }

    /// Run `ah task create` and check the window it opened.
    fn assert_task_window_has_only_the_session_pane(&self, configured_shell: Option<&str>) {
        let launched = self.task_create();
        assert!(
            launched.status.success(),
            "the local task launches (see {}):\n{}",
            self.log_path.display(),
            describe(&launched)
        );

        let windows = self.task_windows();
        assert_eq!(
            windows.len(),
            1,
            "one task opens one task window; the server has {windows:?} (see {})",
            self.log_path.display()
        );
        let window = &windows[0];

        let panes = self.panes(window);
        self.record(&format!("panes of {window}: {panes:#?}"));
        assert_eq!(
            panes.len(),
            1,
            "the task window holds only the session's pane, no shell or editor pane beside it \
             (TWT-AREQ1); it has {panes:#?} (see {})",
            self.log_path.display()
        );
        let pane = &panes[0];

        // The pane is the session's: under its process runs the launch's
        // session command (`ah agent record …`), and nowhere the configured
        // shell. The pane's own start command is tmux's environment launcher
        // script (`ah_mux::tmux`, which execs the command through the user's
        // shell), so the processes under the pane are what tell.
        let shell = configured_shell.unwrap_or(CONFIGURED_SHELL);
        let deadline = Instant::now() + MARKER_BUDGET;
        let processes = loop {
            let processes = self.pane_processes(&pane.id);
            let runs_session = processes.iter().any(|args| args.contains(" agent record"));
            if runs_session || Instant::now() >= deadline {
                break processes;
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        self.record(&format!(
            "processes under {}:\n{}",
            pane.id,
            processes.join("\n")
        ));
        assert!(
            processes.iter().any(|args| args.contains(" agent record")),
            "the session's pane runs the session (`ah agent record …`); under it run \
             {processes:#?} (see {})",
            self.log_path.display()
        );
        for text in processes.iter().chain([&pane.start_command, &pane.current_command]) {
            assert!(
                !text.contains(shell),
                "the session's pane runs the configured shell ({text:?}; see {})",
                self.log_path.display()
            );
        }

        // The launch names the pane after its session (`@ah_session_id`); the
        // marker other surfaces find the session's pane by
        // (`@ah_attach_session`) carries the same id. Polled: the marker may
        // be set by the process the pane runs, after `ah task` returned.
        let session_id = self.pane_option(&pane.id, "@ah_session_id");
        assert!(
            !session_id.is_empty(),
            "the launch names its pane's session (@ah_session_id); pane {pane:#?} (see {})",
            self.log_path.display()
        );
        let deadline = Instant::now() + MARKER_BUDGET;
        let marker = loop {
            let marker = self.pane_option(&pane.id, ATTACH_MARKER);
            if marker == session_id || Instant::now() >= deadline {
                break marker;
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        self.record(&format!(
            "pane {} options:\n{}",
            pane.id,
            self.tmux(&["show-options", "-p", "-t", &pane.id])
        ));
        assert_eq!(
            marker,
            session_id,
            "the session's pane carries {ATTACH_MARKER}=<its session id> (see {})",
            self.log_path.display()
        );

        // Still one pane once the marker is there: nothing the session's
        // process does adds a pane to the window either.
        let panes_after = self.panes(window);
        assert_eq!(
            panes_after.len(),
            1,
            "the task window still holds one pane: {panes_after:#?} (see {})",
            self.log_path.display()
        );
    }

    /// `ah task create` on the local task manager — no remote server — with
    /// the project's default agent (mock-agent).
    fn task_create(&self) -> Output {
        let argv = [
            "task",
            "create",
            "--working-copy",
            "in-place",
            "--non-interactive",
            // The fixture has no remote to push the task branch to.
            "--push-to-remote",
            "false",
            "--prompt",
            PROMPT,
        ];
        let mut invocation = self.ah_command(&argv);
        // Under the test harness a local task window gets the task manager's
        // own `HOME`; this names the fixture's home as the user's real one
        // too, so the window's real-home lookups stay in the fixture
        // (`launcher_session_priority.rs`, `Fixture::task_create`).
        invocation.env(ah_core::user_home::AH_TEST_HOME_ENV, self.root.path());
        let output = run_within_budget(invocation);
        self.record(&format!("$ ah {}\n{}", argv.join(" "), describe(&output)));
        output
    }

    /// `ah <argv>` in the fixture repository, isolated from the developer's
    /// daemon, configuration, agent session and tmux server.
    fn ah_command(&self, argv: &[&str]) -> Command {
        let mut invocation = Command::new(resolve_ah_bin());
        invocation
            .current_dir(&self.repo)
            .env("HOME", self.root.path())
            .env("XDG_CONFIG_HOME", self.root.path().join(".config"))
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.sqlite"))
            // No managed layer from the host (`/etc/agent-harbor/users/…`).
            .env(
                private_daemon::MANAGED_CONFIG_ENV,
                private_daemon::absent_managed_config(&self.ah_home),
            )
            // This fixture's daemon, not whichever one already listens at the
            // default location.
            .env("AH_DAEMON_PID_FILE", self.ah_home.join("server.pid"))
            .env("AH_DAEMON_CONTROL_SOCK", self.ah_home.join("control.sock"))
            .env("AH_SOCKET_DIR", self.root.path().join("sockets"))
            .env(
                "AH_DETACHED_RUNS_DIR",
                self.root.path().join("detached-runs"),
            )
            .env("PATH", &self.path)
            .env_remove("AH_LOG_FILE")
            .env_remove("RUST_LOG")
            .env_remove("AH_PRIORITY")
            .env_remove("AH_DETACH_AGENTS")
            .env_remove("IN_AGENT_SHELL")
            .env_remove("AH_API_BASE_URL")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_TASK_FORCE_MOCK_MANAGER")
            // Not inside the developer's tmux: the launch must use this
            // fixture's private server.
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .env_remove("AH_TMUX_SOCKET")
            .env_remove("ZELLIJ")
            .env_remove("ZELLIJ_SESSION_NAME")
            .env_remove("STY")
            .env_remove("WEZTERM_PANE")
            .env_remove("KITTY_WINDOW_ID")
            // The request capture of whoever runs the test is not this
            // launch's.
            .env_remove("AH_RECORDER_IPC_SOCKET")
            .env_remove("AH_REQUEST_CAPTURE_ACTIVE")
            .env_remove("NODE_EXTRA_CA_CERTS")
            .env_remove("HTTPS_PROXY")
            .env_remove("HTTP_PROXY")
            .env_remove("ALL_PROXY")
            .env_remove("https_proxy")
            .env_remove("http_proxy")
            .env_remove("all_proxy")
            .env("TMUX_TEST_SOCKET", &self.tmux_socket)
            .args(argv);
        // Nothing of the developer's agent session or provider credentials
        // reaches the launch.
        for (key, _) in std::env::vars_os() {
            let key = key.to_string_lossy();
            if key.starts_with("CLAUDE") || key.starts_with("ANTHROPIC") {
                invocation.env_remove(key.as_ref());
            }
        }
        invocation
    }

    /// `tmux -L <this fixture's socket> <args>`'s stdout, trimmed; empty when
    /// tmux fails (the failure is logged).
    fn tmux(&self, args: &[&str]) -> String {
        let output = Command::new("tmux")
            .args(["-L", &self.tmux_socket])
            .args(args)
            .reliable_output()
            .unwrap_or_else(|error| panic!("run tmux {args:?}: {error}"));
        if !output.status.success() {
            self.record(&format!(
                "tmux {args:?} failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// The windows a task opened in this fixture's server, by id. Every
    /// window is listed in the log, so a stray one is visible there.
    fn task_windows(&self) -> Vec<String> {
        let listed = self.tmux(&[
            "list-windows",
            "-a",
            "-F",
            "#{window_id}\t#{window_name}\t#{window_panes}",
        ]);
        self.record(&format!("windows:\n{listed}"));
        listed
            .lines()
            .filter_map(|line| {
                let mut fields = line.split('\t');
                let id = fields.next()?;
                let name = fields.next()?;
                name.starts_with("ah-task-").then(|| id.to_string())
            })
            .collect()
    }

    /// The panes of `window`, with what each runs.
    fn panes(&self, window: &str) -> Vec<PaneFacts> {
        self.tmux(&[
            "list-panes",
            "-t",
            window,
            "-F",
            "#{pane_id}\t#{pane_start_command}\t#{pane_current_command}",
        ])
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let mut fields = line.split('\t').map(str::to_string);
            PaneFacts {
                id: fields.next().unwrap_or_default(),
                start_command: fields.next().unwrap_or_default(),
                current_command: fields.next().unwrap_or_default(),
            }
        })
        .collect()
    }

    /// The command lines of the pane's process and every process under it,
    /// read with POSIX `ps` (parent and command line); empty when the pane's
    /// process has exited.
    fn pane_processes(&self, pane: &str) -> Vec<String> {
        let Ok(root) =
            self.tmux(&["display-message", "-p", "-t", pane, "#{pane_pid}"]).parse::<u32>()
        else {
            return Vec::new();
        };
        let listed = Command::new("ps")
            .args(["-A", "-o", "pid=,ppid=,args="])
            .reliable_output()
            .expect("list processes");
        let table: Vec<(u32, u32, String)> = String::from_utf8_lossy(&listed.stdout)
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                let pid = fields.next()?.parse().ok()?;
                let ppid = fields.next()?.parse().ok()?;
                Some((pid, ppid, fields.collect::<Vec<_>>().join(" ")))
            })
            .collect();
        let mut tree = vec![root];
        let mut index = 0;
        while index < tree.len() {
            let parent = tree[index];
            tree.extend(table.iter().filter(|(_, ppid, _)| *ppid == parent).map(|(pid, ..)| *pid));
            index += 1;
        }
        table
            .into_iter()
            .filter(|(pid, ..)| tree.contains(pid))
            .map(|(_, _, args)| args)
            .collect()
    }

    /// The value of the pane user option `option` on `pane`; empty when unset.
    fn pane_option(&self, pane: &str, option: &str) -> String {
        self.tmux(&["show-options", "-p", "-v", "-q", "-t", pane, option])
    }

    fn record(&self, text: &str) {
        use std::io::Write as _;
        let _ = writeln!(self.log.borrow_mut(), "{text}");
    }
}

impl Drop for Fixture {
    /// Stop the daemon the launch started and this fixture's own tmux server,
    /// so a failing test leaves no process behind; on failure, point at the
    /// log.
    fn drop(&mut self) {
        if let Some(pid) = private_daemon::stop_private_daemon(&self.ah_home) {
            self.record(&format!("stopped daemon pid {pid}"));
        }
        let _ = Command::new("tmux")
            .args(["-L", &self.tmux_socket, "kill-server"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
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

fn describe(output: &Output) -> String {
    format!(
        "status {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// A suffix no other fixture in this run uses.
fn unique_suffix() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos();
    format!("{:x}", nanos & 0xffff_ffff_ffff)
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
