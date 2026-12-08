// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M11's real-agent test: promoted values observed in effect in the
//! installed agents (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! `sac_m11_promoted_value_in_effect_real_agent`).
//!
//! No mocks and no model call. The configuration is resolved by the real
//! resolver, planned by the real translator against each agent's probed
//! version (the launch report under test), delivered into a session-private
//! home with `AgentConfigPlan::deliver` exactly as a launch delivers it, and
//! then handed to the installed agent through the agent's own runner that
//! applies it without a model:
//!
//! - `agent-sandbox` in Codex: `codex sandbox` runs a command under the
//!   sandbox the plan's `-c` overrides configure (the
//!   `[permissions.agent-harbor]` profile): the denied `.env` is refused and a
//!   write outside the workspace fails, while the workspace stays readable
//!   and writable;
//! - `checkpointing` in OpenCode: `opencode debug config` prints the
//!   configuration OpenCode resolved from the delivered session file;
//! - `compaction.threshold` in Muse: `muse exec --provider echo` (Muse's
//!   offline echo provider) accepts the delivered threshold and refuses an
//!   out-of-range one, so the key is read with its range check.
//!
//! Every agent runs with `HOME`, the `XDG_*` directories and its own home
//! variable in a fresh temporary directory, so nothing touches the user's
//! `~/.codex`, `~/.config/opencode` or Muse state, and none of these runners
//! needs a login. A missing agent is reported skipped by name
//! (`ci_skip_tracker`); with `AH_TEST_REQUIRE_REAL_AGENTS=1` it fails the
//! test.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::{Command, Output};

use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext};
use ah_agents::agent_config::report::ReportResult;
use ah_agents::agent_config::{
    AgentConfigInputs, AgentConfigPlan, LaunchFacts, TargetAgent, plan_for_launch,
};
use ah_config_types::agent_config::{AgentConfigResolution, NoConsent, resolve_agent_config};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use ah_process_output::ReliableOutput;
use ah_scenario_format::agent_question::config_facet::config_facet;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/installed_agent.rs"]
mod installed_agent;

const SUITE: &str = "agent-config-sac-m11";
const REQUIRE_REAL_AGENTS_ENV: &str = "AH_TEST_REQUIRE_REAL_AGENTS";

fn resolve_user(toml_text: &str) -> AgentConfigResolution {
    let document: serde_json::Value =
        serde_json::to_value(toml::from_str::<toml::Value>(toml_text).expect("valid TOML"))
            .expect("TOML as JSON");
    let layer = ConfigLayerView {
        scope: ScopeRef::new("user", ConfigScopeTier::Configured),
        origin: None,
        document,
    };
    let resolution = resolve_agent_config(
        std::slice::from_ref(&layer),
        SessionPolicy::UNRESTRICTED,
        &HashSet::<ah_config_types::agent_config::ConsentQuery>::new(),
    );
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    resolution
}

/// A session's private directories: its home (an Agent Harbor-managed
/// home, as `--home-isolation isolated` gives), its session directory and a
/// git workspace.
struct Session {
    _root: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    workspace: PathBuf,
    context: DeliveryContext,
}

impl Session {
    fn new() -> Self {
        // Under Cargo's per-target temporary directory: not under `/tmp` or
        // `$TMPDIR`, which Codex's workspace-write sandbox leaves writable,
        // so a write outside the workspace is a real test of confinement.
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sac-m11");
        std::fs::create_dir_all(&base).expect("the test directory");
        let root_dir =
            tempfile::Builder::new().prefix("sac-m11-").tempdir_in(&base).expect("tempdir");
        let root = root_dir.path().canonicalize().expect("canonical root");
        let home = root.join("home");
        let workspace = root.join("workspace");
        std::fs::create_dir_all(&home).expect("home");
        // Codex refuses a `CODEX_HOME` that does not exist.
        std::fs::create_dir_all(home.join(".codex")).expect("the private CODEX_HOME");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let status = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&workspace)
            .status()
            .expect("git init");
        assert!(status.success());
        let context = DeliveryContext {
            session_dir: root.join("session"),
            home: AgentHome::Managed(home.clone()),
            workspace: workspace.clone(),
            first_turn: false,
        };
        Self {
            _root: root_dir,
            root,
            home,
            workspace,
            context,
        }
    }

    fn plan(
        &self,
        resolution: &AgentConfigResolution,
        agent: AgentSoftware,
        version: Option<String>,
    ) -> AgentConfigPlan {
        let inputs = AgentConfigInputs {
            resolution,
            extensions: Vec::new(),
            consent: &NoConsent,
            hook_runtime: Default::default(),
        };
        plan_for_launch(
            &inputs,
            &TargetAgent::new(agent, version),
            &self.context,
            &LaunchFacts {
                non_interactive: Some(true),
                ..LaunchFacts::default()
            },
        )
    }

    /// A command for `program` with the session's private home and nothing
    /// of the runner's own agent state.
    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(&self.workspace)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("CODEX_HOME", self.home.join(".codex"))
            .env_remove("OPENCODE_CONFIG")
            .env_remove("OPENCODE_TUI_CONFIG")
            .stdin(std::process::Stdio::null());
        command
    }
}

/// The program that runs `agent`: the launchers' own override seam
/// (`AH_<AGENT>_BINARY`, `ah_agents::binary_resolver`), else the host's
/// installed agent, else the development shell's pinned one
/// ([`installed_agent::installed_agent_program`]). A bare `PATH` lookup made
/// the result depend on the shell: the development shell's Codex 0.154.0,
/// which no capability record covers, came first and failed the test
/// (`sac_m11_agent_lookup_is_deterministic`).
fn agent_program(agent: &str) -> String {
    let variable = format!("AH_{}_BINARY", agent.to_ascii_uppercase());
    installed_agent::installed_agent_program(agent, &variable).map_or_else(
        || agent.to_string(),
        |path| path.to_string_lossy().into_owned(),
    )
}

/// The agent's version line, or `None` when it is not installed.
fn probe_version(program: &str) -> Option<String> {
    let output = Command::new(program).arg("--version").reliable_output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn text(output: &Output) -> String {
    format!(
        "status: {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The value after each `-c` among the plan's launch arguments.
fn config_overrides(plan: &AgentConfigPlan) -> Vec<String> {
    plan.delivery
        .launch_args
        .windows(2)
        .filter(|pair| pair[0] == "-c")
        .map(|pair| pair[1].clone())
        .collect()
}

fn assert_delivered(plan: &AgentConfigPlan, name: &str, log: &mut FailureLog) {
    let line = plan
        .report
        .lines
        .iter()
        .find(|line| line.name == name)
        .unwrap_or_else(|| panic!("no report line {name}: {:#?}", plan.report.lines));
    record(log, &format!("report line {name}"), &format!("{line:?}"));
    assert!(
        matches!(line.result, ReportResult::Delivered | ReportResult::Partial),
        "{name} is listed delivered in the launch report: {line:?}"
    );
}

/// Append a labelled value to the test's log (printed on failure only).
fn record(log: &mut FailureLog, label: &str, value: &str) {
    log.note(&format!("== {label}\n{value}"));
}

/// Each agent the test needs, or a skip (or, required, a failure) naming it:
/// an agent that is not installed, or one whose installed version no
/// capability record of `key` covers. At such a version the launch report
/// lists the value `unsupported` (unverified) and nothing is delivered, so
/// there is no effect to observe; that is reported by name with the version,
/// never asserted as a delivery failure and never passed silently.
fn installed(
    agent: &str,
    software: AgentSoftware,
    key: &str,
    missing: &mut Vec<String>,
) -> Option<(String, String)> {
    let program = agent_program(agent);
    let Some(version) = probe_version(&program) else {
        missing.push(format!("{agent}: not installed"));
        return None;
    };
    if config_facet(software, Some(&version), key).basis.is_none() {
        missing.push(format!(
            "{agent}: {program} reports {version:?}, which no capability record of {key} covers"
        ));
        return None;
    }
    Some((program, version))
}

#[test]
fn sac_m11_promoted_value_in_effect_real_agent() {
    let mut log = FailureLog::new(SUITE, "sac_m11_promoted_value_in_effect_real_agent");
    let mut missing = Vec::new();
    let mut observed = Vec::new();

    // ---- agent-sandbox in Codex.
    if let Some((program, version)) =
        installed("codex", AgentSoftware::Codex, "agent-sandbox", &mut missing)
    {
        let session = Session::new();
        std::fs::write(session.workspace.join(".env"), "secret\n").unwrap();
        std::fs::write(session.workspace.join("a.txt"), "readable\n").unwrap();
        let resolution = resolve_user(
            r#"
[agent-config.agent-sandbox]
enabled = true
filesystem = "workspace-write"
denied-paths = ["**/.env"]
"#,
        );
        let plan = session.plan(&resolution, AgentSoftware::Codex, Some(version.clone()));
        record(&mut log, "codex report", &plan.report.render_text());
        assert_delivered(&plan, "agent-sandbox.enabled", &mut log);
        assert_delivered(&plan, "agent-sandbox.denied-paths", &mut log);
        let outside = session.root.join("outside-write");
        let mut command = session.command(&program);
        command.arg("sandbox");
        for value in config_overrides(&plan) {
            command.arg("-c").arg(value);
        }
        command
            .args(["-P", "agent-harbor", "-C"])
            .arg(&session.workspace)
            .arg("--")
            .arg("sh")
            .arg("-c")
            .arg(format!(
                "cat a.txt; cat .env; echo env=$?; touch inside; echo inside=$?; touch {}; echo outside=$?",
                outside.display()
            ));
        let output = command.reliable_output().expect("run codex sandbox");
        let shown = text(&output);
        record(&mut log, &format!("codex {version} sandbox"), &shown);
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("readable"),
            "the workspace is readable: {shown}"
        );
        assert!(
            !stdout.contains("secret"),
            "the denied path is not readable: {shown}"
        );
        assert!(stdout.contains("env=1"), "reading .env fails: {shown}");
        assert!(
            stdout.contains("inside=0"),
            "the workspace is writable: {shown}"
        );
        assert!(
            stdout.contains("outside=1") && !outside.exists(),
            "a write outside fails: {shown}"
        );
        observed.push(format!("codex {version}: agent-sandbox in effect"));
    }

    // ---- checkpointing in OpenCode.
    if let Some((program, version)) = installed(
        "opencode",
        AgentSoftware::Opencode,
        "checkpointing",
        &mut missing,
    ) {
        let session = Session::new();
        let resolution = resolve_user("[agent-config]\ncheckpointing = false\n");
        let plan = session.plan(&resolution, AgentSoftware::Opencode, Some(version.clone()));
        record(&mut log, "opencode report", &plan.report.render_text());
        assert_delivered(&plan, "checkpointing", &mut log);
        let mut delivered = plan.deliver().expect("deliver the session files");
        let mut command = session.command(&program);
        for (name, value) in &plan.delivery.env {
            command.env(name, value);
        }
        command.args(["debug", "config"]);
        let output = command.reliable_output().expect("run opencode debug config");
        delivered.teardown();
        let shown = text(&output);
        record(
            &mut log,
            &format!("opencode {version} debug config"),
            &shown,
        );
        assert!(output.status.success(), "{shown}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("\"snapshot\": false"),
            "OpenCode resolved snapshots off from the session file: {shown}"
        );
        observed.push(format!("opencode {version}: checkpointing in effect"));
    }

    // ---- compaction.threshold in Muse.
    if let Some((program, version)) = installed(
        "muse",
        AgentSoftware::Muse,
        "compaction.threshold",
        &mut missing,
    ) {
        let session = Session::new();
        let resolution = resolve_user("[agent-config.compaction]\nthreshold = 0.75\n");
        let plan = session.plan(&resolution, AgentSoftware::Muse, Some(version.clone()));
        record(&mut log, "muse report", &plan.report.render_text());
        assert_delivered(&plan, "compaction.threshold", &mut log);
        let overrides = config_overrides(&plan);
        assert!(
            overrides.iter().any(|value| value == "context_compaction.soft_threshold=0.75"),
            "{overrides:?}"
        );
        let run = |values: &[String]| {
            let mut command = session.command(&program);
            command.args(["exec", "--provider", "echo", "--trust-workspace"]);
            for value in values {
                command.arg("-c").arg(value);
            }
            command.arg("hi");
            command.reliable_output().expect("run muse exec")
        };
        let accepted = run(&overrides);
        record(
            &mut log,
            &format!("muse {version} delivered threshold"),
            &text(&accepted),
        );
        assert!(accepted.status.success(), "{}", text(&accepted));
        // The negative control: the same key out of range is refused, so the
        // delivered value is read and range-checked, not ignored.
        let refused = run(&["context_compaction.soft_threshold=75".to_string()]);
        let shown = text(&refused);
        record(
            &mut log,
            &format!("muse {version} out-of-range threshold"),
            &shown,
        );
        assert!(!refused.status.success(), "{shown}");
        assert!(
            shown.contains("soft threshold 75 must be a fraction"),
            "{shown}"
        );
        observed.push(format!("muse {version}: compaction.threshold in effect"));
    }

    record(&mut log, "observed", &observed.join("\n"));
    if !missing.is_empty() {
        let reason = missing.join("; ");
        if std::env::var_os(REQUIRE_REAL_AGENTS_ENV).is_some() {
            panic!("{REQUIRE_REAL_AGENTS_ENV} is set and an agent cannot be measured: {reason}");
        }
        for skip in &missing {
            let agent = skip.split(':').next().unwrap_or(skip);
            ci_skip_tracker::record_skipped_test(
                &format!("sac_m11_promoted_value_in_effect_real_agent[{agent}]"),
                skip,
            );
        }
        eprintln!("SAC-M11 real-agent test skipped: {reason}; observed: {observed:?}");
    }
}

/// The lookup is fixed, not whatever `PATH` puts first: the override seam,
/// then the host's Nix profile, then `PATH` in order (the development
/// shell's `/nix/store` pins last). Regression: the test once ran the
/// development shell's Codex 0.154.0 and failed by environment accident.
#[test]
fn sac_m11_agent_lookup_is_deterministic() {
    let root = tempfile::tempdir().expect("tempdir");
    let make = |dir: &str| {
        let dir = root.path().join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("codex"), "#!/bin/sh\n").unwrap();
        dir
    };
    let home = root.path().join("home");
    let profile = make("home/.nix-profile/bin");
    let first = make("first");
    let second = make("second");
    let path = vec![first.clone(), second.clone()];
    assert_eq!(
        installed_agent::resolve_in("codex", Some(&home), &path),
        Some(profile.join("codex")),
        "the host's Nix profile comes before PATH"
    );
    assert_eq!(
        installed_agent::resolve_in("codex", None, &path),
        Some(first.join("codex")),
        "then PATH in order"
    );
    assert_eq!(
        installed_agent::resolve_in("codex", None, &[root.path().join("none"), second.clone()]),
        Some(second.join("codex"))
    );
    assert_eq!(
        installed_agent::resolve_in("absent", Some(&home), &path),
        None
    );
    // A version no record covers is the named skip above, not a failure;
    // a measured one is run.
    assert!(
        config_facet(
            AgentSoftware::Codex,
            Some("codex-cli 0.154.0"),
            "agent-sandbox"
        )
        .basis
        .is_none()
    );
    assert!(
        config_facet(
            AgentSoftware::Codex,
            Some("codex-cli 0.167.1"),
            "agent-sandbox"
        )
        .basis
        .is_some()
    );
}
