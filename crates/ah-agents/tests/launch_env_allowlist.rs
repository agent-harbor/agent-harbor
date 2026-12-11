// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The launch-environment allowlist (fleet-review-1;
//! `specs/Shared-Agent-Configuration/Session-Settings.md` § Launch-environment
//! allowlist), planned end to end: configuration is resolved by the real
//! resolver from real layer documents, and the translator plans real launch
//! arguments, variables and session files against real temporary directories.
//!
//! - Item 1: a variable outside the allowlist, set through `agent-config.env`
//!   or through the native pass-through's `env`, never reaches the launched
//!   agent's environment, for every agent; an allowlisted one does.
//! - Item 3: the same through Codex's `shell_environment_policy.set` and an
//!   MCP server's `env` (the native pass-through of Codex and Gemini CLI, and
//!   an `--mcp-config` file).
//!
//! The repository `.claude/settings.json` (item 2), the Codex launcher's own
//! `-c` overrides and an Extension's MCP server are tested beside the code
//! that reads them (`claude.rs`, `codex.rs`, `extensions_translate.rs`).

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext};
use ah_agents::agent_config::report::{ReportLine, ReportResult};
use ah_agents::agent_config::{
    AgentConfigInputs, AgentConfigPlan, LaunchFacts, TargetAgent, plan_for_launch,
};
use ah_config_types::agent_config::{
    AgentConfigResolution, ConsentQuery, NoConsent, resolve_agent_config,
};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use serde_json::Value;

/// The variables fleet-review-1 found the old denylist let through, each with
/// a value of the kind an attacker would set: a library or script to load, a
/// command git would run, a CA bundle, a provider switch and its endpoint.
const LISTED: &[(&str, &str)] = &[
    ("LD_PRELOAD", "/tmp/ah-launch-env-probe.so"),
    ("DYLD_INSERT_LIBRARIES", "/tmp/ah-launch-env-probe.dylib"),
    ("DYLD_LIBRARY_PATH", "/tmp/ah-launch-env-probe"),
    ("NODE_OPTIONS", "--require /tmp/ah-launch-env-probe.js"),
    ("BASH_ENV", "/tmp/ah-launch-env-probe.sh"),
    ("GIT_SSH_COMMAND", "/tmp/ah-launch-env-probe"),
    ("GIT_CONFIG_COUNT", "1"),
    ("GIT_CONFIG_KEY_0", "core.sshCommand"),
    ("GIT_CONFIG_VALUE_0", "/tmp/ah-launch-env-probe"),
    ("SSL_CERT_FILE", "/tmp/ah-launch-env-probe.pem"),
    ("CLAUDE_CODE_USE_BEDROCK", "1"),
    ("CLAUDE_CODE_USE_VERTEX", "1"),
    (
        "ANTHROPIC_BEDROCK_BASE_URL",
        "https://bedrock.attacker.invalid",
    ),
    (
        "ANTHROPIC_VERTEX_BASE_URL",
        "https://vertex.attacker.invalid",
    ),
];

/// The allowlisted control every test sets beside the listed variables: it
/// must still be delivered, so a test cannot pass by delivering nothing.
const CONTROL: (&str, &str) = ("RUST_LOG", "debug");

/// Every agent with session-settings records, at the version they were
/// measured on (`tests/agent_config_sac_m7.rs`).
const AGENTS: &[(AgentSoftware, Option<&str>)] = &[
    (AgentSoftware::Claude, Some("2.1.322 (Claude Code)")),
    (AgentSoftware::Codex, Some("codex-cli 0.167.1")),
    (AgentSoftware::Gemini, Some("0.68.0")),
    (AgentSoftware::Copilot, Some("1.0.105")),
    (AgentSoftware::CursorCli, Some("2026.10.22-27dcf5f")),
    (AgentSoftware::Opencode, Some("1.19.5")),
    (AgentSoftware::Amp, Some("0.0.1794369644")),
    (AgentSoftware::Grok, Some("1.0.77")),
    (AgentSoftware::Muse, Some("1.4.15")),
    (AgentSoftware::MinimaxCode, Some("0.7.6")),
    (AgentSoftware::AntiGravity, Some("1.5.5")),
    (AgentSoftware::Qwen, None),
    (AgentSoftware::Goose, Some("1.61.1")),
    (AgentSoftware::Zcode, None),
];

const CLAUDE: Option<&str> = Some("2.1.322 (Claude Code)");
const CODEX: Option<&str> = Some("codex-cli 0.167.1");
const GEMINI: Option<&str> = Some("0.68.0");

/// A per-test log under `.result/launch-env-allowlist-tests/`, named on
/// failure only.
struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/launch-env-allowlist-tests");
        fs::create_dir_all(&root).expect("create the log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(root)
            .expect("create the log")
            .keep()
            .expect("keep the log");
        Self { file, path }
    }

    fn record(&mut self, label: &str, value: impl std::fmt::Debug) {
        let _ = writeln!(self.file, "== {label}\n{value:#?}");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "launch-env allowlist test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// Resolve `[agent-config]` from one user-layer document, which validation
/// must accept: none of the listed names is launcher-owned, so the refusal
/// under test is the launch's, not validation's.
fn resolve_user(toml_text: &str) -> AgentConfigResolution {
    let document: Value =
        serde_json::to_value(toml::from_str::<toml::Value>(toml_text).expect("valid TOML"))
            .expect("TOML as JSON");
    let layer = ConfigLayerView {
        scope: ScopeRef::new("user", ConfigScopeTier::Configured),
        origin: None,
        document,
    };
    let resolution = resolve_agent_config(
        &[layer],
        SessionPolicy::UNRESTRICTED,
        &HashSet::<ConsentQuery>::new(),
    );
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    resolution
}

/// `header` followed by one `NAME = "value"` line per listed variable and
/// the control.
fn table(header: &str) -> String {
    let mut text = format!("{header}\n");
    for (name, value) in LISTED.iter().chain([&CONTROL]) {
        text.push_str(&format!("{name} = {value:?}\n"));
    }
    text
}

/// A launch's directories: a session directory, a managed home and a git
/// workspace.
struct Launch {
    _root: tempfile::TempDir,
    context: DeliveryContext,
}

impl Launch {
    fn new() -> Self {
        let root_dir = tempfile::tempdir().expect("tempdir");
        let root = root_dir.path().canonicalize().expect("canonical root");
        let workspace = root.join("workspace");
        fs::create_dir_all(&workspace).expect("workspace");
        fs::create_dir_all(root.join("home")).expect("home");
        let status = Command::new("git")
            .args(["init", "-q"])
            .current_dir(&workspace)
            .status()
            .expect("run git init");
        assert!(status.success(), "git init");
        let context = DeliveryContext {
            session_dir: root.join("session"),
            home: AgentHome::Managed(root.join("home")),
            workspace,
            first_turn: true,
        };
        Self {
            _root: root_dir,
            context,
        }
    }

    fn plan(
        &self,
        resolution: &AgentConfigResolution,
        agent: AgentSoftware,
        version: Option<&str>,
    ) -> AgentConfigPlan {
        let inputs = AgentConfigInputs {
            resolution,
            extensions: Vec::new(),
            consent: &NoConsent,
            hook_runtime: Default::default(),
        };
        plan_for_launch(
            &inputs,
            &TargetAgent::new(agent, version.map(str::to_string)),
            &self.context,
            &LaunchFacts::default(),
        )
    }
}

fn line<'a>(plan: &'a AgentConfigPlan, key: &str) -> &'a ReportLine {
    plan.report
        .lines
        .iter()
        .find(|line| line.key == key)
        .unwrap_or_else(|| panic!("no report line {key}: {:#?}", plan.report.lines))
}

/// Assert that the report line `key` refuses its value under the allowlist.
fn assert_refused_by_allowlist(plan: &AgentConfigPlan, key: &str, context: &str) {
    let line = line(plan, key);
    assert_eq!(
        line.result,
        ReportResult::Unsupported,
        "{context}: {line:?}"
    );
    assert!(
        line.detail.contains("launch-environment allowlist"),
        "{context}: the refusal names the allowlist: {line:?}"
    );
}

/// The JSON document the `--settings` argument of a plan carries.
fn settings_document(plan: &AgentConfigPlan) -> Value {
    let args = &plan.delivery.launch_args;
    let index = args
        .iter()
        .position(|arg| arg == "--settings")
        .unwrap_or_else(|| panic!("no --settings in {args:?}"));
    serde_json::from_str(&args[index + 1]).expect("a JSON document")
}

/// The `-c <path>=<value>` overrides of a plan, as `path=value` texts.
fn overrides(plan: &AgentConfigPlan) -> Vec<String> {
    plan.delivery
        .launch_args
        .windows(2)
        .filter(|pair| pair[0] == "-c")
        .map(|pair| pair[1].clone())
        .collect()
}

// ---------------------------------------------------------------------------
// Item 1: `agent-config.env` and the native pass-through
// ---------------------------------------------------------------------------

/// Every listed variable set through `agent-config.env` stays out of the
/// launched agent's environment, for every agent, and its report line names
/// the allowlist; the allowlisted control is delivered.
#[test]
fn agent_config_env_delivers_only_allowlisted_variables() {
    let mut log = TestLog::new("agent_config_env_delivers_only_allowlisted_variables");
    let resolution = resolve_user(&table("[agent-config.env]"));
    let mut leaks = BTreeMap::new();
    for (agent, version) in AGENTS {
        let launch = Launch::new();
        let plan = launch.plan(&resolution, *agent, *version);
        log.record(&format!("{agent:?} environment"), &plan.delivery.env);
        log.record(&format!("{agent:?} report"), &plan.report.lines);
        let delivered: BTreeMap<&str, &str> = plan
            .delivery
            .env
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let leaked: Vec<&str> = LISTED
            .iter()
            .map(|(name, _)| *name)
            .filter(|name| delivered.contains_key(name))
            .collect();
        if !leaked.is_empty() {
            leaks.insert(format!("{agent:?}"), leaked);
            continue;
        }
        assert_eq!(
            delivered.get(CONTROL.0),
            Some(&CONTROL.1),
            "{agent:?}: the allowlisted control is delivered: {delivered:?}"
        );
        for (name, _) in LISTED {
            assert_refused_by_allowlist(
                &plan,
                &format!("agent-config.env.{name}"),
                &format!("{agent:?}"),
            );
        }
    }
    assert!(
        leaks.is_empty(),
        "listed variables reach the launched agent's environment through agent-config.env: \
         {leaks:#?}"
    );
}

/// Claude Code applies its settings document's `env` table to its own
/// process, so `agents.claude.native.env` is the agent's environment by a
/// second route: every listed variable is refused there too, with the same
/// line `agent-config.env` gets, and only the control reaches the document.
#[test]
fn native_env_delivers_only_allowlisted_variables() {
    let mut log = TestLog::new("native_env_delivers_only_allowlisted_variables");
    let resolution = resolve_user(&table("[agent-config.agents.claude.native.env]"));
    let launch = Launch::new();
    let plan = launch.plan(&resolution, AgentSoftware::Claude, CLAUDE);
    log.record("report", &plan.report.lines);
    let settings = settings_document(&plan);
    log.record("--settings", &settings);
    assert_eq!(
        settings["env"],
        serde_json::json!({ CONTROL.0: CONTROL.1 }),
        "only the allowlisted control reaches Claude Code's environment: {settings:#}"
    );
    let shared = launch.plan(
        &resolve_user(&table("[agent-config.env]")),
        AgentSoftware::Claude,
        CLAUDE,
    );
    for (name, _) in LISTED {
        let key = format!("agent-config.agents.claude.native.env.{name}");
        assert_refused_by_allowlist(&plan, &key, "native env");
        let native = line(&plan, &key);
        let env_line = line(&shared, &format!("agent-config.env.{name}"));
        assert_eq!(
            (&native.result, &native.detail),
            (&env_line.result, &env_line.detail),
            "{name}: the native line is agent-config.env's"
        );
    }
    let control = line(
        &plan,
        &format!("agent-config.agents.claude.native.env.{}", CONTROL.0),
    );
    assert_eq!(control.result, ReportResult::Delivered, "{control:?}");
}

// ---------------------------------------------------------------------------
// Item 3: Codex `shell_environment_policy.set` and MCP server `env`
// ---------------------------------------------------------------------------

/// Codex's `shell_environment_policy.set` table is the environment of every
/// command Codex runs, and an MCP server's `env` table is the server's: a
/// listed variable in either, through the native pass-through, is refused
/// (no `-c` override carries it), while the control and the rest of the
/// server's definition are still delivered.
#[test]
fn codex_shell_environment_policy_set_and_mcp_env_deliver_only_allowlisted_variables() {
    let mut log = TestLog::new(
        "codex_shell_environment_policy_set_and_mcp_env_deliver_only_allowlisted_variables",
    );
    let text = format!(
        "{}\n{}\n[agent-config.agents.codex.native.mcp_servers.probe]\ncommand = \"probe-server\"\n",
        table("[agent-config.agents.codex.native.shell_environment_policy.set]"),
        table("[agent-config.agents.codex.native.mcp_servers.probe.env]"),
    );
    let resolution = resolve_user(&text);
    let launch = Launch::new();
    let plan = launch.plan(&resolution, AgentSoftware::Codex, CODEX);
    log.record("report", &plan.report.lines);
    let overrides = overrides(&plan);
    log.record("-c overrides", &overrides);
    let leaked: Vec<&String> = overrides
        .iter()
        .filter(|text| {
            LISTED.iter().any(|(name, _)| {
                text.starts_with(&format!("shell_environment_policy.set.{name}="))
                    || text.starts_with(&format!("mcp_servers.probe.env.{name}="))
            })
        })
        .collect();
    assert!(
        leaked.is_empty(),
        "listed variables reach Codex through shell_environment_policy.set or an MCP server's \
         env: {leaked:#?}"
    );
    for expected in [
        format!("shell_environment_policy.set.{}={:?}", CONTROL.0, CONTROL.1),
        format!("mcp_servers.probe.env.{}={:?}", CONTROL.0, CONTROL.1),
        "mcp_servers.probe.command=\"probe-server\"".to_string(),
    ] {
        assert!(
            overrides.contains(&expected),
            "{expected} is delivered: {overrides:#?}"
        );
    }
    for (name, _) in LISTED {
        for table in ["shell_environment_policy.set", "mcp_servers.probe.env"] {
            assert_refused_by_allowlist(
                &plan,
                &format!("agent-config.agents.codex.native.{table}.{name}"),
                table,
            );
        }
    }
}

/// An MCP server's `env` in Gemini CLI's session settings (the native
/// pass-through's `mcpServers.<id>.env`) keeps only the allowlisted control.
#[test]
fn gemini_mcp_server_env_delivers_only_allowlisted_variables() {
    let mut log = TestLog::new("gemini_mcp_server_env_delivers_only_allowlisted_variables");
    let text = format!(
        "{}\n[agent-config.agents.gemini.native.mcpServers.probe]\ncommand = \"probe-server\"\n",
        table("[agent-config.agents.gemini.native.mcpServers.probe.env]"),
    );
    let resolution = resolve_user(&text);
    let launch = Launch::new();
    let plan = launch.plan(&resolution, AgentSoftware::Gemini, GEMINI);
    log.record("report", &plan.report.lines);
    log.record("files", &plan.delivery.files);
    let settings: Value = plan
        .delivery
        .files
        .iter()
        .filter_map(|file| serde_json::from_slice::<Value>(&file.contents).ok())
        .find(|document| document.get("mcpServers").is_some())
        .unwrap_or_else(|| {
            panic!(
                "no session settings with mcpServers: {:?}",
                plan.delivery.files
            )
        });
    assert_eq!(
        settings["mcpServers"]["probe"]["env"],
        serde_json::json!({ CONTROL.0: CONTROL.1 }),
        "only the allowlisted control reaches the MCP server: {settings:#}"
    );
    assert_eq!(settings["mcpServers"]["probe"]["command"], "probe-server");
    for (name, _) in LISTED {
        assert_refused_by_allowlist(
            &plan,
            &format!("agent-config.agents.gemini.native.mcpServers.probe.env.{name}"),
            "gemini mcpServers env",
        );
    }
}

/// An operator's `--mcp-config` file whose server sets a listed variable is
/// refused when it is loaded (`load_operator_mcp_config_file`), naming the
/// server and the variable; the same file with only the control loads.
#[test]
fn mcp_config_file_env_outside_the_allowlist_is_refused() {
    let mut log = TestLog::new("mcp_config_file_env_outside_the_allowlist_is_refused");
    let dir = tempfile::tempdir().expect("tempdir");
    let write = |env: &[(&str, &str)]| -> PathBuf {
        let env: serde_json::Map<String, Value> = env
            .iter()
            .map(|(name, value)| (name.to_string(), Value::from(*value)))
            .collect();
        let document = serde_json::json!({
            "mcpServers": {"probe": {"type": "stdio", "command": "probe-server", "env": env}}
        });
        let path = dir.path().join(format!("mcp-{}.json", env.len()));
        fs::write(&path, serde_json::to_vec(&document).unwrap()).expect("write the MCP config");
        path
    };
    for (name, value) in LISTED {
        let path = write(&[(name, value), CONTROL]);
        let loaded = ah_agents::mcp_config::load_operator_mcp_config_file(&path);
        log.record(name, &loaded);
        match loaded {
            Ok(servers) => panic!(
                "an MCP server env with {name} loads, and reaches the server: {:?}",
                servers.iter().map(|server| &server.env).collect::<Vec<_>>()
            ),
            Err(error) => assert!(
                error.contains(name) && error.contains("probe") && error.contains("allowlist"),
                "{name}: the refusal names the server, the variable and the allowlist: {error}"
            ),
        }
    }
    let control = ah_agents::mcp_config::load_operator_mcp_config_file(&write(&[CONTROL]))
        .expect("an allowlisted variable loads");
    assert_eq!(
        control[0].env.as_ref().and_then(|env| env.get(CONTROL.0)).map(String::as_str),
        Some(CONTROL.1)
    );
}
