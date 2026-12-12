// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A ZCode launch does not hand the operator's environment to ZCode.
//!
//! fleet-review-1, finding 3: off the Linux sandbox (whose private mounts
//! and namespaces do not clear the environment either), a ZCode launch
//! started ZCode with the operator's whole environment: other agents' API
//! keys, `GH_TOKEN`, `AWS_*`, `SSH_AUTH_SOCK` and preloads, which ZCode then
//! passes on to every Bash, MCP and WebFetch child. A launch now starts ZCode
//! from a cleared environment plus the shared base allowlist
//! (`ah_agents::launch_env`, `INHERITED_ENV_ALLOWLIST` and
//! `LAUNCH_ENV_ALLOWLIST`) and what the launch sets itself.
//!
//! The test sets canary variables in its own process, plans a headless and
//! a TUI launch whose binary is a stand-in script that writes the
//! environment it was started with into a file, runs it, and reads that
//! file. It is its own test binary because it changes this process's
//! environment. Hermetic: no `zcode` binary runs and no real credential is
//! involved; the full output goes to a log file named on failure.
#![cfg(all(unix, feature = "zcode"))]

use ah_agents::AgentLaunchConfig;
use ah_agents::zcode::{ZcodeAgent, ZcodeLaunchMode};
use ah_domain_types::{AgentOutputConfig, AgentUiStyle, OutputFormat};
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// Variables of the operator's environment a ZCode launch must not pass on,
/// with the canary value this test gives them: credentials of other tools,
/// the SSH agent, and code-loading variables.
const CANARIES: &[(&str, &str)] = &[
    ("GH_TOKEN", "canary-gh-token"),
    ("GITHUB_TOKEN", "canary-github-token"),
    ("OPENAI_API_KEY", "canary-openai-key"),
    ("ANTHROPIC_API_KEY", "canary-anthropic-key"),
    ("AWS_ACCESS_KEY_ID", "canary-aws-key-id"),
    ("AWS_SECRET_ACCESS_KEY", "canary-aws-secret"),
    ("SSH_AUTH_SOCK", "/nonexistent/canary-ssh-agent.sock"),
    ("NODE_OPTIONS", "--require=/nonexistent/canary.js"),
    ("BASH_ENV", "/nonexistent/canary.sh"),
    ("GIT_CONFIG_GLOBAL", "/nonexistent/canary.gitconfig"),
];

/// A per-test log holding the full output; failures are collected and the
/// test fails at the end naming the first one and the log (with its size).
struct TestLog {
    path: PathBuf,
    failures: Vec<String>,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-agents-zcode-test-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        std::fs::write(&path, "").expect("create the test log");
        Self {
            path,
            failures: Vec::new(),
        }
    }

    fn record(&self, section: &str, text: &str) {
        let mut file =
            std::fs::OpenOptions::new().append(true).open(&self.path).expect("open the log");
        let _ = writeln!(file, "── {section} ──\n{text}");
    }

    fn check(&mut self, condition: bool, message: &str) {
        if !condition {
            self.record("FAILURE", message);
            self.failures.push(message.to_owned());
        }
    }

    fn finish(self) {
        if self.failures.is_empty() {
            return;
        }
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{} check(s) failed, the first: {} (all of them in the full log: {}, {size} bytes)",
            self.failures.len(),
            self.failures[0],
            self.path.display()
        );
    }
}

/// Write an executable stand-in for `zcode` at `dir/zcode` that writes the
/// environment it starts with into `out` and exits.
fn stand_in(dir: &Path, out: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let script = dir.join("zcode");
    std::fs::write(&script, format!("#!/bin/sh\nenv > '{}'\n", out.display()))
        .expect("write the stand-in");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("make the stand-in executable");
    script
}

/// The `NAME=value` lines of an `env` listing (a value spanning lines keeps
/// only its first; the canaries are single-line).
fn parse_env(listing: &str) -> HashMap<String, String> {
    listing
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

fn config(home: &Path, work: &Path, tui: bool) -> AgentLaunchConfig {
    let config = AgentLaunchConfig::new(home)
        .working_dir(work)
        .copy_credentials(false)
        .unrestricted(true)
        .interactive(tui);
    if tui {
        config.output_config(AgentOutputConfig {
            output_format: OutputFormat::Text,
            agent_ui_style: AgentUiStyle::Native,
            non_interactive: false,
        })
    } else {
        config.prompt("fix the test").output_config(AgentOutputConfig {
            output_format: OutputFormat::StreamJson,
            agent_ui_style: AgentUiStyle::Native,
            non_interactive: true,
        })
    }
}

/// The defect: each canary of the operator's environment reached ZCode at
/// the base. After the fix none does, in either mode, while `PATH` (which
/// ZCode needs to find its tools), an allowlisted formatting variable and
/// the launch's own variables still do.
#[tokio::test]
async fn zcode_launch_inherits_only_the_allowlisted_environment() {
    let mut log = TestLog::new("zcode_launch_inherits_only_the_allowlisted_environment");
    for (name, value) in CANARIES {
        // Edition 2021: `set_var` is safe. This binary holds only this test,
        // and nothing reads the environment while it is set.
        std::env::set_var(name, value);
    }
    std::env::set_var("NO_COLOR", "1");
    // Not under the shared `/tmp`: a TUI launch refuses a `.env` search path
    // another user can write.
    let root = tempfile::TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("temporary root");
    let home = root.path().join("home");
    let work = root.path().join("repo");
    std::fs::create_dir_all(&home).expect("create the home");
    std::fs::create_dir_all(&work).expect("create the repository");
    for (mode, tui) in [("headless", false), ("tui", true)] {
        let out = root.path().join(format!("{mode}.env"));
        let binary = stand_in(root.path(), &out);
        let launch_mode = if tui {
            ZcodeLaunchMode::Tui { resume: None }
        } else {
            ZcodeLaunchMode::Prompt { resume: None }
        };
        let mut cmd = match ZcodeAgent::with_binary(binary.to_string_lossy().into_owned())
            .prepare_launch_mode(config(&home, &work, tui), launch_mode)
            .await
        {
            Ok(cmd) => cmd,
            Err(error) => {
                log.check(
                    false,
                    &format!("{mode}: the launch must be planned: {error}"),
                );
                continue;
            }
        };
        let status = cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .expect("run the stand-in");
        log.check(
            status.success(),
            &format!("{mode}: the stand-in exits 0 ({status})"),
        );
        let listing = std::fs::read_to_string(&out).unwrap_or_default();
        log.record(&format!("{mode}: environment"), &listing);
        let env = parse_env(&listing);
        for (name, _) in CANARIES {
            log.check(
                !env.contains_key(*name),
                &format!("{mode}: ZCode inherits the operator's {name}"),
            );
        }
        log.check(
            env.contains_key("PATH"),
            &format!("{mode}: ZCode keeps PATH"),
        );
        log.check(
            env.get("NO_COLOR").map(String::as_str) == Some("1"),
            &format!("{mode}: ZCode keeps the allowlisted NO_COLOR"),
        );
        log.check(
            env.get("HOME").map(PathBuf::from) == Some(home.clone()),
            &format!("{mode}: HOME is the launch home"),
        );
    }
    log.finish();
}
