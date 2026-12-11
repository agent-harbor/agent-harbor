// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M2 Verification tests of the Shared Agent Configuration translator
//! (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! `specs/Shared-Agent-Configuration/Commands.md`).
//!
//! No mocks: the configuration is resolved by the real resolver from real
//! layer documents, the translator renders the real native files, and delivery
//! writes them into real temporary homes (and reads them back). The launch-level
//! tests with a fake agent binary are in `crates/ah-cli/tests/agent_config_sac_m2.rs`.
//!
//! Golden files live in `tests/golden/agent_config/commands/`, named
//! `<agent>.<native extension>.golden` so the formatters and the SPDX stamper
//! leave the expected bytes alone; run with
//! `AH_UPDATE_GOLDEN=1` to rewrite them after an intended change, and review
//! the diff.

use std::collections::HashSet;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_agents::agent_config::commands::{
    CommandItem, TemplateSource, carries_model, render, translate_template,
};
use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext};
use ah_agents::agent_config::report::ReportResult;
use ah_agents::agent_config::{
    AgentConfigInputs, ItemSource, LaunchFacts, TargetAgent, plan, plan_for_launch,
};
use ah_config_types::agent_config::{
    AgentConfigResolution, ConsentQuery, LayerRef, resolve_agent_config,
};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use ah_scenario_format::agent_question::config_facet::{COMMANDS, NativeForm, config_facet};

/// The version each agent's command facet was measured on (the plan's SAC-M2
/// Measurements), as the agent prints it; `None` for an agent never measured.
fn measured_version(agent: AgentSoftware) -> Option<String> {
    let version = match agent {
        AgentSoftware::Claude => "2.1.322 (Claude Code)",
        AgentSoftware::Codex => "codex-cli 0.167.1",
        AgentSoftware::Gemini => "0.68.0",
        AgentSoftware::CursorCli => "2026.11.10-731fb78",
        AgentSoftware::Opencode => "1.19.5",
        AgentSoftware::Grok => "1.0.77",
        AgentSoftware::Muse => "1.4.15",
        AgentSoftware::MinimaxCode => "0.7.6",
        _ => return None,
    };
    Some(version.to_string())
}

/// A per-test log under `.result/sac-m2-tests/`, named on failure only.
struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/sac-m2-tests");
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
                "SAC-M2 test log: {} ({size} bytes)",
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
        &ah_config_types::agent_config::NoConsent,
    );
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    resolution
}

fn no_consent() -> HashSet<ConsentQuery> {
    HashSet::new()
}

/// The one command of the golden test: arguments only, the feature every
/// command-capable agent shares.
const GOLDEN_COMMAND: &str = r#"
[agent-config.commands.review]
description = "Review a file for correctness bugs"
argument-hint = "<file> [focus]"
prompt = """
Review $ARGUMENTS for correctness bugs.
Report each finding with a line number.
"""
"#;

/// Every agent whose configuration facet records a command form, the version
/// whose record names it (as the agent prints it; `None` for the `Any`
/// record), the golden file's name, the path under the form's directory and
/// the native name. Codex's form is that of the releases before 0.118.0,
/// which removed it.
type GoldenRow = (
    AgentSoftware,
    Option<&'static str>,
    &'static str,
    &'static str,
    &'static str,
);
const GOLDEN_AGENTS: &[GoldenRow] = &[
    (
        AgentSoftware::Claude,
        Some("2.1.322 (Claude Code)"),
        "claude.md.golden",
        "review.md",
        "/review",
    ),
    (
        AgentSoftware::Codex,
        None,
        "codex.md.golden",
        "review.md",
        "/prompts:review",
    ),
    (
        AgentSoftware::Gemini,
        Some("0.68.0"),
        "gemini.toml.golden",
        "review.toml",
        "/review",
    ),
    (
        AgentSoftware::Qwen,
        None,
        "qwen.md.golden",
        "review.md",
        "/review",
    ),
    (
        AgentSoftware::Copilot,
        None,
        "copilot.md.golden",
        "review/SKILL.md",
        "/review",
    ),
    (
        AgentSoftware::CursorCli,
        Some("2026.11.10-731fb78"),
        "cursor-cli.md.golden",
        "review.md",
        "/review",
    ),
    (
        AgentSoftware::Opencode,
        Some("1.19.5"),
        "opencode.md.golden",
        "review.md",
        "/review",
    ),
    (
        AgentSoftware::Goose,
        None,
        "goose.yaml.golden",
        "review.yaml",
        "/review",
    ),
    (
        AgentSoftware::Grok,
        Some("1.0.77"),
        "grok.md.golden",
        "review.md",
        "/review",
    ),
    (
        AgentSoftware::Zcode,
        None,
        "zcode.md.golden",
        "review.md",
        "/review",
    ),
    (
        AgentSoftware::Muse,
        Some("1.4.15"),
        "muse.md.golden",
        "review.md",
        "/review",
    ),
];

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/agent_config/commands")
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
        "the native artifact differs from {}",
        path.display()
    );
}

/// One configured command produces the expected native artifact for each
/// agent (golden files); for every agent whose facet is measured supported,
/// the launch plan delivers exactly that file into the session's home.
#[test]
fn sac_m2_command_golden_per_agent() {
    let mut log = TestLog::new("sac_m2_command_golden_per_agent");
    let resolution = resolve_user(GOLDEN_COMMAND);
    let consent = no_consent();
    let inputs = AgentConfigInputs {
        resolution: &resolution,
        extensions: Vec::new(),
        consent: &consent,
        hook_runtime: Default::default(),
    };
    let command = CommandItem {
        name: "review".into(),
        description: "Review a file for correctness bugs".into(),
        template: TemplateSource::Inline(
            "Review $ARGUMENTS for correctness bugs.\nReport each finding with a line number.\n"
                .into(),
        ),
        argument_hint: Some("<file> [focus]".into()),
        arguments: Vec::new(),
        model: None,
        subagent: None,
        agents: None,
        required: false,
        source: ItemSource::Config(LayerRef {
            scope: ScopeRef::new("user", ConfigScopeTier::Configured),
            origin: None,
        }),
    };
    let TemplateSource::Inline(template) = &command.template else {
        unreachable!()
    };

    let mut supported = Vec::new();
    for &(agent, form_version, golden, relative, native_name) in GOLDEN_AGENTS {
        // The form and dialect are the capability model's record.
        let facet = config_facet(agent, form_version, COMMANDS);
        let Some(NativeForm::Command { file, dialect }) = facet.native_form else {
            panic!("{agent:?} {form_version:?}: the facet records a command form: {facet:?}");
        };
        let translated = translate_template(template, &command.arguments, dialect)
            .unwrap_or_else(|missing| panic!("{agent:?}: {missing:?}"));
        let model = command.model.as_deref().filter(|_| carries_model(&facet));
        let native = render(file, &command, &translated, model, None);
        assert_eq!(native.relative, Path::new(relative), "{agent:?}");
        assert_eq!(native.native_name, native_name, "{agent:?}");
        check_golden(golden, &native.contents, &mut log);

        if !facet.support.delivers() {
            continue;
        }
        let version = form_version.map(str::to_string);
        // The launch path: plan into a managed home and deliver.
        let root = tempfile::tempdir().expect("tempdir");
        let home = root.path().join("home");
        let workspace = root.path().join("workspace");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        let context = DeliveryContext {
            session_dir: root.path().join("session"),
            home: AgentHome::Managed(home),
            workspace,
            first_turn: true,
        };
        let target = TargetAgent::new(agent, version);
        let launch = plan(&inputs, &target, &context);
        log.record(&format!("{agent:?} report"), &launch.report);
        let line = launch
            .report
            .lines
            .iter()
            .find(|line| line.kind == "command" && line.name == "review")
            .expect("a report line for the command");
        assert_eq!(line.result, ReportResult::Delivered, "{agent:?}: {line:?}");
        assert_eq!(line.native_name.as_deref(), Some(native_name), "{agent:?}");
        let mut delivered = launch.deliver().expect("deliver");
        let file = launch
            .delivery
            .files
            .iter()
            .find(|file| file.path.ends_with(relative))
            .unwrap_or_else(|| panic!("{agent:?}: a delivered {relative}"));
        assert_eq!(
            fs::read_to_string(&file.path).unwrap(),
            native.contents,
            "{agent:?}: the delivered file is the golden artifact"
        );
        supported.push(agent);
        delivered.teardown();
        assert!(!file.path.exists(), "{agent:?}: teardown removes it");
    }
    // The measured rows (Commands.md § "Native forms") are exactly these.
    assert_eq!(
        supported,
        [
            AgentSoftware::Claude,
            AgentSoftware::Gemini,
            AgentSoftware::CursorCli,
            AgentSoftware::Opencode,
            AgentSoftware::Grok,
        ],
        "the agents whose command facet is measured supported"
    );

    // Every other agent gets the command reported, never silently dropped,
    // and nothing written: unverified and unsupported facets deliver nothing.
    for &agent in AgentSoftware::all() {
        if supported.contains(&agent) {
            continue;
        }
        let root = tempfile::tempdir().expect("tempdir");
        let context = DeliveryContext {
            session_dir: root.path().join("session"),
            home: AgentHome::Managed(root.path().join("home")),
            workspace: root.path().join("workspace"),
            first_turn: true,
        };
        let launch = plan(
            &inputs,
            &TargetAgent::new(agent, measured_version(agent)),
            &context,
        );
        log.record(&format!("{agent:?} report"), &launch.report);
        let line = launch
            .report
            .lines
            .iter()
            .find(|line| line.kind == "command" && line.name == "review")
            .unwrap_or_else(|| panic!("{agent:?}: the command is reported"));
        assert_eq!(
            line.result,
            ReportResult::Unsupported,
            "{agent:?}: {line:?}"
        );
        assert!(!line.detail.is_empty(), "{agent:?}: the reason is stated");
        assert!(launch.delivery.is_empty(), "{agent:?}: nothing is written");
    }
}

/// A command using `$1` is reported unsupported for Gemini with the missing
/// feature, and is absent from Gemini's commands directory — while a command
/// Gemini can host is delivered beside it.
#[test]
fn sac_m2_unsupported_feature_reported_not_dropped() {
    let mut log = TestLog::new("sac_m2_unsupported_feature_reported_not_dropped");
    let resolution = resolve_user(
        r#"
[agent-config.commands.review]
description = "Review a file"
prompt = "Review $1 for correctness bugs."

[agent-config.commands.summary]
description = "Summarise"
prompt = "Summarise $ARGUMENTS."
"#,
    );
    let consent = no_consent();
    let inputs = AgentConfigInputs {
        resolution: &resolution,
        extensions: Vec::new(),
        consent: &consent,
        hook_runtime: Default::default(),
    };
    let root = tempfile::tempdir().expect("tempdir");
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    let context = DeliveryContext {
        session_dir: root.path().join("session"),
        home: AgentHome::Managed(home.clone()),
        workspace,
        first_turn: true,
    };
    let launch = plan(
        &inputs,
        &TargetAgent::new(AgentSoftware::Gemini, Some("0.68.0".into())),
        &context,
    );
    log.record("report", &launch.report);
    let review = launch
        .report
        .lines
        .iter()
        .find(|line| line.name == "review")
        .expect("the unsupported command is reported, not dropped");
    assert_eq!(review.result, ReportResult::Unsupported, "{review:?}");
    assert!(
        review.detail.contains("positional"),
        "names the missing feature: {review:?}"
    );
    assert!(review.native_name.is_none());
    let text = launch.report.render_text();
    assert!(
        text.contains("command review") && text.contains("unsupported"),
        "{text}"
    );

    let mut delivered = launch.deliver().expect("deliver");
    let commands = home.join(".gemini/commands");
    assert!(
        !commands.join("review.toml").exists(),
        "review is absent from Gemini's commands"
    );
    assert!(
        commands.join("summary.toml").is_file(),
        "the hostable command is delivered"
    );
    delivered.teardown();
    assert!(
        !home.join(".gemini").exists(),
        "teardown leaves the home as it was"
    );
}

/// The configuration's command shadows an Extension's of the same name, and
/// the report names the shadowed Extension.
#[test]
fn sac_m2_configuration_shadows_an_extension_command() {
    let mut log = TestLog::new("sac_m2_configuration_shadows_an_extension_command");
    let resolution = resolve_user(
        "[agent-config.commands.review]\ndescription = \"mine\"\nprompt = \"Mine: $ARGUMENTS\"\n",
    );
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("extra.toml"),
        "name = \"reviews\"\nversion = \"1.0.0\"\ndescription = \"reviews\"\n\
         [[commands]]\nname = \"review\"\ndescription = \"theirs\"\nprompt = \"Theirs: $ARGUMENTS\"\n\
         [[commands]]\nname = \"triage\"\ndescription = \"triage\"\nprompt_file = \"triage.md\"\n",
    )
    .unwrap();
    fs::write(dir.path().join("triage.md"), "Triage $ARGUMENTS\n").unwrap();
    let extension = ah_extensions::load_extension(dir.path()).expect("load the Extension");
    let consent = no_consent();
    let inputs = AgentConfigInputs {
        resolution: &resolution,
        extensions: vec![ah_agents::agent_config::ExtensionInput {
            name: extension.name(),
            dir: dir.path(),
            manifest: &extension.manifest,
        }],
        consent: &consent,
        hook_runtime: Default::default(),
    };
    let root = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(root.path().join("workspace")).unwrap();
    let context = DeliveryContext {
        session_dir: root.path().join("session"),
        home: AgentHome::Managed(root.path().join("home")),
        workspace: root.path().join("workspace"),
        first_turn: true,
    };
    let launch = plan(
        &inputs,
        &TargetAgent::new(AgentSoftware::Claude, Some("2.1.322".into())),
        &context,
    );
    log.record("report", &launch.report);
    let lines: Vec<_> = launch.report.lines.iter().filter(|l| l.name == "review").collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    let shadowed = lines
        .iter()
        .find(|line| line.result == ReportResult::Ignored)
        .expect("the Extension's command is reported shadowed");
    assert_eq!(shadowed.layer, "extension reviews");
    assert_eq!(shadowed.key, "extensions.reviews.commands.review");
    assert!(
        shadowed.detail.contains("shadowed by the command of the same name from user"),
        "the line names who shadowed it: {shadowed:?}"
    );
    let review_files: Vec<_> = launch
        .delivery
        .files
        .iter()
        .filter(|file| file.path.ends_with("review.md"))
        .collect();
    assert_eq!(
        review_files.len(),
        1,
        "one review command is written: {review_files:?}"
    );
    let kept = lines.iter().find(|line| line.result == ReportResult::Delivered).unwrap();
    assert_eq!(kept.key, "agent-config.commands.review");
    let file = launch
        .delivery
        .files
        .iter()
        .find(|file| file.path.ends_with("review.md"))
        .unwrap();
    assert!(String::from_utf8_lossy(&file.contents).contains("Mine: $ARGUMENTS"));
    let triage = launch.report.lines.iter().find(|l| l.name == "triage").unwrap();
    assert_eq!(
        triage.result,
        ReportResult::Delivered,
        "a prompt_file is read: {triage:?}"
    );
}

/// A command whose `agents` list excludes the launched agent is reported
/// `ignored` ("for … only"), not dropped, and its `required` does not fail
/// that launch; the agent it names gets it.
#[test]
fn sac_m2_agents_filter_is_reported_ignored() {
    let mut log = TestLog::new("sac_m2_agents_filter_is_reported_ignored");
    let resolution = resolve_user(
        r#"
[agent-config.commands.review]
description = "Review"
prompt = "Review $ARGUMENTS."
agents = ["gemini"]
required = true
"#,
    );
    let consent = no_consent();
    let inputs = AgentConfigInputs {
        resolution: &resolution,
        extensions: Vec::new(),
        consent: &consent,
        hook_runtime: Default::default(),
    };
    for (agent, expected) in [
        (AgentSoftware::Claude, ReportResult::Ignored),
        (AgentSoftware::Gemini, ReportResult::Delivered),
    ] {
        let root = tempfile::tempdir().expect("tempdir");
        let context = DeliveryContext {
            session_dir: root.path().join("session"),
            home: AgentHome::Managed(root.path().join("home")),
            workspace: root.path().join("workspace"),
            first_turn: true,
        };
        let launch = plan(
            &inputs,
            &TargetAgent::new(agent, measured_version(agent)),
            &context,
        );
        log.record(&format!("{agent:?} report"), &launch.report);
        let line = launch.report.lines.iter().find(|l| l.name == "review").expect("reported");
        assert_eq!(line.result, expected, "{agent:?}: {line:?}");
        assert!(
            launch.report.launch_failures().is_empty(),
            "{agent:?}: {line:?}"
        );
        if expected == ReportResult::Ignored {
            assert_eq!(line.detail, "for gemini only");
            assert!(launch.delivery.is_empty());
        }
    }
}

/// SAC-M8 (Copilot CLI 1.0.105, measured on arch 2026-12-08): a command is
/// a user-invocable skill in the managed home
/// (`.copilot/skills/<name>/SKILL.md`, `disable-model-invocation: true`,
/// `$ARGUMENTS` kept), delivered to an interactive launch, `unsupported` in
/// a headless one (`--prompt` sends the line unexpanded) and `partial` with
/// that loss where the mode is unknown; a command named like one of Copilot
/// CLI's own slash commands (`/review` runs its code-review agent) is
/// reported unsupported with that reason and nothing is written for it.
#[test]
fn sac_m8_copilot_command_is_a_skill_unless_a_built_in_shadows_it() {
    let mut log = TestLog::new("sac_m8_copilot_command_is_a_skill_unless_a_built_in_shadows_it");
    let resolution = resolve_user(
        r#"
[agent-config.commands.review]
description = "Shadowed by Copilot CLI's own /review"
prompt = "SHADOWED: Review $ARGUMENTS"

[agent-config.commands.sacm8-review]
description = "Review a file"
prompt = "SACM8CMD7Q: Review $ARGUMENTS"
"#,
    );
    let consent = no_consent();
    let inputs = AgentConfigInputs {
        resolution: &resolution,
        extensions: Vec::new(),
        consent: &consent,
        hook_runtime: Default::default(),
    };
    let root = tempfile::tempdir().expect("tempdir");
    let home = root.path().join("home");
    let context = DeliveryContext {
        session_dir: root.path().join("session"),
        home: AgentHome::Managed(home.clone()),
        workspace: root.path().join("workspace"),
        first_turn: true,
    };
    let launch = plan(
        &inputs,
        &TargetAgent::new(AgentSoftware::Copilot, Some("1.0.105".to_string())),
        &context,
    );
    log.record("Copilot report", &launch.report);
    let line = |name: &str| {
        launch
            .report
            .lines
            .iter()
            .find(|line| line.kind == "command" && line.name == name)
            .unwrap_or_else(|| panic!("no line for {name}: {:#?}", launch.report.lines))
    };

    let shadowed = line("review");
    assert_eq!(shadowed.result, ReportResult::Unsupported, "{shadowed:?}");
    assert!(
        shadowed.detail.contains("`/review` is one of") && shadowed.detail.contains("own commands"),
        "{shadowed:?}"
    );

    let unknown_mode = line("sacm8-review");
    assert_eq!(
        unknown_mode.result,
        ReportResult::Partial,
        "{unknown_mode:?}"
    );
    assert!(
        unknown_mode.detail.contains("`--prompt`"),
        "{unknown_mode:?}"
    );
    assert_eq!(unknown_mode.native_name.as_deref(), Some("/sacm8-review"));

    // The launch's mode decides.
    for (non_interactive, expected, written) in [
        (true, ReportResult::Unsupported, 0),
        (false, ReportResult::Delivered, 1),
    ] {
        let facts = LaunchFacts {
            non_interactive: Some(non_interactive),
            ..LaunchFacts::default()
        };
        let moded = plan_for_launch(
            &inputs,
            &TargetAgent::new(AgentSoftware::Copilot, Some("1.0.105".to_string())),
            &context,
            &facts,
        );
        log.record(
            &format!("Copilot non_interactive={non_interactive}"),
            &moded.report,
        );
        let line = moded
            .report
            .lines
            .iter()
            .find(|line| line.kind == "command" && line.name == "sacm8-review")
            .expect("a line for the command");
        assert_eq!(line.result, expected, "{line:?}");
        if non_interactive {
            assert!(line.detail.contains("`--prompt`"), "{line:?}");
        }
        assert_eq!(
            moded.delivery.files.len(),
            written,
            "{:?}",
            moded.delivery.files
        );
    }

    let skills: Vec<_> = launch
        .delivery
        .files
        .iter()
        .map(|file| file.path.strip_prefix(&home).unwrap_or(&file.path).to_path_buf())
        .collect();
    assert_eq!(
        skills,
        [PathBuf::from(".copilot/skills/sacm8-review/SKILL.md")],
        "only the unshadowed command is written"
    );
    let contents = String::from_utf8_lossy(&launch.delivery.files[0].contents).into_owned();
    assert!(
        contents.contains("disable-model-invocation: true"),
        "{contents}"
    );
    assert!(
        contents.contains("SACM8CMD7Q: Review $ARGUMENTS"),
        "{contents}"
    );
}
