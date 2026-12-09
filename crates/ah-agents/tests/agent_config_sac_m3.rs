// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M3 Verification tests of the instructions and rules translator
//! (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! `specs/Shared-Agent-Configuration/Instructions-and-Rules.md`).
//!
//! No mocks: the configuration is resolved by the real resolver from real
//! layer documents, the translator plans against the authored configuration
//! facet, and delivery writes the native files into real temporary homes and
//! git workspaces, where the tests read them back and check that teardown
//! leaves nothing behind.
//!
//! Golden files live in `tests/golden/agent_config/rules/`, named
//! `<agent>.<apply>.<native extension>.golden` (the workspace's absolute path
//! written as `<workspace>`); run with `AH_UPDATE_GOLDEN=1` to rewrite them
//! after an intended change, and review the diff.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext};
use ah_agents::agent_config::report::{ReportLine, ReportResult};
use ah_agents::agent_config::{AgentConfigInputs, AgentConfigPlan, TargetAgent, plan};
use ah_config_types::agent_config::{AgentConfigResolution, NoConsent, resolve_agent_config};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use ah_process_output::ReliableOutput as _;
use ah_scenario_format::agent_question::config_facet_records::SEEDED_VERSIONS;

/// A per-test log under `.result/sac-m3-tests/`, named on failure only.
struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/sac-m3-tests");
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
                "SAC-M3 test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// Resolve `[agent-config]` from one user-layer document.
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
        &NoConsent,
    );
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    resolution
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?} in {}", dir.display());
}

/// A temporary launch: a managed (or host) home and a git workspace whose
/// `files` are committed.
struct Launch {
    _root: tempfile::TempDir,
    home: PathBuf,
    workspace: PathBuf,
    context: DeliveryContext,
}

impl Launch {
    fn new(managed: bool, files: &[(&str, &str)]) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let home = root.path().join("home");
        let workspace = root.path().join("workspace");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        git(&workspace, &["init", "-q"]);
        for (name, text) in files {
            let path = workspace.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        fs::write(workspace.join("README.md"), "tracked\n").unwrap();
        git(&workspace, &["add", "-A"]);
        git(&workspace, &["commit", "-q", "-m", "init"]);
        let context = DeliveryContext {
            session_dir: root.path().join("session"),
            home: if managed {
                AgentHome::Managed(home.clone())
            } else {
                AgentHome::Host(home.clone())
            },
            workspace: workspace.clone(),
            first_turn: true,
        };
        Self {
            _root: root,
            home,
            workspace,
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
        plan(
            &inputs,
            &TargetAgent::new(agent, version.map(str::to_string)),
            &self.context,
        )
    }

    /// Every file (with its contents) and directory under the home, the
    /// workspace and the session directory.
    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        for root in [&self.home, &self.workspace, &self.context.session_dir] {
            walk(root, &mut files);
        }
        files
    }
}

fn walk(dir: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.file_name().is_some_and(|name| name == ".git") {
            // The exclude block is checked through the plan; objects are git's.
            continue;
        }
        if path.is_dir() {
            // A directory is an entry too, so one delivery created and
            // teardown left behind shows up.
            files.insert(path.clone(), b"<directory>".to_vec());
            walk(&path, files);
        } else {
            files.insert(path.clone(), fs::read(&path).unwrap());
        }
    }
}

fn line<'a>(plan: &'a AgentConfigPlan, kind: &str, name: &str) -> &'a ReportLine {
    plan.report
        .lines
        .iter()
        .find(|line| line.kind == kind && line.name == name)
        .unwrap_or_else(|| panic!("a {kind} line for {name}: {:#?}", plan.report.lines))
}

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/agent_config/rules")
}

fn check_golden(name: &str, actual: &str, log: &mut TestLog) {
    let path = golden_dir().join(name);
    log.record(name, actual);
    if std::env::var_os("AH_UPDATE_GOLDEN").is_some() {
        fs::create_dir_all(golden_dir()).expect("create the golden directory");
        fs::write(&path, actual).expect("write the golden file");
        return;
    }
    let expected = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("golden file {}: {error}", path.display()));
    assert_eq!(
        actual,
        expected,
        "the native rule differs from {}",
        path.display()
    );
}

/// One rule per `apply` value, each with a text no other rule shares, so
/// where a rule's text ends up shows where the rule was delivered.
const FOUR_RULES: &str = r#"
[agent-config.instructions]
text = "Answer in English."

[agent-config.rules.always-rule]
text = "RULE-ALWAYS: prefer small functions."

[agent-config.rules.paths-rule]
text = "RULE-PATHS: Rust files use anyhow for errors."
apply = "paths"
paths = ["**/*.rs"]

[agent-config.rules.decision-rule]
text = "RULE-DECISION: how to write migrations."
apply = "model-decision"
description = "Database migrations"

[agent-config.rules.manual-rule]
text = "RULE-MANUAL: release checklist."
apply = "manual"
description = "Release checklist"
"#;

/// How an agent delivers a rule, as Instructions-and-Rules.md § Native forms
/// and § Rules state it (written out here, not read from the facet, so a
/// facet record that widens or narrows a mapping fails the test).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Expect {
    /// In a native rule file with this extension (golden), under the home or
    /// the workspace directory named.
    File(&'static str, &'static str),
    /// Folded into the user-level instructions file at this home path.
    Folded(&'static str),
    /// Not delivered: `unsupported`.
    No,
}

use Expect::{File, Folded, No};

/// The agents whose `rules` record the facet seeds, and the expected
/// delivery of [always, paths, model-decision, manual].
const MAPPING: &[(AgentSoftware, [Expect; 4])] = &[
    (
        AgentSoftware::Claude,
        [
            File(".claude/rules", "md"),
            File(".claude/rules", "md"),
            No,
            No,
        ],
    ),
    (
        AgentSoftware::Codex,
        [Folded(".codex/AGENTS.md"), No, No, No],
    ),
    (
        AgentSoftware::Gemini,
        [Folded(".gemini/GEMINI.md"), No, No, No],
    ),
    (AgentSoftware::Qwen, [Folded(".qwen/QWEN.md"), No, No, No]),
    (
        AgentSoftware::Copilot,
        [
            File(".copilot/instructions", "instructions.md"),
            File(".copilot/instructions", "instructions.md"),
            No,
            No,
        ],
    ),
    (
        AgentSoftware::CursorCli,
        [
            File(".cursor/rules", "mdc"),
            File(".cursor/rules", "mdc"),
            File(".cursor/rules", "mdc"),
            File(".cursor/rules", "mdc"),
        ],
    ),
    (
        AgentSoftware::Opencode,
        [Folded(".config/opencode/AGENTS.md"), No, No, No],
    ),
    (
        AgentSoftware::Goose,
        [Folded(".config/goose/.goosehints"), No, No, No],
    ),
    (AgentSoftware::Grok, [File(".grok/rules", "md"), No, No, No]),
    (
        AgentSoftware::Amp,
        [
            Folded(".config/amp/AGENTS.md"),
            File(".config/amp/agent-config-rules", "md"),
            No,
            No,
        ],
    ),
    (
        AgentSoftware::Zcode,
        [Folded(".zcode/AGENTS.md"), No, No, No],
    ),
    (
        AgentSoftware::AntiGravity,
        [
            File(".gemini/config/rules", "md"),
            File(".gemini/config/rules", "md"),
            File(".gemini/config/rules", "md"),
            File(".gemini/config/rules", "md"),
        ],
    ),
    (AgentSoftware::Muse, [No, No, No, No]),
    (AgentSoftware::MinimaxCode, [No, No, No, No]),
    (AgentSoftware::Cursor, [No, No, No, No]),
    (AgentSoftware::Antigravity, [No, No, No, No]),
];

const RULES: [(&str, &str, &str); 4] = [
    ("always-rule", "always", "RULE-ALWAYS"),
    ("paths-rule", "paths", "RULE-PATHS"),
    ("decision-rule", "model-decision", "RULE-DECISION"),
    ("manual-rule", "manual", "RULE-MANUAL"),
];

/// `always`, `paths`, `model-decision` and `manual` map to each agent's
/// native form or to an `unsupported` report, never to a wider apply: a rule
/// reported unsupported has its text in no delivered file and in no text the
/// launch hands the agent, and a rule delivered as a file has exactly the
/// frontmatter of its `apply` value (golden files). Teardown removes every
/// delivered file and leaves the tracked workspace as it was.
#[test]
fn sac_m3_rules_apply_mapping_per_agent() {
    let mut log = TestLog::new("sac_m3_rules_apply_mapping_per_agent");
    let resolution = resolve_user(FOUR_RULES);
    let seeded: HashMap<AgentSoftware, Option<&str>> = SEEDED_VERSIONS.iter().copied().collect();
    let covered: HashSet<AgentSoftware> = MAPPING.iter().map(|(agent, _)| *agent).collect();
    assert_eq!(
        covered,
        seeded.keys().copied().collect::<HashSet<_>>(),
        "the mapping covers every launcher agent the facet seeds"
    );

    for (agent, expected) in MAPPING {
        let version = seeded[agent];
        let launch = Launch::new(true, &[]);
        let before = launch.snapshot();
        let planned = launch.plan(&resolution, *agent, version);
        log.record(&format!("{agent:?} {version:?} report"), &planned.report);
        log.record(&format!("{agent:?} delivery"), &planned.delivery);
        let mut delivered = planned.deliver().expect("deliver");
        let after = launch.snapshot();
        // The text the launch hands the agent outside files.
        let handed = format!(
            "{}\n{}",
            planned.delivery.system_prompt.clone().unwrap_or_default(),
            planned.delivery.first_turn.clone().unwrap_or_default()
        );
        let new_files: BTreeMap<&PathBuf, String> = after
            .iter()
            .filter(|(path, _)| !before.contains_key(*path))
            .map(|(path, bytes)| (path, String::from_utf8_lossy(bytes).into_owned()))
            .collect();

        for ((name, apply, marker), expect) in RULES.iter().zip(expected) {
            let line = line(&planned, "rule", name);
            let holders: Vec<&PathBuf> = new_files
                .iter()
                .filter(|(_, text)| text.contains(marker))
                .map(|(path, _)| *path)
                .collect();
            let context = format!("{agent:?} {apply}: {line:?}, files holding it: {holders:?}");
            match expect {
                No => {
                    assert_eq!(line.result, ReportResult::Unsupported, "{context}");
                    assert!(holders.is_empty(), "never a wider apply: {context}");
                    assert!(
                        !handed.contains(marker),
                        "not in the prompt either: {context}"
                    );
                }
                Folded(instructions) => {
                    assert_eq!(line.result, ReportResult::Delivered, "{context}");
                    assert!(
                        line.detail.starts_with("folded into the instructions"),
                        "{context}"
                    );
                    assert_eq!(holders, [&launch.home.join(instructions)], "{context}");
                }
                File(dir, extension) => {
                    assert!(matches!(line.result, ReportResult::Delivered), "{context}");
                    let base = if *dir == ".cursor/rules" {
                        launch.workspace.join(dir)
                    } else {
                        launch.home.join(dir)
                    };
                    let path = base.join(format!("{name}.{extension}"));
                    assert_eq!(holders, [&path], "{context}");
                    let text = new_files[&path]
                        .replace(&launch.workspace.display().to_string(), "<workspace>");
                    check_golden(
                        &format!("{}.{apply}.{extension}.golden", agent.cli_arg()),
                        &text,
                        &mut log,
                    );
                }
            }
        }
        delivered.teardown();
        assert_eq!(
            launch.snapshot(),
            before,
            "{agent:?}: teardown leaves the tree as it was"
        );
    }
}

/// With `agents-md` on (the default, and set explicitly), a Gemini CLI launch
/// names a session-owned settings file whose `context.fileName` lists
/// `AGENTS.md` beside `GEMINI.md`, and a Claude Code launch in a repository
/// with `CLAUDE.md` and `AGENTS.md` imports `AGENTS.md` from the delivered
/// user-level `CLAUDE.md`. The negative cases: a user setting that outranks
/// the session's defaults, a workspace with no `CLAUDE.md`, and a host-home
/// launch whose instructions go to the system prompt, which cannot import.
#[test]
fn sac_m3_agents_md_read_by_gemini_and_claude() {
    let mut log = TestLog::new("sac_m3_agents_md_read_by_gemini_and_claude");
    for config in [
        "[agent-config.instructions]\ntext = \"Answer in English.\"\n",
        "[agent-config.instructions]\ntext = \"Answer in English.\"\nagents-md = true\n",
    ] {
        let resolution = resolve_user(config);

        // Gemini CLI 0.68.0: the workspace's settings, excluded for the
        // session, keep the user's own context file names.
        let launch = Launch::new(true, &[("AGENTS.md", "Use tabs.\n")]);
        fs::create_dir_all(launch.home.join(".gemini")).unwrap();
        fs::write(
            launch.home.join(".gemini/settings.json"),
            "{\n  // the user's own\n  \"context\": {\"fileName\": \"CONTEXT.md\"}\n}\n",
        )
        .unwrap();
        let before = launch.snapshot();
        let planned = launch.plan(&resolution, AgentSoftware::Gemini, Some("0.68.0"));
        log.record("gemini report", &planned.report);
        let agents_md = line(&planned, "setting", "instructions.agents-md");
        assert_eq!(agents_md.result, ReportResult::Partial, "{agents_md:?}");
        assert!(agents_md.detail.contains("trusts"), "{agents_md:?}");
        let mut delivered = planned.deliver().expect("deliver");
        let settings_path = launch.workspace.join(".gemini/settings.json");
        let settings: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&settings_path).expect("the settings file"))
                .expect("JSON settings");
        assert_eq!(
            settings["context"]["fileName"],
            serde_json::json!(["CONTEXT.md", "AGENTS.md"]),
            "the settings list AGENTS.md beside the user's own names"
        );
        let status = Command::new("git")
            .args(["status", "--porcelain", "--untracked-files=all"])
            .current_dir(&launch.workspace)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .reliable_output()
            .expect("git status");
        assert!(
            status.stdout.is_empty(),
            "the delivered settings are excluded from git for the session: {}",
            String::from_utf8_lossy(&status.stdout)
        );
        assert!(
            fs::read_to_string(launch.home.join(".gemini/GEMINI.md"))
                .unwrap()
                .contains("Answer in English."),
            "the instructions are Gemini's user-level GEMINI.md"
        );
        delivered.teardown();
        assert_eq!(
            launch.snapshot(),
            before,
            "teardown leaves the tree as it was"
        );

        // A tracked workspace settings file without AGENTS.md is the
        // repository's: reported, not replaced.
        let launch = Launch::new(
            true,
            &[
                ("AGENTS.md", "Use tabs.\n"),
                (
                    ".gemini/settings.json",
                    "{\"context\": {\"fileName\": \"GEMINI.md\"}}\n",
                ),
            ],
        );
        let planned = launch.plan(&resolution, AgentSoftware::Gemini, Some("0.68.0"));
        let agents_md = line(&planned, "setting", "instructions.agents-md");
        assert_eq!(agents_md.result, ReportResult::Unsupported, "{agents_md:?}");
        assert!(
            agents_md.detail.contains("location-occupied"),
            "{agents_md:?}"
        );
        assert!(
            !planned.delivery.files.iter().any(|file| file.path.ends_with("settings.json")),
            "{:?}",
            planned.delivery
        );
        let before = launch.snapshot();
        let mut delivered = planned.deliver().expect("deliver");
        let settings_path = launch.workspace.join(".gemini/settings.json");
        assert_eq!(
            launch.snapshot().get(&settings_path),
            before.get(&settings_path),
            "the tracked settings file is not modified"
        );
        delivered.teardown();
        assert_eq!(launch.snapshot(), before, "the tracked files are untouched");

        // An untracked settings file the user left in the workspace is not
        // Agent Harbor's either: reported, its bytes kept.
        let launch = Launch::new(true, &[("AGENTS.md", "Use tabs.\n")]);
        let user_settings = "{\"theme\": \"dark\"}\n";
        fs::create_dir_all(launch.workspace.join(".gemini")).unwrap();
        fs::write(
            launch.workspace.join(".gemini/settings.json"),
            user_settings,
        )
        .unwrap();
        let before = launch.snapshot();
        let planned = launch.plan(&resolution, AgentSoftware::Gemini, Some("0.68.0"));
        let agents_md = line(&planned, "setting", "instructions.agents-md");
        assert_eq!(agents_md.result, ReportResult::Unsupported, "{agents_md:?}");
        assert!(
            agents_md.detail.contains("location-occupied"),
            "{agents_md:?}"
        );
        let mut delivered = planned.deliver().expect("deliver");
        assert_eq!(
            fs::read_to_string(launch.workspace.join(".gemini/settings.json")).unwrap(),
            user_settings,
            "the user's settings file is not overwritten"
        );
        delivered.teardown();
        assert_eq!(
            launch.snapshot(),
            before,
            "teardown leaves the tree as it was"
        );

        // Claude Code 2.1.322 in a repository with CLAUDE.md and AGENTS.md.
        let tracked = [
            ("CLAUDE.md", "Project rules.\n"),
            ("AGENTS.md", "Use tabs.\n"),
        ];
        let launch = Launch::new(true, &tracked);
        let before = launch.snapshot();
        let planned = launch.plan(&resolution, AgentSoftware::Claude, Some("2.1.322"));
        log.record("claude report", &planned.report);
        let agents_md = line(&planned, "setting", "instructions.agents-md");
        assert_eq!(agents_md.result, ReportResult::Delivered, "{agents_md:?}");
        let mut delivered = planned.deliver().expect("deliver");
        let claude_md = fs::read_to_string(launch.home.join(".claude/CLAUDE.md"))
            .expect("the delivered user-level CLAUDE.md");
        let import = format!("@{}", launch.workspace.join("AGENTS.md").display());
        assert!(
            claude_md.lines().any(|line| line == import),
            "the import names the workspace's AGENTS.md by absolute path: {claude_md}"
        );
        assert!(claude_md.contains("Answer in English."), "{claude_md}");
        delivered.teardown();
        assert_eq!(launch.snapshot(), before, "the tracked files are untouched");

        // No CLAUDE.md: Claude Code reads AGENTS.md itself; nothing imported.
        let launch = Launch::new(true, &[("AGENTS.md", "Use tabs.\n")]);
        let planned = launch.plan(&resolution, AgentSoftware::Claude, Some("2.1.322"));
        let file = planned
            .delivery
            .files
            .iter()
            .find(|file| file.path.ends_with(".claude/CLAUDE.md"))
            .expect("the instructions file");
        assert!(!String::from_utf8_lossy(&file.contents).contains("AGENTS.md"));

        // A host-home launch: the instructions go to the system prompt, which
        // cannot carry an import, and the report says so.
        let launch = Launch::new(false, &tracked);
        let planned = launch.plan(&resolution, AgentSoftware::Claude, Some("2.1.322"));
        log.record("claude host-home report", &planned.report);
        assert!(planned.delivery.files.is_empty(), "{:?}", planned.delivery);
        let text = line(&planned, "instructions", "text");
        assert_eq!(text.result, ReportResult::Delivered, "{text:?}");
        assert!(text.detail.starts_with("system prompt"), "{text:?}");
        assert!(
            planned
                .delivery
                .system_prompt
                .as_deref()
                .is_some_and(|prompt| prompt.contains("Answer in English.")),
            "{:?}",
            planned.delivery
        );
        let agents_md = line(&planned, "setting", "instructions.agents-md");
        assert_eq!(agents_md.result, ReportResult::Unsupported, "{agents_md:?}");
    }
}

/// The fallback chain past the system prompt: an agent with no instruction
/// file Agent Harbor can use and no system-prompt channel gets its
/// instructions in the first user turn (`partial: first-turn only`), and a
/// launch with no initial prompt reports them `unsupported`.
#[test]
fn sac_m3_instructions_fall_back_to_the_first_turn() {
    let resolution = resolve_user(FOUR_RULES);
    let mut launch = Launch::new(true, &[]);
    let planned = launch.plan(
        &resolution,
        AgentSoftware::CursorCli,
        Some("2026.11.10-731fb78"),
    );
    let text = line(&planned, "instructions", "text");
    assert_eq!(text.result, ReportResult::Partial, "{text:?}");
    assert!(text.detail.contains("first-turn only"), "{text:?}");
    let first_turn = planned.delivery.first_turn.as_deref().expect("first-turn text");
    assert!(first_turn.contains("Answer in English."), "{first_turn}");
    assert!(planned.delivery.system_prompt.is_none());

    launch.context.first_turn = false;
    let planned = launch.plan(
        &resolution,
        AgentSoftware::CursorCli,
        Some("2026.11.10-731fb78"),
    );
    let text = line(&planned, "instructions", "text");
    assert_eq!(text.result, ReportResult::Unsupported, "{text:?}");
    assert!(planned.delivery.first_turn.is_none());
    // A Codex launch on the user's own home: no file, no system prompt, the
    // first user turn.
    let launch = Launch::new(false, &[]);
    let planned = launch.plan(&resolution, AgentSoftware::Codex, Some("0.167.1"));
    let rule = line(&planned, "rule", "always-rule");
    assert_eq!(rule.result, ReportResult::Partial, "{rule:?}");
    assert!(
        rule.detail.contains("no-session-private-location"),
        "{rule:?}"
    );
    assert!(planned.delivery.files.is_empty());
}

/// The launch report's `agents-md` line agrees with the configuration facet
/// for every agent the facet seeds (SAC-AREQ5: the facet is the only source
/// of support). A record that does not deliver gets an `unsupported` line
/// with the record's own reason, for the default `true` as well as an
/// explicit one; a record that delivers never gets an `unsupported` line.
/// Qwen Code is the case this guards: its record said `supported` while the
/// launcher, having no settings document of the session's own, reported it
/// `unsupported` on every launch.
#[test]
fn sac_m3_agents_md_report_agrees_with_the_facet() {
    use ah_scenario_format::agent_question::config_facet::ConfigSupport;
    use ah_scenario_format::agent_question::config_facet_records::INSTRUCTIONS_AGENTS_MD;

    let mut log = TestLog::new("sac_m3_agents_md_report_agrees_with_the_facet");
    let tracked = [
        ("CLAUDE.md", "Project rules.\n"),
        ("AGENTS.md", "Use tabs.\n"),
    ];
    for (config, explicit) in [
        (
            "[agent-config.instructions]\ntext = \"Answer in English.\"\n",
            false,
        ),
        (
            "[agent-config.instructions]\ntext = \"Answer in English.\"\nagents-md = true\n",
            true,
        ),
    ] {
        let resolution = resolve_user(config);
        for &(agent, version) in SEEDED_VERSIONS {
            let support = TargetAgent::new(agent, version.map(str::to_string))
                .facet(INSTRUCTIONS_AGENTS_MD)
                .support;
            let launch = Launch::new(true, &tracked);
            let planned = launch.plan(&resolution, agent, version);
            let found = planned
                .report
                .lines
                .iter()
                .find(|line| line.kind == "setting" && line.name == "instructions.agents-md");
            let context =
                format!("{agent:?} {version:?} explicit={explicit}: {support:?}, {found:?}");
            log.record(&context, ());
            match support {
                ConfigSupport::Supported | ConfigSupport::Partial(_) => {
                    if let Some(line) = found {
                        assert_ne!(line.result, ReportResult::Unsupported, "{context}");
                    }
                }
                ConfigSupport::Unsupported(reason) => {
                    let line = found.unwrap_or_else(|| panic!("a line: {context}"));
                    assert_eq!(line.result, ReportResult::Unsupported, "{context}");
                    assert_eq!(line.detail, reason, "the facet's reason: {context}");
                }
                ConfigSupport::Unverified(reason) => {
                    // An unverified record is reported when a layer set it.
                    if explicit {
                        let line = found.unwrap_or_else(|| panic!("a line: {context}"));
                        assert_eq!(line.result, ReportResult::Unsupported, "{context}");
                        assert_eq!(line.detail, format!("unverified: {reason}"), "{context}");
                    } else {
                        assert!(found.is_none(), "{context}");
                    }
                }
            }
        }
    }
    // The case this test was written for, by name.
    let qwen_version = SEEDED_VERSIONS
        .iter()
        .find(|(agent, _)| *agent == AgentSoftware::Qwen)
        .and_then(|(_, version)| *version)
        .map(str::to_string);
    let qwen = TargetAgent::new(AgentSoftware::Qwen, qwen_version).facet(INSTRUCTIONS_AGENTS_MD);
    assert!(
        matches!(qwen.support, ConfigSupport::Unsupported(_)),
        "Qwen Code's agents-md record matches what the launcher can deliver: {qwen:?}"
    );
}

/// A `required` rule for another agent is reported `ignored`, not dropped,
/// and does not fail the launch: `required` applies only where `agents`
/// includes the launched agent (Instructions-and-Rules.md; the pending
/// concepts' test of the same property moved to hooks when rules got their
/// emitter). For the agent it names, the same rule is delivered.
#[test]
fn sac_m3_required_rule_for_another_agent_is_ignored() {
    let resolution = resolve_user(
        "[agent-config.rules.style]\ntext = \"Use tabs.\"\nagents = [\"gemini\"]\nrequired = \
         true\n",
    );
    let launch = Launch::new(true, &[]);
    let planned = launch.plan(&resolution, AgentSoftware::Claude, Some("2.1.322"));
    let rule = line(&planned, "rule", "style");
    assert_eq!(rule.result, ReportResult::Ignored, "{rule:?}");
    assert_eq!(rule.detail, "for gemini only");
    assert!(!rule.fails_launch(), "{rule:?}");
    assert!(
        !planned
            .delivery
            .files
            .iter()
            .any(|file| file.contents.windows(9).any(|w| w == b"Use tabs.")),
        "{:?}",
        planned.delivery
    );

    let planned = launch.plan(&resolution, AgentSoftware::Gemini, Some("0.68.0"));
    let rule = line(&planned, "rule", "style");
    assert_eq!(rule.result, ReportResult::Delivered, "{rule:?}");
    assert!(!rule.fails_launch(), "{rule:?}");
}

/// SAC-M8 (`Instructions-and-Rules.md` § Delivery, "The session preamble"):
/// the launch's session preamble heads the agent's instruction file, before
/// the user's instructions, and the plan names the file, so the launch
/// leaves the preamble out of the first user turn. The preamble alone, with
/// nothing configured, still makes the file. Where step 1 has no file (the
/// user's own home, Cursor CLI's facet) nothing is planned for it: the plan
/// names no file and no first-turn text carries it, because the launch
/// already put it in front of the turn.
#[test]
fn sac_m8_session_preamble_heads_the_instruction_file() {
    use ah_agents::agent_config::instructions::SESSION_PREAMBLE_HEADER;
    use ah_agents::agent_config::{LaunchFacts, plan_for_launch};

    const PREAMBLE: &str = "# Agent Harbor Environment\n\nSACM8PREAMBLE";
    let plan_with_preamble =
        |launch: &Launch, resolution: &AgentConfigResolution, agent, version: &str| {
            plan_for_launch(
                &AgentConfigInputs {
                    resolution,
                    extensions: Vec::new(),
                    consent: &NoConsent,
                    hook_runtime: Default::default(),
                },
                &TargetAgent::new(agent, Some(version.to_string())),
                &launch.context,
                &LaunchFacts {
                    session_preamble: Some(PREAMBLE.to_string()),
                    ..LaunchFacts::default()
                },
            )
        };

    // Merged with the user's instructions, preamble first.
    let resolution = resolve_user("[agent-config.instructions]\ntext = \"SACM8USER\"\n");
    let launch = Launch::new(true, &[]);
    let planned = plan_with_preamble(&launch, &resolution, AgentSoftware::Copilot, "1.0.105");
    let path = launch.home.join(".copilot/copilot-instructions.md");
    assert_eq!(
        planned.delivery.session_preamble_file.as_deref(),
        Some(path.as_path())
    );
    let file = planned
        .delivery
        .files
        .iter()
        .find(|file| file.path == path)
        .expect("the instruction file is planned");
    let text = String::from_utf8(file.contents.clone()).unwrap();
    assert!(
        text.starts_with(&format!(
            "{SESSION_PREAMBLE_HEADER}\n{PREAMBLE}\n\n<!-- agent-config"
        )),
        "{text}"
    );
    assert!(text.contains("SACM8USER"), "{text}");
    assert!(planned.delivery.first_turn.is_none());
    assert_eq!(
        line(&planned, "instructions", "text").result,
        ReportResult::Delivered
    );

    // The preamble alone: the file holds it and nothing is reported.
    let empty = resolve_user("");
    let planned = plan_with_preamble(&launch, &empty, AgentSoftware::Codex, "0.167.1");
    let path = launch.home.join(".codex/AGENTS.md");
    assert_eq!(
        planned.delivery.session_preamble_file.as_deref(),
        Some(path.as_path())
    );
    assert_eq!(
        planned
            .delivery
            .files
            .iter()
            .find(|file| file.path == path)
            .map(|file| file.contents.clone()),
        Some(format!("{SESSION_PREAMBLE_HEADER}\n{PREAMBLE}\n").into_bytes())
    );
    assert!(planned.report.is_empty(), "{:?}", planned.report);

    // No session-private file: nothing planned for the preamble.
    let host = Launch::new(false, &[]);
    let planned = plan_with_preamble(&host, &resolution, AgentSoftware::Copilot, "1.0.105");
    assert!(planned.delivery.session_preamble_file.is_none());
    assert!(planned.delivery.files.is_empty());
    let first_turn = planned.delivery.first_turn.as_deref().unwrap_or_default();
    assert!(!first_turn.contains("SACM8PREAMBLE"), "{first_turn}");
    let planned = plan_with_preamble(
        &launch,
        &empty,
        AgentSoftware::CursorCli,
        "2026.11.10-731fb78",
    );
    assert!(planned.delivery.session_preamble_file.is_none());
    assert!(planned.delivery.files.is_empty() && planned.delivery.first_turn.is_none());
}
