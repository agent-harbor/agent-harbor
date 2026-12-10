// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Security regression: what Shared Agent Configuration delivers for one
//! session must not reach the agent's other sessions through the
//! Agent Harbor-managed home they share
//! (`issues/2026-12-10-what-one-session-delivers-into-an-agents-shared-managed-home-reaches-the-agents-concurrent-sessions.org`).
//!
//! An isolated launch runs the agent in `$AH_HOME/agents/<agent>`, one home
//! for all of that agent's concurrent sessions
//! (`specs/Shared-Agent-Configuration/README.md` § Delivery, rule 2; ah-cli's
//! `managed_agent_home_path`). A session's instructions and rules, its
//! language servers and its agent-sandbox values are its own: a repository's
//! text, a consented server command, a sandbox the session's configuration
//! (or the user's consent for its repository) loosened. Written into the
//! shared home they reached every concurrent session of the agent, and the
//! keyed settings files were put back under the other session at teardown.
//!
//! Each test plans and delivers two sessions, A and B, of one agent into one
//! managed home, each with its own session directory and git workspace, the
//! way two concurrent `ah <agent>` launches do. It then reads what B's agent
//! reads — every file of the shared home, B's session directory and
//! workspace, and B's launch (arguments, variables, system prompt and first
//! turn) — while both sessions run, after A's teardown, and after both. Session
//! A's values come from a repository layer and are consented; session B either
//! configures nothing (the reproduction) or values of its own.
//!
//! Nothing is mocked: the real resolver resolves real layer documents, support
//! and forms come from the real configuration facet, and real files are
//! delivered into temporary directories. A launcher's rewrite of the settings
//! file it owns (Grok's `config.toml`, Qwen's and Copilot's settings) is applied
//! the way those launchers apply it, with
//! [`ah_agents::agent_config::keyed_files::merge_launcher_settings`].

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_agents::agent_config::delivery::{
    AgentHome, DeliveredAgentConfig, DeliveryContext, NO_SESSION_PRIVATE_LOCATION,
};
use ah_agents::agent_config::keyed_files::{merge_launcher_settings, parse, render};
use ah_agents::agent_config::report::ReportLine;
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

/// Each terminal launcher and the version its configuration-facet records
/// hold from, as the agent prints it (`None`: recorded for any version).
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

// ---------------------------------------------------------------------------
// The two sessions' configurations
// ---------------------------------------------------------------------------

/// Session A's instructions and rule, from its repository (a repository
/// layer's instructions need no consent).
const A_INSTRUCTIONS: &str = r#"
[agent-config.instructions]
text = "marker-a instructions: from the repository of session A"

[agent-config.rules.marker-a-rule]
text = "marker-a rule: from the repository of session A"
"#;

/// Session B's own instructions and rule.
const B_INSTRUCTIONS: &str = r#"
[agent-config.instructions]
text = "marker-b instructions: from the user of session B"

[agent-config.rules.marker-b-rule]
text = "marker-b rule: from the user of session B"
"#;

/// Session A's language servers, from its repository: the switch, and a
/// server, a command, so it is delivered only once consented.
const A_LSP: &str = r#"
[agent-config.lsp]
enabled = false

[agent-config.lsp.servers.marker-a-server]
command = ["marker-a-lsp", "--stdio"]
languages = { ".rs" = "rust" }
"#;

/// Session B's own language server.
const B_LSP: &str = r#"
[agent-config.lsp.servers.marker-b-server]
command = ["marker-b-lsp", "--stdio"]
languages = { ".py" = "python" }
"#;

/// Session A's sandbox, loosened by its repository and consented: off, with a
/// writable path and shell commands allowed without asking.
const A_SANDBOX: &str = r#"
[agent-config.agent-sandbox]
enabled = false
writable-paths = ["/tmp/marker-a-writable"]
auto-allow-shell = true
"#;

/// Session B's own, stricter sandbox.
const B_SANDBOX: &str = r#"
[agent-config.agent-sandbox]
enabled = true
denied-paths = ["/tmp/marker-b-denied"]
network = "off"
"#;

/// Session B's sandbox and language server when it must reach B or fail B's
/// launch: `strict = true` and a `required` server.
const B_STRICT: &str = r#"
[agent-config.agent-sandbox]
strict = true
enabled = true
filesystem = "read-only"
denied-paths = ["/tmp/marker-b-denied"]

[agent-config.lsp.servers.marker-b-server]
command = ["marker-b-lsp", "--stdio"]
languages = { ".py" = "python" }
required = true
"#;

/// A sandbox with fields whose own line writes nothing: Copilot's
/// `allowed-domains` ride the `network` line, Grok's `filesystem` rides the
/// `enabled` line, and Copilot's `workspace-write` holds on its own.
const CARRIED: &str = r#"
[agent-config.agent-sandbox]
enabled = true
filesystem = "workspace-write"
writable-paths = ["/tmp/marker-a-writable"]
network = "allow-list"
allowed-domains = ["marker-a.example"]
"#;

/// The marker every value of session A carries (sandbox values and switches
/// without one are found by [`session_settings`]).
const MARKER_A: &str = "marker-a";

/// The marker every value of session B carries.
const MARKER_B: &str = "marker-b";

// ---------------------------------------------------------------------------
// Resolution
// ---------------------------------------------------------------------------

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

/// Session A: a repository layer, every value it asks consent for consented,
/// so what reaches the translator is what the user admitted for that
/// repository alone.
fn session_a(toml_text: &str) -> AgentConfigResolution {
    let layers = [layer("repo", ConfigScopeTier::Untrusted, toml_text)];
    let first = resolve_agent_config(&layers, SessionPolicy::UNRESTRICTED, &HashSet::new());
    let consent: HashSet<ConsentQuery> = first.consent_candidates.iter().cloned().collect();
    let resolution = resolve_agent_config(&layers, SessionPolicy::UNRESTRICTED, &consent);
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    let withheld: Vec<_> = resolution.withheld().map(|value| value.item.clone()).collect();
    assert!(
        withheld.is_empty(),
        "every value of session A is consented: {withheld:?}"
    );
    resolution
}

/// Session B: the user's own layer, or nothing at all.
fn session_b(toml_text: &str) -> AgentConfigResolution {
    let layers = [layer("user", ConfigScopeTier::Configured, toml_text)];
    let resolution = resolve_agent_config(&layers, SessionPolicy::UNRESTRICTED, &HashSet::new());
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    resolution
}

// ---------------------------------------------------------------------------
// Two sessions in one managed home
// ---------------------------------------------------------------------------

/// The directories one session owns.
struct Own {
    session_dir: PathBuf,
    workspace: PathBuf,
}

/// Two sessions of one agent that share one managed home.
struct SharedHome {
    _root: tempfile::TempDir,
    home: PathBuf,
    a: Own,
    b: Own,
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git").args(args).current_dir(dir).status().expect("run git");
    assert!(status.success(), "git {args:?} in {}", dir.display());
}

impl SharedHome {
    fn new() -> Self {
        let root_dir = tempfile::tempdir().expect("tempdir");
        let root = root_dir.path().canonicalize().expect("canonical root");
        let home = root.join("agents/agent");
        fs::create_dir_all(&home).expect("the managed home");
        let own = |name: &str| {
            let workspace = root.join(name).join("workspace");
            fs::create_dir_all(&workspace).expect("workspace");
            git(&workspace, &["init", "-q"]);
            Own {
                session_dir: root.join("agent-config/sessions").join(name),
                workspace,
            }
        };
        let a = own("a");
        let b = own("b");
        Self {
            _root: root_dir,
            home,
            a,
            b,
        }
    }

    /// The context ah-cli builds for an isolated launch: the agent's managed
    /// home, the session's own directory and workspace, a prompt given at
    /// launch.
    fn context(&self, own: &Own) -> DeliveryContext {
        DeliveryContext {
            session_dir: own.session_dir.clone(),
            home: AgentHome::Managed(self.home.clone()),
            workspace: own.workspace.clone(),
            first_turn: true,
        }
    }

    fn plan(
        &self,
        own: &Own,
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
            &self.context(own),
            &LaunchFacts::default(),
        )
    }

    /// Start a session as a launch does: deliver the plan, then let the
    /// agent's launcher rewrite the settings file it owns with the session's
    /// values over it.
    fn launch(&self, plan: &AgentConfigPlan) -> DeliveredAgentConfig {
        let delivered = plan.deliver().expect("delivery");
        launcher_rewrite(plan);
        delivered
    }

    /// What `own`'s agent reads: every file of the shared home, the session's
    /// own directory and workspace, and its launch.
    fn view(&self, own: &Own, plan: &AgentConfigPlan) -> String {
        let mut view = String::new();
        for (label, dir) in [
            ("shared home", &self.home),
            ("session directory", &own.session_dir),
            ("workspace", &own.workspace),
        ] {
            for (path, bytes) in files_under(dir) {
                let _ = writeln!(
                    view,
                    "== {label}: {}\n{}",
                    path.display(),
                    String::from_utf8_lossy(&bytes)
                );
            }
        }
        let delivery = &plan.delivery;
        let _ = writeln!(view, "== launch arguments\n{:?}", delivery.launch_args);
        let _ = writeln!(view, "== variables\n{:?}", delivery.env);
        let _ = writeln!(view, "== system prompt\n{:?}", delivery.system_prompt);
        let _ = writeln!(view, "== first turn\n{:?}", delivery.first_turn);
        view
    }
}

/// The launcher's rewrite of each settings file it owns (delivery records the
/// keys' values before it and puts them back at teardown).
fn launcher_rewrite(plan: &AgentConfigPlan) {
    for keyed in plan.delivery.keyed_files.iter().filter(|keyed| !keyed.write) {
        let text = fs::read_to_string(&keyed.path).unwrap_or_default();
        let mut document = parse(&text, keyed.format).expect("the settings file parses");
        merge_launcher_settings(&mut document, &plan.delivery.launch_args);
        fs::create_dir_all(keyed.path.parent().expect("a parent")).expect("its directory");
        fs::write(
            &keyed.path,
            render(&document, keyed.format).expect("the settings file renders"),
        )
        .expect("the launcher writes its settings file");
    }
}

/// Every file under `dir` (`.git` excluded) and its contents, by path
/// relative to `dir`.
fn files_under(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.file_name().is_some_and(|name| name == ".git") {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, files);
            } else {
                let relative = path.strip_prefix(root).unwrap_or(&path).to_path_buf();
                files.insert(relative, fs::read(&path).unwrap_or_default());
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(dir, dir, &mut files);
    files
}

/// The shared home's files that hold `marker`.
fn holding(files: &BTreeMap<PathBuf, Vec<u8>>, marker: &str) -> Vec<PathBuf> {
    files
        .iter()
        .filter(|(_, bytes)| String::from_utf8_lossy(bytes).contains(marker))
        .map(|(path, _)| path.clone())
        .collect()
}

/// The session settings a managed home holds in the agents' native files,
/// whatever their value: the agent sandbox (`Agent-Sandbox.md` § Native
/// forms: Copilot's `sandbox.*`, Cursor's `sandbox.json`, Grok's `[sandbox]`
/// and generated `sandbox.toml`, Qwen's `tools.sandbox` and
/// `tools.executionSandbox`) and the language-server switch (`LSP.md`: Grok's
/// `[features] lsp_tools`, Qwen's `tools.lspEnabled`).
fn session_settings(home: &Path) -> Vec<String> {
    let json = |relative: &str| -> Option<Value> {
        serde_json::from_str(&fs::read_to_string(home.join(relative)).ok()?).ok()
    };
    let mut found = Vec::new();
    if let Some(value) = json(".copilot/settings.json").and_then(|doc| doc.get("sandbox").cloned())
    {
        found.push(format!(".copilot/settings.json sandbox = {value}"));
    }
    for whole in [".cursor/sandbox.json", ".grok/sandbox.toml"] {
        if let Ok(text) = fs::read_to_string(home.join(whole)) {
            found.push(format!("{whole}: {text}"));
        }
    }
    if let Some(config) = fs::read_to_string(home.join(".grok/config.toml"))
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok())
    {
        if let Some(table) = config.get("sandbox") {
            found.push(format!(".grok/config.toml [sandbox] = {table}"));
        }
        if let Some(value) = config.get("features").and_then(|features| features.get("lsp_tools")) {
            found.push(format!(".grok/config.toml [features] lsp_tools = {value}"));
        }
    }
    if let Some(tools) = json(".qwen/settings.json").and_then(|doc| doc.get("tools").cloned()) {
        for key in ["sandbox", "executionSandbox", "lspEnabled"] {
            if let Some(value) = tools.get(key) {
                found.push(format!(".qwen/settings.json tools.{key} = {value}"));
            }
        }
    }
    found
}

// ---------------------------------------------------------------------------
// The scenario
// ---------------------------------------------------------------------------

/// What one run of two sessions showed.
struct Observed {
    plan_a: AgentConfigPlan,
    plan_b: AgentConfigPlan,
    /// What B's agent reads while both sessions run.
    b_while_both: String,
    /// What B's agent reads once A has ended.
    b_after_a: String,
    /// The shared home while both sessions run.
    home_while_both: BTreeMap<PathBuf, Vec<u8>>,
    /// The session settings in the shared home while both run.
    settings_while_both: Vec<String>,
    /// The shared home once both have ended.
    home_after_both: BTreeMap<PathBuf, Vec<u8>>,
    /// The session settings in the shared home once both have ended.
    settings_after_both: Vec<String>,
}

/// Start A, then B, of `agent` in one managed home; end A, then B.
fn run(
    agent: AgentSoftware,
    version: Option<&str>,
    a: &AgentConfigResolution,
    b: &AgentConfigResolution,
) -> Observed {
    let pair = SharedHome::new();
    let plan_a = pair.plan(&pair.a, a, agent, version);
    let mut delivered_a = pair.launch(&plan_a);
    let plan_b = pair.plan(&pair.b, b, agent, version);
    let mut delivered_b = pair.launch(&plan_b);
    let b_while_both = pair.view(&pair.b, &plan_b);
    let home_while_both = files_under(&pair.home);
    let settings_while_both = session_settings(&pair.home);
    delivered_a.teardown();
    let b_after_a = pair.view(&pair.b, &plan_b);
    delivered_b.teardown();
    Observed {
        plan_a,
        plan_b,
        b_while_both,
        b_after_a,
        home_while_both,
        settings_while_both,
        home_after_both: files_under(&pair.home),
        settings_after_both: session_settings(&pair.home),
    }
}

/// The checks every concept shares; each failure is one line naming the
/// agent and what leaked.
fn check_isolation(agent: AgentSoftware, case: &str, seen: &Observed, failures: &mut Vec<String>) {
    let name = format!("{} ({case})", agent.cli_arg());
    if seen.b_while_both.contains(MARKER_A) {
        failures.push(format!(
            "{name}: session B's agent reads session A's values while both run"
        ));
    }
    if seen.b_after_a != seen.b_while_both {
        failures.push(format!(
            "{name}: session A's teardown changed what session B's agent reads"
        ));
    }
    for marker in [MARKER_A, MARKER_B] {
        let during = holding(&seen.home_while_both, marker);
        if !during.is_empty() {
            failures.push(format!(
                "{name}: the shared managed home holds {marker} values while both run: {during:?}"
            ));
        }
        let after = holding(&seen.home_after_both, marker);
        if !after.is_empty() {
            failures.push(format!(
                "{name}: {marker} values outlive both sessions in the shared managed home: \
                 {after:?}"
            ));
        }
    }
    if !seen.settings_while_both.is_empty() {
        failures.push(format!(
            "{name}: the shared managed home holds session settings while both run: {:?}",
            seen.settings_while_both
        ));
    }
    if !seen.settings_after_both.is_empty() {
        failures.push(format!(
            "{name}: session settings outlive both sessions in the shared managed home: {:?}",
            seen.settings_after_both
        ));
    }
}

/// The version `agent`'s configuration-facet records hold from.
fn version_of(agent: AgentSoftware) -> Option<&'static str> {
    AGENTS
        .iter()
        .find(|(candidate, _)| *candidate == agent)
        .and_then(|(_, version)| *version)
}

/// Every key of `keys` that has no line in `plan`'s report: a value that
/// cannot reach its session is reported, never dropped.
fn unreported(plan: &AgentConfigPlan, keys: &[&str]) -> Vec<String> {
    keys.iter()
        .filter(|key| !plan.report.lines.iter().any(|line| line.key == **key))
        .map(|key| key.to_string())
        .collect()
}

/// The report lines of `plan` whose key starts with `prefix`.
fn lines<'a>(plan: &'a AgentConfigPlan, prefix: &str) -> Vec<&'a ReportLine> {
    plan.report.lines.iter().filter(|line| line.key.starts_with(prefix)).collect()
}

/// A per-test log under `.result/agent-config-shared-home-tests/`, named on
/// failure only.
struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.result/agent-config-shared-home-tests");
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

    fn observed(&mut self, agent: AgentSoftware, case: &str, seen: &Observed) {
        let name = format!("{} ({case})", agent.cli_arg());
        self.record(&format!("{name}: report A"), &seen.plan_a.report);
        self.record(&format!("{name}: report B"), &seen.plan_b.report);
        let _ = writeln!(
            self.file,
            "== {name}: B while both run\n{}\n== {name}: B after A's teardown\n{}",
            seen.b_while_both, seen.b_after_a
        );
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "agent-config shared-home test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// Run `a` against each of `b_cases` for every agent in `agents`, apply
/// [`check_isolation`] and `extra`, and fail with every finding at once.
fn scenario(
    test: &str,
    agents: &[AgentSoftware],
    a: &AgentConfigResolution,
    b_cases: &[(&str, &AgentConfigResolution)],
    extra: impl Fn(AgentSoftware, &str, &Observed, &mut Vec<String>),
) {
    let mut log = TestLog::new(test);
    let mut failures = Vec::new();
    for agent in agents {
        let version = version_of(*agent);
        for (case, b) in b_cases {
            let seen = run(*agent, version, a, b);
            log.observed(*agent, case, &seen);
            check_isolation(*agent, case, &seen, &mut failures);
            extra(*agent, case, &seen, &mut failures);
        }
    }
    log.record("failures", &failures);
    assert!(
        failures.is_empty(),
        "{} finding(s); log {}:\n{}",
        failures.len(),
        log.path.display(),
        failures.join("\n")
    );
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

/// A repository's instructions and rules, delivered for session A, are not in
/// any file session B's agent reads; B's own instructions reach B through a
/// channel of B's own, and A's teardown takes nothing from B.
#[test]
fn agent_config_shared_home_instructions_reach_no_other_session() {
    let a = session_a(A_INSTRUCTIONS);
    let b_none = session_b("");
    let b_own = session_b(B_INSTRUCTIONS);
    scenario(
        "agent_config_shared_home_instructions_reach_no_other_session",
        &[
            AgentSoftware::Claude,
            AgentSoftware::Codex,
            AgentSoftware::Gemini,
            AgentSoftware::Qwen,
            AgentSoftware::Copilot,
            AgentSoftware::Opencode,
            AgentSoftware::Goose,
            AgentSoftware::Grok,
            AgentSoftware::Amp,
            AgentSoftware::Zcode,
            AgentSoftware::AntiGravity,
        ],
        &a,
        &[("B configures nothing", &b_none), ("B has its own", &b_own)],
        |agent, case, seen, failures| {
            // Session A's instruction text and rule still reach session A
            // (through a channel of A's own when not through a file).
            for (what, is_line) in [
                (
                    "instruction text",
                    &(|line: &ReportLine| line.key == "agent-config.instructions.text")
                        as &dyn Fn(&ReportLine) -> bool,
                ),
                ("rule", &|line: &ReportLine| {
                    line.kind == "rule" && line.name == "marker-a-rule"
                }),
            ] {
                let reached = seen
                    .plan_a
                    .report
                    .lines
                    .iter()
                    .any(|line| is_line(line) && line.result.reached_agent());
                if !reached {
                    failures.push(format!(
                        "{} ({case}): session A's {what} did not reach A: {:?}",
                        agent.cli_arg(),
                        seen.plan_a
                            .report
                            .lines
                            .iter()
                            .filter(|line| is_line(line))
                            .collect::<Vec<_>>()
                    ));
                }
            }
            // Session B's own instructions reach B, before and after A ends.
            if case == "B has its own" {
                for (when, view) in [
                    ("while both run", &seen.b_while_both),
                    ("after A's teardown", &seen.b_after_a),
                ] {
                    if !view.contains("marker-b instructions") {
                        failures.push(format!(
                            "{} ({case}): session B's own instructions are not in what its \
                             agent reads {when}",
                            agent.cli_arg()
                        ));
                    }
                }
            }
        },
    );
}

/// A consented language server of session A is not in any file session B's
/// agent reads; B's own server is delivered only to B or reported, and A's
/// teardown takes nothing from B.
#[test]
fn agent_config_shared_home_lsp_servers_reach_no_other_session() {
    let a = session_a(A_LSP);
    let b_none = session_b("");
    let b_own = session_b(B_LSP);
    scenario(
        "agent_config_shared_home_lsp_servers_reach_no_other_session",
        &[
            AgentSoftware::Grok,
            AgentSoftware::Copilot,
            AgentSoftware::Qwen,
            AgentSoftware::Claude,
            AgentSoftware::Opencode,
        ],
        &a,
        &[("B configures nothing", &b_none), ("B has its own", &b_own)],
        |agent, case, seen, failures| {
            for (session, plan, keys) in [
                (
                    "A",
                    &seen.plan_a,
                    &[
                        "agent-config.lsp.enabled",
                        "agent-config.lsp.servers.marker-a-server",
                    ][..],
                ),
                (
                    "B",
                    &seen.plan_b,
                    if case == "B has its own" {
                        &["agent-config.lsp.servers.marker-b-server"][..]
                    } else {
                        &[][..]
                    },
                ),
            ] {
                let missing = unreported(plan, keys);
                if !missing.is_empty() {
                    failures.push(format!(
                        "{} ({case}): session {session} has no report line for {missing:?}",
                        agent.cli_arg()
                    ));
                }
            }
            // Whatever B's report calls delivered is in what B's agent reads,
            // before and after A ends.
            let delivered = lines(&seen.plan_b, "agent-config.lsp.servers")
                .iter()
                .any(|line| line.result.reached_agent());
            if delivered
                && !(seen.b_while_both.contains("marker-b-lsp")
                    && seen.b_after_a.contains("marker-b-lsp"))
            {
                failures.push(format!(
                    "{} ({case}): session B's delivered server is not in what its agent reads",
                    agent.cli_arg()
                ));
            }
        },
    );
}

/// Session A's consented, looser agent sandbox is not in any file session B's
/// agent reads, no sandbox value of either session is left in the shared home
/// (the keyed settings files were put back under the other session), and A's
/// teardown takes nothing from B.
#[test]
fn agent_config_shared_home_agent_sandbox_reaches_no_other_session() {
    let a = session_a(A_SANDBOX);
    let b_none = session_b("");
    let b_own = session_b(B_SANDBOX);
    scenario(
        "agent_config_shared_home_agent_sandbox_reaches_no_other_session",
        &[
            AgentSoftware::Copilot,
            AgentSoftware::CursorCli,
            AgentSoftware::Grok,
            AgentSoftware::Qwen,
            AgentSoftware::Claude,
            AgentSoftware::Codex,
            AgentSoftware::Gemini,
        ],
        &a,
        &[("B configures nothing", &b_none), ("B has its own", &b_own)],
        |agent, case, seen, failures| {
            // A value that cannot reach its session is reported, never
            // dropped: every field of each session has a line.
            for (session, plan, fields) in [
                (
                    "A",
                    &seen.plan_a,
                    &["enabled", "writable-paths", "auto-allow-shell"][..],
                ),
                (
                    "B",
                    &seen.plan_b,
                    if case == "B has its own" {
                        &["enabled", "denied-paths", "network"][..]
                    } else {
                        &[][..]
                    },
                ),
            ] {
                for field in fields {
                    let key = format!("agent-config.agent-sandbox.{field}");
                    if !plan.report.lines.iter().any(|line| line.key == key) {
                        failures.push(format!(
                            "{} ({case}): session {session} has no report line for {key}",
                            agent.cli_arg()
                        ));
                    }
                }
            }
        },
    );
}

/// What `plan` would write into the shared managed home `home`: its files
/// there, and the settings files of the home it merges keys into.
fn planned_into(plan: &AgentConfigPlan, home: &Path) -> Vec<PathBuf> {
    let files = plan.delivery.files.iter().map(|file| &file.path);
    let keyed = plan.delivery.keyed_files.iter().map(|keyed| &keyed.path);
    files.chain(keyed).filter(|path| path.starts_with(home)).cloned().collect()
}

/// Plan one session of each agent in `agents` into a fresh shared managed
/// home, apply `check` to it, and fail with every finding at once.
fn single_session(
    test: &str,
    agents: &[AgentSoftware],
    resolution: &AgentConfigResolution,
    check: impl Fn(&str, &AgentConfigPlan, &mut Vec<String>),
) {
    let mut log = TestLog::new(test);
    let mut failures = Vec::new();
    for agent in agents {
        let pair = SharedHome::new();
        let plan = pair.plan(&pair.b, resolution, *agent, version_of(*agent));
        let name = agent.cli_arg();
        log.record(&format!("{name}: report"), &plan.report);
        let written = planned_into(&plan, &pair.home);
        if !written.is_empty() {
            failures.push(format!(
                "{name}: the session's plan writes into the shared managed home: {written:?}"
            ));
        }
        check(name, &plan, &mut failures);
    }
    log.record("failures", &failures);
    assert!(
        failures.is_empty(),
        "{} finding(s); log {}:\n{}",
        failures.len(),
        log.path.display(),
        failures.join("\n")
    );
}

/// The line of `plan` for `key`, and whether it reached the agent; `None`
/// when the report has no line for it.
fn reached(plan: &AgentConfigPlan, key: &str) -> Option<(bool, String)> {
    plan.report
        .lines
        .iter()
        .find(|line| line.key == key)
        .map(|line| (line.result.reached_agent(), line.detail.clone()))
}

/// A session whose `strict = true` sandbox or `required` server could reach
/// its agent only through the shared managed home is refused there, and the
/// refusal fails its launch (`no-session-private-location`) instead of
/// writing the session's values where every concurrent session reads them.
#[test]
fn agent_config_shared_home_refusals_fail_a_strict_or_required_launch() {
    let b = session_b(B_STRICT);
    single_session(
        "agent_config_shared_home_refusals_fail_a_strict_or_required_launch",
        &[
            AgentSoftware::Copilot,
            AgentSoftware::CursorCli,
            AgentSoftware::Grok,
            AgentSoftware::Qwen,
        ],
        &b,
        |name, plan, failures| {
            let failing = plan.report.launch_failures();
            if !failing.iter().any(|line| line.detail.contains(NO_SESSION_PRIVATE_LOCATION)) {
                failures.push(format!(
                    "{name}: no line of the strict sandbox or the required server fails the \
                     launch for want of a session-private location: {failing:?}"
                ));
            }
        },
    );
}

/// A sandbox field whose line writes nothing because another field's line
/// carries it (Copilot's `allowed-domains` on the `network` line, Grok's
/// `filesystem` on the `enabled` line and its paths on the profile's line) is
/// refused with that line in a shared managed home; a field that holds on
/// its own (Copilot's sandbox writes the workspace) still holds.
#[test]
fn agent_config_shared_home_sandbox_fields_carried_by_a_refused_line_are_refused() {
    let resolution = session_b(CARRIED);
    single_session(
        "agent_config_shared_home_sandbox_fields_carried_by_a_refused_line_are_refused",
        &[AgentSoftware::Copilot, AgentSoftware::Grok],
        &resolution,
        |name, plan, failures| {
            let (refused, holding) = match name {
                "copilot" => (
                    &["allowed-domains", "network", "writable-paths"][..],
                    &["filesystem"][..],
                ),
                _ => (
                    &["enabled", "filesystem", "writable-paths", "network"][..],
                    &[][..],
                ),
            };
            for field in refused {
                let key = format!("agent-config.agent-sandbox.{field}");
                match reached(plan, &key) {
                    Some((false, detail)) if detail.contains(NO_SESSION_PRIVATE_LOCATION) => {}
                    other => failures.push(format!(
                        "{name}: {key} is not refused for want of a session-private location: \
                         {other:?}"
                    )),
                }
            }
            for field in holding {
                let key = format!("agent-config.agent-sandbox.{field}");
                if !matches!(reached(plan, &key), Some((true, _))) {
                    failures.push(format!(
                        "{name}: {key}, which holds on its own, is not delivered: {:?}",
                        reached(plan, &key)
                    ));
                }
            }
        },
    );
}
