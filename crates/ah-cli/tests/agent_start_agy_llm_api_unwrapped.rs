// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent start --agent agy --llm-api <backend> --no-monitoring` is refused
//! before `agy` starts (`specs/LLM-Request-Capture.md` LRC-REQ10): `agy` has no
//! setting of its own for an API server, so only the capture wrapper, which
//! `--no-monitoring` turns off, reaches the backend.
//!
//! The test runs the real `ah` binary with its own `HOME` and `AH_HOME`. The
//! agent is a stand-in shell script pinned through the production
//! `AH_ANTIGRAVITY_BINARY` seam, which writes a mark when it is started. That is
//! the one substitution, and it is justified: what is under test is whether
//! `ah` starts the agent at all, which the mark shows without an LLM, a real
//! login or network. An invented token file in the test's own home stands in
//! for a login wherever the launch looks for one.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use ah_process_output::ReliableOutput;

#[path = "common/own_home.rs"]
mod own_home;

/// Remove the ambient Agent Harbor, provider and agent configuration of the
/// test's own environment from `command`.
fn insulate(command: &mut Command) {
    const KEPT: &[&str] = &["AH_DEV_MODE", "AH_SANDBOX_TOOLS_DIR"];
    for (name, _) in std::env::vars_os() {
        let Some(name) = name.to_str() else {
            continue;
        };
        let ambient = ["AH_", "_AH_", "ANTHROPIC_", "GEMINI_", "AGY_", "XDG_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
            || name.to_ascii_lowercase().ends_with("_proxy")
            || name == "LLM_API_PROXY"
            || name == "IN_AGENT_SHELL";
        if ambient && !KEPT.contains(&name) {
            command.env_remove(name);
        }
    }
}

const BACKEND: &str = "http://127.0.0.1:9/v1";

struct Fixture {
    _root: tempfile::TempDir,
    base: PathBuf,
    home: PathBuf,
    repo: PathBuf,
    agent: PathBuf,
    mark: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("temp root");
        let base = root.path().canonicalize().expect("resolved temp root");
        let home = base.join("home");
        let repo = base.join("repo");
        for dir in [&home, &repo, &base.join("ah-home")] {
            std::fs::create_dir_all(dir).expect("fixture folder");
        }
        // An invented agy login in the test's own home.
        let data_root = home.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&data_root).expect("agy's data root");
        std::fs::write(
            data_root.join("antigravity-oauth-token"),
            r#"{"auth_method":"consumer","token":{"access_token":"a","refresh_token":"r"}}"#,
        )
        .expect("the invented agy login");
        let status = Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .stdin(Stdio::null())
            .status()
            .expect("run git init");
        assert!(status.success(), "git init failed: {status}");
        let mark = base.join("agy-started");
        let agent = base.join("agy");
        ah_test_process_tree::write_executable(
            &agent,
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"--version\" ]; then echo 'agy 1.5.5 (stand-in)'; exit 0; fi\n\
                 echo started > '{}'\n\
                 exit 0\n",
                mark.display()
            ),
        )
        .expect("write the stand-in agy");
        Self {
            _root: root,
            base,
            home,
            repo,
            agent,
            mark,
        }
    }

    /// `ah agent start --agent agy --no-monitoring`, headless, unsandboxed and
    /// unrecorded, with `extra` launch arguments.
    fn launch(&self, extra: &[&str]) -> Output {
        let _ = std::fs::remove_file(&self.mark);
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        insulate(&mut command);
        own_home::use_home(&mut command, &self.home);
        command
            .args(["agent", "start", "--agent", "agy", "--no-monitoring"])
            .args(extra)
            .args([
                "--no-record",
                "--non-interactive",
                "--no-sandbox",
                "--working-copy",
                "in-place",
                "--fs-snapshots",
                "disable",
                "--prompt",
                "say hi",
                "--cwd",
            ])
            .arg(&self.repo)
            .current_dir(&self.repo)
            .stdin(Stdio::null())
            .env("AH_HOME", self.base.join("ah-home"))
            .env("AH_CACHE_HOME", self.base.join("ah-home/cache"))
            .env("AH_DAEMON_DB_PATH", self.base.join("ah-home/daemon.db"))
            // A host may have a managed configuration; this launch has none.
            .env(
                "AH_MANAGED_CONFIG",
                self.base.join("no-managed-config.toml"),
            )
            .env("AH_TEST_HARNESS", "1")
            .env("AH_ANTIGRAVITY_BINARY", &self.agent)
            .env("AH_LOG_LEVEL", "error");
        command.reliable_output().expect("run ah")
    }
}

fn text(output: &Output) -> String {
    format!(
        "status: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn started(mark: &Path) -> bool {
    mark.exists()
}

#[test]
fn an_agy_backend_launch_without_monitoring_is_refused_before_agy_starts() {
    let fixture = Fixture::new();

    // Control: without `--llm-api` the same launch starts agy.
    let plain = fixture.launch(&[]);
    assert!(
        started(&fixture.mark),
        "vacuity: the stand-in agy never started without --llm-api:\n{}",
        text(&plain)
    );

    let refused = fixture.launch(&["--llm-api", BACKEND]);
    let output = text(&refused);
    assert!(
        !started(&fixture.mark),
        "an agy backend launch without monitoring must not start agy:\n{output}"
    );
    assert!(
        !refused.status.success(),
        "the refused launch fails:\n{output}"
    );
    assert!(
        output.contains("refusing to launch") && output.contains(BACKEND),
        "the refusal names the backend:\n{output}"
    );
    assert!(
        output.contains("`--no-monitoring`"),
        "the refusal names the flag:\n{output}"
    );
}
