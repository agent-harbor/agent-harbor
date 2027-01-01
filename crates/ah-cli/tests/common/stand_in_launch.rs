// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A private machine for tests that ask whether the real `ah` starts an agent:
//! a home, a repository and stand-in agents that record that they were started.
//! Used through `#[path]`, beside `common/user_profile.rs`.
#![allow(dead_code)]

use crate::user_profile;
use ah_test_process_tree::ProcessTree;
use std::io::{Read as _, Seek as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Every launch path that starts an agent, and whether it takes the flag.
pub const PATHS: &[(&str, bool, &[&str])] = &[
    (
        "unmonitored",
        true,
        &["claude", "--no-record", "--no-monitoring", "say-hello"],
    ),
    (
        "recorded",
        true,
        &["claude", "--non-interactive", "say-hello"],
    ),
    ("unrecorded", true, &["claude", "--no-record", "say-hello"]),
    (
        "unsandboxed",
        true,
        &["claude", "--no-record", "--no-sandbox", "say-hello"],
    ),
    (
        "detached",
        true,
        &["claude", "--detach", "--non-interactive", "say-hello"],
    ),
    ("supervised", true, &["claude", "--supervised", "say-hello"]),
    (
        "ACP mode",
        true,
        &["claude", "--acp", "--non-interactive", "say-hello"],
    ),
    (
        "session new",
        true,
        &[
            "session",
            "new",
            "--agent",
            "claude",
            "--no-record",
            "say-hello",
        ],
    ),
    (
        "ah code",
        true,
        &["code", "--agent", "claude", "--no-record", "say-hello"],
    ),
    (
        "ACP client",
        true,
        &[
            "acp",
            "client",
            "--acp-agent-cmd",
            "claude",
            "--no-record",
            "--prompt",
            "say-hello",
        ],
    ),
    (
        "agent start",
        false,
        &[
            "agent",
            "start",
            "--agent",
            "claude",
            "--prompt",
            "say-hello",
        ],
    ),
    (
        "agent start, unmonitored",
        false,
        &[
            "agent",
            "start",
            "--agent",
            "claude",
            "--no-monitoring",
            "--prompt",
            "say-hello",
        ],
    ),
    (
        "VM",
        false,
        &[
            "agent",
            "start",
            "--agent",
            "claude",
            "--sandbox-profile",
            "vm",
            "--prompt",
            "say-hello",
        ],
    ),
    (
        "devcontainer",
        false,
        &[
            "agent",
            "start",
            "--agent",
            "claude",
            "--sandbox-profile",
            "devcontainer",
            "--prompt",
            "say-hello",
        ],
    ),
];

/// The machine; everything of it is below `root`.
pub struct Machine {
    pub root: tempfile::TempDir,
}

impl Machine {
    pub fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        for dir in ["repo/.git", "home", "ah-home", "bin", "runtime"] {
            std::fs::create_dir_all(root.path().join(dir)).expect("mkdir");
        }
        for name in ["claude", "codex", "opencode"] {
            ah_test_process_tree::write_executable(
                root.path().join("bin").join(name),
                format!(
                    "#!/bin/sh\necho \"$0 $*\" >> '{started}'\n\
                     case \"$1\" in --version) echo '1.2.3 (Claude Code)'; exit 0 ;; esac\n\
                     # A prompt in print mode comes on standard input.\n\
                     case \" $* \" in *' --print '*) cat >> '{started}' ;; esac\nexit 0\n",
                    started = root.path().join("started").display()
                ),
            )
            .expect("write the stand-in agent");
        }
        let machine = Self { root };
        // Whatever any command writes the first time it runs is there before
        // the first count.
        machine.configure("");
        machine.ah(&["config", "get", "secret-shielding.mode"]);
        machine
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// The user's configuration file.
    pub fn configure(&self, text: &str) {
        std::fs::write(self.path("ah-home/config.toml"), text).expect("write");
    }

    /// Run `ah` with `args` as this machine's user.
    pub fn ah(&self, args: &[&str]) -> Output {
        self.ah_with(args, &[])
    }

    /// [`Self::ah`] with variables of its own. What it leaves running ends here.
    pub fn ah_with(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut tree = ProcessTree::new("stand_in_launch");
        tree.output(&mut self.command(args, env)).expect("run ah")
    }

    /// What `ah` says on its standard error until it ends, or for `limit` when it
    /// goes on: a launch that is not refused may wait for its agent. Everything it
    /// started ends here.
    pub fn said_within(&self, args: &[&str], env: &[(&str, &str)], limit: Duration) -> String {
        let mut said = tempfile::tempfile().expect("a file for standard error");
        let mut command = self.command(args, env);
        command.stdout(Stdio::null()).stderr(said.try_clone().expect("the same file"));
        let mut tree = ProcessTree::new("stand_in_launch");
        let child = tree.spawn(&mut command).expect("run ah");
        let end = Instant::now() + limit;
        while child.try_wait().expect("wait for ah").is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        tree.teardown();
        let mut bytes = Vec::new();
        said.rewind().expect("rewind");
        said.read_to_end(&mut bytes).expect("read standard error");
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
        let home = self.path("home");
        let claude = self.path("bin/claude");
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .args(args)
            .current_dir(self.path("repo"))
            .envs(user_profile::user_profile_env(&self.path("profile")))
            .env("HOME", &home)
            .env(ah_core::AH_TEST_HOME_ENV, &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_RUNTIME_DIR", self.path("runtime"))
            .env("AH_HOME", self.path("ah-home"))
            .env("AH_DAEMON_DB_PATH", self.path("ah-home/daemon.sqlite"))
            .env("AH_CLAUDE_BINARY", claude)
            .env("AH_FS_SNAPSHOTS", "disable")
            .env("ANTHROPIC_API_KEY", "sk-ant-test-not-a-key")
            .stdin(Stdio::null());
        for name in [
            "AH_SECRET_SHIELD_MODE",
            "AH_SHIELD_SECRET",
            "AH_SHIELD_FROM",
            "AH_SHIELD_ENV",
            "AH_SHIELD_PATTERNS",
            "AH_SHIELD_DEPARTMENT_PATTERNS",
            "AH_THIRD_PARTY_GRANT",
            "AH_API_BASE_URL",
            "AH_REMOTE_SERVER",
            "AH_TASK_CONFIG",
            "AH_SESSION_ID",
            "AH_DETACHED_CHILD",
            "AH_DETACH_AGENTS",
            "AH_MANAGED_CONFIG",
            "AH_LLM_API_PROXY_BIN",
            "LLM_API_PROXY",
            "AH_REQUEST_CAPTURE",
            "AH_REQUEST_CAPTURE_ACTIVE",
            "IN_AGENT_SHELL",
        ] {
            command.env_remove(name);
        }
        command.envs(env.iter().copied());
        command
    }

    /// The files a launch could leave: everything below the test's directory
    /// except `ah`'s own log and the marks it keeps to show a notice once.
    pub fn files(&self) -> Vec<PathBuf> {
        fn walk(dir: &Path, found: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).expect("read a directory").flatten() {
                let path = entry.path();
                if entry.file_type().expect("file type").is_dir() {
                    walk(&path, found);
                } else {
                    found.push(path);
                }
            }
        }
        let mut found = Vec::new();
        walk(self.root.path(), &mut found);
        found.retain(|path| !path.starts_with(self.path("profile/logs")));
        found.sort();
        found
    }
}

pub fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}
