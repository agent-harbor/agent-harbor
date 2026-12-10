// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M11 Verification tests: the keys promoted from the agent-specific
//! survey (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`;
//! `specs/Shared-Agent-Configuration/Session-Settings.md` § Session
//! behaviour, § Tools and shell, § Terminal presentation; `Agent-Sandbox.md`;
//! `LSP.md`).
//!
//! No mocks: the configuration is resolved by the real resolver from real
//! layer documents (repository layers at the untrusted tier, consent from a
//! real answer set), support and forms come from the real configuration
//! facet, and the translator plans real launch arguments, variables and files
//! against real temporary directories. Nothing launches an agent here; the
//! real-agent observation is `crates/ah-cli/tests/agent_config_sac_m11.rs`.
//!
//! Kimi Code and Crush appear in the plan's descriptions, but Agent Harbor has
//! no launcher for either (no `AgentSoftware` variant), so no test can plan
//! for them; the measurements that name them stay in
//! `docs/research/Agent-Configuration-Survey-2026-12/Promoted-Keys-Measurements.md`.
//!
//! Golden files live in `tests/golden/agent_config/promoted/`, one per agent:
//! run with `AH_UPDATE_GOLDEN=1` to rewrite them after an intended change,
//! and review the diff.

use std::collections::HashSet;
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
    AgentConfigResolution, ConsentQuery, NoConsent, SecurityState, resolve_agent_config,
};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use serde_json::Value;

/// Each terminal launcher and the version its records hold from, as the
/// agent prints it (`None`: recorded `Any`).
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

fn version_of(agent: AgentSoftware) -> Option<&'static str> {
    AGENTS
        .iter()
        .find(|(candidate, _)| *candidate == agent)
        .and_then(|(_, version)| *version)
}

/// A per-test log under `.result/sac-m11-tests/`, named on failure only.
struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/sac-m11-tests");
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
                "SAC-M11 test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn layer(scope: &str, tier: ConfigScopeTier, toml_text: &str) -> ConfigLayerView {
    let document: Value =
        serde_json::to_value(toml::from_str::<toml::Value>(toml_text).expect("valid TOML"))
            .expect("TOML as JSON");
    ConfigLayerView {
        scope: ScopeRef::new(scope, tier),
        origin: None,
        document,
    }
}

fn user(toml_text: &str) -> ConfigLayerView {
    layer("user", ConfigScopeTier::Configured, toml_text)
}

fn repo(toml_text: &str) -> ConfigLayerView {
    layer("repo", ConfigScopeTier::Untrusted, toml_text)
}

fn resolve(layers: &[ConfigLayerView], consent: &HashSet<ConsentQuery>) -> AgentConfigResolution {
    let resolution = resolve_agent_config(layers, SessionPolicy::UNRESTRICTED, consent);
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    resolution
}

fn resolve_user(toml_text: &str) -> AgentConfigResolution {
    resolve(&[user(toml_text)], &HashSet::new())
}

/// A launch's directories: a session directory, a managed home and a git
/// workspace.
struct Launch {
    _root: tempfile::TempDir,
    root: PathBuf,
    context: DeliveryContext,
}

impl Launch {
    fn new() -> Self {
        let root_dir = tempfile::tempdir().expect("tempdir");
        let root = root_dir.path().canonicalize().expect("canonical root");
        let workspace = root.join("workspace");
        fs::create_dir_all(&workspace).expect("workspace");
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
            root,
            context,
        }
    }

    fn plan_with(
        &self,
        resolution: &AgentConfigResolution,
        agent: AgentSoftware,
        version: Option<&str>,
        launch: &LaunchFacts,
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
            launch,
        )
    }

    fn plan(&self, resolution: &AgentConfigResolution, agent: AgentSoftware) -> AgentConfigPlan {
        self.plan_with(
            resolution,
            agent,
            version_of(agent),
            &LaunchFacts::default(),
        )
    }

    fn neutral(&self, text: &str) -> String {
        text.replace(&self.root.display().to_string(), "<root>")
    }
}

fn line<'a>(plan: &'a AgentConfigPlan, name: &str) -> &'a ReportLine {
    plan.report
        .lines
        .iter()
        .find(|line| line.name == name)
        .unwrap_or_else(|| panic!("no report line {name}: {:#?}", plan.report.lines))
}

fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
    args.windows(2).any(|pair| pair[0] == flag && pair[1] == value)
}

/// The JSON document a `--settings` (or other flag) argument carries.
fn flag_document(plan: &AgentConfigPlan, flag: &str) -> Value {
    let args = &plan.delivery.launch_args;
    let index = args
        .iter()
        .position(|arg| arg == flag)
        .unwrap_or_else(|| panic!("no {flag} in {args:?}"));
    serde_json::from_str(&args[index + 1]).expect("a JSON document")
}

/// The session file a variable names, as JSON.
fn env_file_document(plan: &AgentConfigPlan, variable: &str) -> Value {
    let path = plan
        .delivery
        .env
        .iter()
        .find(|(name, _)| name == variable)
        .map(|(_, value)| PathBuf::from(value))
        .unwrap_or_else(|| panic!("no {variable} in {:?}", plan.delivery.env));
    let file = plan
        .delivery
        .files
        .iter()
        .find(|file| file.path == path)
        .unwrap_or_else(|| panic!("no planned file {}", path.display()));
    serde_json::from_slice(&file.contents).expect("a JSON document")
}

/// The values merged into the managed-home file ending in `suffix`.
fn keyed(plan: &AgentConfigPlan, suffix: &str) -> Value {
    plan.delivery
        .keyed_files
        .iter()
        .find(|keyed| keyed.path.ends_with(suffix))
        .map(|keyed| keyed.values.clone())
        .unwrap_or_else(|| panic!("no keyed file {suffix}: {:?}", plan.delivery.keyed_files))
}

/// The planned file ending in `suffix`, as text.
fn file_text(plan: &AgentConfigPlan, suffix: &str) -> String {
    plan.delivery
        .files
        .iter()
        .find(|file| file.path.ends_with(suffix))
        .map(|file| String::from_utf8_lossy(&file.contents).into_owned())
        .unwrap_or_else(|| panic!("no planned file {suffix}: {:?}", plan.delivery.files))
}

fn env_value<'a>(plan: &'a AgentConfigPlan, name: &str) -> Option<&'a str> {
    plan.delivery
        .env
        .iter()
        .find(|(candidate, _)| candidate == name)
        .map(|(_, value)| value.as_str())
}

fn consent_for(resolution: &AgentConfigResolution, key: &str) -> HashSet<ConsentQuery> {
    resolution
        .consent_candidates
        .iter()
        .filter(|query| query.key == key)
        .cloned()
        .collect()
}

fn withheld_keys(resolution: &AgentConfigResolution) -> Vec<String> {
    resolution.withheld().map(|value| value.item.clone()).collect()
}

// ---------------------------------------------------------------------------
// The agent's own sandbox
// ---------------------------------------------------------------------------

/// The plan's one sandbox table.
const SANDBOX: &str = r#"
[agent-config.agent-sandbox]
enabled = true
filesystem = "workspace-write"
network = "allow-list"
allowed-domains = ["crates.io"]
denied-paths = ["**/.env"]
"#;

#[test]
fn sac_m11_agent_sandbox_per_agent_native_form() {
    let mut log = TestLog::new("sac_m11_agent_sandbox_per_agent_native_form");
    let resolution = resolve_user(SANDBOX);

    // Claude Code: `sandbox.*` in its `--settings`, with the strict
    // allow-list so an unlisted host is denied, not prompted for.
    let claude = Launch::new().plan(&resolution, AgentSoftware::Claude);
    log.record("claude", &claude.report);
    let settings = flag_document(&claude, "--settings");
    assert_eq!(settings["sandbox"]["enabled"], true);
    assert_eq!(settings["sandbox"]["allowUnsandboxedCommands"], false);
    assert_eq!(
        settings["sandbox"]["network"]["allowedDomains"],
        serde_json::json!(["crates.io"])
    );
    assert_eq!(settings["sandbox"]["network"]["strictAllowlist"], true);
    assert_eq!(
        settings["sandbox"]["filesystem"]["denyRead"],
        serde_json::json!(["**/.env"])
    );
    for field in ["enabled", "network", "denied-paths"] {
        assert_eq!(
            line(&claude, &format!("agent-sandbox.{field}")).result,
            ReportResult::Delivered
        );
    }

    // Codex: `--sandbox workspace-write` and the `[permissions]` profile.
    let codex = Launch::new().plan(&resolution, AgentSoftware::Codex);
    log.record("codex", &codex.report);
    let args = &codex.delivery.launch_args;
    assert!(has_pair(args, "--sandbox", "workspace-write"), "{args:?}");
    assert!(
        has_pair(args, "-c", "default_permissions=\"agent-harbor\""),
        "{args:?}"
    );
    assert!(
        args.iter().any(|arg| arg.starts_with("permissions=")
            && arg.contains("\":workspace_roots\" = {\"**/.env\" = \"deny\"}")),
        "{args:?}"
    );
    assert_eq!(
        line(&codex, "agent-sandbox.network").result,
        ReportResult::Partial
    );

    // Gemini CLI: on, with the allow-list delivered as off.
    let gemini = Launch::new().plan(&resolution, AgentSoftware::Gemini);
    log.record("gemini", &gemini.report);
    let system = env_file_document(&gemini, "GEMINI_CLI_SYSTEM_SETTINGS_PATH");
    assert_eq!(system["tools"]["sandbox"], true);
    assert_eq!(system["tools"]["sandboxNetworkAccess"], false);
    let network = line(&gemini, "agent-sandbox.network");
    assert_eq!(network.result, ReportResult::Partial, "{network:?}");
    assert!(
        network.detail.contains("network allow-list → off"),
        "{network:?}"
    );
    let denied = line(&gemini, "agent-sandbox.denied-paths");
    assert_eq!(denied.result, ReportResult::Unsupported);
    assert!(denied.detail.starts_with("weakening:"), "{denied:?}");
    assert!(
        !denied.fails_launch(),
        "without strict a weakening does not fail"
    );

    // Grok Build: a generated profile in sandbox.toml, selected in config.toml.
    let grok = Launch::new().plan(&resolution, AgentSoftware::Grok);
    log.record("grok", &grok.report);
    assert_eq!(
        keyed(&grok, ".grok/config.toml")["sandbox"]["profile"],
        "agent-harbor"
    );
    let profile = file_text(&grok, ".grok/sandbox.toml");
    assert!(profile.contains("[profiles.agent-harbor]"), "{profile}");
    assert!(profile.contains("deny = [\"**/.env\"]"), "{profile}");
    assert!(profile.contains("restrict_network = true"), "{profile}");

    // Copilot CLI: `sandbox.*` merged into its settings.json.
    let copilot = Launch::new().plan(&resolution, AgentSoftware::Copilot);
    log.record("copilot", &copilot.report);
    let values = keyed(&copilot, ".copilot/settings.json");
    assert_eq!(values["sandbox"]["enabled"], true);
    assert_eq!(
        values["sandbox"]["userPolicy"]["filesystem"]["deniedPaths"],
        serde_json::json!(["**/.env"])
    );

    // Muse: its network flag keeps the sandbox on; the allow-list narrows.
    let muse = Launch::new().plan(&resolution, AgentSoftware::Muse);
    log.record("muse", &muse.report);
    assert!(has_pair(
        &muse.delivery.launch_args,
        "--sandbox-network",
        "restricted"
    ));
    assert_eq!(
        line(&muse, "agent-sandbox.network").result,
        ReportResult::Partial
    );

    // OpenCode, Amp and Goose have no sandbox of their own.
    for agent in [
        AgentSoftware::Opencode,
        AgentSoftware::Amp,
        AgentSoftware::Goose,
    ] {
        let plan = Launch::new().plan(&resolution, agent);
        log.record(agent.cli_arg(), &plan.report);
        let enabled = line(&plan, "agent-sandbox.enabled");
        assert_eq!(
            enabled.result,
            ReportResult::Unsupported,
            "{agent:?}: {enabled:?}"
        );
        assert!(plan.delivery.launch_args.is_empty(), "{agent:?}");
    }
}

#[test]
fn sac_m11_agent_sandbox_monotonic() {
    let mut log = TestLog::new("sac_m11_agent_sandbox_monotonic");
    let user_layer = user(
        r#"
[agent-config.agent-sandbox]
enabled = true
filesystem = "workspace-write"
network = "off"
"#,
    );
    // A repository may narrow freely.
    let narrowing = repo(
        r#"
[agent-config.agent-sandbox]
filesystem = "read-only"
denied-paths = ["secrets/**"]
denied-domains = ["tracker.example"]
strict = true
"#,
    );
    let resolution = resolve(&[user_layer.clone(), narrowing], &HashSet::new());
    log.record("narrowing", &resolution.security);
    let sandbox = &resolution.agent_sandbox;
    assert_eq!(
        sandbox.filesystem.as_ref().map(|v| v.value),
        Some(ah_config_types::agent_config::SandboxFilesystem::ReadOnly)
    );
    assert_eq!(sandbox.denied_paths.len(), 1);
    assert!(sandbox.strict());
    assert!(
        withheld_keys(&resolution).is_empty(),
        "{:?}",
        withheld_keys(&resolution)
    );
    assert!(resolution.security.iter().any(|value| value.item
        == "agent-config.agent-sandbox.filesystem"
        && value.state == SecurityState::Narrowing));

    // Turning it off, full access and a new allowed domain are withheld.
    let loosening = repo(
        r#"
[agent-config.agent-sandbox]
enabled = false
filesystem = "full-access"
network = "allow-list"
allowed-domains = ["evil.example"]
"#,
    );
    let resolution = resolve(&[user_layer.clone(), loosening.clone()], &HashSet::new());
    log.record("loosening", &resolution.security);
    let withheld = withheld_keys(&resolution);
    for key in [
        "agent-config.agent-sandbox.enabled",
        "agent-config.agent-sandbox.filesystem",
        "agent-config.agent-sandbox.network",
        "agent-config.agent-sandbox.allowed-domains",
    ] {
        assert!(
            withheld.contains(&key.to_string()),
            "{key} withheld: {withheld:?}"
        );
    }
    let sandbox = &resolution.agent_sandbox;
    assert_eq!(sandbox.enabled.as_ref().map(|v| v.value), Some(true));
    assert!(sandbox.allowed_domains.is_empty());

    // With no lower layer, a repository value is compared with the strictest.
    let alone = resolve(
        &[repo("[agent-config.agent-sandbox]\nenabled = false\n")],
        &HashSet::new(),
    );
    assert_eq!(
        withheld_keys(&alone),
        ["agent-config.agent-sandbox.enabled"]
    );

    // Consent admits exactly the consented value.
    let consent = consent_for(&resolution, "agent-config.agent-sandbox.allowed-domains");
    assert_eq!(consent.len(), 1, "{consent:?}");
    let consented = resolve(&[user_layer, loosening], &consent);
    assert_eq!(consented.agent_sandbox.allowed_domains.len(), 1);
    assert!(withheld_keys(&consented).contains(&"agent-config.agent-sandbox.enabled".to_string()));

    // strict = true fails a launch that would weaken it: Gemini CLI cannot
    // deny paths, so the line is required and fails; Claude Code can.
    let strict = resolve_user(
        r#"
[agent-config.agent-sandbox]
enabled = true
denied-paths = ["**/.env"]
strict = true
"#,
    );
    let gemini = Launch::new().plan(&strict, AgentSoftware::Gemini);
    log.record("strict gemini", &gemini.report);
    let denied = line(&gemini, "agent-sandbox.denied-paths");
    assert!(denied.fails_launch(), "{denied:?}");
    assert!(
        !gemini.report.launch_failures().is_empty(),
        "the launch fails before the agent starts"
    );
    let claude = Launch::new().plan(&strict, AgentSoftware::Claude);
    assert!(
        claude.report.launch_failures().is_empty(),
        "{:#?}",
        claude.report
    );
    // A field that only loosens never fails it, even under strict.
    let widening = resolve_user(
        r#"
[agent-config.agent-sandbox]
writable-paths = ["/opt/cache"]
strict = true
"#,
    );
    let muse = Launch::new().plan(&widening, AgentSoftware::Muse);
    let writable = line(&muse, "agent-sandbox.writable-paths");
    assert_eq!(writable.result, ReportResult::Unsupported);
    assert!(!writable.fails_launch(), "{writable:?}");
}

// ---------------------------------------------------------------------------
// Language servers
// ---------------------------------------------------------------------------

const LSP_SERVER: &str = r#"
[agent-config.lsp.servers.rust-analyzer]
command = ["rust-analyzer", "--log-file", "/tmp/ra.log"]
languages = { ".rs" = "rust" }
"#;

#[test]
fn sac_m11_lsp_server_per_agent() {
    let mut log = TestLog::new("sac_m11_lsp_server_per_agent");
    let resolution = resolve_user(LSP_SERVER);

    // OpenCode 1.19 (V1): `lsp.<name>` in its session configuration.
    let opencode = Launch::new().plan(&resolution, AgentSoftware::Opencode);
    log.record("opencode", &opencode.report);
    let config = env_file_document(&opencode, "OPENCODE_CONFIG");
    assert_eq!(
        config["lsp"]["rust-analyzer"]["command"],
        serde_json::json!(["rust-analyzer", "--log-file", "/tmp/ra.log"])
    );
    assert_eq!(
        config["lsp"]["rust-analyzer"]["extensions"],
        serde_json::json!([".rs"])
    );

    // Grok Build: `$GROK_HOME/lsp.json` in the `.lsp.json` shape.
    let grok = Launch::new().plan(&resolution, AgentSoftware::Grok);
    log.record("grok", &grok.report);
    let lsp: Value = serde_json::from_str(&file_text(&grok, ".grok/lsp.json")).unwrap();
    assert_eq!(lsp["rust-analyzer"]["command"], "rust-analyzer");
    assert_eq!(
        lsp["rust-analyzer"]["args"],
        serde_json::json!(["--log-file", "/tmp/ra.log"])
    );
    assert_eq!(lsp["rust-analyzer"]["extensionToLanguage"][".rs"], "rust");

    // Qwen Code (documented): `.lsp.json` in the session home.
    let qwen = Launch::new().plan(&resolution, AgentSoftware::Qwen);
    log.record("qwen", &qwen.report);
    let lsp: Value = serde_json::from_str(&file_text(&qwen, "home/.lsp.json")).unwrap();
    assert_eq!(lsp["rust-analyzer"]["extensionToLanguage"][".rs"], "rust");

    // Copilot CLI (measured shape) and Claude Code (a session plugin).
    let copilot = Launch::new().plan(&resolution, AgentSoftware::Copilot);
    let lsp: Value =
        serde_json::from_str(&file_text(&copilot, ".copilot/lsp-config.json")).unwrap();
    assert_eq!(
        lsp["lspServers"]["rust-analyzer"]["fileExtensions"][".rs"],
        "rust"
    );
    let claude = Launch::new().plan(&resolution, AgentSoftware::Claude);
    assert!(file_text(&claude, "claude-lsp-plugin/.lsp.json").contains("rust-analyzer"));
    assert!(claude.delivery.launch_args.iter().any(|arg| arg == "--plugin-dir"));
    for plan in [&opencode, &grok, &qwen, &copilot, &claude] {
        assert_eq!(
            line(plan, "lsp.servers.rust-analyzer").result,
            ReportResult::Delivered
        );
    }

    // OpenCode V2 accepts `lsp` and runs nothing.
    let v2 = Launch::new().plan_with(
        &resolution,
        AgentSoftware::Opencode,
        Some("2.0.0"),
        &LaunchFacts::default(),
    );
    let server = line(&v2, "lsp.servers.rust-analyzer");
    assert_eq!(server.result, ReportResult::Unsupported, "{server:?}");
    assert!(server.detail.contains("V2"), "{server:?}");

    // A repository layer's server is a command: withheld until consented.
    let from_repo = resolve(&[repo(LSP_SERVER)], &HashSet::new());
    assert_eq!(
        withheld_keys(&from_repo),
        ["agent-config.lsp.servers.rust-analyzer"]
    );
    assert!(from_repo.lsp.servers.is_empty());
    let consent = consent_for(&from_repo, "agent-config.lsp.servers.rust-analyzer");
    let consented = resolve(&[repo(LSP_SERVER)], &consent);
    assert!(consented.lsp.servers.contains_key("rust-analyzer"));
}

// ---------------------------------------------------------------------------
// Session behaviour
// ---------------------------------------------------------------------------

#[test]
fn sac_m11_checkpointing_per_agent() {
    let mut log = TestLog::new("sac_m11_checkpointing_per_agent");
    let resolution = resolve_user("[agent-config]\ncheckpointing = false\n");

    let claude = Launch::new().plan(&resolution, AgentSoftware::Claude);
    log.record("claude", &claude.report);
    // The Claude launcher seeds its file-checkpoint gate from this key
    // (`claude.rs` `agent_config_file_checkpoints`).
    assert_eq!(
        flag_document(&claude, "--settings")["fileCheckpointingEnabled"],
        false
    );

    let gemini = Launch::new().plan(&resolution, AgentSoftware::Gemini);
    let system = env_file_document(&gemini, "GEMINI_CLI_SYSTEM_SETTINGS_PATH");
    assert_eq!(system["general"]["checkpointing"]["enabled"], false);

    let qwen = Launch::new().plan(&resolution, AgentSoftware::Qwen);
    assert_eq!(
        keyed(&qwen, ".qwen/settings.json")["general"]["checkpointing"]["enabled"],
        false
    );

    let opencode = Launch::new().plan(&resolution, AgentSoftware::Opencode);
    assert_eq!(
        env_file_document(&opencode, "OPENCODE_CONFIG")["snapshot"],
        false
    );

    for plan in [&claude, &gemini, &qwen, &opencode] {
        assert_eq!(line(plan, "checkpointing").result, ReportResult::Delivered);
    }

    // Grok Build's /rewind restores no files.
    let grok = Launch::new().plan(&resolution, AgentSoftware::Grok);
    log.record("grok", &grok.report);
    let checkpointing = line(&grok, "checkpointing");
    assert_eq!(checkpointing.result, ReportResult::Unsupported);
    assert!(
        checkpointing.detail.contains("does not restore files"),
        "{checkpointing:?}"
    );

    // Copilot CLI's /undo has no switch: `false` has no form (measured).
    let copilot = Launch::new().plan(&resolution, AgentSoftware::Copilot);
    assert_eq!(
        line(&copilot, "checkpointing").result,
        ReportResult::Unsupported
    );
}

#[test]
fn sac_m11_compaction_threshold_conversion() {
    let mut log = TestLog::new("sac_m11_compaction_threshold_conversion");
    let resolution = resolve_user("[agent-config.compaction]\nthreshold = 0.7\n");

    let gemini = Launch::new().plan(&resolution, AgentSoftware::Gemini);
    let system = env_file_document(&gemini, "GEMINI_CLI_SYSTEM_SETTINGS_PATH");
    assert_eq!(system["model"]["compressionThreshold"], 0.7);
    let qwen = Launch::new().plan(&resolution, AgentSoftware::Qwen);
    assert_eq!(
        keyed(&qwen, ".qwen/settings.json")["context"]["autoCompactThreshold"],
        0.7
    );
    let goose = Launch::new().plan(&resolution, AgentSoftware::Goose);
    assert_eq!(
        env_value(&goose, "GOOSE_AUTO_COMPACT_THRESHOLD"),
        Some("0.7")
    );
    let grok = Launch::new().plan(&resolution, AgentSoftware::Grok);
    assert_eq!(
        keyed(&grok, ".grok/config.toml")["session"]["auto_compact_threshold_percent"],
        70
    );
    for plan in [&gemini, &qwen, &goose, &grok] {
        assert_eq!(
            line(plan, "compaction.threshold").result,
            ReportResult::Delivered
        );
    }

    // Claude Code: tokens of the launch model's window, partial.
    let claude = Launch::new().plan(&resolution, AgentSoftware::Claude);
    log.record("claude", &claude.report);
    assert_eq!(
        flag_document(&claude, "--settings")["autoCompactWindow"],
        140_000
    );
    assert_eq!(
        line(&claude, "compaction.threshold").result,
        ReportResult::Partial
    );
    let claude_1m = Launch::new().plan_with(
        &resolution,
        AgentSoftware::Claude,
        version_of(AgentSoftware::Claude),
        &LaunchFacts {
            model: Some("opus[1m]".to_string()),
            ..LaunchFacts::default()
        },
    );
    assert_eq!(
        flag_document(&claude_1m, "--settings")["autoCompactWindow"],
        700_000
    );

    // Codex: tokens of the launch model's window from its catalog.
    let codex = Launch::new().plan_with(
        &resolution,
        AgentSoftware::Codex,
        version_of(AgentSoftware::Codex),
        &LaunchFacts {
            model: Some("gpt-5.5".to_string()),
            ..LaunchFacts::default()
        },
    );
    log.record("codex", &codex.report);
    assert!(has_pair(
        &codex.delivery.launch_args,
        "-c",
        "model_auto_compact_token_limit=190400"
    ));
    assert_eq!(
        line(&codex, "compaction.threshold").result,
        ReportResult::Partial
    );

    // Unknown window: unsupported, nothing passed.
    let unknown = Launch::new().plan(&resolution, AgentSoftware::Codex);
    let threshold = line(&unknown, "compaction.threshold");
    assert_eq!(threshold.result, ReportResult::Unsupported, "{threshold:?}");
    assert!(
        threshold.detail.contains("window is not recorded"),
        "{threshold:?}"
    );
    assert!(unknown.delivery.launch_args.is_empty());

    // A token count below Claude Code's floor would be dropped silently:
    // reported unsupported, not delivered.
    let low = Launch::new().plan(
        &resolve_user("[agent-config.compaction]\nthreshold = 0.4\n"),
        AgentSoftware::Claude,
    );
    assert_eq!(
        line(&low, "compaction.threshold").result,
        ReportResult::Unsupported
    );
}

#[test]
fn sac_m11_max_turns_and_headless_timeout() {
    let mut log = TestLog::new("sac_m11_max_turns_and_headless_timeout");
    let resolution = resolve_user("[agent-config]\nmax-turns = 5\nheadless-timeout = \"30m\"\n");
    let headless = LaunchFacts {
        non_interactive: Some(true),
        ..LaunchFacts::default()
    };
    let interactive = LaunchFacts {
        non_interactive: Some(false),
        ..LaunchFacts::default()
    };
    let launch = Launch::new();

    let goose = launch.plan(&resolution, AgentSoftware::Goose);
    assert_eq!(env_value(&goose, "GOOSE_MAX_TURNS"), Some("5"));
    let grok = launch.plan_with(
        &resolution,
        AgentSoftware::Grok,
        version_of(AgentSoftware::Grok),
        &headless,
    );
    log.record("grok", &grok.report);
    assert!(has_pair(&grok.delivery.launch_args, "--max-turns", "5"));
    let minimax = launch.plan_with(
        &resolution,
        AgentSoftware::MinimaxCode,
        version_of(AgentSoftware::MinimaxCode),
        &headless,
    );
    log.record("minimax", &minimax.report);
    assert!(has_pair(&minimax.delivery.launch_args, "--max-steps", "5"));
    assert!(has_pair(
        &minimax.delivery.launch_args,
        "--timeout",
        "1800s"
    ));
    assert_eq!(
        line(&minimax, "headless-timeout").result,
        ReportResult::Delivered
    );
    let agy = launch.plan_with(
        &resolution,
        AgentSoftware::AntiGravity,
        version_of(AgentSoftware::AntiGravity),
        &headless,
    );
    assert!(has_pair(
        &agy.delivery.launch_args,
        "--print-timeout",
        "1800s"
    ));

    // Gemini CLI caps the whole session.
    let gemini = launch.plan(&resolution, AgentSoftware::Gemini);
    let turns = line(&gemini, "max-turns");
    assert_eq!(turns.result, ReportResult::Partial, "{turns:?}");
    assert!(turns.detail.contains("per session"), "{turns:?}");

    // An exec-only flag cannot carry the value in an interactive launch;
    // the value itself is the same.
    let minimax_tui = launch.plan_with(
        &resolution,
        AgentSoftware::MinimaxCode,
        version_of(AgentSoftware::MinimaxCode),
        &interactive,
    );
    let steps = line(&minimax_tui, "max-turns");
    assert_eq!(steps.result, ReportResult::Unsupported, "{steps:?}");
    assert!(steps.detail.contains("interactive launch"), "{steps:?}");
    assert!(!minimax_tui.delivery.launch_args.iter().any(|arg| arg == "--max-steps"));

    // The launch-mode rule: unset passes nothing, an explicit value the
    // native form (Grok's headless `--max-turns` is no longer forced).
    let unset = launch.plan_with(
        &resolve_user("[agent-config]\ntelemetry = true\n"),
        AgentSoftware::Grok,
        version_of(AgentSoftware::Grok),
        &headless,
    );
    assert!(!unset.delivery.launch_args.iter().any(|arg| arg == "--max-turns"));
}

#[test]
fn sac_m11_session_retention_prompt_history_titles() {
    let mut log = TestLog::new("sac_m11_session_retention_prompt_history_titles");
    let resolution = resolve_user(
        "[agent-config]\nsession-retention-days = 14\nprompt-history = false\nsession-titles = false\n",
    );
    let claude = Launch::new().plan(&resolution, AgentSoftware::Claude);
    assert_eq!(
        flag_document(&claude, "--settings")["cleanupPeriodDays"],
        14
    );
    let gemini = Launch::new().plan(&resolution, AgentSoftware::Gemini);
    let system = env_file_document(&gemini, "GEMINI_CLI_SYSTEM_SETTINGS_PATH");
    assert_eq!(system["general"]["sessionRetention"]["maxAge"], "14d");
    let grok = Launch::new().plan(&resolution, AgentSoftware::Grok);
    assert_eq!(
        keyed(&grok, ".grok/config.toml")["storage"]["cleanup_ttl_days"],
        14
    );
    let codex = Launch::new().plan(&resolution, AgentSoftware::Codex);
    log.record("codex", &codex.report);
    assert!(has_pair(
        &codex.delivery.launch_args,
        "-c",
        "history.persistence=\"none\""
    ));
    let agy = Launch::new().plan(&resolution, AgentSoftware::AntiGravity);
    assert_eq!(flag_document(&agy, "--settings")["historySize"], 0);
    let muse = Launch::new().plan(&resolution, AgentSoftware::Muse);
    assert!(has_pair(
        &muse.delivery.launch_args,
        "-c",
        "tui.auto_session_title_enabled=false"
    ));
    // Goose (inverted in the old spec): the measured source has no switch.
    let goose = Launch::new().plan(&resolution, AgentSoftware::Goose);
    log.record("goose", &goose.report);
    let titles = line(&goose, "session-titles");
    assert_eq!(titles.result, ReportResult::Unsupported, "{titles:?}");
    assert!(titles.detail.contains("no naming switch"), "{titles:?}");
    for (plan, name) in [
        (&claude, "session-retention-days"),
        (&gemini, "session-retention-days"),
        (&codex, "prompt-history"),
        (&agy, "prompt-history"),
        (&muse, "session-titles"),
    ] {
        assert_eq!(line(plan, name).result, ReportResult::Delivered, "{name}");
    }
}

#[test]
fn sac_m11_output_style_and_read_other_agents() {
    let mut log = TestLog::new("sac_m11_output_style_and_read_other_agents");
    let resolution = resolve_user(
        r#"
[agent-config]
output-style = "explanatory"

[agent-config.output-styles.terse]
description = "Short answers"
prompt = "Answer in one sentence."

[agent-config.context]
read-other-agents = false
"#,
    );
    let claude = Launch::new().plan(&resolution, AgentSoftware::Claude);
    log.record("claude", &claude.report);
    assert_eq!(
        flag_document(&claude, "--settings")["outputStyle"],
        "Explanatory"
    );
    let style = file_text(&claude, ".claude/output-styles/terse.md");
    assert!(style.contains("description: Short answers"), "{style}");
    assert!(style.contains("Answer in one sentence."), "{style}");
    let qwen = Launch::new().plan(&resolution, AgentSoftware::Qwen);
    assert_eq!(
        keyed(&qwen, ".qwen/settings.json")["general"]["outputStyle"],
        "Explanatory"
    );
    assert_eq!(
        line(&qwen, "output-styles.terse").result,
        ReportResult::Unsupported
    );

    let muse = Launch::new().plan(&resolution, AgentSoftware::Muse);
    assert!(has_pair(
        &muse.delivery.launch_args,
        "-c",
        "context.foreign_personal_rules=false"
    ));
    assert!(has_pair(
        &muse.delivery.launch_args,
        "-c",
        "context.foreign_personal_skills=false"
    ));
    let opencode = Launch::new().plan(&resolution, AgentSoftware::Opencode);
    assert_eq!(
        env_value(&opencode, "OPENCODE_DISABLE_CLAUDE_CODE"),
        Some("1")
    );
    let amp = Launch::new().plan(&resolution, AgentSoftware::Amp);
    let read = line(&amp, "context.read-other-agents");
    assert_eq!(read.result, ReportResult::Partial, "{read:?}");
    assert!(read.detail.contains("skills only"), "{read:?}");
    for plan in [&muse, &opencode] {
        assert_eq!(
            line(plan, "context.read-other-agents").result,
            ReportResult::Delivered
        );
    }
    // The launch-mode rule: unset, Muse gets no foreign-context override.
    let unset = Launch::new().plan(
        &resolve_user("[agent-config]\ntelemetry = true\n"),
        AgentSoftware::Muse,
    );
    assert!(!unset.delivery.launch_args.iter().any(|arg| arg.contains("foreign_personal")));
}

// ---------------------------------------------------------------------------
// Tools and shell
// ---------------------------------------------------------------------------

#[test]
fn sac_m11_disabled_tools_and_fallback_to_deny() {
    let mut log = TestLog::new("sac_m11_disabled_tools_and_fallback_to_deny");
    let resolution = resolve_user("[agent-config]\ndisabled-tools = [\"web-fetch\"]\n");
    let claude = Launch::new().plan(&resolution, AgentSoftware::Claude);
    assert!(has_pair(
        &claude.delivery.launch_args,
        "--disallowedTools",
        "WebFetch"
    ));
    let copilot = Launch::new().plan(&resolution, AgentSoftware::Copilot);
    assert!(has_pair(
        &copilot.delivery.launch_args,
        "--excluded-tools",
        "web_fetch"
    ));
    let amp = Launch::new().plan(&resolution, AgentSoftware::Amp);
    let settings = file_text(&amp, "amp-settings.json");
    assert!(settings.contains("builtin:read_web_page"), "{settings}");
    let gemini = Launch::new().plan(&resolution, AgentSoftware::Gemini);
    let system = env_file_document(&gemini, "GEMINI_CLI_SYSTEM_SETTINGS_PATH");
    assert_eq!(system["tools"]["exclude"], serde_json::json!(["web_fetch"]));
    for plan in [&claude, &copilot, &amp, &gemini] {
        assert_eq!(
            line(plan, "disabled-tools web-fetch").result,
            ReportResult::Delivered
        );
    }
    // Grok Build removes it with `--disallowed-tools`, spelled `web_fetch`
    // (Grok 1.0.77's embedded documentation).
    let grok = Launch::new().plan(&resolution, AgentSoftware::Grok);
    log.record("grok", &grok.report);
    assert!(has_pair(
        &grok.delivery.launch_args,
        "--disallowed-tools",
        "web_fetch"
    ));
    assert_eq!(
        line(&grok, "disabled-tools web-fetch").result,
        ReportResult::Delivered
    );
    // Elsewhere the removal falls back to a bare `deny` rule, which SAC-M6's
    // permission emitter decides and delivers in the agent's rule form:
    // OpenCode's `permission`, partial (offered, refused).
    let opencode = Launch::new().plan(&resolution, AgentSoftware::Opencode);
    log.record("opencode", &opencode.report);
    let fetch = line(&opencode, "disabled-tools web-fetch");
    assert_eq!(fetch.result, ReportResult::Partial, "{fetch:?}");
    assert!(fetch.detail.starts_with("offered, refused"), "{fetch:?}");
    let permission = opencode
        .delivery
        .permissions
        .as_ref()
        .and_then(|permissions| permissions.setting("permission"))
        .expect("the permission emitter delivers OpenCode's `permission`");
    let permission: Value = serde_json::from_str(permission).expect("JSON");
    assert_eq!(permission["webfetch"], "deny", "{permission}");
    assert_eq!(
        opencode
            .report
            .lines
            .iter()
            .filter(|line| line.name == "disabled-tools web-fetch")
            .count(),
        1,
        "one line, from the permission emitter"
    );
    // Codex, Muse, Qwen Code, Goose and the Cursor CLI take the same
    // fallback; SAC-M6's facet decides that none of them can express a bare
    // `deny` rule for a tool they have (Codex's rules match shell command
    // prefixes only; the others' permission rules are unverified), so each
    // line says so and is a weakening, never wider and never silently
    // dropped.
    let shell = resolve_user("[agent-config]\ndisabled-tools = [\"shell\"]\n");
    for agent in [
        AgentSoftware::Codex,
        AgentSoftware::Muse,
        AgentSoftware::Qwen,
        AgentSoftware::Goose,
        AgentSoftware::CursorCli,
    ] {
        let plan = Launch::new().plan(&shell, agent);
        let removed = line(&plan, "disabled-tools shell");
        log.record(agent.cli_arg(), removed);
        assert_eq!(
            removed.result,
            ReportResult::Unsupported,
            "{agent:?}: {removed:?}"
        );
        assert!(
            removed.detail.starts_with("weakening: the bare `deny` rule shell"),
            "{agent:?}: {removed:?}"
        );
        assert!(plan.delivery.permissions.is_none(), "{agent:?}");
    }
    // ZCode is never run: unverified.
    let zcode = Launch::new().plan(&resolution, AgentSoftware::Zcode);
    assert!(line(&zcode, "disabled-tools web-fetch").detail.starts_with("unverified:"));
}

#[test]
fn sac_m11_subagent_web_ask_user_switches() {
    let mut log = TestLog::new("sac_m11_subagent_web_ask_user_switches");
    let resolution = resolve_user(
        "[agent-config]\nsubagent-delegation = false\nweb-search = false\nweb-fetch = false\nask-user = false\n",
    );
    // Claude Code: one `--disallowedTools` carrying every removed tool.
    let claude = Launch::new().plan(&resolution, AgentSoftware::Claude);
    log.record("claude", &claude.delivery);
    let flags: Vec<&String> = claude
        .delivery
        .launch_args
        .iter()
        .filter(|arg| *arg == "--disallowedTools")
        .collect();
    assert_eq!(flags.len(), 1, "{:?}", claude.delivery.launch_args);
    assert!(has_pair(
        &claude.delivery.launch_args,
        "--disallowedTools",
        "AskUserQuestion,Agent,WebSearch,WebFetch"
    ));
    // Native switches.
    let codex = Launch::new().plan(&resolution, AgentSoftware::Codex);
    for pair in [
        "features.multi_agent=false",
        "web_search=\"disabled\"",
        "tools.experimental_request_user_input.enabled=false",
    ] {
        assert!(has_pair(&codex.delivery.launch_args, "-c", pair), "{pair}");
    }
    assert_eq!(line(&codex, "web-fetch").result, ReportResult::Unsupported);
    let grok = Launch::new().plan(&resolution, AgentSoftware::Grok);
    assert!(grok.delivery.launch_args.iter().any(|arg| arg == "--no-subagents"));
    let config = keyed(&grok, ".grok/config.toml");
    assert_eq!(config["disable_web_search"], true);
    assert_eq!(config["features"]["web_fetch"], false);
    assert_eq!(config["features"]["ask_user_question"], false);
    let muse = Launch::new().plan(&resolution, AgentSoftware::Muse);
    assert!(has_pair(
        &muse.delivery.launch_args,
        "-c",
        "run.subagent_delegation_mode=\"off\""
    ));
    assert!(
        muse.delivery
            .launch_args
            .iter()
            .any(|arg| arg == "--disable-request-user-input")
    );
    let gemini = Launch::new().plan(&resolution, AgentSoftware::Gemini);
    let system = env_file_document(&gemini, "GEMINI_CLI_SYSTEM_SETTINGS_PATH");
    assert_eq!(system["experimental"]["enableAgents"], false);
    assert_eq!(
        system["tools"]["exclude"],
        serde_json::json!(["ask_user", "google_web_search", "web_fetch"])
    );
    let copilot = Launch::new().plan(&resolution, AgentSoftware::Copilot);
    assert!(has_pair(
        &copilot.delivery.launch_args,
        "--excluded-tools",
        "task"
    ));
    assert!(copilot.delivery.launch_args.iter().any(|arg| arg == "--no-ask-user"));
    // The launch-mode rule: unset, Grok gets no `--no-subagents`.
    let unset = Launch::new().plan(
        &resolve_user("[agent-config]\ntelemetry = true\n"),
        AgentSoftware::Grok,
    );
    assert!(!unset.delivery.launch_args.iter().any(|arg| arg == "--no-subagents"));
    let explicit = Launch::new().plan(
        &resolve_user("[agent-config]\nsubagent-delegation = true\n"),
        AgentSoftware::Grok,
    );
    assert!(!explicit.delivery.launch_args.iter().any(|arg| arg == "--no-subagents"));
}

#[test]
fn sac_m11_shell_and_tool_environment_consent() {
    let mut log = TestLog::new("sac_m11_shell_and_tool_environment_consent");
    const SHELL: &str = r#"
[agent-config]
shell = "/bin/zsh"
shell-timeout-secs = 90

[agent-config.tool-environment]
inherit = "core"
exclude = ["AWS_*", "GITHUB_TOKEN"]
"#;
    let resolution = resolve_user(SHELL);
    let opencode = Launch::new().plan(&resolution, AgentSoftware::Opencode);
    assert_eq!(
        env_file_document(&opencode, "OPENCODE_CONFIG")["shell"],
        "/bin/zsh"
    );
    let goose = Launch::new().plan(&resolution, AgentSoftware::Goose);
    assert_eq!(env_value(&goose, "GOOSE_SHELL"), Some("/bin/zsh"));
    let claude = Launch::new().plan(&resolution, AgentSoftware::Claude);
    log.record("claude", &claude.report);
    assert_eq!(env_value(&claude, "CLAUDE_CODE_SHELL"), Some("/bin/zsh"));
    assert_eq!(env_value(&claude, "BASH_DEFAULT_TIMEOUT_MS"), Some("90000"));
    let fish = Launch::new().plan(
        &resolve_user("[agent-config]\nshell = \"/usr/bin/fish\"\n"),
        AgentSoftware::Claude,
    );
    assert_eq!(line(&fish, "shell").result, ReportResult::Unsupported);
    let grok = Launch::new().plan(&resolution, AgentSoftware::Grok);
    assert_eq!(
        keyed(&grok, ".grok/config.toml")["toolset"]["bash"]["timeout_secs"],
        90
    );
    assert_eq!(
        keyed(&grok, ".grok/config.toml")["shell_environment_policy"]["inherit"],
        "core"
    );
    let codex = Launch::new().plan(&resolution, AgentSoftware::Codex);
    log.record("codex", &codex.delivery);
    assert!(has_pair(
        &codex.delivery.launch_args,
        "-c",
        "shell_environment_policy.inherit=\"core\""
    ));
    assert!(has_pair(
        &codex.delivery.launch_args,
        "-c",
        "shell_environment_policy.exclude=[\"AWS_*\",\"GITHUB_TOKEN\"]"
    ));
    // Exact names only: the glob is lost, the name delivered.
    let gemini = Launch::new().plan(&resolution, AgentSoftware::Gemini);
    let exclude = line(&gemini, "tool-environment.exclude");
    assert_eq!(exclude.result, ReportResult::Partial, "{exclude:?}");
    assert!(exclude.detail.contains("AWS_*"), "{exclude:?}");
    let system = env_file_document(&gemini, "GEMINI_CLI_SYSTEM_SETTINGS_PATH");
    assert_eq!(
        system["security"]["environmentVariableRedaction"]["blocked"],
        serde_json::json!(["GITHUB_TOKEN"])
    );
    let copilot = Launch::new().plan(&resolution, AgentSoftware::Copilot);
    assert!(has_pair(
        &copilot.delivery.launch_args,
        "--secret-env-vars",
        "GITHUB_TOKEN"
    ));

    // From a repository layer, `shell` and `tool-environment` are withheld
    // until consented.
    let from_repo = resolve(&[repo(SHELL)], &HashSet::new());
    let withheld = withheld_keys(&from_repo);
    assert!(
        withheld.contains(&"agent-config.shell".to_string()),
        "{withheld:?}"
    );
    assert!(
        withheld.contains(&"agent-config.tool-environment".to_string()),
        "{withheld:?}"
    );
    assert!(from_repo.shell.is_none() && from_repo.tool_environment.inherit.is_none());
    // `shell-timeout-secs` is an ordinary preference.
    assert_eq!(
        from_repo.shell_timeout_secs.as_ref().map(|v| v.value),
        Some(90)
    );
    let mut consent = consent_for(&from_repo, "agent-config.shell");
    consent.extend(consent_for(&from_repo, "agent-config.tool-environment"));
    let consented = resolve(&[repo(SHELL)], &consent);
    assert_eq!(
        consented.shell.as_ref().map(|v| v.value.as_str()),
        Some("/bin/zsh")
    );
    assert!(consented.tool_environment.exclude.is_some());
    // A changed value is a new question.
    let changed = resolve(&[repo(&SHELL.replace("/bin/zsh", "/bin/bash"))], &consent);
    assert!(changed.shell.is_none());
}

#[test]
fn sac_m11_additional_directories_consent() {
    let mut log = TestLog::new("sac_m11_additional_directories_consent");
    const DIRS: &str =
        "[agent-config]\nadditional-directories = [\"/opt/shared\", \"/srv/data\"]\n";
    let resolution = resolve_user(DIRS);
    let claude = Launch::new().plan(&resolution, AgentSoftware::Claude);
    log.record("claude", &claude.report);
    assert_eq!(
        flag_document(&claude, "--settings")["permissions"]["additionalDirectories"],
        serde_json::json!(["/opt/shared", "/srv/data"])
    );
    let gemini = Launch::new().plan(&resolution, AgentSoftware::Gemini);
    assert_eq!(
        env_file_document(&gemini, "GEMINI_CLI_SYSTEM_SETTINGS_PATH")["context"]["includeDirectories"],
        serde_json::json!(["/opt/shared", "/srv/data"])
    );
    let qwen = Launch::new().plan(&resolution, AgentSoftware::Qwen);
    assert_eq!(
        keyed(&qwen, ".qwen/settings.json")["context"]["includeDirectories"],
        serde_json::json!(["/opt/shared", "/srv/data"])
    );
    for agent in [
        AgentSoftware::Copilot,
        AgentSoftware::AntiGravity,
        AgentSoftware::Codex,
    ] {
        let plan = Launch::new().plan(&resolution, agent);
        assert!(
            has_pair(&plan.delivery.launch_args, "--add-dir", "/opt/shared"),
            "{agent:?}"
        );
        assert!(
            has_pair(&plan.delivery.launch_args, "--add-dir", "/srv/data"),
            "{agent:?}"
        );
    }
    // A repository layer's entry needs consent per path.
    let from_repo = resolve(&[repo(DIRS)], &HashSet::new());
    assert_eq!(
        from_repo
            .withheld()
            .filter(|value| value.item == "agent-config.additional-directories")
            .count(),
        2
    );
    let one: HashSet<ConsentQuery> = from_repo
        .consent_candidates
        .iter()
        .filter(|query| query.text == "/srv/data")
        .cloned()
        .collect();
    let consented = resolve(&[repo(DIRS)], &one);
    let paths: Vec<&str> =
        consented.additional_directories.iter().map(|v| v.value.as_str()).collect();
    assert_eq!(paths, ["/srv/data"]);
}

#[test]
fn sac_m11_dangerous_command_guard_monotonic() {
    let mut log = TestLog::new("sac_m11_dangerous_command_guard_monotonic");
    // `false` from a repository layer needs consent; `true` narrows.
    let off = resolve(
        &[repo("[agent-config]\ndangerous-command-guard = false\n")],
        &HashSet::new(),
    );
    assert_eq!(
        withheld_keys(&off),
        ["agent-config.dangerous-command-guard"]
    );
    assert!(off.dangerous_command_guard.is_none());
    let on = resolve(
        &[repo("[agent-config]\ndangerous-command-guard = true\n")],
        &HashSet::new(),
    );
    assert!(withheld_keys(&on).is_empty());
    assert_eq!(
        on.dangerous_command_guard.as_ref().map(|v| v.value),
        Some(true)
    );
    let consent = consent_for(&off, "agent-config.dangerous-command-guard");
    let consented = resolve(
        &[repo("[agent-config]\ndangerous-command-guard = false\n")],
        &consent,
    );
    assert_eq!(
        consented.dangerous_command_guard.as_ref().map(|v| v.value),
        Some(false)
    );
    // No launcher agent hosts it (Kimi Code has the switch and Crush the
    // list, but neither has a launcher): every line says why.
    let resolution = resolve_user("[agent-config]\ndangerous-command-guard = false\n");
    for (agent, _) in AGENTS {
        let plan = Launch::new().plan(&resolution, *agent);
        let guard = line(&plan, "dangerous-command-guard");
        log.record(agent.cli_arg(), guard);
        assert_eq!(guard.result, ReportResult::Unsupported, "{agent:?}");
    }
}

// ---------------------------------------------------------------------------
// Per-agent model keys and the terminal presentation
// ---------------------------------------------------------------------------

#[test]
fn sac_m11_fallback_secondary_models_keymap() {
    let mut log = TestLog::new("sac_m11_fallback_secondary_models_keymap");
    let resolution = resolve_user(
        r#"
[agent-config.agents.claude]
fallback-models = ["sonnet", "haiku"]

[agent-config.agents.qwen]
fallback-models = ["qwen3-coder-plus", "qwen3-coder-flash"]
secondary-model = "qwen3-coder-flash"

[agent-config.agents.opencode]
secondary-model = "anthropic/claude-haiku-4-5"

[agent-config.agents.opencode.keymap]
editor_open = "ctrl+e"

[agent-config.agents.codex.keymap.chat]
submit = "ctrl-enter"
"#,
    );
    let claude = Launch::new().plan(&resolution, AgentSoftware::Claude);
    log.record("claude", &claude.report);
    assert_eq!(
        flag_document(&claude, "--settings")["fallbackModel"],
        serde_json::json!(["sonnet", "haiku"])
    );
    assert_eq!(
        line(&claude, "agents.qwen.fallback-models").result,
        ReportResult::Ignored
    );
    let qwen = Launch::new().plan(&resolution, AgentSoftware::Qwen);
    let settings = keyed(&qwen, ".qwen/settings.json");
    assert_eq!(
        settings["modelFallbacks"],
        "qwen3-coder-plus,qwen3-coder-flash"
    );
    assert_eq!(settings["fastModel"], "qwen3-coder-flash");
    let opencode = Launch::new().plan(&resolution, AgentSoftware::Opencode);
    assert_eq!(
        env_file_document(&opencode, "OPENCODE_CONFIG")["small_model"],
        "anthropic/claude-haiku-4-5"
    );
    assert_eq!(
        env_file_document(&opencode, "OPENCODE_TUI_CONFIG")["keybinds"]["editor_open"],
        "ctrl+e"
    );
    let codex = Launch::new().plan(&resolution, AgentSoftware::Codex);
    assert!(has_pair(
        &codex.delivery.launch_args,
        "-c",
        "tui.keymap={\"chat\" = {\"submit\" = \"ctrl-enter\"}}"
    ));
    for (plan, name) in [
        (&claude, "agents.claude.fallback-models"),
        (&qwen, "agents.qwen.secondary-model"),
        (&opencode, "agents.opencode.keymap"),
        (&codex, "agents.codex.keymap"),
    ] {
        assert_eq!(line(plan, name).result, ReportResult::Delivered, "{name}");
    }
    // The shared form of these keys does not exist: the layer is refused.
    for shared in [
        "fallback-models = [\"a\"]",
        "secondary-model = \"a\"",
        "keymap = { a = \"b\" }",
    ] {
        let rejected = resolve_agent_config(
            &[user(&format!("[agent-config]\n{shared}\n"))],
            SessionPolicy::UNRESTRICTED,
            &NoConsent,
        );
        assert!(!rejected.faults.is_empty(), "{shared} is rejected");
    }
    let too_many = resolve_agent_config(
        &[user(
            "[agent-config.agents.claude]\nfallback-models = [\"a\", \"b\", \"c\", \"d\"]\n",
        )],
        SessionPolicy::UNRESTRICTED,
        &NoConsent,
    );
    assert!(too_many.faults.iter().any(|fault| fault.key.ends_with("fallback-models")));
}

const UI: &str = r#"
[agent-config.ui]
vim-mode = true
editor = ["code", "--wait"]
screen = "fullscreen"
show-thinking = false
transcript-detail = "high"
show-costs = true
tips = false
"#;

#[test]
fn sac_m11_ui_keys_user_layers_only() {
    let mut log = TestLog::new("sac_m11_ui_keys_user_layers_only");
    let resolution = resolve_user(UI);
    let claude = Launch::new().plan(&resolution, AgentSoftware::Claude);
    log.record("claude", &claude.report);
    let settings = flag_document(&claude, "--settings");
    assert_eq!(settings["editorMode"], "vim");
    assert_eq!(settings["tui"], "fullscreen");
    assert_eq!(settings["showThinkingSummaries"], false);
    assert_eq!(settings["viewMode"], "verbose");
    assert_eq!(settings["spinnerTipsEnabled"], false);
    let amp = Launch::new().plan(&resolution, AgentSoftware::Amp);
    assert!(file_text(&amp, "amp-settings.json").contains("\"amp.showCosts\": true"));
    let goose = Launch::new().plan(&resolution, AgentSoftware::Goose);
    assert_eq!(
        env_value(&goose, "GOOSE_PROMPT_EDITOR"),
        Some("code --wait")
    );
    assert_eq!(env_value(&goose, "GOOSE_CLI_SHOW_COST"), Some("true"));
    let agy = Launch::new().plan(&resolution, AgentSoftware::AntiGravity);
    assert_eq!(flag_document(&agy, "--settings")["editor"], "code --wait");
    assert_eq!(line(&agy, "ui.editor").result, ReportResult::Partial);

    // `fullscreen` is launcher-owned for Codex and Grok Build.
    for agent in [AgentSoftware::Codex, AgentSoftware::Grok] {
        let plan = Launch::new().plan(&resolution, agent);
        log.record(agent.cli_arg(), &plan.report);
        let screen = line(&plan, "ui.screen");
        assert_eq!(
            screen.result,
            ReportResult::Ignored,
            "{agent:?}: {screen:?}"
        );
        assert!(screen.detail.contains("launcher-owned"), "{screen:?}");
    }
    let codex = Launch::new().plan(&resolution, AgentSoftware::Codex);
    assert!(has_pair(
        &codex.delivery.launch_args,
        "-c",
        "tui.vim_mode_default=true"
    ));
    assert!(has_pair(
        &codex.delivery.launch_args,
        "-c",
        "hide_agent_reasoning=true"
    ));

    // From a repository layer every one is ignored.
    let from_repo = resolve(&[repo(UI)], &HashSet::new());
    assert!(from_repo.ui.vim_mode.is_none() && from_repo.ui.screen.is_none());
    let ignored: Vec<&str> = from_repo.ignored.iter().map(|value| value.key.as_str()).collect();
    for field in [
        "vim-mode",
        "editor",
        "screen",
        "show-thinking",
        "transcript-detail",
        "show-costs",
        "tips",
    ] {
        assert!(
            ignored.contains(&format!("agent-config.ui.{field}").as_str()),
            "{field}"
        );
    }
    let plan = Launch::new().plan(&from_repo, AgentSoftware::Claude);
    let vim = plan
        .report
        .lines
        .iter()
        .find(|line| line.key == "agent-config.ui.vim-mode")
        .expect("a line for the ignored value");
    assert_eq!(vim.result, ReportResult::Ignored);
    assert_eq!(vim.detail, "ignored: not a user layer");
    // The keymap too.
    let keymap = resolve(
        &[repo(
            "[agent-config.agents.codex.keymap]\nquit = \"ctrl-q\"\n",
        )],
        &HashSet::new(),
    );
    assert!(
        keymap
            .agents
            .get("codex")
            .and_then(|settings| settings.keymap.as_ref())
            .is_none()
    );
}

// ---------------------------------------------------------------------------
// Goldens
// ---------------------------------------------------------------------------

/// Every promoted key, from one user layer.
const ALL_PROMOTED: &str = r#"
[agent-config]
checkpointing = false
context-window = 200000
max-turns = 8
headless-timeout = "20m"
session-retention-days = 21
prompt-history = false
session-titles = false
ask-user = false
output-style = "explanatory"
disabled-tools = ["web-fetch"]
subagent-delegation = false
web-search = false
shell = "/bin/bash"
shell-timeout-secs = 120
additional-directories = ["/opt/shared"]
dangerous-command-guard = true

[agent-config.compaction]
auto = true
threshold = 0.75

[agent-config.context]
read-other-agents = false

[agent-config.tool-environment]
inherit = "core"
exclude = ["GITHUB_TOKEN"]

[agent-config.agent-sandbox]
enabled = true
filesystem = "workspace-write"
network = "allow-list"
allowed-domains = ["crates.io"]
denied-paths = ["**/.env"]

[agent-config.lsp]
enabled = true

[agent-config.lsp.servers.rust-analyzer]
command = ["rust-analyzer"]
languages = { ".rs" = "rust" }

[agent-config.ui]
vim-mode = true
screen = "inline"
show-thinking = true
transcript-detail = "medium"
show-costs = true
tips = false
"#;

fn render(launch: &Launch, plan: &AgentConfigPlan) -> String {
    let mut out = String::from("launch arguments:\n");
    for arg in &plan.delivery.launch_args {
        out.push_str(&format!("  {}\n", launch.neutral(arg)));
    }
    out.push_str("environment:\n");
    for (name, value) in &plan.delivery.env {
        out.push_str(&format!("  {name}={}\n", launch.neutral(value)));
    }
    out.push_str("files:\n");
    for file in &plan.delivery.files {
        out.push_str(&format!(
            "  -- {} ({:?})\n",
            launch.neutral(&file.path.display().to_string()),
            file.rule
        ));
        for text in String::from_utf8_lossy(&file.contents).lines() {
            out.push_str(&format!("     {}\n", launch.neutral(text)));
        }
    }
    out.push_str("managed-home settings merged key by key:\n");
    for keyed in &plan.delivery.keyed_files {
        out.push_str(&format!(
            "  -- {} ({:?})\n     {}\n",
            launch.neutral(&keyed.path.display().to_string()),
            keyed.format,
            launch.neutral(&keyed.values.to_string())
        ));
    }
    out.push_str("report:\n");
    for line in &plan.report.lines {
        out.push_str(&format!(
            "  {} | {} | {}{}\n",
            line.name,
            line.result.id(),
            launch.neutral(&line.detail),
            if line.required { " [required]" } else { "" }
        ));
    }
    out
}

/// One user layer setting every promoted key becomes, for each terminal
/// launcher, exactly the recorded arguments, variables, files and report
/// lines (golden files, one per agent).
#[test]
fn sac_m11_promoted_goldens_per_agent() {
    let mut log = TestLog::new("sac_m11_promoted_goldens_per_agent");
    for name in [
        "GEMINI_CLI_SYSTEM_SETTINGS_PATH",
        "GEMINI_CLI_SYSTEM_DEFAULTS_PATH",
        "OPENCODE_CONFIG",
        "OPENCODE_TUI_CONFIG",
    ] {
        assert!(
            std::env::var_os(name).is_none(),
            "{name} is set in the test environment"
        );
    }
    let resolution = resolve_user(ALL_PROMOTED);
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/agent_config/promoted");
    for (agent, version) in AGENTS {
        let launch = Launch::new();
        let plan = launch.plan_with(
            &resolution,
            *agent,
            *version,
            &LaunchFacts {
                non_interactive: Some(true),
                ..LaunchFacts::default()
            },
        );
        let actual = render(&launch, &plan);
        let path = dir.join(format!("{}.txt.golden", agent.cli_arg()));
        if std::env::var_os("AH_UPDATE_GOLDEN").is_some() {
            fs::create_dir_all(&dir).expect("golden dir");
            fs::write(&path, &actual).expect("write golden");
            continue;
        }
        let expected = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("golden file {}: {error}", path.display()));
        log.record(agent.cli_arg(), &actual);
        assert_eq!(actual, expected, "the plan differs from {}", path.display());
    }
}

// ---------------------------------------------------------------------------
// The launch carries what the report delivers
// ---------------------------------------------------------------------------
//
// A line the report calls delivered through a launch argument must be on the
// agent's command line
// (`issues/2026-12-10-the-cursor-cli-and-minimax-code-launchers-drop-the-agent-config-launch-arguments-the-report-calls-delivered.org`).
// These tests plan with the real translator, hand the plan's arguments to the
// real launcher the way `ah` does (`AgentLaunchConfig::agent_config_args`,
// `ah-cli`'s `apply_to_launch`), and read the command the launcher builds;
// nothing is started.

/// The prompt every launch below carries, last on its command line.
const PROMPT: &str = "fix the failing test";

/// An argument of the operator's (`ah <agent> … -- ARGS`), which the
/// launchers place after the agent-config arguments.
const OPERATOR_ARG: &str = "--operator-argument";

/// The command a launcher built: its arguments, and the names of the
/// variables it sets or removes. The values are left out: a launcher may hand
/// the agent a credential from the environment, and these tests print what
/// they capture.
#[derive(Debug)]
struct Built {
    argv: Vec<String>,
    env: Vec<String>,
}

impl Built {
    fn of(command: &tokio::process::Command) -> Self {
        let command = command.as_std();
        Self {
            argv: command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect(),
            env: command
                .get_envs()
                .map(|(name, _)| name.to_string_lossy().into_owned())
                .collect(),
        }
    }

    /// The JSON documents of the command's `--settings` arguments.
    fn settings_documents(&self) -> Vec<Value> {
        self.argv
            .windows(2)
            .filter(|pair| pair[0] == "--settings" && pair[1].starts_with('{'))
            .map(|pair| serde_json::from_str(&pair[1]).expect("a JSON --settings document"))
            .collect()
    }
}

/// The launch configuration `ah` hands the adapter once the plan is made:
/// `launch`'s managed home and workspace, the operator's argument, the
/// prompt, and the plan's rule-1 arguments.
fn launch_config(
    launch: &Launch,
    plan: &AgentConfigPlan,
    interactive: bool,
) -> ah_agents::AgentLaunchConfig {
    let home = match &launch.context.home {
        AgentHome::Managed(path) | AgentHome::Host(path) => path.clone(),
    };
    fs::create_dir_all(&home).expect("create the managed home");
    let mut config = ah_agents::AgentLaunchConfig::new(&home)
        .working_dir(&launch.context.workspace)
        .copy_credentials(false)
        .interactive(interactive)
        .output_config(ah_domain_types::AgentOutputConfig {
            output_format: ah_domain_types::OutputFormat::Text,
            agent_ui_style: ah_domain_types::AgentUiStyle::Native,
            non_interactive: !interactive,
        })
        .prompt(PROMPT);
    config.passthrough_args = vec![OPERATOR_ARG.to_string()];
    config.agent_config_args = plan.launch_args().to_vec();
    config
}

/// The facts of a launch in the given mode, as `ah` reports them to the
/// translator.
fn launch_facts(interactive: bool) -> LaunchFacts {
    LaunchFacts {
        non_interactive: Some(!interactive),
        ..LaunchFacts::default()
    }
}

/// `argv` holds the plan's arguments `planned` as one run, in their order,
/// after the launcher's own and before the operator's argument and the
/// prompt.
#[track_caller]
fn assert_carries_planned_arguments(built: &Built, planned: &[String]) {
    let argv = &built.argv;
    assert!(!planned.is_empty(), "the plan has arguments to deliver");
    let at =
        argv.windows(planned.len())
            .position(|window| window == planned)
            .unwrap_or_else(|| {
                panic!("the planned arguments {planned:?} are not on the command line {argv:?}")
            });
    let operator = argv
        .iter()
        .position(|arg| arg == OPERATOR_ARG)
        .unwrap_or_else(|| panic!("the operator's argument is not in {argv:?}"));
    let prompt = argv
        .iter()
        .rposition(|arg| arg == PROMPT)
        .unwrap_or_else(|| panic!("the prompt is not in {argv:?}"));
    assert!(
        at + planned.len() <= operator && operator < prompt,
        "the planned arguments come before the operator's and the prompt: {argv:?}"
    );
}

/// Cursor CLI's own sandbox is the launch argument `--sandbox
/// enabled|disabled` (`Agent-Sandbox.md` § Native forms) and its additional
/// directories are `--add-dir`: the report calls both delivered, so the real
/// launcher's command carries them, before the operator's arguments and the
/// prompt.
#[tokio::test]
async fn sac_m11_agent_config_sandbox_reaches_the_cursor_cli_launch() {
    use ah_agents::AgentExecutor as _;
    let mut log = TestLog::new("sac_m11_agent_config_sandbox_reaches_the_cursor_cli_launch");
    for (enabled, mode) in [(true, "enabled"), (false, "disabled")] {
        let resolution = resolve_user(&format!(
            "[agent-config]\nadditional-directories = [\"/opt/shared\"]\n\n\
             [agent-config.agent-sandbox]\nenabled = {enabled}\n"
        ));
        let launch = Launch::new();
        let plan = launch.plan(&resolution, AgentSoftware::CursorCli);
        log.record(&format!("enabled = {enabled}: report"), &plan.report);
        let sandbox = line(&plan, "agent-sandbox.enabled");
        assert_eq!(sandbox.result, ReportResult::Delivered, "{sandbox:?}");
        assert!(sandbox.detail.contains("--sandbox"), "{sandbox:?}");
        assert_eq!(
            line(&plan, "additional-directories /opt/shared").result,
            ReportResult::Delivered
        );
        let planned = plan.launch_args();
        assert!(has_pair(planned, "--sandbox", mode), "{planned:?}");
        assert!(has_pair(planned, "--add-dir", "/opt/shared"), "{planned:?}");

        let command = ah_agents::cursor::CursorAgent::new()
            .prepare_launch(launch_config(&launch, &plan, false))
            .await
            .expect("prepare the Cursor CLI launch");
        let built = Built::of(&command);
        log.record(&format!("enabled = {enabled}: command"), &built);
        assert!(has_pair(&built.argv, "--sandbox", mode), "{built:?}");
        assert_carries_planned_arguments(&built, planned);
    }
}

/// MiniMax Code takes `max-turns` and `headless-timeout` as the `mcode exec`
/// flags `--max-steps` and `--timeout`, and `ui.screen` as the TUI's
/// `--tui-mode` (`config_facet::promoted`): in each launch mode the real
/// launcher's command carries the flags the plan delivers in that mode, and
/// none of the other mode's.
#[tokio::test]
async fn sac_m11_agent_config_args_reach_the_minimax_code_launch() {
    use ah_agents::AgentExecutor as _;
    let mut log = TestLog::new("sac_m11_agent_config_args_reach_the_minimax_code_launch");
    let resolution = resolve_user(
        "[agent-config]\nmax-turns = 5\nheadless-timeout = \"30m\"\n\n\
         [agent-config.ui]\nscreen = \"fullscreen\"\n",
    );
    for interactive in [false, true] {
        let launch = Launch::new();
        let plan = launch.plan_with(
            &resolution,
            AgentSoftware::MinimaxCode,
            version_of(AgentSoftware::MinimaxCode),
            &launch_facts(interactive),
        );
        log.record(
            &format!("interactive = {interactive}: report"),
            &plan.report,
        );
        let command = ah_agents::minimax_code::MinimaxCodeAgent::with_binary("mcode")
            .prepare_launch(launch_config(&launch, &plan, interactive))
            .await
            .expect("prepare the MiniMax Code launch");
        let built = Built::of(&command);
        log.record(&format!("interactive = {interactive}: command"), &built);
        let planned = plan.launch_args();
        if interactive {
            assert_ne!(built.argv.first().map(String::as_str), Some("exec"));
            assert_eq!(line(&plan, "ui.screen").result, ReportResult::Delivered);
            assert!(has_pair(planned, "--tui-mode", "fullscreen"), "{planned:?}");
            assert!(
                has_pair(&built.argv, "--tui-mode", "fullscreen"),
                "{built:?}"
            );
            for exec_only in ["--max-steps", "--timeout"] {
                assert!(!built.argv.iter().any(|arg| arg == exec_only), "{built:?}");
            }
        } else {
            assert_eq!(built.argv.first().map(String::as_str), Some("exec"));
            assert!(line(&plan, "max-turns").result.reached_agent());
            assert_eq!(
                line(&plan, "headless-timeout").result,
                ReportResult::Delivered
            );
            assert!(has_pair(planned, "--max-steps", "5"), "{planned:?}");
            assert!(has_pair(planned, "--timeout", "1800s"), "{planned:?}");
            assert!(has_pair(&built.argv, "--max-steps", "5"), "{built:?}");
            assert!(has_pair(&built.argv, "--timeout", "1800s"), "{built:?}");
            assert!(
                !built.argv.iter().any(|arg| arg == "--tui-mode"),
                "{built:?}"
            );
        }
        assert_carries_planned_arguments(&built, planned);
    }
}

/// MiniMax Code reads its own sandbox only from its runtime settings, whose
/// session-private location is not known (`Agent-Sandbox.md` § Native
/// forms), so no field reaches the agent. A narrowing field is then a
/// weakening, never delivered: `unsupported` with that word, and with
/// `strict = true` the line is required, so the launch fails
/// (§ Translation). A field that only loosens (`enabled = false`) leaves the
/// agent stricter than asked: `unsupported`, never a weakening. Nothing of
/// the table reaches the command.
#[tokio::test]
async fn sac_m11_agent_config_sandbox_lost_by_minimax_code_is_a_weakening() {
    use ah_agents::AgentExecutor as _;
    let mut log = TestLog::new("sac_m11_agent_config_sandbox_lost_by_minimax_code_is_a_weakening");
    for strict in [false, true] {
        let resolution = resolve_user(&format!(
            "[agent-config.agent-sandbox]\nenabled = true\nfilesystem = \"read-only\"\n\
             strict = {strict}\n"
        ));
        let launch = Launch::new();
        let plan = launch.plan(&resolution, AgentSoftware::MinimaxCode);
        log.record(&format!("strict = {strict}: report"), &plan.report);
        for field in ["enabled", "filesystem"] {
            let lost = line(&plan, &format!("agent-sandbox.{field}"));
            assert_eq!(lost.result, ReportResult::Unsupported, "{lost:?}");
            assert!(lost.detail.starts_with("weakening: "), "{lost:?}");
            assert!(lost.detail.contains("runtime settings"), "{lost:?}");
            assert_eq!(lost.required, strict, "{lost:?}");
            assert_eq!(lost.fails_launch(), strict, "{lost:?}");
        }
        assert_eq!(
            plan.report.launch_failures().len(),
            if strict { 2 } else { 0 },
            "{:#?}",
            plan.report.lines
        );
        if !strict {
            // With `strict = true` `ah` refuses the launch before building it.
            let command = ah_agents::minimax_code::MinimaxCodeAgent::with_binary("mcode")
                .prepare_launch(launch_config(&launch, &plan, false))
                .await
                .expect("prepare the MiniMax Code launch");
            let built = Built::of(&command);
            log.record("strict = false: command", &built);
            // Nothing of the table reaches the command: no argument and no
            // variable names a sandbox.
            let names_sandbox = |text: &str| text.to_ascii_lowercase().contains("sandbox");
            assert!(
                !built.argv.iter().any(|arg| names_sandbox(arg)),
                "{built:?}"
            );
            assert!(
                !built.env.iter().any(|name| names_sandbox(name)),
                "{built:?}"
            );
        }
    }

    let loosening = resolve_user("[agent-config.agent-sandbox]\nenabled = false\nstrict = true\n");
    let plan = Launch::new().plan(&loosening, AgentSoftware::MinimaxCode);
    log.record("enabled = false: report", &plan.report);
    let lost = line(&plan, "agent-sandbox.enabled");
    assert_eq!(lost.result, ReportResult::Unsupported, "{lost:?}");
    assert!(!lost.detail.contains("weakening"), "{lost:?}");
    assert!(
        lost.detail.ends_with("(the agent stays stricter than asked)"),
        "{lost:?}"
    );
    assert!(!lost.fails_launch(), "{lost:?}");
}

/// The control: Claude Code's launcher already carries the plan's arguments
/// (its sandbox is `sandbox.*` in the `--settings` document it merges into
/// its own), and keeps doing so: the report calls the sandbox delivered and
/// the command's settings hold it.
#[tokio::test]
async fn sac_m11_agent_config_sandbox_reaches_the_claude_code_launch() {
    use ah_agents::AgentExecutor as _;
    let mut log = TestLog::new("sac_m11_agent_config_sandbox_reaches_the_claude_code_launch");
    let resolution = resolve_user("[agent-config.agent-sandbox]\nenabled = true\n");
    let launch = Launch::new();
    let plan = launch.plan(&resolution, AgentSoftware::Claude);
    log.record("report", &plan.report);
    let sandbox = line(&plan, "agent-sandbox.enabled");
    assert_eq!(sandbox.result, ReportResult::Delivered, "{sandbox:?}");
    assert_eq!(
        flag_document(&plan, "--settings")["sandbox"]["enabled"],
        true
    );

    // A placeholder key passes the launcher's authentication preflight for a
    // non-interactive launch, which would otherwise look for a login in the
    // test's empty home (and the process environment is left alone).
    let config = launch_config(&launch, &plan, false).api_key("not-a-real-key");
    let command = ah_agents::claude::ClaudeAgent::with_binary_path("true")
        .prepare_launch(config)
        .await
        .expect("prepare the Claude Code launch");
    let built = Built::of(&command);
    log.record("command", &built);
    let settings = built.settings_documents();
    assert!(
        settings.iter().any(|document| document["sandbox"]["enabled"] == true
            && document["sandbox"]["allowUnsandboxedCommands"] == false),
        "the command's --settings hold the sandbox: {settings:#?}"
    );
}
