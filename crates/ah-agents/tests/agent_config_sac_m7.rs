// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M7 Verification tests of the session-settings emitter
//! (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! `specs/Shared-Agent-Configuration/Session-Settings.md`).
//!
//! No mocks: the configuration is resolved by the real resolver from real
//! layer documents, support and forms come from the real configuration facet,
//! and the translator plans real launch arguments, variables and files
//! against real temporary directories (a real git repository for rule 3).
//! The launch-level tests with a fake agent binary are in
//! `crates/ah-cli/tests/agent_config_sac_m7.rs`.
//!
//! Golden files live in `tests/golden/agent_config/session_settings/`, one per
//! agent (`<agent>.txt.golden`): the launch arguments, variables, default
//! model and files the plan delivers, and its report lines. Run with
//! `AH_UPDATE_GOLDEN=1` to rewrite them after an intended change, and review
//! the diff.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext};
use ah_agents::agent_config::report::{ReportLine, ReportResult};
use ah_agents::agent_config::{
    AgentConfigInputs, AgentConfigPlan, LaunchFacts, TargetAgent, plan_for_launch,
};
use ah_config_types::agent_config::validate::layer_faults;
use ah_config_types::agent_config::{AgentConfigResolution, NoConsent, resolve_agent_config};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;

/// The version each agent's session settings were measured on, as the agent
/// prints it; `None` for the agents recorded from documentation (`Any`).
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

/// The variables that would move a session file elsewhere; the emitter
/// refuses to replace them, so the goldens need them unset.
const SESSION_FILE_VARIABLES: &[&str] = &[
    "GEMINI_CLI_SYSTEM_SETTINGS_PATH",
    "GEMINI_CLI_SYSTEM_DEFAULTS_PATH",
    "OPENCODE_CONFIG",
    "OPENCODE_TUI_CONFIG",
];

/// A per-test log under `.result/sac-m7-tests/`, named on failure only.
struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/sac-m7-tests");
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
                "SAC-M7 test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

fn layer(scope: &str, toml_text: &str) -> ConfigLayerView {
    let document: serde_json::Value =
        serde_json::to_value(toml::from_str::<toml::Value>(toml_text).expect("valid TOML"))
            .expect("TOML as JSON");
    ConfigLayerView {
        scope: ScopeRef::new(scope, ConfigScopeTier::Configured),
        origin: None,
        document,
    }
}

/// Resolve `[agent-config]` from one user-layer document that must load.
fn resolve_user(toml_text: &str) -> AgentConfigResolution {
    let resolution = resolve_agent_config(
        &[layer("user", toml_text)],
        SessionPolicy::UNRESTRICTED,
        &NoConsent,
    );
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    resolution
}

/// A launch's directories: a session directory, a managed home and a git
/// workspace (rule 3 needs one).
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

    fn plan(
        &self,
        resolution: &AgentConfigResolution,
        agent: AgentSoftware,
        version: Option<&str>,
        launch_model: Option<&str>,
    ) -> AgentConfigPlan {
        let launch = LaunchFacts {
            model: launch_model.map(str::to_string),
            ..LaunchFacts::default()
        };
        self.plan_with(resolution, agent, version, &launch)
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

    fn with_host_home(mut self) -> Self {
        let home = self.root.join("host-home");
        fs::create_dir_all(&home).expect("host home");
        self.context.home = AgentHome::Host(home);
        self
    }

    fn home(&self) -> &Path {
        match &self.context.home {
            AgentHome::Managed(home) | AgentHome::Host(home) => home,
        }
    }

    /// `text` with this launch's root spelled `<root>`.
    fn neutral(&self, text: &str) -> String {
        text.replace(&self.root.display().to_string(), "<root>")
    }
}

fn assert_session_file_variables_unset() {
    for name in SESSION_FILE_VARIABLES {
        assert!(
            std::env::var_os(name).is_none(),
            "{name} is set in the test environment; the emitter would (rightly) refuse to replace it"
        );
    }
}

/// The plan as golden text: arguments, variables, model, files, report.
fn render(launch: &Launch, plan: &AgentConfigPlan) -> String {
    let mut out = String::new();
    out.push_str("launch arguments:\n");
    for arg in &plan.delivery.launch_args {
        out.push_str(&format!("  {}\n", launch.neutral(arg)));
    }
    out.push_str("environment:\n");
    for (name, value) in &plan.delivery.env {
        out.push_str(&format!("  {name}={}\n", launch.neutral(value)));
    }
    out.push_str(&format!(
        "default model: {}\n",
        plan.delivery.model.as_deref().unwrap_or("(none)")
    ));
    out.push_str("files:\n");
    for file in &plan.delivery.files {
        out.push_str(&format!(
            "  -- {} ({:?})\n",
            launch.neutral(&file.path.display().to_string()),
            file.rule
        ));
        for line in String::from_utf8_lossy(&file.contents).lines() {
            out.push_str(&format!("     {}\n", launch.neutral(line)));
        }
    }
    out.push_str("managed-home settings merged key by key:\n");
    for keyed in &plan.delivery.keyed_files {
        out.push_str(&format!(
            "  -- {} ({:?}, {})\n     {}\n",
            launch.neutral(&keyed.path.display().to_string()),
            keyed.format,
            if keyed.write {
                "written by delivery"
            } else {
                "merged by the launcher's rewrite"
            },
            launch.neutral(&keyed.values.to_string())
        ));
    }
    out.push_str("report:\n");
    for line in &plan.report.lines {
        out.push_str(&format!(
            "  {} | {} | {}\n",
            line.name,
            line.result.id(),
            launch.neutral(&line.detail)
        ));
    }
    out
}

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/agent_config/session_settings")
}

fn check_golden(name: &str, actual: &str, log: &mut TestLog) {
    let path = golden_dir().join(name);
    if std::env::var_os("AH_UPDATE_GOLDEN").is_some() {
        fs::create_dir_all(golden_dir()).expect("create the golden directory");
        fs::write(&path, actual).expect("write the golden file");
        return;
    }
    let expected = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("golden file {}: {error}", path.display()));
    log.record(name, actual);
    assert_eq!(
        actual,
        expected,
        "the session settings differ from {}",
        path.display()
    );
}

fn line<'a>(plan: &'a AgentConfigPlan, name: &str) -> &'a ReportLine {
    plan.report
        .lines
        .iter()
        .find(|line| line.name == name)
        .unwrap_or_else(|| panic!("no report line {name}: {:#?}", plan.report.lines))
}

/// Whether `args` holds `flag` immediately followed by `value`.
fn has_pair(args: &[String], flag: &str, value: &str) -> bool {
    args.windows(2).any(|pair| pair[0] == flag && pair[1] == value)
}

/// Every setting of the golden test, from one user layer.
const ALL_SETTINGS: &str = r#"
[agent-config]
effort = "high"
telemetry = false
auto-memory = false
commit-attribution = "none"

[agent-config.env]
RUST_LOG = "info"

[agent-config.context]
ignore = ["/secrets/", "*.pem"]
respect-gitignore = false

[agent-config.ui]
theme = "dark"
notifications = false
status-line = ["ah", "agent", "status-line", "--format", "short line"]
"#;

/// Each emitter's native artifacts per agent (golden files): one user layer
/// setting every SAC-M7 key becomes, for each agent with records, exactly the
/// recorded arguments, variables and session files, and one report line per
/// value. Nothing lands in the managed home.
#[test]
fn sac_m7_session_settings_golden_per_agent() {
    let mut log = TestLog::new("sac_m7_session_settings_golden_per_agent");
    assert_session_file_variables_unset();
    let resolution = resolve_user(ALL_SETTINGS);
    for (agent, version) in AGENTS {
        let launch = Launch::new();
        let plan = launch.plan(&resolution, *agent, *version, None);
        log.record(&format!("{agent:?} plan"), &plan);
        let text = render(&launch, &plan);
        check_golden(&format!("{}.txt.golden", agent.cli_arg()), &text, &mut log);
        let values = 4 + 1 + 3 + 3; // switches+effort, env, context, ui
        // The instructions emitter (SAC-M3) runs in the same plan: the
        // default `agents-md = true` gives a line wherever it delivers
        // something or cannot be delivered (Gemini CLI's workspace
        // settings, Qwen Code's `unsupported`). Every other line is one of
        // this layer's values, exactly one each; the golden pins the text.
        let (instructions, session): (Vec<_>, Vec<_>) =
            plan.report.lines.iter().partition(|line| line.name.starts_with("instructions"));
        assert_eq!(session.len(), values, "{agent:?}: one line per value");
        assert!(
            instructions.len() <= 1
                && instructions.iter().all(|line| line.name == "instructions.agents-md"),
            "{agent:?}: only the default agents-md line besides the values: {instructions:#?}"
        );
        for file in &plan.delivery.files {
            assert!(
                !file.path.starts_with(launch.root.join("home")),
                "{agent:?}: nothing is written to a home: {file:?}"
            );
        }
    }
}

/// The planned files are written, and teardown removes every one of them
/// (the session directory and Cursor's rule-3 `.cursorignore` with its
/// exclude block).
#[test]
fn sac_m7_session_files_are_delivered_and_torn_down() {
    let mut log = TestLog::new("sac_m7_session_files_are_delivered_and_torn_down");
    assert_session_file_variables_unset();
    let resolution = resolve_user(ALL_SETTINGS);
    for agent in [
        AgentSoftware::Gemini,
        AgentSoftware::Opencode,
        AgentSoftware::CursorCli,
    ] {
        let version = AGENTS.iter().find(|(a, _)| *a == agent).and_then(|(_, v)| *v);
        let launch = Launch::new();
        let plan = launch.plan(&resolution, agent, version, None);
        log.record(&format!("{agent:?}"), &plan.delivery);
        assert!(!plan.delivery.files.is_empty(), "{agent:?} delivers a file");
        let mut delivered = plan.deliver().expect("deliver");
        for file in &plan.delivery.files {
            assert_eq!(fs::read(&file.path).expect("delivered"), file.contents);
        }
        if agent == AgentSoftware::CursorCli {
            let exclude = fs::read_to_string(launch.context.workspace.join(".git/info/exclude"))
                .unwrap_or_default();
            assert!(exclude.contains("/.cursorignore"), "{exclude}");
        }
        delivered.teardown();
        for file in &plan.delivery.files {
            assert!(
                !file.path.exists(),
                "{agent:?}: teardown removes {}",
                file.path.display()
            );
        }
        assert!(
            !launch.context.session_dir.exists(),
            "{agent:?}: the session directory is gone"
        );
        let exclude = fs::read_to_string(launch.context.workspace.join(".git/info/exclude"))
            .unwrap_or_default();
        assert!(!exclude.contains("/.cursorignore"), "{agent:?}: {exclude}");
    }
}

/// Each effort level reaches each agent's native flag or setting with the
/// mapping of Session-Settings.md: `--effort` for Claude Code, `max` native
/// for Codex and Muse, Amp's `xhigh` and `max` as `--mode ultra` (partial),
/// OpenCode's `agent.build.variant`; the agents without a form report it
/// unsupported. A level the selected model lacks clamps down and is reported
/// `partial(effort <asked> → <delivered>)`.
#[test]
fn sac_m7_effort_mapping_per_agent() {
    let mut log = TestLog::new("sac_m7_effort_mapping_per_agent");
    assert_session_file_variables_unset();
    for level in ["low", "medium", "high", "xhigh", "max"] {
        let resolution = resolve_user(&format!("[agent-config]\neffort = \"{level}\"\n"));
        for (agent, version) in AGENTS {
            let launch = Launch::new();
            let plan = launch.plan(&resolution, *agent, *version, None);
            log.record(&format!("{level} {agent:?}"), &plan);
            let args = &plan.delivery.launch_args;
            let effort = line(&plan, "effort");
            let expect_delivered = |result: ReportResult| {
                assert_eq!(effort.result, result, "{level} {agent:?}: {effort:?}");
            };
            match agent {
                AgentSoftware::Claude => {
                    expect_delivered(ReportResult::Delivered);
                    assert!(
                        has_pair(args, "--effort", level),
                        "{level} {agent:?}: {args:?}"
                    );
                }
                AgentSoftware::Codex => {
                    // No model named: the level is passed as asked.
                    expect_delivered(ReportResult::Delivered);
                    let value = format!("model_reasoning_effort=\"{level}\"");
                    assert!(has_pair(args, "-c", &value), "{level} {agent:?}: {args:?}");
                }
                AgentSoftware::Muse => {
                    expect_delivered(ReportResult::Delivered);
                    let value = format!("reasoning_effort=\"{level}\"");
                    assert!(has_pair(args, "-c", &value), "{level} {agent:?}: {args:?}");
                }
                AgentSoftware::Copilot | AgentSoftware::Grok => {
                    expect_delivered(ReportResult::Delivered);
                    assert!(
                        has_pair(args, "--reasoning-effort", level),
                        "{level} {agent:?}: {args:?}"
                    );
                }
                AgentSoftware::AntiGravity => {
                    expect_delivered(ReportResult::Delivered);
                    assert!(
                        has_pair(args, "--effort", level),
                        "{level} {agent:?}: {args:?}"
                    );
                }
                AgentSoftware::Amp => {
                    expect_delivered(ReportResult::Partial);
                    let mode = if matches!(level, "xhigh" | "max") {
                        "ultra"
                    } else {
                        level
                    };
                    assert!(
                        has_pair(args, "--mode", mode),
                        "{level} {agent:?}: {args:?}"
                    );
                    assert!(effort.detail.contains("mode also chooses"), "{effort:?}");
                }
                AgentSoftware::Opencode => {
                    expect_delivered(ReportResult::Delivered);
                    let file = plan
                        .delivery
                        .files
                        .iter()
                        .find(|file| file.path.ends_with("opencode-config.json"))
                        .expect("OpenCode's session configuration");
                    let document: serde_json::Value =
                        serde_json::from_slice(&file.contents).expect("JSON");
                    assert_eq!(document["agent"]["build"]["variant"], level, "{document}");
                    assert!(
                        plan.delivery.env.iter().any(|(name, value)| name == "OPENCODE_CONFIG"
                            && Path::new(value) == file.path),
                        "{:?}",
                        plan.delivery.env
                    );
                }
                AgentSoftware::Gemini
                | AgentSoftware::Qwen
                | AgentSoftware::Goose
                | AgentSoftware::CursorCli
                | AgentSoftware::MinimaxCode
                | AgentSoftware::Zcode => {
                    expect_delivered(ReportResult::Unsupported);
                    assert!(args.is_empty() && plan.delivery.env.is_empty(), "{agent:?}");
                }
                other => panic!("no expectation for {other:?}"),
            }
        }
    }

    // The clamp: gpt-5.5 advertises low…xhigh in Codex 0.167.1's catalog, so
    // `max` becomes `xhigh`, whether the model is the configured default or
    // the launch's own.
    let codex = Some("codex-cli 0.167.1");
    let configured = resolve_user(
        "[agent-config]\neffort = \"max\"\n[agent-config.agents.codex]\nmodel = \"gpt-5.5\"\n",
    );
    let launch = Launch::new();
    let plan = launch.plan(&configured, AgentSoftware::Codex, codex, None);
    log.record("clamp, configured model", &plan);
    let effort = line(&plan, "effort");
    assert_eq!(effort.result, ReportResult::Partial, "{effort:?}");
    assert!(
        effort.detail.starts_with("effort max → xhigh"),
        "{effort:?}"
    );
    assert!(has_pair(
        &plan.delivery.launch_args,
        "-c",
        "model_reasoning_effort=\"xhigh\""
    ));
    assert_eq!(plan.delivery.model.as_deref(), Some("gpt-5.5"));

    let shared = resolve_user("[agent-config]\neffort = \"max\"\n");
    let plan = launch.plan(&shared, AgentSoftware::Codex, codex, Some("gpt-5.5"));
    log.record("clamp, launch model", &plan);
    let effort = line(&plan, "effort");
    assert_eq!(effort.result, ReportResult::Partial, "{effort:?}");
    assert!(
        effort.detail.starts_with("effort max → xhigh"),
        "{effort:?}"
    );
    assert!(has_pair(
        &plan.delivery.launch_args,
        "-c",
        "model_reasoning_effort=\"xhigh\""
    ));

    // A model that has `max` keeps it.
    let plan = launch.plan(&shared, AgentSoftware::Codex, codex, Some("gpt-6-luna"));
    assert_eq!(line(&plan, "effort").result, ReportResult::Delivered);
    assert!(has_pair(
        &plan.delivery.launch_args,
        "-c",
        "model_reasoning_effort=\"max\""
    ));

    // The per-agent form overrides the shared one, which is reported ignored;
    // another agent's form is ignored too.
    let both = resolve_user(
        "[agent-config]\neffort = \"low\"\n[agent-config.agents.claude]\neffort = \"max\"\n\
         [agent-config.agents.codex]\neffort = \"medium\"\n",
    );
    let plan = launch.plan(
        &both,
        AgentSoftware::Claude,
        Some("2.1.322 (Claude Code)"),
        None,
    );
    log.record("per-agent override", &plan);
    assert!(has_pair(&plan.delivery.launch_args, "--effort", "max"));
    assert_eq!(
        line(&plan, "agents.claude.effort").result,
        ReportResult::Delivered
    );
    let shared_line = line(&plan, "effort");
    assert_eq!(shared_line.result, ReportResult::Ignored);
    assert!(
        shared_line.detail.contains("agents.claude.effort"),
        "{shared_line:?}"
    );
    assert_eq!(
        line(&plan, "agents.codex.effort").result,
        ReportResult::Ignored
    );

    // An unknown version has no record: nothing is delivered.
    let plan = launch.plan(&shared, AgentSoftware::Claude, None, None);
    assert_eq!(line(&plan, "effort").result, ReportResult::Unsupported);
    assert!(plan.delivery.launch_args.is_empty());
}

/// Setting a proxy or credential variable a launcher owns fails validation
/// with an error naming the launcher; the layer's section is then dropped and
/// the launch report says why, while an allowlisted variable is delivered
/// (`ah_agents::launch_env::LAUNCH_ENV_ALLOWLIST`).
#[test]
fn sac_m7_env_refuses_launcher_owned_names() {
    let mut log = TestLog::new("sac_m7_env_refuses_launcher_owned_names");
    let owned = r#"
[agent-config.env]
ANTHROPIC_BASE_URL = "http://127.0.0.1:9/elsewhere"
HTTPS_PROXY = "http://127.0.0.1:9"
GEMINI_API_KEY = "not-a-real-key"
RUST_LOG = "info"
"#;
    let document = layer("user", owned).document;
    let faults = layer_faults(&document);
    log.record("faults", &faults);
    let fault = |name: &str| {
        faults
            .iter()
            .find(|(key, _)| key == &format!("agent-config.env.{name}"))
            .map(|(_, problem)| problem.clone())
            .unwrap_or_else(|| panic!("no fault for {name}: {faults:?}"))
    };
    assert!(fault("ANTHROPIC_BASE_URL").contains("Claude Code launcher"));
    assert!(fault("HTTPS_PROXY").contains("network proxy"));
    assert!(fault("GEMINI_API_KEY").contains("Gemini CLI launcher"));
    assert!(
        !faults.iter().any(|(key, _)| key.ends_with("RUST_LOG")),
        "an allowlisted name is not refused: {faults:?}"
    );

    // The resolver drops the layer's section, and the launch report names the
    // launcher; nothing from the layer reaches the agent's environment.
    let resolution = resolve_agent_config(
        &[layer("user", owned)],
        SessionPolicy::UNRESTRICTED,
        &NoConsent,
    );
    assert!(!resolution.faults.is_empty());
    let launch = Launch::new();
    let plan = launch.plan(
        &resolution,
        AgentSoftware::Claude,
        Some("2.1.322 (Claude Code)"),
        None,
    );
    log.record("plan", &plan);
    assert!(plan.delivery.env.is_empty(), "{:?}", plan.delivery.env);
    assert!(
        plan.report
            .lines
            .iter()
            .any(|line| line.key == "agent-config.env.ANTHROPIC_BASE_URL"
                && line.detail.contains("Claude Code launcher")),
        "{:#?}",
        plan.report.lines
    );

    // The allowlisted variable alone is delivered.
    let resolution = resolve_user("[agent-config.env]\nRUST_LOG = \"info\"\n");
    let plan = launch.plan(
        &resolution,
        AgentSoftware::Claude,
        Some("2.1.322 (Claude Code)"),
        None,
    );
    assert_eq!(
        plan.delivery.env,
        vec![("RUST_LOG".to_string(), "info".to_string())]
    );
    assert_eq!(line(&plan, "env.RUST_LOG").result, ReportResult::Delivered);
}

/// Defence in depth behind validation: a resolution that carries a
/// launcher-owned name anyway (built without the validating resolver, or with
/// a differently cased spelling) still delivers nothing for it; the emitter
/// refuses it naming the launcher, and the allowlisted name beside it is
/// delivered.
#[test]
fn sac_m7_emitter_refuses_launcher_owned_names_validation_missed() {
    let mut resolution = resolve_user(
        "[agent-config.env]
RUST_LOG = \"info\"\n",
    );
    let probe = resolution.env.get("RUST_LOG").expect("resolved").clone();
    for name in ["ANTHROPIC_BASE_URL", "anthropic_base_url", "AH_SESSION_ID"] {
        let mut value = probe.clone();
        value.value = "http://127.0.0.1:9/elsewhere".to_string();
        resolution.env.insert(name.to_string(), value);
    }
    let launch = Launch::new();
    let plan = launch.plan(
        &resolution,
        AgentSoftware::Claude,
        Some("2.1.322 (Claude Code)"),
        None,
    );
    assert_eq!(
        plan.delivery.env,
        vec![("RUST_LOG".to_string(), "info".to_string())]
    );
    for name in ["ANTHROPIC_BASE_URL", "anthropic_base_url"] {
        let refused = line(&plan, &format!("env.{name}"));
        assert_eq!(refused.result, ReportResult::Unsupported, "{refused:?}");
        assert!(
            refused.detail.contains("Claude Code launcher"),
            "{refused:?}"
        );
    }
    assert_eq!(
        line(&plan, "env.AH_SESSION_ID").result,
        ReportResult::Unsupported
    );
}

/// `commit-attribution = none` becomes the Claude Code setting that
/// suppresses its co-author trailer and "Generated with" lines:
/// `attribution: {commit: "", pr: ""}` in the session's `--settings`.
/// (The launch-level test of the same name checks that the Claude launcher
/// passes it in its one `--settings`.)
#[test]
fn sac_m7_commit_attribution_none_for_claude() {
    let mut log = TestLog::new("sac_m7_commit_attribution_none_for_claude");
    let resolution = resolve_user("[agent-config]\ncommit-attribution = \"none\"\n");
    let launch = Launch::new();
    let plan = launch.plan(
        &resolution,
        AgentSoftware::Claude,
        Some("2.1.322 (Claude Code)"),
        None,
    );
    log.record("plan", &plan);
    let args = &plan.delivery.launch_args;
    let position = args.iter().position(|arg| arg == "--settings").expect("--settings");
    let settings: serde_json::Value =
        serde_json::from_str(&args[position + 1]).expect("--settings carries JSON");
    assert_eq!(
        settings,
        serde_json::json!({"attribution": {"commit": "", "pr": ""}}),
        "the deprecated includeCoAuthoredBy is not used"
    );
    assert_eq!(
        line(&plan, "commit-attribution").result,
        ReportResult::Delivered
    );

    // `agent-default` writes nothing.
    let resolution = resolve_user("[agent-config]\ncommit-attribution = \"agent-default\"\n");
    let plan = launch.plan(
        &resolution,
        AgentSoftware::Claude,
        Some("2.1.322 (Claude Code)"),
        None,
    );
    assert!(
        plan.delivery.launch_args.is_empty(),
        "{:?}",
        plan.delivery.launch_args
    );
    assert_eq!(
        line(&plan, "commit-attribution").result,
        ReportResult::Delivered
    );
}

/// `ui.*` from a repository layer is reported `ignored: not a user layer`
/// and delivers nothing; the same values from the user layer are delivered.
#[test]
fn sac_m7_ui_keys_are_user_scope_only() {
    let mut log = TestLog::new("sac_m7_ui_keys_are_user_scope_only");
    let ui = "[agent-config.ui]\ntheme = \"light\"\nnotifications = true\n";
    let resolution = resolve_agent_config(
        &[layer("repo", ui)],
        SessionPolicy::UNRESTRICTED,
        &NoConsent,
    );
    let launch = Launch::new();
    let plan = launch.plan(
        &resolution,
        AgentSoftware::Claude,
        Some("2.1.322 (Claude Code)"),
        None,
    );
    log.record("repo layer", &plan);
    assert!(
        plan.delivery.launch_args.is_empty(),
        "{:?}",
        plan.delivery.launch_args
    );
    for key in ["agent-config.ui.theme", "agent-config.ui.notifications"] {
        let line = plan.report.lines.iter().find(|line| line.key == key).expect(key);
        assert_eq!(line.result, ReportResult::Ignored, "{line:?}");
        assert_eq!(line.detail, "ignored: not a user layer");
    }
    let plan = launch.plan(
        &resolve_user(ui),
        AgentSoftware::Claude,
        Some("2.1.322 (Claude Code)"),
        None,
    );
    let position = plan.delivery.launch_args.iter().position(|arg| arg == "--settings").unwrap();
    let settings: serde_json::Value =
        serde_json::from_str(&plan.delivery.launch_args[position + 1]).unwrap();
    assert_eq!(
        settings,
        serde_json::json!({"theme": "light", "preferredNotifChannel": "auto"})
    );
}

/// A configured default model is used only when the launch names none.
#[test]
fn sac_m7_default_model_yields_to_the_launch_model() {
    let resolution = resolve_user("[agent-config.agents.claude]\nmodel = \"claude-sonnet-x\"\n");
    let launch = Launch::new();
    let version = Some("2.1.322 (Claude Code)");
    let plan = launch.plan(&resolution, AgentSoftware::Claude, version, None);
    assert_eq!(plan.delivery.model.as_deref(), Some("claude-sonnet-x"));
    assert_eq!(
        line(&plan, "agents.claude.model").result,
        ReportResult::Delivered
    );
    let plan = launch.plan(
        &resolution,
        AgentSoftware::Claude,
        version,
        Some("claude-opus-y"),
    );
    assert_eq!(plan.delivery.model, None);
    let model = line(&plan, "agents.claude.model");
    assert_eq!(model.result, ReportResult::Ignored);
    assert!(model.detail.contains("claude-opus-y"), "{model:?}");
    let plan = launch.plan(&resolution, AgentSoftware::Codex, Some("0.167.1"), None);
    assert_eq!(
        line(&plan, "agents.claude.model").result,
        ReportResult::Ignored
    );
    assert_eq!(plan.delivery.model, None);
}

const GROK: Option<&str> = Some("1.0.77");

/// An ACP stdio launch of Grok Build (`grok agent stdio`) takes
/// `--reasoning-effort` and no `--deny`: the effort and the variables are
/// delivered, the deny rules are reported unsupported with that reason, and
/// nothing the ACP command lacks is on its command line (SAC-AREQ3: the
/// report never says delivered for a value not in effect). A Claude Code ACP
/// launch, with no recorded ACP flag, takes no `--settings`.
#[test]
fn sac_m7_grok_acp_launch_delivers_only_what_acp_takes() {
    let mut log = TestLog::new("sac_m7_grok_acp_launch_delivers_only_what_acp_takes");
    let resolution = resolve_user(
        "[agent-config]\neffort = \"high\"\ntelemetry = false\nauto-memory = true\n\
         [agent-config.context]\nignore = [\"/secrets/\"]\n[agent-config.ui]\ntheme = \"dark\"\n",
    );
    let launch = Launch::new();
    let acp = LaunchFacts {
        acp_stdio: true,
        ..LaunchFacts::default()
    };
    let plan = launch.plan_with(&resolution, AgentSoftware::Grok, GROK, &acp);
    log.record("grok acp", &plan);
    let args = &plan.delivery.launch_args;
    assert!(has_pair(args, "--reasoning-effort", "high"), "{args:?}");
    assert!(!args.iter().any(|arg| arg == "--deny"), "{args:?}");
    assert_eq!(line(&plan, "effort").result, ReportResult::Delivered);
    let ignore = line(&plan, "context.ignore /secrets/");
    assert_eq!(ignore.result, ReportResult::Unsupported, "{ignore:?}");
    assert!(
        ignore.detail.contains("ACP stdio launch") && ignore.detail.contains("--deny"),
        "{ignore:?}"
    );
    for (name, value) in [
        ("GROK_TELEMETRY_ENABLED", "false"),
        ("GROK_MEMORY", "1"),
        ("GROK_THEME", "dark"),
    ] {
        assert!(
            plan.delivery.env.iter().any(|(n, v)| n == name && v == value),
            "{name}: {:?}",
            plan.delivery.env
        );
    }
    for name in ["telemetry", "auto-memory", "ui.theme"] {
        assert_eq!(line(&plan, name).result, ReportResult::Delivered, "{name}");
    }

    // The same values in a TUI launch reach `--deny`.
    let tui = launch.plan(&resolution, AgentSoftware::Grok, GROK, None);
    assert!(has_pair(
        &tui.delivery.launch_args,
        "--deny",
        "Read(./secrets/**)"
    ));

    let claude = launch.plan_with(
        &resolution,
        AgentSoftware::Claude,
        Some("2.1.322 (Claude Code)"),
        &acp,
    );
    log.record("claude acp", &claude);
    assert!(
        claude.delivery.launch_args.is_empty(),
        "{:?}",
        claude.delivery.launch_args
    );
    for name in ["effort", "ui.theme", "context.ignore /secrets/"] {
        let line = line(&claude, name);
        assert_eq!(line.result, ReportResult::Unsupported, "{line:?}");
        assert!(line.detail.contains("ACP stdio launch"), "{line:?}");
    }
    assert_eq!(
        line(&claude, "telemetry").result,
        ReportResult::Delivered,
        "a variable still works"
    );
}

/// Amp's settings travel in a session file named by `--settings-file`,
/// holding the agent home's own settings with this session's over them, in a
/// managed home and in the user's own home alike (the user's file is read,
/// never written); an anchored ignore pattern becomes an absolute path rule.
/// A settings file that is not plain JSON is not replaced: the values are
/// unsupported with the reason.
#[test]
fn sac_m7_amp_settings_merge_over_the_users_own() {
    let mut log = TestLog::new("sac_m7_amp_settings_merge_over_the_users_own");
    let resolution = resolve_user("[agent-config.context]\nignore = [\"/secrets/\"]\n");
    for host in [false, true] {
        let launch = if host {
            Launch::new().with_host_home()
        } else {
            Launch::new()
        };
        let own = launch.home().join(".config/amp/settings.json");
        fs::create_dir_all(own.parent().unwrap()).unwrap();
        let own_text =
            r#"{"amp.showCosts": true, "amp.permissions": [{"tool": "Bash", "action": "ask"}]}"#;
        fs::write(&own, own_text).unwrap();
        let plan = launch.plan(
            &resolution,
            AgentSoftware::Amp,
            Some("0.0.1794369644"),
            None,
        );
        log.record(&format!("host={host}"), &plan);
        let position = plan
            .delivery
            .launch_args
            .iter()
            .position(|a| a == "--settings-file")
            .expect("flag");
        let path = PathBuf::from(&plan.delivery.launch_args[position + 1]);
        assert!(path.starts_with(&launch.context.session_dir), "{path:?}");
        let file = plan.delivery.files.iter().find(|f| f.path == path).expect("planned");
        let merged: serde_json::Value = serde_json::from_slice(&file.contents).unwrap();
        assert_eq!(merged["amp.showCosts"], true, "{merged}");
        let rules = merged["amp.permissions"].as_array().unwrap();
        assert_eq!(rules[0]["tool"], "Bash", "{merged}");
        let workspace = launch.context.workspace.display().to_string();
        assert_eq!(
            rules[1]["matches"]["path"],
            format!("{workspace}/secrets/**"),
            "{merged}"
        );
        assert_eq!(rules[1]["action"], "reject");
        assert_eq!(
            line(&plan, "context.ignore /secrets/").result,
            ReportResult::Delivered
        );
        assert_eq!(
            fs::read_to_string(&own).unwrap(),
            own_text,
            "the user's settings are untouched"
        );
        let mut delivered = plan.deliver().expect("deliver");
        assert!(path.exists());
        delivered.teardown();
        assert!(!path.exists() && own.exists());
    }

    let launch = Launch::new();
    let own = launch.home().join(".config/amp/settings.json");
    fs::create_dir_all(own.parent().unwrap()).unwrap();
    fs::write(&own, "{ // a comment\n}").unwrap();
    let plan = launch.plan(
        &resolution,
        AgentSoftware::Amp,
        Some("0.0.1794369644"),
        None,
    );
    let ignore = line(&plan, "context.ignore /secrets/");
    assert_eq!(ignore.result, ReportResult::Unsupported, "{ignore:?}");
    assert!(
        ignore.detail.contains("not a plain JSON object"),
        "{ignore:?}"
    );
    assert!(plan.delivery.files.is_empty());
}

/// The home-only settings of the launcher-written files.
const HOME_SETTINGS: &str = "[agent-config]\nauto-memory = false\ncommit-attribution = \"none\"\n\
                             [agent-config.ui]\nstatus-line = [\"ah\", \"status\"]\nnotifications = false\n";

/// `(agent, version, a key that lives only in the home file, the file under
/// the home, whether the launcher rewrites it)`.
const HOME_ONLY: &[(AgentSoftware, Option<&str>, &str, &str, bool)] = &[
    (
        AgentSoftware::Copilot,
        Some("1.0.105"),
        "auto-memory",
        ".copilot/config.json",
        true,
    ),
    (
        AgentSoftware::Grok,
        GROK,
        "ui.status-line",
        ".grok/config.toml",
        true,
    ),
    (
        AgentSoftware::Qwen,
        None,
        "auto-memory",
        ".qwen/settings.json",
        true,
    ),
    (
        AgentSoftware::CursorCli,
        Some("2026.10.22-27dcf5f"),
        "commit-attribution",
        ".cursor/cli-config.json",
        false,
    ),
];

/// In an isolated managed home, the values that live only in Copilot's,
/// Grok's, Qwen's and Cursor CLI's own settings file are delivered: merged
/// into the launcher's rewrite (the marker argument) or, for Cursor CLI, by
/// delivery, and recorded for key-by-key removal at teardown.
#[test]
fn sac_m7_home_settings_are_delivered_in_a_managed_home() {
    let mut log = TestLog::new("sac_m7_home_settings_are_delivered_in_a_managed_home");
    let resolution = resolve_user(HOME_SETTINGS);
    for (agent, version, name, file, launcher_rewrites) in HOME_ONLY {
        let launch = Launch::new();
        let plan = launch.plan(&resolution, *agent, *version, None);
        log.record(&format!("{agent:?}"), &plan);
        let line = line(&plan, name);
        assert_eq!(line.result, ReportResult::Delivered, "{agent:?}: {line:?}");
        assert!(line.detail.contains("managed home"), "{line:?}");
        let keyed = plan
            .delivery
            .keyed_files
            .iter()
            .find(|keyed| keyed.path == launch.home().join(file))
            .unwrap_or_else(|| panic!("{agent:?}: {:?}", plan.delivery.keyed_files));
        assert_eq!(keyed.write, !launcher_rewrites, "{agent:?}");
        let marker = plan
            .delivery
            .launch_args
            .iter()
            .any(|arg| arg == ah_agents::agent_config::keyed_files::LAUNCHER_SETTINGS_FLAG);
        assert_eq!(
            marker, *launcher_rewrites,
            "{agent:?}: {:?}",
            plan.delivery.launch_args
        );
    }
}

/// In the user's own home the same values are unsupported, naming the
/// managed home, and nothing is planned for the home.
#[test]
fn sac_m7_home_settings_are_unsupported_in_the_users_home() {
    let mut log = TestLog::new("sac_m7_home_settings_are_unsupported_in_the_users_home");
    let resolution = resolve_user(HOME_SETTINGS);
    for (agent, version, name, file, _) in HOME_ONLY {
        let launch = Launch::new().with_host_home();
        let plan = launch.plan(&resolution, *agent, *version, None);
        log.record(&format!("{agent:?}"), &plan);
        let line = line(&plan, name);
        assert_eq!(
            line.result,
            ReportResult::Unsupported,
            "{agent:?}: {line:?}"
        );
        assert!(
            line.detail.contains("managed home") && line.detail.contains(file),
            "{agent:?}: {line:?}"
        );
        assert!(plan.delivery.keyed_files.is_empty(), "{agent:?}");
        assert!(
            !plan
                .delivery
                .launch_args
                .iter()
                .any(|arg| arg == ah_agents::agent_config::keyed_files::LAUNCHER_SETTINGS_FLAG),
            "{agent:?}"
        );
    }
}

fn read_json(path: &Path) -> serde_json::Value {
    serde_json::from_str(&fs::read_to_string(path).expect("read")).expect("JSON")
}

/// The real Copilot launcher merges the session's values into its rewrite
/// of `config.json` in the managed home, keeping Copilot's login and its own
/// keys; teardown removes only the session's values, and the marker never
/// reaches Copilot's command line.
#[test]
fn sac_m7_copilot_login_is_preserved() {
    use ah_agents::AgentExecutor as _;
    let mut log = TestLog::new("sac_m7_copilot_login_is_preserved");
    let launch = Launch::new();
    let config_path = launch.home().join(".copilot/config.json");
    fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    let login = serde_json::json!({
        "logged_in_users": [{"host": "https://github.com", "login": "octo"}],
        "copilot_tokens": {"https://github.com:octo": "gho_not_a_real_token"},
    });
    fs::write(&config_path, login.to_string()).unwrap();
    let plan = launch.plan(
        &resolve_user(HOME_SETTINGS),
        AgentSoftware::Copilot,
        Some("1.0.105"),
        None,
    );
    log.record("plan", &plan);
    let mut delivered = plan.deliver().expect("deliver");

    let mut config = ah_agents::AgentLaunchConfig::new(launch.home())
        .prompt("hi")
        .interactive(false)
        .working_dir(&launch.context.workspace)
        .copy_credentials(false);
    config.agent_config_args = plan.delivery.launch_args.clone();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let command = runtime
        .block_on(ah_agents::copilot::CopilotAgent::new().prepare_launch(config))
        .expect("prepare the Copilot launch");
    let argv: Vec<String> = command
        .as_std()
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    log.record("argv", &argv);
    assert!(
        !argv.iter().any(|arg| arg.contains("ah-agent-config")),
        "the marker never reaches Copilot: {argv:?}"
    );
    let during = read_json(&config_path);
    log.record("during", &during);
    assert_eq!(during["logged_in_users"], login["logged_in_users"]);
    assert_eq!(during["copilot_tokens"], login["copilot_tokens"]);
    assert_eq!(during["memory"], false, "{during}");
    assert_eq!(during["includeCoAuthoredBy"], false, "{during}");
    assert_eq!(during["notifications"], false, "{during}");
    assert_eq!(during["statusLine"]["command"], "ah status", "{during}");
    assert!(
        during["trusted_folders"].is_array(),
        "the launcher's own keys stay: {during}"
    );

    delivered.teardown();
    let after = read_json(&config_path);
    log.record("after", &after);
    assert_eq!(
        after["logged_in_users"], login["logged_in_users"],
        "{after}"
    );
    assert_eq!(after["copilot_tokens"], login["copilot_tokens"], "{after}");
    for key in [
        "memory",
        "includeCoAuthoredBy",
        "notifications",
        "beep",
        "statusLine",
    ] {
        assert!(after.get(key).is_none(), "{key} removed: {after}");
    }
    assert!(after["trusted_folders"].is_array(), "{after}");
}

/// The real Grok and Qwen launchers merge the session's values into their
/// rewrite of their managed home's settings file, over their own keys (Qwen
/// forces `telemetry.enabled = false` for automation; the session's `true`
/// wins); teardown removes only the session's values.
#[test]
fn sac_m7_grok_and_qwen_launchers_merge_the_session_values() {
    use ah_agents::AgentExecutor as _;
    use ah_agents::agent_config::keyed_files::{KeyedFormat, parse};
    let mut log = TestLog::new("sac_m7_grok_and_qwen_launchers_merge_the_session_values");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let resolution = resolve_user(
        &format!("{HOME_SETTINGS}\n[agent-config.context]\nrespect-gitignore = false\n")
            .replace("[agent-config]\n", "[agent-config]\ntelemetry = true\n"),
    );
    for agent in [AgentSoftware::Grok, AgentSoftware::Qwen] {
        let launch = Launch::new();
        let version = if agent == AgentSoftware::Grok {
            GROK
        } else {
            None
        };
        let plan = launch.plan(&resolution, agent, version, None);
        log.record(&format!("{agent:?} plan"), &plan);
        let mut delivered = plan.deliver().expect("deliver");
        let mut config = ah_agents::AgentLaunchConfig::new(launch.home())
            .prompt("hi")
            .interactive(false)
            .working_dir(&launch.context.workspace)
            .copy_credentials(false);
        config.agent_config_args = plan.delivery.launch_args.clone();
        let command = if agent == AgentSoftware::Grok {
            runtime.block_on(ah_agents::grok::GrokAgent::new().prepare_launch(config))
        } else {
            runtime.block_on(ah_agents::qwen::QwenAgent::new().prepare_launch(config))
        }
        .expect("prepare the launch");
        let argv: Vec<String> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(
            !argv.iter().any(|arg| arg.contains("ah-agent-config")),
            "{agent:?}: {argv:?}"
        );
        let (path, format) = if agent == AgentSoftware::Grok {
            (launch.home().join(".grok/config.toml"), KeyedFormat::Toml)
        } else {
            (launch.home().join(".qwen/settings.json"), KeyedFormat::Json)
        };
        let during = parse(&fs::read_to_string(&path).unwrap(), format).unwrap();
        log.record(&format!("{agent:?} during"), &during);
        if agent == AgentSoftware::Grok {
            assert_eq!(
                during["ui"]["status_line"]["command"], "ah status",
                "{during}"
            );
            assert_eq!(during["tools"]["respect_gitignore"], false, "{during}");
        } else {
            assert_eq!(
                during["memory"]["enableManagedAutoMemory"], false,
                "{during}"
            );
            assert_eq!(
                during["ui"]["statusLine"]["command"], "ah status",
                "{during}"
            );
            assert_eq!(
                during["telemetry"]["enabled"], true,
                "the session's value wins: {during}"
            );
            assert_eq!(
                during["ui"]["hideTips"], true,
                "the launcher's own key stays: {during}"
            );
        }
        delivered.teardown();
        let after = parse(&fs::read_to_string(&path).unwrap(), format).unwrap();
        log.record(&format!("{agent:?} after"), &after);
        if agent == AgentSoftware::Grok {
            assert!(
                after.get("ui").and_then(|ui| ui.get("status_line")).is_none(),
                "{after}"
            );
            assert!(
                after.get("tools").and_then(|t| t.get("respect_gitignore")).is_none(),
                "{after}"
            );
        } else {
            assert!(after.get("memory").is_none(), "{after}");
            assert!(after["ui"].get("statusLine").is_none(), "{after}");
            assert!(after["telemetry"].get("enabled").is_none(), "{after}");
            assert_eq!(after["ui"]["hideTips"], true, "{after}");
        }
    }
}

/// Cursor CLI: delivery merges the values into the managed home's
/// `cli-config.json` before launch and, at teardown, removes only them; the
/// agent's own state, from before and from during the session, stays.
#[test]
fn sac_m7_cursor_state_is_preserved_after_teardown() {
    let mut log = TestLog::new("sac_m7_cursor_state_is_preserved_after_teardown");
    let launch = Launch::new();
    let path = launch.home().join(".cursor/cli-config.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let state =
        serde_json::json!({"authInfo": {"email": "e@example.invalid"}, "notifications": true});
    fs::write(&path, state.to_string()).unwrap();
    let plan = launch.plan(
        &resolve_user(HOME_SETTINGS),
        AgentSoftware::CursorCli,
        Some("2026.10.22-27dcf5f"),
        None,
    );
    log.record("plan", &plan);
    let mut delivered = plan.deliver().expect("deliver");
    let during = read_json(&path);
    assert_eq!(during["notifications"], false, "{during}");
    assert_eq!(
        during["attribution"]["attributeCommitsToAgent"], false,
        "{during}"
    );
    assert_eq!(during["statusLine"]["command"], "ah status", "{during}");
    assert_eq!(during["authInfo"], state["authInfo"]);
    // The agent writes its own state during the session.
    let mut agent = during.clone();
    agent["selectedModel"] = serde_json::json!("auto");
    fs::write(&path, agent.to_string()).unwrap();
    delivered.teardown();
    let after = read_json(&path);
    log.record("after", &after);
    assert_eq!(
        after,
        serde_json::json!({
            "authInfo": {"email": "e@example.invalid"},
            "notifications": true,
            "selectedModel": "auto",
        })
    );
}

/// The session-settings emitter reads its records through the target's
/// facet table (`TargetAgent::facet`, SAC-M10's structure), and those records
/// carry the Session form: with Claude Code's `telemetry` record flipped to
/// unsupported in the target's table, nothing is delivered for it and the
/// report gives the flipped reason; the authored table delivers it.
#[test]
fn sac_m7_session_emitter_reads_the_targets_facet_table() {
    use ah_scenario_format::agent_question::config_facet::{
        CONFIG_FACETS, ConfigFacetEntry, ConfigFacets, ConfigSupport, NativeForm,
    };
    let mut log = TestLog::new("sac_m7_session_emitter_reads_the_targets_facet_table");
    let resolution = resolve_user("[agent-config]\ntelemetry = false\n");
    let agent = AgentSoftware::Claude;
    let version = Some("2.1.322 (Claude Code)".to_string());

    let authored = TargetAgent::new(agent, version.clone());
    assert!(
        matches!(
            authored.facet("telemetry").native_form,
            Some(NativeForm::Session(_))
        ),
        "the authored record carries the Session form: {:?}",
        authored.facet("telemetry")
    );
    let launch = Launch::new();
    let inputs = AgentConfigInputs {
        resolution: &resolution,
        extensions: Vec::new(),
        consent: &NoConsent,
        hook_runtime: Default::default(),
    };
    let facts = LaunchFacts::default();
    let plan = plan_for_launch(&inputs, &authored, &launch.context, &facts);
    log.record("authored", &plan);
    assert_eq!(line(&plan, "telemetry").result, ReportResult::Delivered);
    assert!(plan.delivery.env.iter().any(|(name, _)| name == "DISABLE_TELEMETRY"));

    const FLIPPED: &str = "synthetic: the telemetry record was flipped by the test";
    let entries: Vec<ConfigFacetEntry> = CONFIG_FACETS
        .entries()
        .map(|entry| {
            let mut entry = entry.clone();
            if entry.agent == agent && entry.key == "telemetry" {
                entry.support = ConfigSupport::Unsupported(FLIPPED);
            }
            entry
        })
        .collect();
    let table: &'static [ConfigFacetEntry] = Box::leak(entries.into_boxed_slice());
    let flipped = TargetAgent {
        facets: ConfigFacets::new(Box::leak(Box::new([table]))),
        ..TargetAgent::new(agent, version)
    };
    let plan = plan_for_launch(&inputs, &flipped, &launch.context, &facts);
    log.record("flipped", &plan);
    let telemetry = line(&plan, "telemetry");
    assert_eq!(telemetry.result, ReportResult::Unsupported, "{telemetry:?}");
    assert_eq!(telemetry.detail, FLIPPED);
    assert!(plan.delivery.env.is_empty(), "{:?}", plan.delivery.env);
}

/// The launch mode never changes a setting's value (operator decision of
/// 2026-12-06; Session-Settings.md § Delivery of session settings). A
/// headless Grok launch with `auto-memory` unset forces no memory setting
/// (no `--no-memory`, no `GROK_MEMORY`: Grok keeps its default); with
/// `auto-memory = false` the facet's form reaches it, `GROK_MEMORY=0`, the
/// variable Grok documents as the equivalent of `--no-memory`. Neither launch
/// passes `--no-subagents`: only `subagent-delegation = false` may, and that
/// key is not in the schema yet (SAC-M11).
#[test]
fn sac_m7_headless_grok_memory_and_subagents_follow_only_their_settings() {
    use ah_agents::AgentExecutor as _;
    let mut log =
        TestLog::new("sac_m7_headless_grok_memory_and_subagents_follow_only_their_settings");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let headless = |toml_text: &str| -> (Vec<String>, std::collections::BTreeMap<String, String>) {
        let launch = Launch::new();
        let plan = launch.plan(&resolve_user(toml_text), AgentSoftware::Grok, GROK, None);
        let mut config = ah_agents::AgentLaunchConfig::new(launch.home())
            .prompt("hi")
            .interactive(false)
            .working_dir(&launch.context.workspace)
            .copy_credentials(false);
        config.agent_config_args = plan.delivery.launch_args.clone();
        config.env_vars.extend(plan.delivery.env.iter().cloned());
        let command = runtime
            .block_on(ah_agents::grok::GrokAgent::new().prepare_launch(config))
            .expect("prepare the headless Grok launch");
        let argv: Vec<String> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let env = command
            .as_std()
            .get_envs()
            .filter_map(|(name, value)| {
                Some((
                    name.to_string_lossy().into_owned(),
                    value?.to_string_lossy().into_owned(),
                ))
            })
            .collect();
        (argv, env)
    };

    let (argv, env) = headless("[agent-config]\neffort = \"high\"\n");
    log.record("unset", (&argv, &env));
    assert!(
        argv.iter().any(|arg| arg == "-p"),
        "a headless launch: {argv:?}"
    );
    assert!(!argv.iter().any(|arg| arg == "--no-memory"), "{argv:?}");
    assert!(!argv.iter().any(|arg| arg == "--no-subagents"), "{argv:?}");
    assert!(!env.contains_key("GROK_MEMORY"), "{env:?}");

    let (argv, env) = headless("[agent-config]\nauto-memory = false\n");
    log.record("auto-memory = false", (&argv, &env));
    assert_eq!(
        env.get("GROK_MEMORY").map(String::as_str),
        Some("0"),
        "{env:?}"
    );
    assert!(!argv.iter().any(|arg| arg == "--no-subagents"), "{argv:?}");

    let (argv, env) = headless("[agent-config]\nauto-memory = true\n");
    log.record("auto-memory = true", (&argv, &env));
    assert_eq!(
        env.get("GROK_MEMORY").map(String::as_str),
        Some("1"),
        "{env:?}"
    );
    assert!(!argv.iter().any(|arg| arg == "--no-memory"), "{argv:?}");
}
