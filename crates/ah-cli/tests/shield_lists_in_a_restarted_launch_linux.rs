// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A launch that runs itself again keeps the secret shield's lists: the values
//! to mask reach the capture proxy of the second run
//! (`specs/Self-Hosted-Fleet.md`, the shield's variables). One test per
//! restart: into a control group of its own (every sandboxed launch) and into
//! the view of its branch, there also with the lists a server handed over.
//!
//! Everything is real but two programs. `claude` is a shell script that answers
//! `--version`; no test needs the agent. The proxy (`AH_LLM_API_PROXY_BIN`) is a
//! shell script that copies the secrets file it is given: what is asserted is
//! what the launch hands to it, and the real proxy takes the file away. Its own
//! handling of the file is tested in `llm-api-proxy`'s
//! `shield_secrets_file_launch`.
//!
//! The first test needs a systemd user manager, the others unprivileged user
//! namespaces. Where one is missing the test fails: it does not pass over the
//! restart in silence.

#![cfg(target_os = "linux")]

use ah_proc_contain::launch_secrets::{self, LaunchSecrets};
use ah_process_output::ReliableOutput as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const VALUE: &str = "planted-value-7c41";
/// The secrets file that holds [`VALUE`] and nothing else.
const FILE: &str = r#"["planted-value-7c41"]"#;

/// One launch's directories, outside `/tmp`: a sandbox has a `/tmp` of its own.
struct Launch {
    _scratch: tempfile::TempDir,
    root: PathBuf,
}

impl Launch {
    fn new() -> Self {
        let scratch = tempfile::Builder::new()
            .prefix("ah-restart-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("scratch dir");
        let root = scratch.path().canonicalize().expect("canonical scratch dir");
        assert!(
            !root.starts_with("/tmp"),
            "a sandbox does not see what is below /tmp: {root:?}"
        );
        for dir in ["home", "ah-home", "tmp", "capture", "repo", "branch"] {
            std::fs::create_dir(root.join(dir)).expect("mkdir");
        }
        for repository in ["repo", "branch"] {
            let status = Command::new("git")
                .args(["init", "-q"])
                .current_dir(root.join(repository))
                .status()
                .expect("run git");
            assert!(status.success(), "git init");
        }
        ah_test_process_tree::write_executable(
            root.join("claude"),
            "#!/bin/sh\ncase \"$1\" in --version) echo '2.1.0 (Claude Code)' ;; esac\nexit 0\n",
        )
        .expect("write the stand-in agent");
        // It writes at the repository's path, which every run may write to and
        // which is the branch's in the view of a branch.
        ah_test_process_tree::write_executable(
            root.join("proxy"),
            format!(
                "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = --shield-secrets-file ]; then\n    \
                 cat \"$2\" > '{handed}' 2>&1\n  fi\n  shift\ndone\nexit 0\n",
                handed = root.join("repo/handed").display()
            ),
        )
        .expect("write the stand-in proxy");
        std::fs::write(root.join("shim.so"), b"").expect("write the shim's stand-in");
        Self {
            _scratch: scratch,
            root,
        }
    }

    /// `ah agent start` in the repository with the shield on, in an environment
    /// free of the test runner's own session.
    fn command(&self, sandbox: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        for (name, _) in std::env::vars_os() {
            let Some(name) = name.to_str() else { continue };
            if ["AH_", "_AH_", "ANTHROPIC_", "CLAUDE"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
                || name.to_ascii_lowercase().ends_with("_proxy")
                || ["LLM_API_PROXY", "IN_AGENT_SHELL", "TMUX"].contains(&name)
            {
                command.env_remove(name);
            }
        }
        let home = self.root.join("home");
        command
            .args(["agent", "start", "--agent", "claude", sandbox])
            .args(["--no-record", "--non-interactive"])
            .args(["--working-copy", "in-place", "--prompt", "Say hi."])
            .current_dir(self.root.join("repo"))
            .env("TMPDIR", self.root.join("tmp"))
            .env("HOME", &home)
            .env(ah_core::AH_TEST_HOME_ENV, &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("AH_HOME", self.root.join("ah-home"))
            .env("AH_LEAK_GC_ENABLED", "0")
            .env("AH_CLAUDE_BINARY", self.root.join("claude"))
            .env("ANTHROPIC_API_KEY", "sk-ant-test-not-a-key")
            .env("AH_REQUEST_CAPTURE", "1")
            .env(
                "AH_REQUEST_CAPTURE_ROUTES",
                "api.anthropic.com=http://127.0.0.1:9",
            )
            .env("AH_REQUEST_CAPTURE_ORIGINS", "127.0.0.1:443")
            .env("AH_REQUEST_CAPTURE_OUT_DIR", self.root.join("capture"))
            .env("AH_LLM_API_PROXY_BIN", self.root.join("proxy"))
            .env("AH_CMDTRACE_SHIM_PATH", self.root.join("shim.so"))
            .env("AH_SECRET_SHIELD_MODE", "on")
            .stdin(Stdio::null());
        command
    }

    /// [`Self::command`] of a process that a branch's variables reached outside
    /// the branch's view, which the launch therefore enters first. The branch's
    /// working copy is `branch`.
    fn command_of_a_branch(&self) -> Command {
        let mut command = self.command("--no-sandbox");
        command
            .env("AH_BRANCH_ID", "restarted-launch")
            .env("AH_BRANCH_PATH", self.root.join("repo"))
            .env("AH_BRANCH_EXEC_PATH", self.root.join("branch"));
        command
    }

    /// Run `command`; what the proxy was handed, as the host sees it in the
    /// working copy `seen_in`, and what the launch said.
    fn handed(&self, command: &mut Command, seen_in: &str) -> (String, String) {
        let output = command.reliable_output().expect("run ah agent start");
        let handed = std::fs::read_to_string(self.root.join(seen_in).join("handed"))
            .unwrap_or_else(|_| "no secrets file".to_string());
        let said = format!(
            "{}\n{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        (handed, said)
    }
}

/// A sandboxed launch runs itself again in a control group of its own; not
/// inside another sandbox, whose control group it may use where it is.
#[test]
fn the_lists_reach_the_proxy_through_the_restart_in_a_control_group() {
    assert_ne!(
        std::env::var("container").as_deref(),
        Ok("agent-harbor-sandbox"),
        "vacuity guard: no restart inside a sandbox"
    );
    let launch = Launch::new();
    let mut command = launch.command("--sandbox");
    command.env("AH_SHIELD_SECRET", VALUE);
    let (handed, said) = launch.handed(&mut command, "repo");
    assert_eq!(handed, FILE, "after the control group's restart: {said}");
}

/// A launch in a branch runs itself again in the view of the branch.
#[test]
fn the_lists_reach_the_proxy_through_the_restart_in_a_branch_view() {
    let launch = Launch::new();
    let mut command = launch.command_of_a_branch();
    command.env("AH_SHIELD_SECRET", VALUE);
    let (handed, said) = launch.handed(&mut command, "branch");
    assert_eq!(handed, FILE, "after the branch view's restart: {said}");
}

/// The same for a launch a server makes, whose lists were never in its
/// environment.
#[test]
fn a_servers_lists_reach_the_proxy_through_the_restart_in_a_branch_view() {
    let launch = Launch::new();
    let mut command = launch.command_of_a_branch();
    let values = LaunchSecrets {
        shield: vec![("AH_SHIELD_SECRET".to_string(), VALUE.to_string())],
        ..Default::default()
    };
    let read = launch_secrets::open_descriptor(&values).expect("open the descriptor");
    launch_secrets::attach_descriptor(&mut command, &read);
    let (handed, said) = launch.handed(&mut command, "branch");
    assert_eq!(handed, FILE, "the server's lists after the restart: {said}");
}
