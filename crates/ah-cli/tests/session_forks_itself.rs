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
//! (1) is fixed by M10 and is what the delivery cells here would fail on if it
//! were reverted. (2) and (3) are why the capability exists at all.
//!
//! ## What these cells claim, and why nothing here is supplied
//!
//! Everything is the launch's: the session it produces, the daemon that holds
//! it, the endpoint the launch binds, **the delivery of that endpoint's name to
//! the agent**, the two REST calls a fork is, the `ah` binary the agent runs,
//! and the reader that resolves the child. No cell sets
//! `AH_SESSION_FORK_SOCKET` — each one reads it back out of the stand-in
//! agent's own recorded environment and asserts the fork that agent itself took
//! through it. An earlier version of this suite bound the endpoint itself and
//! said so, which made it a proof of the mechanism and silent about the wiring;
//! both delivery sites were then measured dead, and that is the hole these
//! cells close. Two postures, because two different sites carry the name:
//! `agent_launchers::run_with_recording`'s export for an unsandboxed launch,
//! and `agent::start`'s Linux local-sandbox arm's allowlist re-add for the
//! default sandboxed one. (That arm also bind-mounts the socket's directory.
//! That line is *not* pinned here and the milestone's mutation table records it
//! as unmeasured: the arm's sandbox is always the dynamic posture, where a
//! `mount_rw` self-bind of an already-visible directory is a no-op. It matters
//! only when the socket lands under the host `/tmp`, which a fixture that has
//! to repoint `AH_SOCKET_DIR` cannot arrange.)
//!
//! ## One launch is two agents, and that cost the campaign its measurement
//!
//! A fork works, so the stand-in agent is also the agent of the child session
//! the fork creates. The daemon launches that child, which correctly gives it
//! no fork endpoint of its own. While every invocation wrote the same fixture
//! files the child's environment overwrote its parent's, and what was left
//! behind looked exactly like a capability that never arrives: a socket
//! recorded absent, and a session id different from the one the endpoint was
//! bound for. M10's verification pass measured that three times and recorded it
//! as two product defects; it was this fixture. [`Launch::write_fake_agent`]
//! now has the launch's own agent claim a directory atomically, before any fork
//! of it exists, and only that invocation writes what the cells assert on.
//!
//! The agent is a deterministic shell script behind the production
//! `AH_CLAUDE_BINARY` override: no real LLM, no real credentials, no network.
//! `ah claude --non-interactive` refuses to launch without some Claude
//! credential, so the fixture hands it a fake API key ([`FAKE_ANTHROPIC_API_KEY`])
//! and removes every ambient one; the script never uses it.
//!
//! @tag ah-cli
//! @tag cli

#![cfg(unix)]

use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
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

/// The key the stand-in agent records its own PID namespace under. Not an
/// environment variable: it is the witness that a `--sandbox` launch really
/// reached the **Linux local sandbox** arm rather than falling through to the
/// plain spawn, which the campaign measured happening and mistook for the arm
/// being wrong. A different namespace from the test process's own is that arm's
/// unforgeable signature.
const PID_NAMESPACE: &str = "PID_NAMESPACE";

/// What the fork's injected message says, asserted end to end so the cell is
/// about *this* fork rather than about any branch existing.
const FORK_MESSAGE: &str = "fix the off-by-one in the parser";
/// The label the moment is taken with, which is how a human reading the
/// timeline later learns why it forked here.
const FORK_LABEL: &str = "a side problem";
/// A session id that is not the launch's, which the launch's own agent claims
/// once so the delivered endpoint's refusal is measured against a live endpoint
/// rather than one a cell bound for itself.
const OTHER_SESSION: &str = "ses-not-this-one";
/// The route `ah agent command fork` names when the delivered endpoint served
/// it. Asserted, because the command falls back to a direct REST route when no
/// endpoint was delivered and that route can succeed from a shell that holds
/// the daemon's coordinates — so a cell that only checked "the fork worked"
/// could pass with the delivery dead.
const ENDPOINT_ROUTE: &str = "via this launch's own session fork endpoint";

/// The Claude credential the launch is given. `ah claude --non-interactive`
/// refuses a launch with no Claude authentication at all (`ClaudeAgent`'s
/// preflight); the stand-in agent is a shell script and never sends it
/// anywhere. Supplied rather than inherited: these cells used to pass only
/// while the launch projected the developer's own Claude login into the
/// managed home, and failed everywhere once it stopped (`1dc2eca7f1`).
const FAKE_ANTHROPIC_API_KEY: &str = "sk-ant-not-a-real-key";

/// The other variables Claude authenticates from. Removed, so whatever the
/// host exports cannot decide the result.
const AMBIENT_CLAUDE_CREDENTIALS: [&str; 4] = [
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY_FILE",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "AH_CLAUDE_CREDENTIALS_JSON_FILE",
];

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// One launch's worth of scaffolding: a private `AH_HOME`, a working copy, and
/// the files the agent writes its own observations into.
///
/// Two roots. `root` holds what only the launcher uses — `AH_HOME` (with the
/// managed agent home inside it) and the socket directory — and stays in a
/// temporary directory, where the socket paths are short.
/// The agent side holds what the stand-in agent itself runs and writes: the
/// script, the working copy and every observation file. For a sandboxed launch
/// it is outside `/tmp` ([`Launch::for_sandbox`]), because the sandbox gives the
/// agent a private `/tmp`: a script there does not exist for the agent, and an
/// observation written there vanishes with the sandbox. `AH_HOME` stays under
/// `/tmp` on purpose, so the sandboxed cell also measures that the launch
/// carries the managed agent home (and the prompt file in it) across that
/// private `/tmp`.
///
/// Dropping it stops the daemon the launch started, so a failed cell does not
/// leave `ah daemon serve --daemon-child` running.
struct Launch {
    root: tempfile::TempDir,
    agent_side: tempfile::TempDir,
    ah_home: PathBuf,
    work: PathBuf,
    bin: PathBuf,
    agent_env: PathBuf,
    /// The directory the launch's **own** agent claims, atomically, before any
    /// fork of it exists. See [`Launch::write_fake_agent`].
    claim: PathBuf,
    /// Where every *later* agent invocation records its environment — the
    /// agents of the child sessions a fork produces, which this script is also
    /// the stand-in for.
    other_agents: PathBuf,
    /// This launch's own socket directory. Short, and directly under the
    /// fixture root, because a Unix socket path is bounded at 108 bytes and
    /// the names allocated inside it (`fork-<12>/fork.sock`,
    /// `sess-<19>.sock`, `tm-<pid>-<8>.sock`) spend most of the budget.
    sockets: PathBuf,
    fork_stdout: PathBuf,
    fork_stderr: PathBuf,
    fork_status: PathBuf,
    /// What the delivered endpoint answered the launch's own agent when that
    /// agent claimed to be a *different* session — the narrowness of the
    /// capability, measured against the live endpoint a launch really bound
    /// rather than one the cell bound for itself.
    wrong_session_stderr: PathBuf,
    wrong_session_status: PathBuf,
    operator_route: PathBuf,
    log: PathBuf,
}

impl Drop for Launch {
    fn drop(&mut self) {
        stop_daemon(&self.ah_home);
    }
}

impl Launch {
    /// A launch whose agent runs outside any sandbox.
    fn new() -> Self {
        Self::with_roots(
            tempfile::tempdir().expect("tempdir"),
            tempfile::tempdir().expect("agent-side tempdir"),
        )
    }

    /// A launch whose agent runs in the Linux local sandbox: the agent side
    /// lives outside the private `/tmp` the sandbox mounts, as the other
    /// sandbox suites' fixtures do (`CARGO_TARGET_TMPDIR`), and `root` lives
    /// directly in `/tmp` rather than in `$TMPDIR`: a `$TMPDIR` below `/tmp`
    /// (a `nix develop` shell's `/tmp/nix-shell.*`) is carried into the
    /// sandbox whole, which would make the managed agent home visible whether
    /// or not the launch carries it.
    #[cfg(target_os = "linux")]
    fn for_sandbox() -> Self {
        Self::with_roots(
            tempfile::Builder::new()
                .prefix("ah-sfi-")
                .tempdir_in("/tmp")
                .expect("tempdir in /tmp"),
            tempfile::Builder::new()
                .prefix("ah-sfi-")
                .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
                .expect("agent-side tempdir outside /tmp"),
        )
    }

    fn with_roots(root: tempfile::TempDir, agent_side: tempfile::TempDir) -> Self {
        let ah_home = root.path().join("ah-home");
        let work = agent_side.path().join("work");
        let bin = agent_side.path().join("bin");
        let sockets = root.path().join("s");
        for dir in [&ah_home, &work, &bin, &sockets] {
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
            agent_env: agent_side.path().join("agent-environment.txt"),
            claim: agent_side.path().join("the-launchs-own-agent"),
            other_agents: agent_side.path().join("later-agents.txt"),
            wrong_session_stderr: agent_side.path().join("wrong-session.stderr"),
            wrong_session_status: agent_side.path().join("wrong-session.status"),
            fork_stdout: agent_side.path().join("fork.stdout"),
            fork_stderr: agent_side.path().join("fork.stderr"),
            fork_status: agent_side.path().join("fork.status"),
            operator_route: agent_side.path().join("operator-route.txt"),
            log: agent_side.path().join("ah.log"),
            root,
            agent_side,
            ah_home,
            work,
            bin,
            sockets,
        }
    }

    /// Write the stand-in agent. It answers the catalog's `--version` probe,
    /// records the capability coordinates it was given, runs
    /// `ah agent command fork`, and then runs the **operator** spelling so the
    /// cell can assert the premise as well as the conclusion.
    ///
    /// ## Why the first line of it is a `mkdir`
    ///
    /// A fork **works**, which means this script is the stand-in agent of more
    /// than one session per launch: the launch's own, and then the child
    /// session the fork produces, which the daemon launches with the same
    /// `AH_CLAUDE_BINARY`. That child is launched by the daemon rather than by
    /// the launcher, so it correctly gets **no** fork endpoint of its own — and
    /// when every invocation wrote the same files, the child's environment
    /// overwrote its parent's and left behind exactly the evidence of a
    /// capability that never arrives: a socket recorded as absent, and a
    /// session id different from the one the endpoint was bound for.
    ///
    /// That is what M10's verification pass measured three times and recorded
    /// as two product defects. It is an artefact of this fixture. `mkdir` is
    /// atomic and cannot succeed twice, so the one invocation that claims it is
    /// the one that ran **before any fork of it existed** — the launch's own
    /// agent — and only that invocation writes the files the cells read. Later
    /// invocations record into [`Launch::other_agents`], which is diagnostics
    /// and never an assertion, and take no fork, so one launch costs one fork
    /// rather than a cascade.
    fn write_fake_agent(&self) -> PathBuf {
        let path = self.bin.join("claude");
        let ah = ah_bin().display().to_string();
        ah_test_process_tree::write_executable(
            &path,
            format!(
                "#!/bin/sh\n\
                 case \"$1\" in\n\
                 --version) echo '1.2.3 (Claude Code)'; exit 0 ;;\n\
                 esac\n\
                 if mkdir {claim} 2>/dev/null; then\n\
                 recorded={agent_env}; mine=yes\n\
                 else\n\
                 recorded={other_agents}; mine=no\n\
                 fi\n\
                 {{\n\
                 printf 'AH_SESSION_FORK_SOCKET=%s\\n' \"${{AH_SESSION_FORK_SOCKET-{UNSET}}}\"\n\
                 printf 'AH_SESSION_ID=%s\\n' \"${{AH_SESSION_ID-{UNSET}}}\"\n\
                 printf 'AH_HOME=%s\\n' \"${{AH_HOME-{UNSET}}}\"\n\
                 printf 'AH_DAEMON_DB_PATH=%s\\n' \"${{AH_DAEMON_DB_PATH-{UNSET}}}\"\n\
                 printf '{PID_NS}=%s\\n' \
                 \"$(readlink /proc/self/ns/pid 2>/dev/null || echo '{UNSET}')\"\n\
                 }} >> $recorded\n\
                 if [ \"$mine\" != yes ]; then exit 0; fi\n\
                 \"{ah}\" agent command fork --message '{message}' --label '{label}' \
                 > {stdout} 2> {stderr}\n\
                 printf '%s' \"$?\" > {status}\n\
                 AH_SESSION_ID={other_session} \"{ah}\" agent command fork \
                 --message '{message}' > /dev/null 2> {wrong_stderr}\n\
                 printf '%s' \"$?\" > {wrong_status}\n\
                 \"{ah}\" session branch \"${{AH_SESSION_ID-none}}\" --message '{message}' \
                 > {operator} 2>&1\n\
                 printf '\\noperator-exit=%s\\n' \"$?\" >> {operator}\n\
                 exit 0\n",
                UNSET = UNSET,
                PID_NS = PID_NAMESPACE,
                claim = self.claim.display(),
                agent_env = self.agent_env.display(),
                other_agents = self.other_agents.display(),
                ah = ah,
                message = FORK_MESSAGE,
                label = FORK_LABEL,
                stdout = self.fork_stdout.display(),
                stderr = self.fork_stderr.display(),
                status = self.fork_status.display(),
                other_session = OTHER_SESSION,
                wrong_stderr = self.wrong_session_stderr.display(),
                wrong_status = self.wrong_session_status.display(),
                operator = self.operator_route.display(),
            ),
        )
        .expect("write the fake agent");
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
        if sandbox {
            // The agent side is outside the workspace: a sandboxed agent's
            // observations reach the host only through a writable area
            // (Local-Sandboxing-on-Linux §5.4.3), as an operator would keep
            // a directory with `--mount-rw`.
            command.arg("--mount-rw").arg(self.agent_side.path());
        } else {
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
            .env("ANTHROPIC_API_KEY", FAKE_ANTHROPIC_API_KEY)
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
            // and a cell that looked like a product defect.
            //
            // `AH_SOCKET_DIR` is therefore repointed too rather than left
            // alone, and that is this file's own flake fixed rather than a
            // tidy-up. The task-manager socket lives in it under a name that is
            // the *same* for every launch, so two cells in this binary running
            // at once both register their sessions over one socket and a launch
            // can have its session registered with the other cell's daemon.
            // Measured as exactly that: one run in eight failed on "the
            // launched session must be resolvable from outside" with a 404 for
            // a session whose own launch had just succeeded. It did not show up
            // while only one cell here started a daemon.
            .env("AH_SOCKET_DIR", &self.sockets)
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.sqlite"))
            .env("AH_DAEMON_PID_FILE", self.ah_home.join("server.pid"))
            .env("AH_DAEMON_CONTROL_SOCK", self.ah_home.join("daemon.sock"))
            // Nothing here may supply a fork coordinate: if the cell set any of
            // these it would be proving the mechanism and not the wiring.
            .env_remove("AH_SESSION_FORK_SOCKET")
            .env_remove("AH_SESSION_ID")
            .env_remove("AH_DETACH_AGENTS")
            .stdin(Stdio::null());
        for name in AMBIENT_CLAUDE_CREDENTIALS {
            command.env_remove(name);
        }
        command
    }

    /// What **the launch's own agent** saw in its own environment — the one
    /// invocation that claimed [`Launch::claim`], so never a child session's.
    fn agent_environment(&self) -> BTreeMap<String, String> {
        self.recorded_agent_environment().unwrap_or_else(|error| {
            panic!(
                "the fake agent did not record its environment at {}: {error}",
                self.agent_env.display()
            )
        })
    }

    /// [`Self::agent_environment`], or why there is none — the agent never
    /// ran, typically because the launch failed before it.
    fn recorded_agent_environment(&self) -> std::io::Result<BTreeMap<String, String>> {
        let text = std::fs::read_to_string(&self.agent_env)?;
        Ok(text
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect())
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

    /// `(status, stderr)` of the launch's own agent claiming to be
    /// [`OTHER_SESSION`] through the endpoint its launch delivered.
    fn wrong_session_attempt(&self) -> (String, String) {
        (
            std::fs::read_to_string(&self.wrong_session_status)
                .unwrap_or_default()
                .trim()
                .to_string(),
            std::fs::read_to_string(&self.wrong_session_stderr).unwrap_or_default(),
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

    /// Everything a failed cell reports beside the launcher's own output.
    /// Never panics, so the launcher's stderr — which names why a launch
    /// stopped before its agent ran — is always printed.
    fn diagnostics(&self) -> String {
        let (status, stdout, stderr) = self.fork();
        let agent_environment = match self.recorded_agent_environment() {
            Ok(env) => format!("{env:#?}"),
            Err(error) => format!(
                "<not recorded at {}: {error}; the agent never ran>",
                self.agent_env.display()
            ),
        };
        format!(
            "\n--- agent environment ---\n{agent_environment}\n--- fork status ---\n{status}\n\
             --- fork stdout ---\n{stdout}\n--- fork stderr ---\n{stderr}\n\
             --- later agents (the forks' own, no endpoint expected) ---\n{}\n\
             --- claiming another session ---\n{:?}\n\
             --- operator route ---\n{}\n--- launch log (session_fork) ---\n{}\n",
            std::fs::read_to_string(&self.other_agents).unwrap_or_default(),
            self.wrong_session_attempt(),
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
        .reliable_output()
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
        .reliable_wait_with_output()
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

/// Everything one launch must have delivered, asserted off what the launch's
/// **own agent** recorded about itself and what that agent's own
/// `ah agent command fork` did — never off anything a cell supplied.
///
/// Shared by the two postures because the claim is identical and the postures
/// differ only in which delivery site has to carry it: the unsandboxed launch
/// travels by `agent_launchers::run_with_recording`'s export, and the sandboxed
/// one by `agent::start`'s Linux local-sandbox arm, which drops the name with
/// the rest of the parent environment and has to re-add it after the allowlist.
/// One site covering for the other is exactly the masking this campaign has
/// been bitten by twice, so both postures are measured rather than one.
///
/// Returns the launch's own session id, so a caller can keep asserting.
fn assert_the_launch_delivered_a_working_fork_capability(
    launch: &Launch,
    launcher: &str,
) -> String {
    let env = launch.agent_environment();

    // PREMISE, before any conclusion: the launch really ran an agent, and that
    // agent really was a session. Without this the rest could be vacuously
    // true of a launch that never got as far as an agent.
    let session = env
        .get("AH_SESSION_ID")
        .map(String::as_str)
        .filter(|value| *value != UNSET)
        .unwrap_or_else(|| panic!("the launch must have run the agent as some session{launcher}"))
        .to_string();

    // PREMISE: the capability's name reached that agent's own environment.
    // This is the assertion the campaign's own rule said was missing — the cell
    // this replaces supplied `AH_SESSION_FORK_SOCKET` itself, so it could not
    // have failed when the delivery did.
    let socket = env
        .get(ah_cli::session_fork::ENV_SESSION_FORK_SOCKET)
        .map(String::as_str)
        .filter(|value| *value != UNSET && !value.is_empty())
        .unwrap_or_else(|| {
            panic!(
                "the launch must hand its own agent the name of the fork endpoint it bound. \
                 Every role prompt tells its agent it can fork itself, so a launch that binds \
                 an endpoint and does not deliver the name costs that agent a turn and some \
                 context to discover nothing is there{launcher}"
            )
        })
        .to_string();

    // PREMISE: the session is one the substrate serves, so a fork of it is a
    // fork of something real rather than of an id.
    let shown = launch.show(&session);
    assert!(
        shown.status.success(),
        "the launched session must be resolvable from outside: {}{launcher}",
        String::from_utf8_lossy(&shown.stderr)
    );

    // CONCLUSION: that agent forked itself through that name.
    let (status, stdout, stderr) = launch.fork();
    let forking = format!(
        "\n--- the agent's own socket ---\n{socket}\n--- fork status ---\n{status}\n\
         --- fork stdout ---\n{stdout}\n--- fork stderr ---\n{stderr}{launcher}"
    );
    assert_eq!(
        status, "0",
        "the agent's own `ah agent command fork` must succeed{forking}"
    );
    assert!(
        stderr.contains(ENDPOINT_ROUTE),
        "the fork must have been served by the delivered endpoint and not by the direct REST \
         route the command falls back to when no endpoint arrived{forking}"
    );
    // The endpoint NAMES THE SESSION THE AGENT IS RUNNING AS, which is the half
    // of the claim a present socket alone does not carry: `ah agent command
    // fork` states its own `AH_SESSION_ID` in the request, and
    // `SessionForkScope::answer` refuses a mismatch naming both sessions rather
    // than forking. So an endpoint scoped to an enclosing launch's session —
    // which is the shape this campaign measured and could not previously
    // distinguish — fails here instead of passing.
    assert!(
        stderr.contains(&format!("forked session {session}")),
        "the delivered endpoint must be scoped to the session the agent is running as, not to \
         some enclosing launch's{forking}"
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

    // And the delivered capability really is narrow: the SAME live endpoint,
    // reached by the same agent inside the same launch, refuses a request that
    // names another session rather than redirecting the fork. Measured through
    // the delivered socket rather than one this cell bound, so it is the
    // production endpoint's own refusal.
    let (wrong_status, wrong_stderr) = launch.wrong_session_attempt();
    assert_ne!(
        wrong_status, "0",
        "claiming another session through the delivered endpoint must fail: \
         {wrong_stderr}{forking}"
    );
    assert!(
        wrong_stderr.contains(OTHER_SESSION) && wrong_stderr.contains(&session),
        "the refusal must name both sessions, so an agent handed an inherited endpoint can see \
         which one it got: {wrong_stderr}{forking}"
    );

    session
}

/// An **unsandboxed** launch delivers the fork endpoint it bound to its own
/// agent, and that agent forks itself through it.
///
/// ## Nothing here is supplied
///
/// The cell this replaces bound the endpoint itself and set
/// `AH_SESSION_FORK_SOCKET` for the forking process, and said so — which made
/// it a proof of the mechanism and silent about the wiring. Both delivery sites
/// were then measured dead: deleting `agent_launchers::run_with_recording`'s
/// export left every cell in `ah-cli` green. This cell asserts the socket's
/// name **out of the stand-in agent's own recorded environment** and then
/// asserts the fork that agent itself took through it, so the export is load
/// bearing: delete it and the premise fails before the conclusion is reached.
///
/// Real here: the launcher, the recorder, the monitoring daemon, the session
/// registration, the `sessions`-row-less *legacy session material* that a
/// locally launched session actually is, the endpoint the launcher bound, its
/// delivery, the two REST calls a fork is, the `ah` binary the agent ran, and
/// the reader that resolves the child afterwards.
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
// `multi_thread`, and that is load-bearing rather than a default: `ah session
// show` is awaited while a launch's own processes are still winding down, so a
// current-thread runtime that is blocked on a child process never polls
// anything else. Measured as exactly that — one timed-out cell.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_launch_delivers_its_fork_endpoint_and_its_agent_forks_itself_through_it() {
    let launch = Launch::new();
    launch.write_fake_agent();
    let output = run_bounded(launch.command(false), "the direct launcher");
    let launcher = format!(
        "\n--- launcher stdout ---\n{}\n--- launcher stderr ---\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        launch.diagnostics(),
    );
    assert!(output.status.success(), "the launch must succeed{launcher}");

    assert_the_launch_delivered_a_working_fork_capability(&launch, &launcher);
}

/// A **sandboxed** launch — the default for `ah claude`, `ah codex` and
/// `ah review` — delivers the same capability across the sandbox boundary.
///
/// ## Why the default posture needs its own cell
///
/// The Linux local sandbox builds an untrusted agent's environment from a
/// closed allowlist (`agent::start::build_sandbox_process_environment`), and
/// `AH_SESSION_FORK_SOCKET` is not on it. So the name only arrives because
/// `agent::start`'s arm re-adds it after the allowlist, and **that line was
/// reached by no cell**: deleting it left `ah-cli` green, which is the same hole
/// M6's supervisor endpoint had
/// (issue `2026-10-04-the-supervisor-channel-does-not-cross-the-sandbox-env-allowlist`, fixed in `2424814000`)
/// and for the same reason — every other cell passed `--no-sandbox`. Deleting
/// the re-add kills this cell.
///
/// The same arm also pushes the socket's directory onto `extended_mount_rw`,
/// and this cell does **not** pin that: removing it, removing it together with
/// the task-manager socket's mount, and removing only that one all leave the
/// suite green. The arm's sandbox is the dynamic posture here, because that is
/// `--sandbox-mode`'s default and this fixture does not set it (milestone S4 of
/// specs/Agent-Safety-Prompts.md made the posture a flag). The dynamic posture
/// seals the tree outside its writable areas, so the fixture keeps the agent
/// side with `--mount-rw`. The socket directory's mount is for the private
/// `/tmp` — `mount_private_tmp_carrying_mounts` carries bind targets under
/// `/tmp` across the tmpfs — so it matters when the
/// socket directory lands under the host `/tmp`, and this fixture cannot both
/// reach that layout and repoint `AH_SOCKET_DIR` to isolate its own daemon.
///
/// The cell also asserts it really took that arm, because the campaign measured
/// a `--sandbox` launch that never reached it and read the result as the arm
/// being wrong. The witness is the agent's own PID namespace: the local sandbox
/// unshares one, so an agent in this test process's namespace did not go
/// through it and a green cell would be green about the wrong thing.
///
/// Linux only: the arm it measures, and the PID-namespace witness it reads
/// from `/proc`, exist only there.
///
/// @tag ah-cli
/// @tag cli
/// @tag e2e
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_a_sandboxed_launch_delivers_its_fork_endpoint_across_the_boundary() {
    let launch = Launch::for_sandbox();
    launch.write_fake_agent();
    // No `--no-sandbox`. That one absence is what this cell is for.
    let output = run_bounded(launch.command(true), "the direct launcher (sandboxed)");
    let launcher = format!(
        "\n--- launcher stdout ---\n{}\n--- launcher stderr ---\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
        launch.diagnostics(),
    );
    assert!(
        output.status.success(),
        "the sandboxed launch must succeed{launcher}"
    );

    // PREMISE first: this launch really is the sandboxed one. Asserted before
    // the capability, because a `--sandbox` launch that silently fell through
    // to the plain spawn would make every assertion below a second copy of the
    // unsandboxed cell.
    let env = launch.agent_environment();
    let ours = std::fs::read_link("/proc/self/ns/pid")
        .map(|target| target.to_string_lossy().into_owned())
        .expect("read this process's own PID namespace");
    let theirs = env
        .get(PID_NAMESPACE)
        .map(String::as_str)
        .filter(|value| *value != UNSET && !value.is_empty())
        .unwrap_or_else(|| {
            panic!("the stand-in agent must record its own PID namespace{launcher}")
        });
    assert_ne!(
        theirs, ours,
        "a default `ah claude` launch must reach the Linux local sandbox, which unshares a PID \
         namespace — an agent in this process's own namespace means the launch took another arm \
         and this cell would be measuring the unsandboxed delivery twice{launcher}"
    );

    assert_the_launch_delivered_a_working_fork_capability(&launch, &launcher);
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
}
