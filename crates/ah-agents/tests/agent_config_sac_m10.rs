// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M10 Verification tests: the configuration facet of the Agent
//! Capability Model (`specs/Agent-Capability-Model.md` § Configuration Facet;
//! SAC-AREQ5 in `specs/Shared-Agent-Configuration/README.md`;
//! `milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`).
//!
//! No mocks. The facet is the authored one; where a test needs a record
//! changed, it builds a copy of the authored table with that one record
//! changed and hands it to the translator the way every launch hands the
//! authored one (`TargetAgent::facets`), so the production lookup and
//! translator run unchanged. The configuration is resolved by the real
//! resolver from a real layer document, and plans are made against real
//! temporary directories. The schema the key list is checked against is the
//! checked-in `specs/config.schema.expected.json`, which `config-core`
//! generates from the same declaration as the runtime types.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext};
use ah_agents::agent_config::report::{LaunchReport, ReportLine, ReportResult};
use ah_agents::agent_config::{AgentConfigInputs, AgentConfigPlan, TargetAgent, plan};
use ah_config_types::agent_config::{AgentConfigResolution, NoConsent, resolve_agent_config};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use ah_domain_types::agent_config_names::config_agent_name;
use ah_scenario_format::agent_question::config_facet::{
    COMMANDS, CONFIG_FACET_RECORDS_FILE, CONFIG_FACETS, CONFIG_KEYS, CheckExpectation,
    ConfigFacetEntry, ConfigFacets, ConfigObservation, ConfigSupport, NO_RECORD, Observed,
    config_facet_check_plan, config_facet_diff,
};
use ah_scenario_format::agent_question::config_facet_records::{EFFORT, RULES, SEEDED_VERSIONS};
use ah_scenario_format::agent_question::{QuestionAgent, TrackingRecord, UpkeepTestReport};

/// A per-test log under `.result/sac-m10-tests/`, named on failure only.
struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/sac-m10-tests");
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
                "SAC-M10 test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// The agents Agent Harbor launches itself: every [`AgentSoftware`] but the
/// generic ACP bridge and the cloud browser-automation adapters, which have
/// no local launcher and no configuration to deliver. A new agent is in this
/// set until it is excluded here deliberately.
fn launcher_agents() -> Vec<AgentSoftware> {
    AgentSoftware::all()
        .iter()
        .copied()
        .filter(|agent| {
            !matches!(
                agent,
                AgentSoftware::Acp
                    | AgentSoftware::CloudCodex
                    | AgentSoftware::CloudCopilot
                    | AgentSoftware::CloudCursor
                    | AgentSoftware::CloudJules
            )
        })
        .collect()
}

/// The `agent-config` schema's paths, relative to `agent-config.`: a struct
/// is descended into, the `agents` table's entries are spelled
/// `agents.<agent>.<field>`, and anything else (a scalar, a list, a table of
/// named items) is one path.
fn schema_paths(node: &serde_json::Value, prefix: &str, out: &mut Vec<String>) {
    let properties = node["properties"]
        .as_object()
        .unwrap_or_else(|| panic!("`{prefix}` has properties"));
    for (name, child) in properties {
        let path = format!("{prefix}{name}");
        if path == "agents" {
            // SAC-M12: one table per agent. The keys every table has are
            // `agents.<agent>.<field>`; a per-agent form of a shared key is
            // covered by the shared key's own facet key (the same record);
            // the agent's own keys and `native-files` ids are spelled with
            // the agent. An alias (`claude-code`, `agy`, `cursor-gui`, …;
            // Agent-Specific.md § Agent names) is its agent, walked once
            // under the canonical name.
            let agents = child["properties"].as_object().expect("agents has properties");
            for (agent, table) in agents {
                let canonical = ah_domain_types::agent_config_names::config_agent(agent)
                    .unwrap_or_else(|| {
                        panic!("the schema's agent `{agent}` is a configuration name")
                    });
                if canonical.name != agent {
                    continue;
                }
                // The keys every table shares are written once, in the
                // definition each table references (`$ref`, SAC-M12).
                let root: serde_json::Value = serde_json::from_str(include_str!(
                    "../../../specs/config.schema.expected.json"
                ))
                .expect("the checked-in configuration schema parses");
                let mut fields = table["properties"]
                    .as_object()
                    .cloned()
                    .unwrap_or_else(|| panic!("agents.{agent} has properties"));
                if let Some(reference) = table["$ref"].as_str() {
                    let name = reference.trim_start_matches("#/definitions/");
                    let shared = root["definitions"][name]["properties"]
                        .as_object()
                        .unwrap_or_else(|| panic!("{reference} has properties"));
                    fields.extend(shared.clone());
                }
                for (field, schema) in &fields {
                    match field.as_str() {
                        "model" | "effort" | "fallback-models" | "secondary-model" | "keymap"
                        | "native" => out.push(format!("agents.<agent>.{field}")),
                        "native-files" => {
                            let files = schema["properties"]
                                .as_object()
                                .or_else(|| schema["anyOf"][0]["properties"].as_object())
                                .cloned()
                                .unwrap_or_default();
                            for id in files.keys() {
                                out.push(format!("agents.{agent}.native-files.{id}"));
                            }
                        }
                        shared if properties.contains_key(shared) => {}
                        "lsp" => {}
                        own => out.push(format!("agents.{agent}.{own}")),
                    }
                }
            }
        } else if child.get("properties").is_some() {
            schema_paths(child, &format!("{path}."), out);
        } else {
            out.push(path);
        }
    }
}

/// A copy of the authored facet with every record of `(agent, key)` given
/// `support`. The translator reads it exactly as it reads the authored one.
fn flipped(agent: AgentSoftware, key: &str, support: ConfigSupport) -> ConfigFacets {
    let mut changed = 0;
    let entries: Vec<ConfigFacetEntry> = CONFIG_FACETS
        .entries()
        .map(|entry| {
            let mut entry = entry.clone();
            if entry.agent == agent && entry.key == key {
                entry.support = support;
                changed += 1;
            }
            entry
        })
        .collect();
    assert!(changed > 0, "{agent:?} has a `{key}` record to flip");
    let table: &'static [ConfigFacetEntry] = Box::leak(entries.into_boxed_slice());
    ConfigFacets::new(Box::leak(Box::new([table])))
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

/// Plan `resolution` for `target` into fresh temporary directories (a
/// managed home of the session's own, rule 2's location for a rule file too;
/// a shared one takes none: `agent_config_shared_managed_home.rs`), writing
/// nothing.
fn plan_for(resolution: &AgentConfigResolution, target: &TargetAgent) -> AgentConfigPlan {
    let root = tempfile::tempdir().expect("tempdir");
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    let context = DeliveryContext {
        session_dir: root.path().join("session"),
        home: AgentHome::SessionPrivate(home),
        workspace,
        first_turn: true,
    };
    let inputs = AgentConfigInputs {
        resolution,
        extensions: Vec::new(),
        consent: &NoConsent,
        hook_runtime: Default::default(),
    };
    plan(&inputs, target, &context)
}

fn line<'a>(report: &'a LaunchReport, kind: &str, name: &str) -> &'a ReportLine {
    report
        .lines
        .iter()
        .find(|line| line.kind == kind && line.name == name)
        .unwrap_or_else(|| panic!("a `{kind}` line named `{name}` in {report:#?}"))
}

/// For every launcher agent and every key the agent-config schema declares,
/// the facet answers a record (supported, partial, unsupported or
/// unverified) at the version the agent's records were seeded at; a schema
/// path no facet key covers, a facet key the schema does not have, and a key
/// an agent has no record for each fail.
#[test]
fn sac_m10_facet_entry_for_every_agent_and_concept() {
    let mut log = TestLog::new("sac_m10_facet_entry_for_every_agent_and_concept");
    let schema: serde_json::Value =
        serde_json::from_str(include_str!("../../../specs/config.schema.expected.json"))
            .expect("the checked-in configuration schema parses");
    let mut paths = Vec::new();
    schema_paths(&schema["properties"]["agent-config"], "", &mut paths);
    log.record("schema paths", &paths);
    assert!(
        paths.len() >= 30,
        "the walk found the section's paths: {paths:?}"
    );

    // Every schema path is covered by exactly one key, and every key's paths
    // are schema paths.
    let mut covered: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for key in CONFIG_KEYS {
        for path in key.covers {
            covered.entry(path).or_default().push(key.key);
        }
    }
    for path in &paths {
        let keys = covered.get(path.as_str()).cloned().unwrap_or_default();
        assert_eq!(
            keys.len(),
            1,
            "schema path agent-config.{path} is covered by exactly one facet key (CONFIG_KEYS), \
             got {keys:?}"
        );
    }
    let schema_set: BTreeSet<&str> = paths.iter().map(String::as_str).collect();
    for path in covered.keys() {
        assert!(
            schema_set.contains(path),
            "facet key path agent-config.{path} is a schema path"
        );
    }

    // Every launcher agent has a seeded version, and a record for every key
    // at it.
    let agents = launcher_agents();
    let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    for &agent in &agents {
        let seeded = SEEDED_VERSIONS
            .iter()
            .find(|(seeded, _)| *seeded == agent)
            .unwrap_or_else(|| panic!("{agent:?} has a seeded version"))
            .1;
        for key in CONFIG_KEYS {
            // An agent's own key (`agents.claude.language`, SAC-M12) has a
            // record for that agent only.
            if !key.is_per_agent()
                && key.key.starts_with("agents.")
                && !key.key.starts_with(&format!("agents.{}.", config_agent_name(agent)))
            {
                continue;
            }
            let key = key.for_agent(agent);
            let facet = CONFIG_FACETS.lookup(agent, seeded, &key);
            log.record(&format!("{} {seeded:?} {key}", agent.cli_arg()), facet);
            assert!(
                facet.basis.is_some(),
                "{agent:?} at {seeded:?} has a configuration-facet record for agent-config.{key}"
            );
            let label = match facet.support {
                ConfigSupport::Supported => "supported",
                ConfigSupport::Partial(_) => "partial",
                ConfigSupport::Unsupported(_) => "unsupported",
                ConfigSupport::Unverified(_) => "unverified",
            };
            *counts.entry(label).or_default() += 1;
        }
    }
    log.record("support counts", &counts);
    // Vacuity guard: the records say something, not only "unverified".
    assert!(
        counts.get("supported").copied().unwrap_or(0) > 100,
        "{counts:?}"
    );
    assert!(
        counts.get("unsupported").copied().unwrap_or(0) > 10,
        "{counts:?}"
    );

    // No record names a key outside the list: a key joins CONFIG_KEYS (with
    // its schema key) before it gets records.
    let known: BTreeSet<String> = AgentSoftware::all()
        .iter()
        .flat_map(|&agent| CONFIG_KEYS.iter().map(move |key| key.for_agent(agent)))
        .collect();
    for entry in CONFIG_FACETS.entries() {
        assert!(
            known.contains(entry.key),
            "the record {:?} {} names a key of CONFIG_KEYS",
            entry.agent,
            entry.key
        );
    }
}

/// One command and one rule, to plan for Claude Code.
const COMMAND_AND_RULE: &str = r#"
[agent-config.commands.review]
description = "Review a file"
prompt = "Review $ARGUMENTS for correctness bugs."

[agent-config.rules.style]
text = "Use tabs."
"#;

/// With a facet record flipped to unsupported (or unverified) for one key,
/// the translator delivers nothing for it and the launch report gives the
/// facet's reason; with the authored record back, it is delivered.
#[test]
fn sac_m10_translator_refuses_what_facet_does_not_support() {
    let mut log = TestLog::new("sac_m10_translator_refuses_what_facet_does_not_support");
    let resolution = resolve_user(COMMAND_AND_RULE);
    let agent = AgentSoftware::Claude;
    let version = Some("2.1.322 (Claude Code)".to_string());

    // The authored record: Claude Code hosts the command.
    let authored = plan_for(&resolution, &TargetAgent::new(agent, version.clone()));
    log.record("authored", &authored.report);
    let review = line(&authored.report, "command", "review");
    assert_eq!(review.result, ReportResult::Delivered, "{review:?}");
    let style = line(&authored.report, "rule", "style");
    assert_eq!(style.result, ReportResult::Delivered, "{style:?}");
    // The command file and, since SAC-M3, the rule file.
    assert_eq!(authored.delivery.files.len(), 2, "{:?}", authored.delivery);
    let is_command = |path: &Path| path.ends_with(".claude/commands/review.md");
    let is_rule = |path: &Path| path.ends_with(".claude/rules/style.md");
    // A plan's files as (path below its temporary root, bytes): each plan
    // gets its own root (`plan_for`), so only the part below it is
    // comparable. The root is the parent of the plan's session directory.
    let files_of = |plan: &AgentConfigPlan| {
        let root = plan.delivery.session_dir.parent().expect("a temporary root").to_path_buf();
        plan.delivery
            .files
            .iter()
            .map(|file| {
                let below_root = file.path.strip_prefix(&root).expect("under the root");
                (below_root.to_path_buf(), file.contents.clone())
            })
            .collect::<Vec<_>>()
    };
    // The authored plan's files other than those `dropped` matches: what a
    // plan with one key flipped must deliver, exactly.
    let authored_without = |dropped: &dyn Fn(&Path) -> bool| {
        files_of(&authored)
            .into_iter()
            .filter(|(path, _)| !dropped(path))
            .collect::<Vec<_>>()
    };
    assert!(
        authored.delivery.files.iter().any(|file| is_command(&file.path))
            && authored.delivery.files.iter().any(|file| is_rule(&file.path)),
        "{:?}",
        authored.delivery
    );

    const UNSUPPORTED: &str = "synthetic: this record was flipped to unsupported by the test";
    const UNVERIFIED: &str = "synthetic: this record was flipped to unverified by the test";
    for (support, detail) in [
        (
            ConfigSupport::Unsupported(UNSUPPORTED),
            UNSUPPORTED.to_string(),
        ),
        (
            ConfigSupport::Unverified(UNVERIFIED),
            format!("unverified: {UNVERIFIED}"),
        ),
    ] {
        let target = TargetAgent {
            facets: flipped(agent, COMMANDS, support),
            ..TargetAgent::new(agent, version.clone())
        };
        let refused = plan_for(&resolution, &target);
        log.record(&format!("commands flipped to {support:?}"), &refused.report);
        let review = line(&refused.report, "command", "review");
        assert_eq!(review.result, ReportResult::Unsupported, "{review:?}");
        assert_eq!(review.detail, detail, "the report gives the facet's reason");
        assert!(
            refused.delivery.launch_args.is_empty(),
            "nothing is delivered for the command: {:?}",
            refused.delivery
        );
        assert_eq!(
            files_of(&refused),
            authored_without(&is_command),
            "only the command's file is gone; every other file is the authored plan's"
        );
        let style = line(&refused.report, "rule", "style");
        assert_eq!(style.result, ReportResult::Delivered, "{style:?}");
    }

    // The rules emitter (SAC-M3) reads its record the same way.
    let target = TargetAgent {
        facets: flipped(agent, RULES, ConfigSupport::Unsupported(UNSUPPORTED)),
        ..TargetAgent::new(agent, version.clone())
    };
    let refused = plan_for(&resolution, &target);
    let style = line(&refused.report, "rule", "style");
    log.record("rules flipped", style);
    assert_eq!(style.result, ReportResult::Unsupported, "{style:?}");
    assert!(style.detail.starts_with(UNSUPPORTED), "{style:?}");
    assert_eq!(
        files_of(&refused),
        authored_without(&is_rule),
        "only the rule's file is gone; every other file is the authored plan's"
    );
    // The command's launch arguments stay (they name this plan's own
    // session directory, so only their shape is comparable).
    assert_eq!(
        refused.delivery.launch_args.len(),
        authored.delivery.launch_args.len(),
        "{:?}",
        refused.delivery
    );
    let review = line(&refused.report, "command", "review");
    assert_eq!(review.result, ReportResult::Delivered, "{review:?}");

    // Flipped back: delivered again, byte for byte the same plan.
    let again = plan_for(&resolution, &TargetAgent::new(agent, version));
    let review = line(&again.report, "command", "review");
    assert_eq!(review.result, ReportResult::Delivered, "{review:?}");
    assert_eq!(
        again
            .delivery
            .files
            .iter()
            .map(|file| file.contents.clone())
            .collect::<Vec<_>>(),
        authored
            .delivery
            .files
            .iter()
            .map(|file| file.contents.clone())
            .collect::<Vec<_>>()
    );
}

/// The upkeep check run on a synthetic new version whose replayed behaviour
/// differs from the record (a key accepted that is recorded unsupported, an
/// effect missing for one recorded supported) emits one facet-diff line per
/// difference, and none for an unchanged version; step (c)'s proposal edits
/// the facet once per line.
#[test]
fn sac_m10_upkeep_facet_diff_for_synthetic_version() {
    let mut log = TestLog::new("sac_m10_upkeep_facet_diff_for_synthetic_version");
    let agent = AgentSoftware::Codex;
    let version = "0.170.0";

    // Unchanged: every observation agrees with its record.
    let unchanged: Vec<ConfigObservation> =
        config_facet_check_plan(CONFIG_FACETS, agent, Some(version))
            .into_iter()
            .map(|(key, expectation)| ConfigObservation {
                key,
                observed: match expectation {
                    CheckExpectation::Effect => Observed::InEffect,
                    CheckExpectation::Validator => Observed::Rejected,
                    CheckExpectation::Probe => Observed::NoEffect,
                },
            })
            .collect();
    log.record("unchanged observations", &unchanged);
    assert_eq!(unchanged.len(), CONFIG_KEYS.len());
    assert!(
        unchanged.iter().any(|o| o.observed == Observed::InEffect)
            && unchanged.iter().any(|o| o.observed == Observed::Rejected),
        "the plan checks both effects and validators"
    );
    let none = config_facet_diff(CONFIG_FACETS, agent, Some(version), &unchanged);
    assert!(
        none.is_empty(),
        "an unchanged release has no facet-diff line: {none:?}"
    );

    // Changed: Codex 0.170.0 accepts custom prompts again (recorded
    // unsupported from 0.118.0), and its reasoning effort no longer takes
    // effect (recorded supported).
    let mut changed = unchanged.clone();
    for observation in &mut changed {
        if observation.key == COMMANDS {
            observation.observed = Observed::Accepted;
        }
        if observation.key == EFFORT {
            observation.observed = Observed::NoEffect;
        }
    }
    let diff = config_facet_diff(CONFIG_FACETS, agent, Some(version), &changed);
    let lines: Vec<String> = diff.iter().map(ToString::to_string).collect();
    log.record("facet-diff lines", &lines);
    assert_eq!(
        lines,
        [
            "codex 0.170.0: agent-config.commands, recorded: unsupported, observed: accepted",
            "codex 0.170.0: agent-config.effort, recorded: supported, observed: no effect",
        ]
    );

    // Step (c): the proposal cites the lines and edits the facet.
    let record = TrackingRecord {
        agent: QuestionAgent::Codex,
        version: version.to_string(),
    };
    let report = UpkeepTestReport {
        fixture_validation_pass: true,
        recognizer_pass: true,
        matrices_pass: true,
        facet_diff: Vec::new(),
        config_facet_diff: diff,
    };
    let proposal = ah_scenario_format::agent_question::propose_model_update(&record, &report);
    log.record("proposal", &proposal);
    for line in &lines {
        assert!(proposal.evidence.contains(line), "{:?}", proposal.evidence);
    }
    // The edits are compared whole, so a stray character in their wording
    // (a broken string continuation once put a run of spaces in each) fails.
    assert_eq!(
        proposal.facet_edits,
        [
            format!(
                "{CONFIG_FACET_RECORDS_FILE}: record agent-config.commands for codex 0.170.0 \
                 onwards as unverified until a value is observed in effect"
            ),
            format!(
                "{CONFIG_FACET_RECORDS_FILE}: record agent-config.effort for codex 0.170.0 \
                 onwards as unsupported, with the observation as the reason"
            ),
        ]
    );
}

/// Every key a launch can carry, for the unknown-version test.
const EVERY_CONCEPT: &str = r#"
[agent-config]
effort = "high"
telemetry = false
auto-memory = false
commit-attribution = "none"

[agent-config.commands.review]
description = "Review a file"
prompt = "Review $ARGUMENTS."

[agent-config.instructions]
text = "Be brief."

[agent-config.rules.style]
text = "Use tabs."

[agent-config.subagents.reviewer]
description = "Reviews code"
prompt = "You review."

[[agent-config.hooks]]
event = "post-tool-use"
matcher = "edit"
command = ["true"]

[agent-config.permissions]
deny = ["read(**/.env)"]
approval-mode = "ask"

[agent-config.agents.claude]
model = "opus"
effort = "low"

[agent-config.env]
SAC_M10 = "1"

[agent-config.context]
ignore = ["secrets/**"]

[agent-config.ui]
theme = "dark"
"#;

/// A version no facet entry covers answers no record: every key reads
/// unverified, nothing is delivered, and the upkeep check reports the release
/// in use. Claude Code's records all start at a measured or verified version,
/// so 1.0.0 and an unknown version (a failed `--version` probe) are below
/// every one of them.
#[test]
fn sac_m10_unknown_version_reads_unverified() {
    let mut log = TestLog::new("sac_m10_unknown_version_reads_unverified");
    let agent = AgentSoftware::Claude;
    let resolution = resolve_user(EVERY_CONCEPT);
    for version in [Some("1.0.0"), None] {
        for key in CONFIG_KEYS {
            let key = key.for_agent(agent);
            let facet = CONFIG_FACETS.lookup(agent, version, &key);
            assert_eq!(
                facet.support,
                ConfigSupport::Unverified(NO_RECORD),
                "{version:?} {key}: {facet:?}"
            );
            assert_eq!(facet.basis, None, "{version:?} {key}");
            assert_eq!(facet.native_form, None, "{version:?} {key}");
        }

        let launch = plan_for(
            &resolution,
            &TargetAgent::new(agent, version.map(str::to_string)),
        );
        log.record(&format!("{version:?} report"), &launch.report);
        assert!(
            launch.delivery.files.is_empty() && launch.delivery.launch_args.is_empty(),
            "nothing is delivered: {:?}",
            launch.delivery
        );
        assert!(launch.report.lines.len() >= 15, "{:#?}", launch.report);
        for line in &launch.report.lines {
            assert_eq!(line.result, ReportResult::Unsupported, "{line:?}");
            // A `deny` or `ask` rule that cannot be delivered is marked a
            // weakening first (SAC-M6, Permissions.md § Translation).
            assert!(
                line.detail
                    .trim_start_matches(ah_agents::agent_config::permissions::WEAKENING)
                    .starts_with(&format!("unverified: {NO_RECORD}")),
                "every key is reported unverified: {line:?}"
            );
        }

        let diff = config_facet_diff(CONFIG_FACETS, agent, version, &[]);
        let lines: Vec<String> = diff.iter().map(ToString::to_string).collect();
        log.record(&format!("{version:?} upkeep"), &lines);
        let release = version.unwrap_or("(unknown version)");
        assert_eq!(
            lines,
            [format!(
                "claude {release}: no configuration-facet record covers this version"
            )]
        );
    }
    // The same agent at its measured version is covered: the line above is
    // about the version, not the agent.
    assert!(config_facet_diff(CONFIG_FACETS, agent, Some("2.1.322"), &[]).is_empty());
}
