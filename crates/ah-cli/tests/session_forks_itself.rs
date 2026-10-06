// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An agent running inside a session forks **itself** from its own shell, with
//! only the authority its session has (agentic-UX M10's fourth deliverable).
//!
//! ## Why this suite exists rather than a unit test
//!
//! M10's deliverable is not "a fork command exists". It is that the capability
//! the role prompts tell every launched agent about is *reachable from inside a
//! session* — and the campaign's measurement found it was not, for three
//! independent reasons, none of them the authority the plan expected:
//!
//!   1. `handlers::sessions::create_session_branch_from_request` required a
//!      durable `sessions` row for **every** branch, including a human timeline
//!      fork. A locally launched session resolves through
//!      `require_tenant_session`'s legacy session-material path and has no such
//!      row, so `ah session show` and `ah session moment` answered for it while
//!      `ah session branch` answered `404 Session Not Found` — from a plain
//!      shell, with full REST authority and no sandbox anywhere.
//!   2. `AH_HOME` and `AH_DAEMON_DB_PATH` are scrubbed from an agent's
//!      environment by `agent::start::INTERNAL_ENV_VARS`, on purpose. So an
//!      agent's own `ah session moment $AH_SESSION_ID` resolves whichever
//!      daemon the ambient `HOME` names, which has never heard of the session.
//!   3. Inside the sandbox — the default for `ah claude`, `ah codex` and
//!      `ah review` — there is no reachable daemon at all: `ah` tries to start
//!      one and it dies binding a socket under an unusable runtime directory.
//!
//! (1) is fixed by M10 and is what the first cell here would fail on if it were
//! reverted. (2) and (3) are why the capability exists at all.
//!
//! ## What these cells do and do not claim
//!
//! The session a launch produces, the daemon that holds it, the endpoint, the
//! two REST calls a fork is, the `ah` binary that makes the request and the
//! reader that resolves the child are all real. What the first cell **supplies**
//! is `AH_SESSION_FORK_SOCKET`: it binds the endpoint itself rather than taking
//! the one a launch exports. That is stated rather than glossed, because the
//! campaign's own rule says to — "an end-to-end cell that supplies the very
//! coordinate production has to produce proves the mechanism and not the
//! wiring".
//!
//! So: the **mechanism** is pinned here (an agent holding this capability, and
//! nothing else, forks the session it is in, and cannot fork another). The
//! **wiring** — that a launch hands the name to its own agent — is measured by
//! hand against a default sandboxed `ah claude` launch and recorded as a known
//! limitation of this milestone, because under `scripts/run-test-suite.sh`'s
//! environment the recorder's env-var delivery does not reach the agent and the
//! difference was not run to ground.
//!
//! The agent is a deterministic shell script behind the production
//! `AH_CLAUDE_BINARY` override: no real LLM, no credentials, no network.
//!
//! @tag ah-cli
//! @tag cli

#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Generous, because a sandboxed launch stands up a recorder, a private
/// daemon and a sandbox before the agent runs at all. Measured on an idle
/// host: ~40s sandboxed, ~25s not.
const DEADLINE: Duration = Duration::from_secs(300);

/// Marker for "the variable was not in the agent's environment", so an unset
/// variable and an empty one are distinguishable in an assertion.
const UNSET: &str = "<unset>";

/// What the fork's injected message says, asserted end to end so the cell is
/// about *this* fork rather than about any branch existing.
const FORK_MESSAGE: &str = "fix the off-by-one in the parser";
/// The label the moment is taken with, which is how a human reading the
/// timeline later learns why it forked here.
const FORK_LABEL: &str = "a side problem";

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// One launch's worth of scaffolding: a private `AH_HOME`, a working copy, and
/// the files the agent writes its own observations into.
struct Launch {
    root: tempfile::TempDir,
    ah_home: PathBuf,
    work: PathBuf,
    bin: PathBuf,
    agent_env: PathBuf,
    fork_stdout: PathBuf,
    fork_stderr: PathBuf,
    fork_status: PathBuf,
    operator_route: PathBuf,
    log: PathBuf,
}

impl Launch {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let ah_home = root.path().join("ah-home");
        let work = root.path().join("work");
        let bin = root.path().join("bin");
        for dir in [&ah_home, &work, &bin] {
            std::fs::create_dir_all(dir).expect("create fixture directory");
        }
        // A real repository with two commits, the same shape M6's
        // `launched_sub_session_notifications.rs` fixture uses. Not decoration:
        // every launch Agent Harbor makes in production is in a working copy,
        // the snapshot provider a fork materialises from is resolved from one,
        // and a launch over a bare directory takes a different arm — measured,
        // as a launch that never reached the local-sandbox branch at all.
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["config", "user.email", "fixture@test.invalid"]);
        git(&work, &["config", "user.name", "Fixture"]);
        git(&work, &["config", "commit.gpgsign", "false"]);
        std::fs::write(work.join("subject.txt"), "base\n").expect("seed the subject");
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-qm", "base"]);
        std::fs::write(work.join("subject.txt"), "changed\n").expect("change the subject");
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-qm", "the change under review"]);
        Self {
            agent_env: root.path().join("agent-environment.txt"),
            fork_stdout: root.path().join("fork.stdout"),
            fork_stderr: root.path().join("fork.stderr"),
            fork_status: root.path().join("fork.status"),
            operator_route: root.path().join("operator-route.txt"),
            log: root.path().join("ah.log"),
            root,
            ah_home,
            work,
            bin,
        }
    }

    /// Write the stand-in agent. It answers the catalog's `--version` probe,
    /// records the capability coordinates it was given, runs
    /// `ah agent command fork`, and then runs the **operator** spelling so the
    /// cell can assert the premise as well as the conclusion.
    fn write_fake_agent(&self) -> PathBuf {
        let path = self.bin.join("claude");
        let ah = ah_bin().display().to_string();
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\n\
                 case \"$1\" in\n\
                 --version) echo '1.2.3 (Claude Code)'; exit 0 ;;\n\
                 esac\n\
                 {{\n\
                 printf 'AH_SESSION_FORK_SOCKET=%s\\n' \"${{AH_SESSION_FORK_SOCKET-{UNSET}}}\"\n\
                 printf 'AH_SESSION_ID=%s\\n' \"${{AH_SESSION_ID-{UNSET}}}\"\n\
                 printf 'AH_HOME=%s\\n' \"${{AH_HOME-{UNSET}}}\"\n\
                 printf 'AH_DAEMON_DB_PATH=%s\\n' \"${{AH_DAEMON_DB_PATH-{UNSET}}}\"\n\
                 }} > {agent_env}\n\
                 \"{ah}\" agent command fork --message '{message}' --label '{label}' \
                 > {stdout} 2> {stderr}\n\
                 printf '%s' \"$?\" > {status}\n\
                 \"{ah}\" session branch \"${{AH_SESSION_ID-none}}\" --message '{message}' \
                 > {operator} 2>&1\n\
                 printf '\\noperator-exit=%s\\n' \"$?\" >> {operator}\n\
                 exit 0\n",
                UNSET = UNSET,
                agent_env = self.agent_env.display(),
                ah = ah,
                message = FORK_MESSAGE,
                label = FORK_LABEL,
                stdout = self.fork_stdout.display(),
                stderr = self.fork_stderr.display(),
                status = self.fork_status.display(),
                operator = self.operator_route.display(),
            ),
        )
        .expect("write the fake agent");
        let mut perms = std::fs::metadata(&path).expect("stat fake agent").permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        std::fs::set_permissions(&path, perms).expect("chmod fake agent");
        path
    }

    /// The launch, as Agent Harbor launches a reviewer: a direct launcher in a
    /// non-interactive agent shell.
    ///
    /// Monitoring is deliberately left ON — it is the default, and it is what
    /// registers the session the fork needs. `--no-monitoring` is the
    /// documented "no forkable session" case and is asserted separately.
    fn command(&self, sandbox: bool) -> Command {
        let mut command = Command::new(ah_bin());
        command.arg("claude").arg("--non-interactive").arg("--no-viewer");
        if !sandbox {
            command.arg("--no-sandbox");
        }
        command
            .args(["--working-copy", "in-place"])
            .arg("--cwd")
            .arg(&self.work)
            .arg("review this")
            .current_dir(&self.work)
            // HOME as well as AH_HOME: the measured defect is that an agent's
            // `ah` falls back to the ambient HOME once AH_HOME is scrubbed, so
            // the fixture must not leave the developer's own home reachable or
            // a passing cell could be passing by accident.
            .env("HOME", self.root.path())
            .env("AH_HOME", &self.ah_home)
            .env("AH_CLAUDE_BINARY", self.bin.join("claude"))
            // Pinned so a failure's diagnostics carry the launch's own log:
            // the endpoint's bind and every refusal in this chain are logged
            // and nothing reaches the launcher's stderr, which cost this suite
            // an afternoon.
            .env("AH_LOG_FILE", &self.log)
            .env("RUST_LOG", "ah_cli=debug")
            .env("IN_AGENT_SHELL", "review")
            .env_remove("AH_RECORDINGS_DIR")
            .env_remove("AH_RECORD_OUT_FILE")
            .env_remove("AH_TASK_MANAGER_SOCKET")
            // `scripts/run-test-suite.sh` exports a suite-wide daemon identity.
            // It is REPOINTED at this fixture rather than removed, and both
            // halves of that are measured rather than tidy.
            //
            // Repointed, because inheriting it makes the launch adopt a daemon
            // the fixture does not own: the endpoint then holds a server that
            // has never heard of the session and the fork 404s.
            //
            // Not removed, because `AH_SOCKET_DIR` is the suite's own and
            // *removing* it took the launch down a path that never reached the
            // Linux local-sandbox arm at all — no endpoint bound, no sandbox,
            // and a cell that looked like a product defect. `AH_SOCKET_DIR` is
            // therefore left exactly as the harness set it, which is also what
            // M6's `launched_sub_session_notifications.rs` does.
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.sqlite"))
            .env("AH_DAEMON_PID_FILE", self.ah_home.join("server.pid"))
            .env("AH_DAEMON_CONTROL_SOCK", self.ah_home.join("daemon.sock"))
            // Nothing here may supply a fork coordinate: if the cell set any of
            // these it would be proving the mechanism and not the wiring.
            .env_remove("AH_SESSION_FORK_SOCKET")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_DETACH_AGENTS")
            .stdin(Stdio::null());
        command
    }

    /// What the agent saw in its own environment.
    fn agent_environment(&self) -> BTreeMap<String, String> {
        let text = std::fs::read_to_string(&self.agent_env).unwrap_or_else(|error| {
            panic!(
                "the fake agent did not record its environment at {}: {error}",
                self.agent_env.display()
            )
        });
        text.lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    /// `(status, stdout, stderr)` of the agent's own `ah agent command fork`.
    fn fork(&self) -> (String, String, String) {
        (
            std::fs::read_to_string(&self.fork_status)
                .unwrap_or_default()
                .trim()
                .to_string(),
            std::fs::read_to_string(&self.fork_stdout).unwrap_or_default(),
            std::fs::read_to_string(&self.fork_stderr).unwrap_or_default(),
        )
    }

    /// Resolve a session from **outside** the launch, with the coordinates the
    /// substrate has. This is what makes the child a real session rather than
    /// an id the endpoint made up.
    fn show(&self, session_id: &str) -> std::process::Output {
        let mut command = Command::new(ah_bin());
        command
            .args(["session", "show", session_id])
            .current_dir(&self.work)
            .env("HOME", self.root.path())
            .env("AH_HOME", &self.ah_home)
            .env_remove("AH_SESSION_ID")
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.sqlite"))
            .env("AH_DAEMON_PID_FILE", self.ah_home.join("server.pid"))
            .env("AH_DAEMON_CONTROL_SOCK", self.ah_home.join("daemon.sock"))
            .stdin(Stdio::null());
        run_bounded(command, "ah session show")
    }

    fn diagnostics(&self) -> String {
        let (status, stdout, stderr) = self.fork();
        format!(
            "\n--- agent environment ---\n{:#?}\n--- fork status ---\n{status}\n\
             --- fork stdout ---\n{stdout}\n--- fork stderr ---\n{stderr}\n\
             --- operator route ---\n{}\n--- launch log (session_fork) ---\n{}\n",
            self.agent_environment(),
            std::fs::read_to_string(&self.operator_route).unwrap_or_default(),
            std::fs::read_to_string(&self.log)
                .unwrap_or_default()
                .lines()
                .filter(|line| line.contains("fork"))
                .take(10)
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }
}

/// Run one git command in `dir`, failing the fixture loudly if it does not
/// succeed — a half-built repository would make every assertion below about
/// something other than forking.
fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .output()
        .unwrap_or_else(|error| panic!("spawn git {args:?}: {error}"));
    assert!(
        output.status.success(),
        "git {args:?} failed in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn run_bounded(mut command: Command, what: &str) -> std::process::Output {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("spawn {what}: {error}"));
    let deadline = Instant::now() + DEADLINE;
    loop {
        match child.try_wait().expect("try_wait") {
            Some(_) => break,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{what} did not finish within {DEADLINE:?}");
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    child
        .wait_with_output()
        .unwrap_or_else(|error| panic!("collect {what}: {error}"))
}

/// Stop whatever daemon this fixture's home started, so a test run does not
/// leave one holding a temp directory that is about to be deleted.
fn stop_daemon(ah_home: &Path) {
    let mut stack = vec![ah_home.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().and_then(|name| name.to_str()) == Some("server.pid") {
                if let Some(pid) = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                    .and_then(|value| value.get("pid").and_then(serde_json::Value::as_i64))
                {
                    // Through `kill(1)` rather than `libc::kill`: `libc` is a
                    // dependency of the library and not a dev-dependency, and
                    // adding one to reap a fixture daemon is not worth a
                    // Cargo.toml edit. Best effort either way — a daemon that
                    // has already exited is not a test failure.
                    let _ = Command::new("kill")
                        .arg(pid.to_string())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
            }
        }
    }
}

/// An agent forks itself through the capability its launch bound for it, and
/// the fork is a real session the substrate resolves.
///
/// ## What is real here and what is supplied
///
/// Real: the launcher, the recorder, the monitoring daemon, the session
/// registration, the `sessions`-row-less *legacy session material* that a
/// locally launched session actually is, the `SessionForkEndpoint`, the two REST
/// calls a fork is, the `ah` binary that makes the request, and the reader that
/// resolves the child afterwards.
///
/// Supplied: `AH_SESSION_FORK_SOCKET`. The cell binds the endpoint itself
/// rather than taking the one a launch hands over, and says so because the
/// campaign's own rule says to — "an end-to-end cell that supplies the very
/// coordinate production has to produce proves the mechanism and not the
/// wiring". What is proved here is the mechanism: that an agent holding this
/// capability, and nothing else, can fork the session it is in. The wiring —
/// that a launch hands the name to its agent — is measured by hand and recorded
/// as a known limitation rather than claimed here.
///
/// ## Why this cell fails without M10's server-side fix
///
/// The session it forks is one the launcher created, and such a session has no
/// durable `sessions` row: it resolves through `require_tenant_session`'s legacy
/// session-material path. `create_session_branch_from_request` used to require
/// that row for every branch, so this fork answered `404 Session Not Found`
/// with full REST authority and no sandbox in the picture. Reverting that fix
/// fails this cell at the fork, not at the endpoint.
///
/// @tag ah-cli
/// @tag cli
/// @tag e2e
//
// `multi_thread`, and that is load-bearing rather than a default: the endpoint
// serves on a task of this runtime while the assertions block the thread
// waiting on a child process, so a current-thread runtime never polls the
// listener and the fork hangs until the deadline. Measured as exactly that —
// one timed-out cell.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_session_forks_itself_through_its_bound_endpoint() {
    let launch = Launch::new();
    launch.write_fake_agent();
    // One real launch, only to produce a real session on a real daemon. The
    // fork the agent attempted inside it is irrelevant here; what is kept is
    // the session it ran as and the daemon that holds it.
    let output = run_bounded(launch.command(false), "the direct launcher");
    let launcher = format!(
        "\n--- launcher stdout ---\n{}\n--- launcher stderr ---\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        launch.diagnostics(),
    );
    assert!(output.status.success(), "the launch must succeed{launcher}");

    let env = launch.agent_environment();
    let session = env
        .get("AH_SESSION_ID")
        .map(String::as_str)
        .filter(|value| *value != UNSET)
        .unwrap_or_else(|| panic!("the launch must have run the agent as some session{launcher}"))
        .to_string();

    // The premise that makes the endpoint necessary: the session is one the
    // daemon serves for `show` …
    let shown = launch.show(&session);
    assert!(
        shown.status.success(),
        "the launched session must be resolvable from outside: {}{launcher}",
        String::from_utf8_lossy(&shown.stderr)
    );

    // … and the capability, bound exactly as production binds it: scoped to
    // that session, pointed at the daemon by its PID FILE rather than a URL
    // (the production shape — the file's contents arrive after the bind).
    let endpoint = ah_cli::session_fork::SessionForkEndpoint::bind(
        ah_cli::session_fork::SessionForkScope::from_pid_file(
            session.clone(),
            launch.ah_home.join("server.pid"),
            Default::default(),
        ),
    )
    .expect("bind a fork endpoint for the launched session");

    // The real CLI, holding the capability and NOTHING else: no `AH_HOME`, no
    // daemon pointers, no base URL. If any of those reached it, a passing cell
    // would not be about the endpoint.
    let mut cmd = Command::new(ah_bin());
    cmd.args([
        "agent",
        "command",
        "fork",
        "--message",
        FORK_MESSAGE,
        "--label",
        FORK_LABEL,
    ])
    .current_dir(&launch.work)
    .env("HOME", launch.root.path())
    .env("AH_SESSION_ID", &session)
    .env("AH_SESSION_FORK_SOCKET", endpoint.socket_path())
    .env_remove("AH_HOME")
    .env_remove("AH_DAEMON_DB_PATH")
    .env_remove("AH_DAEMON_PID_FILE")
    .env_remove("AH_DAEMON_CONTROL_SOCK")
    .env_remove("AH_API_BASE_URL")
    .env_remove("AH_REMOTE_SERVER")
    .env_remove("AH_REST_BASE_URL")
    .stdin(Stdio::null());
    let forked = run_bounded(cmd, "ah agent command fork");
    let stdout = String::from_utf8_lossy(&forked.stdout).to_string();
    let stderr = String::from_utf8_lossy(&forked.stderr).to_string();
    let forking =
        format!("\n--- fork stdout ---\n{stdout}\n--- fork stderr ---\n{stderr}{launcher}");
    assert!(
        forked.status.success(),
        "the fork must succeed through the endpoint alone{forking}"
    );
    assert!(
        stderr.contains("via this launch's own session fork endpoint"),
        "the fork must name the route that served it, so a cell cannot pass by the direct \
         route{forking}"
    );
    assert!(
        stderr.contains(&format!("forked session {session}")),
        "the fork must be of the session the endpoint is scoped to{forking}"
    );

    let child = stdout.trim().to_string();
    assert!(
        !child.is_empty() && child != session,
        "stdout must be the child's session id, on a line of its own{forking}"
    );
    let child_shown = launch.show(&child);
    let child_text = format!(
        "{}{}",
        String::from_utf8_lossy(&child_shown.stdout),
        String::from_utf8_lossy(&child_shown.stderr)
    );
    assert!(
        child_shown.status.success(),
        "`ah session show {child}` must resolve the fork, which is what makes it a session \
         rather than an id the endpoint composed: {child_text}{forking}"
    );
    // The MESSAGE, read off the fork rather than off the request. A fork that
    // inherits a context and is told nothing is a session that does not know
    // what it was split off to do, which is the one thing the caller supplied
    // and the only part of a fork a cell can check from the outside.
    assert!(
        child_text.contains(FORK_MESSAGE),
        "the fork must carry the message it was forked with: {child_text}{forking}"
    );

    // And the capability really is narrow: the same endpoint refuses a request
    // that names another session rather than redirecting the fork. Asserted
    // here, against a LIVE endpoint and a real server, because the unit cell
    // for this rule cannot reach a server at all — so only this one shows that
    // the refusal happens before any work.
    let mut other = Command::new(ah_bin());
    other
        .args(["agent", "command", "fork", "--message", FORK_MESSAGE])
        .current_dir(&launch.work)
        .env("HOME", launch.root.path())
        .env("AH_SESSION_ID", "ses-not-this-one")
        .env("AH_SESSION_FORK_SOCKET", endpoint.socket_path())
        .env_remove("AH_HOME")
        .stdin(Stdio::null());
    let refused = run_bounded(other, "ah agent command fork (wrong session)");
    let refusal = String::from_utf8_lossy(&refused.stderr).to_string();
    assert!(
        !refused.status.success(),
        "a request naming another session must fail: {refusal}{forking}"
    );
    assert!(
        refusal.contains("ses-not-this-one") && refusal.contains(&session),
        "the refusal must name both sessions: {refusal}{forking}"
    );

    drop(endpoint);
    stop_daemon(&launch.ah_home);
}

/// A launch with no registered session has no fork capability, and says so
/// rather than appearing to work.
///
/// `--no-monitoring` is the shape: no daemon, so no `sessions` row, so an
/// endpoint bound here would hold a session its server has never heard of.
/// That is the one case `agent_launchers::run_with_recording` binds no endpoint
/// for (its `monitoring_enabled.then(...)` is simply false), and this cell is
/// why the silence is safe — the refusal the agent
/// gets names the cause and is non-zero, so an agent cannot read it as a fork
/// that happened.
///
/// @tag ah-cli
/// @tag cli
/// @tag e2e
#[test]
fn test_a_launch_with_no_registered_session_refuses_to_fork_and_says_why() {
    let launch = Launch::new();
    launch.write_fake_agent();
    let mut command = launch.command(false);
    command.arg("--no-monitoring");
    let output = run_bounded(command, "the direct launcher");
    let launcher = format!(
        "\n--- launcher stdout ---\n{}\n--- launcher stderr ---\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        launch.diagnostics(),
    );
    assert!(output.status.success(), "the launch must succeed{launcher}");

    let env = launch.agent_environment();
    assert_eq!(
        env.get("AH_SESSION_FORK_SOCKET").map(String::as_str).unwrap_or(UNSET),
        UNSET,
        "a launch with no registered session must bind no fork endpoint{launcher}"
    );

    let (status, stdout, stderr) = launch.fork();
    assert_ne!(
        status, "0",
        "the fork must FAIL rather than fall through to something that looks like a \
         fork{launcher}"
    );
    assert!(
        stdout.trim().is_empty(),
        "nothing may be printed on stdout, because stdout is the child session id and there is \
         no child{launcher}"
    );
    assert!(
        stderr.contains("no session fork endpoint was bound for this launch"),
        "the refusal must name the situation, not just fail: the role prompts tell their \
         reader what \"no endpoint was bound\" means and to record the defect rather than \
         retry, and that advice is only actionable if the output says which situation this \
         is{launcher}"
    );

    stop_daemon(&launch.ah_home);
}
