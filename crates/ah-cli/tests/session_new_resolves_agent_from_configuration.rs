// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session new` resolves its agent from the `default-agents` configuration —
//! from **every layer this invocation has** — and runs it.
//!
//! This is M8's own leading clause ("the agent-agnostic launcher, resolving the
//! agent from `default-agents`"), and it was un-ticked because the *reader* was
//! broken in two independent ways while the *rule* was pinned four ways:
//!
//! 1. `resolve_session_new_agent` called `load_config(None, None, None)`.
//!    `config_core` reads `<repo>/.agents/config.toml` at the path it is handed
//!    and does no discovery of its own, so `None` meant the **repository layer
//!    was not read at all**, and the global `--config` layer was not read
//!    either — the one layer an existing fixture
//!    (`crates/ah-cli/tests/repo_init_integration.rs`) proves `default-agents`
//!    parses in.
//! 2. The layer that *was* read rejected the key outright, taking the whole
//!    file with it (see `configuration_layer_load_diagnostics.rs`).
//!
//! `choose_session_agent` is pure and already has unit cells
//! (`session_cmd::tests::test_session_new_resolves_the_agent_from_configuration`).
//! What those cells cannot see is which **document** it is handed, which is what
//! every cell here is about. `specs/CLI/session.md` §`ah session new`.

#![cfg(unix)]

use ah_process_output::ReliableWaitWithOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Exact bytes the stand-in agent writes, so a passing run is a statement about
/// *which* agent was started rather than about a launch having succeeded.
const CLAUDE_MARKER: &str = "AH-SESSION-NEW-RAN-CLAUDE-4c81";

/// An agent that `AgentBinary::from_agent_type` returns `None` for
/// unconditionally (it is driven through browser automation and has no CLI), so
/// "configured but not installed" is a property of the code rather than of this
/// host. Asserted as such below.
const NEVER_INSTALLED_AGENT: &str = "cloud-cursor";

/// Write a deterministic stand-in for the `claude` CLI: it answers `--version`
/// (the agent-catalog probe) and otherwise prints a known line and exits.
fn write_fake_claude(dir: &Path) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create bin dir");
    let path = dir.join("claude");
    ah_test_process_tree::write_executable(
        &path,
        format!(
            "#!/bin/sh\n\
             case \"$1\" in\n\
             --version) echo '1.2.3 (Claude Code)'; exit 0 ;;\n\
             esac\n\
             printf '{CLAUDE_MARKER}\\n'\n\
             exit 0\n"
        ),
    )
    .expect("write fake agent");
    path
}

fn run_with_timeout(mut cmd: Command, timeout: Duration) -> Output {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ah");
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().expect("try_wait") {
            Some(_) => break,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    child.reliable_wait_with_output().expect("collect output")
}

/// An initialized git checkout, because `ah session new` prepares a workspace.
fn init_repo(root: &Path) {
    std::fs::create_dir_all(root).expect("create repo");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(root)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "--quiet", "."]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "Test"]);
    std::fs::write(root.join("README.md"), "scratch\n").expect("write");
    git(&["add", "-A"]);
    git(&["commit", "--quiet", "-m", "init"]);
}

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// `default-agents` is read from the **user**, **repository** and **`--config`**
/// layers, and from none of them when it is in none of them.
///
/// Measured through the two refusals `choose_session_agent` distinguishes, which
/// is what makes "the key was read" observable without starting an agent:
/// `NotConfigured` ("nothing configures one") when the array is absent, and
/// `NoneAvailable` ("`default-agents` names <agent>") when it is present and
/// names nothing installable. The repository and `--config` rows are the two
/// layers `resolve_session_new_agent` was not passing.
///
/// @tag ah-cli
/// @tag cli
/// @tag integration
#[test]
fn default_agents_is_read_from_the_user_repository_and_config_layers() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).expect("create AH_HOME");
    let entry = format!("[[default-agents]]\nsoftware = \"{NEVER_INSTALLED_AGENT}\"\n");

    let run = |extra: &[&str]| -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
        cmd.args(extra)
            .args(["session", "new", "--non-interactive", "--detach", "--json"])
            .current_dir(&repo)
            .env("AH_HOME", &home)
            .env("AH_LOG_LEVEL", "error");
        run_with_timeout(cmd, Duration::from_secs(120))
    };

    // PREMISE 1: with the key nowhere, this refuses for the OTHER reason. Without
    // this cell every assertion below is also satisfied by a resolver that never
    // reads any layer.
    std::fs::write(home.join("config.toml"), "editor = \"vim\"\n").expect("write");
    let output = run(&[]);
    let text = combined(&output);
    assert!(
        text.contains("nothing configures one"),
        "the premise failed: an unconfigured host must refuse as NotConfigured: {text}"
    );
    // PREMISE 2: the agent this test configures really is one nothing can
    // install, so `NoneAvailable` below is about availability and not about this
    // host's PATH.
    assert!(
        !text.contains(NEVER_INSTALLED_AGENT),
        "the premise failed: {NEVER_INSTALLED_AGENT} is listed as installed here: {text}"
    );

    // The USER layer.
    std::fs::write(home.join("config.toml"), &entry).expect("write");
    let text = combined(&run(&[]));
    assert!(
        text.contains(NEVER_INSTALLED_AGENT),
        "the user layer's default-agents was not read: {text}"
    );

    // The REPOSITORY layer, alone. `--repo` is how config-core is told where to
    // look; it does no discovery of its own.
    std::fs::write(home.join("config.toml"), "editor = \"vim\"\n").expect("write");
    std::fs::create_dir_all(repo.join(".agents")).expect("create .agents");
    std::fs::write(repo.join(".agents/config.toml"), &entry).expect("write");
    let text = combined(&run(&["--repo", &repo.display().to_string()]));
    assert!(
        text.contains(NEVER_INSTALLED_AGENT),
        "the repository layer's default-agents was not read: {text}"
    );
    std::fs::remove_file(repo.join(".agents/config.toml")).expect("remove");

    // The global `--config` layer, alone.
    let explicit = tmp.path().join("explicit.toml");
    std::fs::write(&explicit, &entry).expect("write");
    let text = combined(&run(&["--config", &explicit.display().to_string()]));
    assert!(
        text.contains(NEVER_INSTALLED_AGENT),
        "the --config layer's default-agents was not read: {text}"
    );
}

/// A caller writes `default-agents` into a configuration file, runs
/// `ah session new` with no `--agent`, and **that agent runs**.
///
/// The end of the deliverable's own sentence, through the production launch
/// path: the agent is a deterministic stand-in pinned through the production
/// `AH_CLAUDE_BINARY` seam, so there is no real LLM, no credentials and no
/// network, and the marker in the output is proof of *which* agent was started
/// rather than that a launch succeeded.
///
/// @tag ah-cli
/// @tag cli
/// @tag integration
#[test]
fn a_configured_default_agent_is_the_agent_session_new_runs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    init_repo(&repo);
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).expect("create AH_HOME");
    let fake = write_fake_claude(&tmp.path().join("bin"));

    // The flat shape `specs/TUI-PRD.md` §Configuration writes, with the
    // command-line spelling of `software` and no `model` — the minimum a caller
    // has to write, and the shape that used to void the whole file.
    std::fs::write(
        home.join("config.toml"),
        "[[default-agents]]\nsoftware = \"claude\"\n",
    )
    .expect("write user config");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
    cmd.args([
        "session",
        "new",
        "--non-interactive",
        "--no-viewer",
        "--no-monitoring",
        "--no-sandbox",
        "--working-copy",
        "in-place",
    ])
    .arg("--cwd")
    .arg(&repo)
    .arg("say something")
    .current_dir(&repo)
    .env("AH_HOME", &home)
    .env("AH_CLAUDE_BINARY", &fake)
    .env("IN_AGENT_SHELL", "test")
    // The stand-in needs no credential, but `ah`'s non-interactive Claude
    // preflight refuses a launch it cannot authenticate. Without this the
    // test passed only where the preflight found the developer's own login
    // (on macOS, Claude Code's `Claude Code-credentials` Keychain item) and
    // failed on a host whose login Keychain is locked or empty. A fixed,
    // invalid key makes the launch independent of whoever runs it.
    .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
    .env_remove("AH_RECORDINGS_DIR")
    .env_remove("AH_RECORD_OUT_FILE")
    .env_remove("AH_TASK_MANAGER_SOCKET");

    let output = run_with_timeout(cmd, Duration::from_secs(180));
    let text = combined(&output);
    assert!(
        text.contains(CLAUDE_MARKER),
        "the configured agent did not run; status={:?}\n{text}",
        output.status
    );
    // It must not have taken the `--agent` path or a hard-coded default: those
    // are the two ways this cell could pass without the configuration being read.
    assert!(
        !text.contains("nothing configures one") && !text.contains("none of them is installed"),
        "resolution refused rather than reading the configuration:\n{text}"
    );
}
