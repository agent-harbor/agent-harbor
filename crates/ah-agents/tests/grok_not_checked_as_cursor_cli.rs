// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A Grok launch is not asked whether it answers as Cursor CLI, even when its
//! program is the Grok package's `cursor-agent`
//! (`specs/3rd-Party-Agents/Cursor-CLI.md` § "Which program answers as
//! `cursor-agent`"). Kept apart from `cursor_program_identity.rs` because it
//! calls `AgentExecutor::check_program_identity`.
//!
//! Mocks, and why: the program is the `fake_agent_cli` fixture answering
//! with Grok's version line; Grok cannot be installed on CI. It appends each
//! invocation's arguments to a log. The adapter and the ACP spawn are real.

#![cfg(unix)]

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use ah_agents::AgentExecutor;
use ah_agents::agent_init::{AgentInitConfig, spawn_and_initialize};
use ah_agents::fake_agent_cli::{FakeAgentCli, FakeAppendLog, FakeLogValue};
use ah_agents::grok::GrokAgent;
use ah_domain_types::AcpLaunchCommand;
use tempfile::tempdir;

/// What the Grok package's `cursor-agent` answers to `--version`.
const GROK_ANSWER: &str = "grok 2.0.25 (d45bc0d81417, public 1.0.116) [unified]";

fn install_fake(dir: &Path, name: &str, answer: &str) -> PathBuf {
    ah_agents::fake_agent_cli::install(
        Path::new(env!("CARGO_BIN_EXE_fake_agent_cli")),
        dir,
        name,
        &FakeAgentCli {
            append_log: Some(FakeAppendLog::new(
                dir.join("invocations.log"),
                vec![("ARGS", FakeLogValue::Argv)],
            )),
            stdout: answer.to_string(),
            ..FakeAgentCli::default()
        },
    )
    .expect("install the fake program")
}

/// The logged invocations' arguments, one per invocation.
fn invocations(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("invocations.log"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.strip_prefix("ARGS: "))
        .map(str::to_string)
        .collect()
}

struct EnvVarGuard {
    key: &'static str,
    previous: Option<OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, value: impl AsRef<OsStr>) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }

    fn remove(key: &'static str) -> Self {
        let previous = std::env::var_os(key);
        std::env::remove_var(key);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

/// Grok is untouched: its executor checks nothing, so the Grok package's
/// `cursor-agent`, named as Grok's binary, is not even asked; and an ACP
/// command whose program is named `grok` is started without a probe.
///
/// @tag ah-agents
#[serial_test::serial(env)]
#[tokio::test]
async fn a_grok_launch_is_not_checked_as_cursor_cli() {
    let tmp = tempdir().expect("tempdir");
    let fake = install_fake(tmp.path(), "cursor-agent", GROK_ANSWER);
    let _binary = EnvVarGuard::set("AH_GROK_BINARY", &fake);
    let _xai = EnvVarGuard::remove("XAI_API_KEY");
    let _legacy_xai = EnvVarGuard::remove("GROK_CODE_XAI_API_KEY");
    let _cache = EnvVarGuard::set("AH_VERSION_PROBE_CACHE", "0");
    let grok = GrokAgent::new();
    grok.check_program_identity().await.expect("Grok's executor checks nothing");
    assert_eq!(
        invocations(tmp.path()),
        Vec::<String>::new(),
        "Grok's executor asked its program nothing"
    );

    let acp_dir = tmp.path().join("acp");
    std::fs::create_dir_all(&acp_dir).expect("acp dir");
    let grok_acp = install_fake(&acp_dir, "grok", GROK_ANSWER);
    let command = AcpLaunchCommand {
        binary: grok_acp,
        args: vec!["agent".to_string(), "stdio".to_string()],
    };
    // The fake speaks no ACP, so initialisation fails; what matters is that
    // the program was started, and not asked for its version first.
    let _ = spawn_and_initialize(&command, &AgentInitConfig::new()).await;
    let seen = invocations(&acp_dir);
    assert!(
        seen.first().is_some_and(|line| line.starts_with("agent stdio")),
        "an ACP command for Grok starts at once: {seen:?}"
    );
}
