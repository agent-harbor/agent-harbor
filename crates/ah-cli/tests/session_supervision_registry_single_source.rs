// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision M2 P2: the recovery capability registry
//! (`crates/ah-recovery-capability`) is the single source of every resume
//! spelling (`specs/Agent-Session-Supervision.md` §6, "argument construction").
//!
//! The test lives in `ah-cli` because this is where the consumers meet:
//! `ah-core`'s session forker, `ah-rest-server`'s executor relaunch, `ah-cli`'s
//! live-upgrade resume and archived-session resume, `ah-agents`' process
//! fork, `ah-session-supervision`'s capability report and launch admission
//! (`admission_capability`, which the REST first launch records from), and
//! the e2e harness's resume matrix cells (generated from the registry by its
//! `build.rs`, launched with argv and environment rendered from the
//! registry's recipe). For every registry entry with a native resume recipe,
//! each surface is driven through its public function and must produce
//! exactly the argv (or answer) the registry renders; agents the registry
//! does not resume must be refused by every surface (fail closed).
//!
//! A narrow source scan then rejects new hard-coded resume flag literals
//! outside the registry crate, with an explicit allowlist naming each
//! exception's reason.
//!
//! No mocks: every surface is the production function. The in-repo mock
//! agent appears only to prove it resumes through the registry's explicitly
//! test-only recipe and through nothing else.

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use ah_cli::session_file_cmd::SessionFileAgent;
use ah_cli::session_resume_archived::{LaunchOptions, resume_argv};
use ah_core::{AgentLaunchConfig, AgentRestoreSupport, AgentType, agent_restore_support};
use ah_domain_types::AgentSoftware;
use ah_recovery_capability::{Backend, Operation, registry, test_only};

#[path = "../../../tests/e2e-tests/acp-client-runs-scenario/src/resume_cells.rs"]
mod resume_cells;

/// A native id every registry identity format accepts (a hyphenated UUID is
/// also an opaque id, and it is not all digits nor a reserved word).
const NATIVE_ID: &str = "0199a1b2-3c4d-7e5f-8a9b-0c1d2e3f4a5b";
const SESSION_FILE: &str = "/ws/.agent/seeded-session";

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

/// The test's own log (AGENTS.md: each test writes a unique log and names
/// it on failure).
struct TestLog {
    path: PathBuf,
    text: String,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = repository_root().join("target/test-logs/session-supervision-registry");
        fs::create_dir_all(&dir).expect("log directory");
        Self {
            path: dir.join(format!("{name}-{}.log", std::process::id())),
            text: String::new(),
        }
    }

    fn line(&mut self, line: impl AsRef<str>) {
        self.text.push_str(line.as_ref());
        self.text.push('\n');
    }

    fn finish(&self, failures: &[String]) {
        fs::write(&self.path, &self.text).expect("write test log");
        assert!(
            failures.is_empty(),
            "{} failure(s); first: {}; log: {} ({} bytes)",
            failures.len(),
            failures[0],
            self.path.display(),
            self.text.len()
        );
    }
}

fn words(list: &[&str]) -> Vec<String> {
    list.iter().map(|word| word.to_string()).collect()
}

/// Registry resume cells that `tests/resume_from_ahr_matrix.rs` has no
/// per-installed-version arm for, each with its reason, so the gap is visible
/// instead of silent. Every cell, these included, has a cell of the native
/// resume history matrix (`test_session_supervision_native_resume_history_matrix`),
/// which fails a cell it has no production-path arm for.
const CELLS_WITHOUT_A_RESUME_TEST: &[(&str, &str)] = &[(
    "grok",
    "the registry resumes Grok natively (`grok --resume <id>` over its production \
     writer), but the resume matrix has no per-version Grok arm \
     (`e2e_grok_resume_from_checkpoint` runs the dev shell's grok only)",
)];

/// String literals that spell the words an agent's resume recipe uses to
/// select a conversation (`claude --resume <id>`, `codex resume <id>`,
/// `qwen -r <id>`, `opencode --session <id>`, `agy --conversation=<id>`).
/// The resume matrix test renders them from the registry and spells none.
const RECIPE_SELECTION_LITERALS: &[&str] = &[
    "\"--resume\"",
    "\"--resume=",
    "\"resume\"",
    "\"-r\"",
    "\"--session\"",
    "\"--conversation\"",
    "\"--conversation=",
];

/// @tag session-supervision
/// @spec specs/Agent-Session-Supervision.md#6-versioned-recovery-capability-contract
#[test]
fn test_session_supervision_registry_is_single_source() {
    let mut log = TestLog::new("test_session_supervision_registry_is_single_source");
    let mut failures = Vec::new();
    let mut check = |ok: bool, what: String, log: &mut TestLog| {
        log.line(format!("{} {what}", if ok { "ok  " } else { "FAIL" }));
        if !ok {
            failures.push(what);
        }
    };
    let registry = registry();
    let seeded: HashSet<AgentSoftware> = registry.seeded_resume_software().into_iter().collect();
    let mut covered = 0;

    for entry in registry.entries() {
        let software = entry.key.software;
        let key = entry.key.to_string();
        let agent_type = AgentType::for_software(software);
        let native_entry = entry.key.backend == Backend::NativeCli;
        let recipe = match (&entry.operations.resume, native_entry) {
            (Operation::Launch { recipe }, true) => recipe,
            _ => continue,
        };
        covered += 1;
        let resume = registry.native_resume(software).expect("a native recipe");
        let passthrough = resume.passthrough_args(NATIVE_ID).expect("the id renders");
        log.line(format!("{key}: passthrough {passthrough:?}"));

        // (1) ah-core SessionForker launch configuration, and its restore
        // decision.
        let config = AgentLaunchConfig::for_resumed_fork(
            agent_type.clone(),
            PathBuf::from("/ws"),
            PathBuf::from(SESSION_FILE),
            Some(NATIVE_ID.to_string()),
        );
        let restores = agent_restore_support(&agent_type) == AgentRestoreSupport::Resume;
        check(
            restores == seeded.contains(&software),
            format!(
                "{key}: restore support Resume={restores}, registry seeded={}",
                seeded.contains(&software)
            ),
            &mut log,
        );
        let forker = config.resume_args();
        if seeded.contains(&software) {
            check(
                forker.as_ref().ok() == Some(&passthrough),
                format!("{key}: SessionForker resume args {forker:?}"),
                &mut log,
            );
            let cli = config.to_cli_args().unwrap_or_default();
            check(
                cli.starts_with(&passthrough),
                format!("{key}: SessionForker CLI args {cli:?} start with the registry's"),
                &mut log,
            );

            // (2) ah-rest-server executor relaunch: launcher word and args.
            let executor = ah_rest_server::executor::resumed_agent_cli_args(&config);
            let mut expected = words(&["--resume-session-file", SESSION_FILE, "--"]);
            expected.extend(passthrough.iter().cloned());
            check(
                executor.as_ref().ok() == Some(&expected),
                format!("{key}: executor resumed args {executor:?}"),
                &mut log,
            );
        } else {
            check(
                forker.is_err(),
                format!(
                    "{key}: SessionForker refuses a resume nothing was written for: {forker:?}"
                ),
                &mut log,
            );
        }
        // The executor relaunches through an agent type; software without
        // one (Amp) has no relaunch and is refused.
        let name = ah_rest_server::executor::resumed_agent_cli_name(&agent_type);
        let expected_name = AgentType::from_software(software).map(|_| recipe.program.as_str());
        check(
            name.as_ref().ok().copied() == expected_name,
            format!("{key}: executor launcher word {name:?}, expected {expected_name:?}"),
            &mut log,
        );

        // (3) ah-cli live-upgrade resume (`ah <agent> --no-record -- …`).
        let launch = ah_cli::resume_launch::resume_args(
            &words(&[recipe.program.as_str(), "--no-record"]),
            NATIVE_ID,
        );
        let mut expected = words(&[recipe.program.as_str(), "--no-record", "--"]);
        expected.extend(passthrough.iter().cloned());
        check(
            launch.as_ref().ok() == Some(&expected),
            format!("{key}: resume_launch {launch:?}"),
            &mut log,
        );

        // (4) ah-cli archived-session resume, for the agents it resumes.
        let archived_agent = match software {
            AgentSoftware::Claude => Some(SessionFileAgent::ClaudeCode),
            AgentSoftware::Codex => Some(SessionFileAgent::Codex),
            _ => None,
        };
        if let Some(agent) = archived_agent {
            let options = LaunchOptions {
                prompt: Some("go on".to_string()),
                non_interactive: false,
                agent_args: Vec::new(),
            };
            let argv = resume_argv(agent, recipe.program.clone(), NATIVE_ID, &options);
            let mut expected = vec![recipe.program.clone()];
            expected.extend(resume.direct_argv(NATIVE_ID, Some("go on")).expect("direct"));
            check(
                argv.as_ref().ok() == Some(&expected),
                format!("{key}: archived resume_argv {argv:?}"),
                &mut log,
            );
        }

        // (5) ah-agents process fork of a Claude Code parent.
        if software == AgentSoftware::Claude {
            let spec = ah_agents::agent_fork::process::ProcessForkSpec {
                kind: ah_agents::agent_fork::process::ProcessForkKind::ClaudeCode {
                    resume_session_at: None,
                },
                program: PathBuf::from("claude"),
                agent_args: Vec::new(),
                parent_native_session_id: NATIVE_ID.to_string(),
                working_dir: PathBuf::from("/ws"),
                env: Vec::new(),
                env_remove: Vec::new(),
                question: "q".to_string(),
                timeout: std::time::Duration::from_secs(1),
                stderr_log: None,
            };
            let args = spec.args().unwrap_or_default();
            check(
                args.windows(passthrough.len()).any(|window| window == passthrough.as_slice()),
                format!("{key}: process fork args {args:?} carry the registry's resume"),
                &mut log,
            );
        }
    }
    check(
        covered > 0,
        format!("{covered} native resume recipes covered"),
        &mut log,
    );

    // (6) The capability report renders exactly the registry.
    let rows = ah_session_supervision::registry_capability_rows();
    check(
        rows.len() == registry.entries().len(),
        format!(
            "report rows {} vs registry entries {}",
            rows.len(),
            registry.entries().len()
        ),
        &mut log,
    );
    let report = ah_session_supervision::render_capability_report_markdown();
    for (row, entry) in rows.iter().zip(registry.entries()) {
        let expected_resume = entry.resume_recipe().map(|recipe| recipe.template());
        check(
            row.key == entry.key.to_string()
                && row.revision_id == entry.revision_id()
                && row.resume == expected_resume
                && report.contains(&row.revision_id),
            format!("report row {row:?}"),
            &mut log,
        );
    }

    // (7) The e2e resume matrix cells are the registry's seeded resume
    // targets (AHR-import cells) and its native-id resume targets (native-id
    // cells), each kind exactly, and every matrix the resume test includes is
    // an AHR-import cell.
    let cells = resume_cells::resume_cells();
    let native_id: HashSet<AgentSoftware> =
        registry.native_id_resume_software().into_iter().collect();
    let cells_of = |kind: resume_cells::CellKind| -> Option<HashSet<AgentSoftware>> {
        cells.as_ref().ok().map(|cells| {
            cells
                .iter()
                .filter(|cell| cell.kind == kind)
                .map(|cell| cell.software)
                .collect()
        })
    };
    check(
        cells_of(resume_cells::CellKind::AhrImport).as_ref() == Some(&seeded),
        format!("e2e AHR-import resume cells {cells:?} vs registry {seeded:?}"),
        &mut log,
    );
    check(
        cells_of(resume_cells::CellKind::NativeId).as_ref() == Some(&native_id)
            && seeded.is_disjoint(&native_id),
        format!("e2e native-id resume cells {cells:?} vs registry {native_id:?}"),
        &mut log,
    );
    // Copilot and Cursor are native-id resume only (SS-9).
    check(
        native_id.contains(&AgentSoftware::Copilot)
            && native_id.contains(&AgentSoftware::CursorCli),
        format!("Copilot and Cursor are native-id cells: {native_id:?}"),
        &mut log,
    );
    let matrix_test = fs::read_to_string(
        repository_root()
            .join("tests/e2e-tests/acp-client-runs-scenario/tests/resume_from_ahr_matrix.rs"),
    )
    .expect("read the resume matrix test");
    let idents: BTreeSet<&str> = cells
        .as_ref()
        .map(|cells| {
            cells
                .iter()
                .filter(|cell| cell.kind == resume_cells::CellKind::AhrImport)
                .map(|cell| cell.tool_ident)
                .collect()
        })
        .unwrap_or_default();
    let all_idents: BTreeSet<&str> = cells
        .as_ref()
        .map(|cells| cells.iter().map(|cell| cell.tool_ident).collect())
        .unwrap_or_default();
    check(
        cells.as_ref().is_ok_and(|cells| all_idents.len() == cells.len()),
        format!("every resume cell has its own name: {all_idents:?}"),
        &mut log,
    );
    let mut included_idents = BTreeSet::new();
    for included in matrix_test.split("\"/").skip(1) {
        if let Some(ident) = included
            .split('"')
            .next()
            .and_then(|file| file.strip_suffix("_resume_matrix.rs"))
        {
            check(
                idents.contains(ident),
                format!("resume matrix {ident} is a registry cell"),
                &mut log,
            );
            included_idents.insert(ident);
        }
    }
    // The converse: a cell build.rs generates but the resume test does not
    // include is never run, so it is either included or named here as a
    // known gap, and a named gap that has since been included or left the
    // registry fails as stale.
    for ident in &idents {
        let gap = CELLS_WITHOUT_A_RESUME_TEST.iter().any(|(gap, _)| gap == ident);
        check(
            included_idents.contains(ident) != gap,
            format!(
                "resume cell {ident}: included by the resume test={}, named as a gap={gap}",
                included_idents.contains(ident)
            ),
            &mut log,
        );
    }
    for (gap, reason) in CELLS_WITHOUT_A_RESUME_TEST {
        check(
            idents.contains(gap) && !reason.is_empty(),
            format!("named resume-matrix gap {gap} is a registry cell"),
            &mut log,
        );
    }

    // (7b) The native resume history matrix is generated from the same cells:
    // one test per cell, dispatching that cell's own software, included by
    // the resume test under the verification entry's name.
    let generated = cells
        .as_ref()
        .map(|cells| resume_cells::native_history_matrix_source(cells))
        .unwrap_or_default();
    for cell in cells.as_deref().unwrap_or_default() {
        let runner = match cell.kind {
            resume_cells::CellKind::AhrImport => "run_native_resume_history_cell",
            resume_cells::CellKind::NativeId => "run_native_id_resume_cell",
        };
        let dispatch = format!(
            "async fn {}() -> anyhow::Result<()> {{\n    \
             super::{runner}(ah_domain_types::AgentSoftware::{:?}).await",
            cell.tool_ident, cell.software
        );
        check(
            generated.contains(&dispatch),
            format!(
                "native resume history cell {} runs {:?}",
                cell.tool_ident, cell.software
            ),
            &mut log,
        );
    }
    check(
        generated.matches("#[tokio::test").count() == all_idents.len() && !idents.is_empty(),
        format!(
            "native resume history matrix has {} tests for {} cells",
            generated.matches("#[tokio::test").count(),
            all_idents.len()
        ),
        &mut log,
    );
    check(
        compact_source(&matrix_test).contains(
            "modtest_session_supervision_native_resume_history_matrix{\
             include!(concat!(env!(\"OUT_DIR\"),\"/native_resume_history_matrix.rs\"));",
        ),
        "the resume test includes the generated native resume history matrix".to_string(),
        &mut log,
    );

    // (7c) The cells launch through the registry's recipe: the helpers the
    // resume test renders every launch with produce exactly the registry's
    // words, and the only credential they place is the mocked endpoint's,
    // redacted in every printed form.
    for cell in cells.as_deref().unwrap_or_default() {
        let software = cell.software;
        let resume = match cell.kind {
            resume_cells::CellKind::AhrImport => registry.seeded_resume(software),
            resume_cells::CellKind::NativeId => registry.native_resume(software),
        }
        .expect("a cell resumes natively");
        let passthrough = resume.passthrough_args(NATIVE_ID).expect("the id renders");
        check(
            resume_cells::launcher_selection_args(software, NATIVE_ID).ok()
                == Some(passthrough.clone()),
            format!(
                "{}: the cell's launcher selection is the registry's",
                cell.tool_ident
            ),
            &mut log,
        );
        let settings = resume_cells::ResumeSettings {
            store_root: Some(PathBuf::from("/ws/.store")),
            ..Default::default()
        };
        let credential = resume_cells::MockLlmCredential::new(software, "mock-llm-key");
        let rendered = resume_cells::render_resume_launch(
            software,
            NATIVE_ID,
            Path::new("/ws"),
            &settings,
            &credential,
        );
        let input = ah_recovery_capability::RenderInput {
            native_id: Some(NATIVE_ID.to_string()),
            cwd: PathBuf::from("/ws"),
            paths: [(
                ah_recovery_capability::PathRole::NativeStoreRoot,
                PathBuf::from("/ws/.store"),
            )]
            .into_iter()
            .collect(),
            ..Default::default()
        };
        let expected_argv = resume.render_argv(&input).ok();
        let ok = rendered.as_ref().is_ok_and(|launch| {
            let words: Vec<String> =
                launch.argv.iter().map(|word| word.to_string_lossy().into_owned()).collect();
            let secret_names: Vec<&str> = launch
                .env
                .iter()
                .filter(|(_, value)| {
                    matches!(value, ah_recovery_capability::RenderedEnvValue::Secret(_))
                })
                .map(|(name, _)| name.as_str())
                .collect();
            let printed = format!("{launch:?} {launch}");
            Some(&launch.argv) == expected_argv.as_ref()
                && words.windows(passthrough.len()).any(|window| window == passthrough.as_slice())
                && launch.program == resume.program()
                && secret_names.len() <= 1
                && !printed.contains("mock-llm-key")
        });
        check(
            ok,
            format!(
                "{}: the cell's rendered launch {rendered:?} is the registry's",
                cell.tool_ident
            ),
            &mut log,
        );
    }
    // A credential reference of another agent is not resolved.
    let foreign = resume_cells::MockLlmCredential::new(AgentSoftware::Claude, "k");
    check(
        ah_recovery_capability::SecretResolver::resolve(
            &foreign,
            &ah_recovery_capability::SecretRef {
                id: "agent-credential:codex".to_string(),
            },
        )
        .is_none(),
        "the mocked endpoint's credential resolves only its own agent's reference".to_string(),
        &mut log,
    );

    // (7d) ... and the resume test spells no conversation-selection word
    // itself: every launch renders it, and every agent arm checks that the
    // argv it spawns carries the registry's selection of the exact id the
    // production import reported.
    for (number, line) in matrix_test.lines().enumerate() {
        let code = line.split("//").next().unwrap_or("");
        if let Some(literal) =
            RECIPE_SELECTION_LITERALS.iter().find(|literal| code.contains(**literal))
        {
            check(
                false,
                format!(
                    "resume_from_ahr_matrix.rs:{} spells the resume word {literal}: {}",
                    number + 1,
                    line.trim()
                ),
                &mut log,
            );
        }
    }
    let compact = compact_source(&matrix_test);
    for software in [
        "Claude", "Codex", "Goose", "Opencode", "Gemini", "Qwen", "Grok", "Copilot",
    ] {
        check(
            compact.contains(&format!(
                "assert_resumes_exact_id(AgentSoftware::{software},"
            )),
            format!("the {software} arm checks its argv against the registry's selection"),
            &mut log,
        );
    }

    // (8) Fail closed: no registry entry, no resume anywhere.
    let unknown = AgentType::Unknown("custom-agent".to_string());
    let config = AgentLaunchConfig::for_resumed_fork(
        unknown.clone(),
        PathBuf::from("/ws"),
        PathBuf::from(SESSION_FILE),
        Some(NATIVE_ID.to_string()),
    );
    check(
        matches!(
            agent_restore_support(&unknown),
            AgentRestoreSupport::Stateless { .. }
        ) && config.to_cli_args().is_err()
            && ah_rest_server::executor::resumed_agent_cli_name(&unknown).is_err()
            && ah_cli::resume_launch::resume_args(
                &words(&["cursor-gui", "--no-record"]),
                NATIVE_ID,
            )
            .is_err(),
        "an unknown agent is refused by every surface".to_string(),
        &mut log,
    );

    // (9) The mock agent resumes only through the explicitly test-only
    // recipe, which no production lookup returns.
    let mock = AgentLaunchConfig::new_for_fork(
        AgentType::MockAgent,
        PathBuf::from("/ws"),
        PathBuf::from(SESSION_FILE),
    );
    let expected = test_only::mock_agent_resume().passthrough_args(SESSION_FILE).ok();
    check(
        mock.resume_args().ok() == expected
            && ah_recovery_capability::canonical_software("mock-agent").is_err()
            && registry.entries().iter().all(|entry| {
                entry.resume_recipe().is_none_or(|recipe| recipe.program != "mock-agent")
            }),
        "the mock agent's recipe is test-only".to_string(),
        &mut log,
    );

    // (10) Admission records the registry's own decision: a probe inside an
    // entry's tested range selects that entry's revision and exact version;
    // a probe no entry selects (outside every tested range of the pair, or
    // of a pair that cannot be planned) records the refusal and the pair's
    // classified revision, never another entry's.
    for entry in registry.entries() {
        let key = entry.key.to_string();
        let (software, backend) = (entry.key.software, entry.key.backend);
        let classified = registry
            .classification(software, backend)
            .map(|classification| classification.revision_id())
            .ok();
        let probe = |version: &str| ah_recovery_capability::ProbeOutcome::Succeeded {
            version_output: format!("agent {version}"),
            executable_digest: format!("sha256:{}", "0".repeat(64)),
        };
        let (decided, expected_revision) =
            match (registry.probe_plan(software, backend), &entry.key.versions) {
                (Ok(_), ah_recovery_capability::VersionRange::Tested { min, .. }) => {
                    let decided = ah_session_supervision::admission_capability(
                        software,
                        backend,
                        Ok(&probe(&min.to_string())),
                        "latest",
                    );
                    check(
                        decided.as_ref().is_ok_and(|decided| {
                            decided.selection == "selected"
                                && decided.agent_version_constraint == format!("={min}")
                        }),
                        format!("{key}: admission of an in-range probe {decided:?}"),
                        &mut log,
                    );
                    (decided, Some(entry.revision_id()))
                }
                (Ok(_), ah_recovery_capability::VersionRange::Undeclared) => {
                    // A version no tested range of the pair holds.
                    let decided = ah_session_supervision::admission_capability(
                        software,
                        backend,
                        Ok(&probe("0.0.1")),
                        "latest",
                    );
                    check(
                        decided.as_ref().is_ok_and(|decided| {
                            decided.selection == "refused:version_outside_range"
                                && decided.agent_version_constraint == "latest"
                        }),
                        format!("{key}: admission of an out-of-range probe {decided:?}"),
                        &mut log,
                    );
                    (decided, classified.clone())
                }
                (Err(refusal), _) => {
                    let decided = ah_session_supervision::admission_capability(
                        software,
                        backend,
                        Err(&refusal),
                        "latest",
                    );
                    check(
                        decided.as_ref().is_ok_and(|decided| {
                            decided.selection.starts_with("refused:")
                                && decided.agent_version_constraint == "latest"
                        }),
                        format!("{key}: admission of an unplanned entry {decided:?}"),
                        &mut log,
                    );
                    (decided, classified.clone())
                }
            };
        check(
            decided.as_ref().is_ok_and(|decided| {
                Some(&decided.capability_revision) == expected_revision.as_ref()
            }),
            format!("{key}: admission records the selected or classified revision"),
            &mut log,
        );
    }

    log.finish(&failures);
}

/// `source` without whitespace, so a check does not depend on formatting.
fn compact_source(source: &str) -> String {
    source.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Files allowed to carry a resume flag literal, each with its reason. Paths
/// are relative to the repository root.
const RESUME_LITERAL_ALLOWLIST: &[(&str, &str)] = &[
    (
        "crates/ah-cli/src/resume_launch.rs",
        "parses Claude Code's conversation-selection options out of an operator's argv \
         (`--resume`, `-r`, `--session-id`) to replace them; it renders none",
    ),
    (
        "crates/ah-tui/src/lineage.rs",
        "parses an operator-written launch to tell whether it continues a session, \
         including aliases and `--continue` forms the registry does not render",
    ),
    (
        "crates/ah-agents/src/goose/mod.rs",
        "detects a resume (`--resume`/`-r`) in operator passthrough to keep goose's session \
         store; it renders none",
    ),
    (
        "crates/ah-agent-activity/src/probe_agents.rs",
        "lab-probe declarations (Live-upgrade measurements), mirrored from the agent specs; \
         they drive a recorded screen, not a supervised resume",
    ),
];

/// Whether `line` holds a string literal that is a resume flag: exactly
/// `"--resume"`, `"--resume=…"`, `"--resume "`, `"--conversation"` or
/// `"--conversation=…"`.
fn has_resume_literal(line: &str) -> bool {
    [
        "\"--resume\"",
        "\"--resume=",
        "\"--resume \"",
        "\"--conversation\"",
        "\"--conversation=",
    ]
    .iter()
    .any(|literal| line.contains(literal))
}

/// The production part of a Rust source: everything before an inline
/// `#[cfg(test)] mod … {` block.
fn production_part(source: &str) -> &str {
    let mut offset = 0;
    let lines: Vec<&str> = source.split_inclusive('\n').collect();
    for (index, line) in lines.iter().enumerate() {
        if line.trim() == "#[cfg(test)]" {
            if let Some(next) = lines.get(index + 1) {
                let next = next.trim();
                if next.starts_with("mod ") && next.ends_with('{') {
                    return &source[..offset];
                }
            }
        }
        offset += line.len();
    }
    source
}

/// @tag session-supervision
/// @spec specs/Agent-Session-Supervision.md#6-versioned-recovery-capability-contract
#[test]
fn test_session_supervision_no_resume_flag_literal_outside_the_registry() {
    let mut log =
        TestLog::new("test_session_supervision_no_resume_flag_literal_outside_the_registry");
    let root = repository_root();
    let mut offenders = Vec::new();
    let mut stack = vec![root.join("crates")];
    let mut scanned = 0;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
            if path.is_dir() {
                // Test code may spell what it checks; only production
                // sources are scanned.
                if matches!(name, "target" | "tests" | "benches" | "examples") {
                    continue;
                }
                if path.ends_with("crates/ah-recovery-capability") {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if !name.ends_with(".rs") || name == "tests.rs" || name.ends_with("_tests.rs") {
                continue;
            }
            let Ok(source) = fs::read_to_string(&path) else {
                continue;
            };
            scanned += 1;
            let relative = path.strip_prefix(&root).unwrap_or(&path).to_string_lossy().into_owned();
            if RESUME_LITERAL_ALLOWLIST.iter().any(|(file, _)| *file == relative) {
                continue;
            }
            for (number, line) in production_part(&source).lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                if has_resume_literal(code) {
                    offenders.push(format!("{relative}:{}: {}", number + 1, line.trim()));
                }
            }
        }
    }
    let _ = writeln!(log.text, "scanned={scanned} offenders={}", offenders.len());
    for offender in &offenders {
        log.line(offender);
    }
    // Every allowlisted file still exists and still needs its exception.
    let mut stale = Vec::new();
    for (file, reason) in RESUME_LITERAL_ALLOWLIST {
        assert!(!reason.is_empty());
        let still_needed = fs::read_to_string(root.join(file))
            .map(|source| production_part(&source).lines().any(has_resume_literal))
            .unwrap_or(false);
        if !still_needed {
            stale.push(format!("allowlisted {file} no longer has a resume literal"));
        }
    }
    for line in &stale {
        log.line(line);
    }
    let mut failures = offenders;
    failures.extend(stale);
    if !failures.is_empty() {
        failures.insert(
            0,
            "render resume argv from ah_recovery_capability instead of hard-coding it".to_string(),
        );
    }
    log.finish(&failures);
}

/// Production writers that are no AHR import target, each with its reason.
/// Every other production writer must be a registry AHR import target.
const WRITERS_WITHOUT_AN_AHR_IMPORT: &[(&str, &str)] = &[(
    "AntiGravity",
    "agy resumes only its own `conversations/<id>.db` (§7.3), so a fork is restored by \
     prompt replay; the transcript its writer produces keeps the history readable by \
     Agent Harbor",
)];

/// @tag session-supervision
/// @spec specs/Agent-Session-Supervision.md#6-versioned-recovery-capability-contract
///
/// The two hand-written session writer maps, `ah session-file convert`'s
/// (`session_file_cmd::writer_for_agent`) and the forker's
/// (`ah_agents::session_writer_registry`), name the same agents, and those
/// are the recovery capability registry's AHR import targets plus the
/// writers named in [`WRITERS_WITHOUT_AN_AHR_IMPORT`].
#[test]
fn test_session_supervision_registry_writer_maps_agree() {
    let mut log = TestLog::new("test_session_supervision_registry_writer_maps_agree");
    let mut failures = Vec::new();
    let names = |agents: &[AgentType]| -> BTreeSet<String> {
        agents.iter().map(|agent| format!("{agent:?}")).collect()
    };
    let session_file = names(&ah_cli::session_file_cmd::session_file_writer_agent_types());
    let forker =
        names(&ah_agents::session_writer_registry::production_session_writer_agent_types());
    // Read from the registry's entries directly, not through a function that
    // already consults a writer map.
    let imports: BTreeSet<String> = registry()
        .entries()
        .iter()
        .filter(|entry| entry.ahr_import.is_some())
        .map(|entry| {
            let agent = AgentType::from_software(entry.key.software)
                .unwrap_or_else(|| panic!("{}: an AHR import has an agent type", entry.key));
            format!("{agent:?}")
        })
        .collect();
    let excused: BTreeSet<String> =
        WRITERS_WITHOUT_AN_AHR_IMPORT.iter().map(|(name, _)| name.to_string()).collect();
    let _ = writeln!(
        log.text,
        "session_file={session_file:?}\nforker={forker:?}\nahr_import={imports:?}\nexcused={excused:?}"
    );

    // Vacuity guard: both kinds of writer are present.
    if imports.len() < 7 || excused.is_empty() {
        failures.push(format!(
            "expected at least seven AHR import targets and one excused writer: {imports:?}"
        ));
    }
    if session_file != forker {
        failures.push(format!(
            "the writer maps disagree: session-file only {:?}, forker only {:?}",
            session_file.difference(&forker).collect::<Vec<_>>(),
            forker.difference(&session_file).collect::<Vec<_>>()
        ));
    }
    let expected: BTreeSet<String> = imports.union(&excused).cloned().collect();
    if forker != expected {
        failures.push(format!(
            "the production writers are not the AHR import targets plus the excused writers: \
             writers only {:?}, expected only {:?}",
            forker.difference(&expected).collect::<Vec<_>>(),
            expected.difference(&forker).collect::<Vec<_>>()
        ));
    }
    if !imports.is_disjoint(&excused) {
        failures.push(format!(
            "an excused writer is an AHR import target: {:?}",
            imports.intersection(&excused).collect::<Vec<_>>()
        ));
    }
    log.finish(&failures);
}

/// @tag session-supervision
/// @spec specs/Agent-Session-Supervision.md#6-versioned-recovery-capability-contract
///
/// Every `capability_key` of the hand-written recovery inventory
/// (`ah_session_supervision::AGENT_RECOVERY_INVENTORY`) names a Supported
/// registry entry of the same software, and every software the registry
/// supports is a Supported row.
#[test]
fn test_session_supervision_registry_inventory_keys_resolve() {
    use ah_session_supervision::inventory::{AGENT_RECOVERY_INVENTORY, CapabilityEvidence};
    let mut log = TestLog::new("test_session_supervision_registry_inventory_keys_resolve");
    let mut failures = Vec::new();
    let mut resolved = 0;
    for row in AGENT_RECOVERY_INVENTORY {
        let CapabilityEvidence::Supported { capability_key, .. } = row.evidence else {
            continue;
        };
        let entry = registry()
            .entries()
            .iter()
            .find(|entry| entry.key.to_string() == capability_key);
        let ok = entry.is_some_and(|entry| {
            entry.key.software == row.software && entry.supervision_promised()
        });
        log.line(format!(
            "{} {:?} {capability_key}",
            if ok { "ok  " } else { "FAIL" },
            row.software
        ));
        if ok {
            resolved += 1;
        } else {
            failures.push(format!(
                "{:?}: inventory key {capability_key} names no Supported registry entry of it",
                row.software
            ));
        }
    }
    let rows: HashSet<AgentSoftware> = AGENT_RECOVERY_INVENTORY
        .iter()
        .filter(|row| matches!(row.evidence, CapabilityEvidence::Supported { .. }))
        .map(|row| row.software)
        .collect();
    for entry in registry().entries().iter().filter(|entry| entry.supervision_promised()) {
        if !rows.contains(&entry.key.software) {
            failures.push(format!(
                "{}: a Supported registry entry whose software has no Supported inventory row",
                entry.key
            ));
        }
    }
    // Vacuity guard: the Supported rows were all compared.
    if resolved < 10 || resolved != rows.len() {
        failures.push(format!(
            "resolved {resolved} of {} Supported rows",
            rows.len()
        ));
    }
    log.finish(&failures);
}

/// The deprecated hand-written resume booleans of `AgentSoftware`
/// (`ah-domain-types` `agent.rs`), which drift from the registry.
const DEPRECATED_BOOLEANS: &[&str] = &["supports_resume", "has_session_writer"];

/// Whether `code` (a line without its `//` comment) calls or names one of
/// [`DEPRECATED_BOOLEANS`] as a method or path: `.supports_resume(`,
/// `::supports_resume`. A longer name that merely ends in one
/// (`has_production_session_writer`) is not a call of it.
fn names_a_deprecated_boolean(code: &str) -> bool {
    DEPRECATED_BOOLEANS.iter().any(|name| {
        [format!(".{name}("), format!("::{name}")].iter().any(|form| {
            code.match_indices(form.as_str()).any(|(at, _)| {
                let end = at + form.len();
                form.ends_with('(')
                    || !code[end..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
            })
        })
    })
}

/// @tag session-supervision
/// @spec specs/Agent-Session-Supervision.md#6-versioned-recovery-capability-contract
///
/// No Rust source outside their definition calls the deprecated
/// `AgentSoftware::supports_resume` or `has_session_writer`: not production
/// code, not a crate's tests and not the e2e tests. Each asks the registry
/// (`native_resume`, `seeded_resume`) or the production writer registry
/// (`has_production_session_writer`) instead.
#[test]
fn test_session_supervision_registry_deprecated_booleans_have_no_caller() {
    let mut log =
        TestLog::new("test_session_supervision_registry_deprecated_booleans_have_no_caller");
    let root = repository_root();
    // The definition, whose own unit tests pin the unchanged values under
    // `#[allow(deprecated)]`, and this file, whose matcher examples spell
    // the calls.
    let definition = "crates/ah-domain-types/src/agent.rs";
    let this_file = "crates/ah-cli/tests/session_supervision_registry_single_source.rs";
    let mut offenders = Vec::new();
    let mut scanned = 0;
    let mut stack = vec![root.join("crates"), root.join("tests")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
            if path.is_dir() {
                if !matches!(name, "target" | "node_modules" | ".git") {
                    stack.push(path);
                }
                continue;
            }
            if !name.ends_with(".rs") {
                continue;
            }
            let relative = path.strip_prefix(&root).unwrap_or(&path).to_string_lossy().into_owned();
            if relative == definition || relative == this_file {
                continue;
            }
            let Ok(source) = fs::read_to_string(&path) else {
                continue;
            };
            scanned += 1;
            for (number, line) in source.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                if names_a_deprecated_boolean(code) {
                    offenders.push(format!("{relative}:{}: {}", number + 1, line.trim()));
                }
            }
        }
    }
    let _ = writeln!(log.text, "scanned={scanned} offenders={}", offenders.len());
    for offender in &offenders {
        log.line(offender);
    }
    let mut failures = offenders;
    // Vacuity guards: the scan reached the e2e tests and many crates, the
    // matcher recognises a call and a path and ignores a longer name, and the
    // definition still declares both functions deprecated.
    if scanned < 1000
        || !root
            .join("tests/e2e-tests/acp-client-runs-scenario/tests/cross_client_resume.rs")
            .is_file()
    {
        failures.push(format!("the scan read only {scanned} files"));
    }
    for (code, expected) in [
        ("AgentSoftware::Claude.supports_resume()", true),
        ("assert!(gui.has_session_writer());", true),
        ("let f = AgentSoftware::supports_resume;", true),
        ("has_production_session_writer(&agent)", false),
        ("fn supports_resume_from_ahr(", false),
        ("x::has_session_writer_registry", false),
    ] {
        if names_a_deprecated_boolean(code) != expected {
            failures.push(format!("matcher wrong on {code:?}"));
        }
    }
    let definition_source = fs::read_to_string(root.join(definition)).unwrap_or_default();
    for name in DEPRECATED_BOOLEANS {
        let declared = definition_source.split("#[deprecated(").skip(1).any(|after| {
            after.split(")]").nth(1).is_some_and(|rest| {
                rest.trim_start().starts_with(&format!("pub fn {name}(&self) -> bool"))
            })
        });
        if !declared {
            failures.push(format!("{definition} no longer declares {name} deprecated"));
        }
    }
    if !failures.is_empty() {
        failures.insert(
            0,
            "ask ah_recovery_capability::registry() (or has_production_session_writer), not the \
             deprecated AgentSoftware booleans"
                .to_string(),
        );
    }
    log.finish(&failures);
}
