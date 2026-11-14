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
//! the e2e harness's resume matrix cells. For every registry entry with a native resume recipe,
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

/// Registry resume cells that `tests/resume_from_ahr_matrix.rs` does not run
/// yet, each with its reason. The native resume history matrix
/// (`test_session_supervision_native_resume_history_matrix`, M2) adds them;
/// until then they are listed here so the gap is visible instead of silent.
const CELLS_WITHOUT_A_RESUME_TEST: &[(&str, &str)] = &[(
    "grok",
    "the registry resumes Grok natively (`grok --resume <id>` over its production \
     writer), but the resume matrix has no Grok arm yet",
)];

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
    // targets, and every matrix the resume test includes is one of them.
    let cells = resume_cells::resume_cells();
    let cell_software: Option<HashSet<AgentSoftware>> = cells
        .as_ref()
        .ok()
        .map(|cells| cells.iter().map(|cell| cell.software).collect());
    check(
        cell_software.as_ref() == Some(&seeded),
        format!("e2e resume cells {cells:?} vs registry {seeded:?}"),
        &mut log,
    );
    let matrix_test = fs::read_to_string(
        repository_root()
            .join("tests/e2e-tests/acp-client-runs-scenario/tests/resume_from_ahr_matrix.rs"),
    )
    .expect("read the resume matrix test");
    let idents: BTreeSet<&str> = cells
        .as_ref()
        .map(|cells| cells.iter().map(|cell| cell.tool_ident).collect())
        .unwrap_or_default();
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
    // an entry that cannot be planned records the refusal and its classified
    // revision, never another entry's.
    for entry in registry.entries() {
        let key = entry.key.to_string();
        let (software, backend) = (entry.key.software, entry.key.backend);
        let decided = match registry.probe_plan(software, backend) {
            Ok(_) => {
                let ah_recovery_capability::VersionRange::Tested { min, .. } = &entry.key.versions
                else {
                    check(
                        false,
                        format!("{key}: planned without a tested range"),
                        &mut log,
                    );
                    continue;
                };
                let probe = ah_recovery_capability::ProbeOutcome::Succeeded {
                    version_output: format!("agent {min}"),
                    executable_digest: format!("sha256:{}", "0".repeat(64)),
                };
                let decided = ah_session_supervision::admission_capability(
                    software,
                    backend,
                    Ok(&probe),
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
                decided
            }
            Err(refusal) => {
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
                decided
            }
        };
        check(
            decided
                .as_ref()
                .is_ok_and(|decided| decided.capability_revision == entry.revision_id()),
            format!("{key}: admission records the entry's own revision"),
            &mut log,
        );
    }

    log.finish(&failures);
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
