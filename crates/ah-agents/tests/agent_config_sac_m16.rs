// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M16 Verification tests of `agents-md` that need no agent
//! (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! § "SAC-M16"; `specs/Shared-Agent-Configuration/Instructions-and-Rules.md`
//! § `agents-md`). The real-agent tests are in
//! `crates/ah-cli/tests/agent_config_sac_m16.rs`.
//!
//! No mocks: the configuration is resolved by the real resolver, the
//! translator plans against the authored configuration facet, and delivery
//! writes into real temporary homes and git workspaces, where the tests read
//! the files back, ask git for the workspace's status, and check that
//! teardown leaves the trees as they were.
//!
//! The fixtures live under `/tmp`, not the test runner's temporary root
//! (which is inside the operator's home on Linux): Claude Code's native
//! condition walks every ancestor of the start directory for a `CLAUDE.md`,
//! and the operator's `~/.claude/CLAUDE.md` is one (SAC-M16's issue
//! `issues/2026-12-16-the-sac-agent-matrix-workspace-sits-in-the-operators-home-so-claude-code-reads-the-operators-claude-md.org`).

// cspell:words SACM unmatch FIRSTWS SECONDWS

#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_agents::agent_config::agents_md::{
    CLAUDE_ADDITIONAL_DIRECTORIES_CLAUDE_MD, claude_md_above,
};
use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext, DeliveryRule};
use ah_agents::agent_config::report::{ReportLine, ReportResult};
use ah_agents::agent_config::{
    AgentConfigInputs, AgentConfigPlan, LaunchFacts, TargetAgent, plan_for_launch,
};
use ah_config_types::agent_config::{AgentConfigResolution, NoConsent, resolve_agent_config};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use ah_process_output::ReliableOutput as _;
use ah_scenario_format::agent_question::config_facet::{
    AgentsMdStep, Basis, ConfigSupport, NativeForm,
};
use ah_scenario_format::agent_question::config_facet_records::{
    AGENTS_MD_NATIVE, AGENTS_MD_NESTED, AGENTS_MD_USER_LEVEL, INSTRUCTIONS_AGENTS_MD,
    SEEDED_VERSIONS,
};

const AGENTS_MD_KEY: &str = "agent-config.instructions.agents-md";

/// A per-test log under `.result/sac-m16-tests/`, named on failure only.
struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/sac-m16-tests");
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
                "SAC-M16 test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// Resolve `[agent-config]` from one user-layer document; `""` is a user
/// with no section at all.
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

fn git_command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    command
}

fn git(dir: &Path, args: &[&str]) {
    let status = git_command(dir).args(args).status().expect("run git");
    assert!(status.success(), "git {args:?} in {}", dir.display());
}

/// `git status --porcelain --untracked-files=all --ignored`: every change,
/// untracked file and ignored file, so an excluded delivery shows as `!!`.
fn git_status(dir: &Path, ignored: bool) -> String {
    let mut args = vec!["status", "--porcelain", "--untracked-files=all"];
    if ignored {
        args.push("--ignored");
    }
    let output = git_command(dir).args(&args).reliable_output().expect("git status");
    assert!(output.status.success(), "git status in {}", dir.display());
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn is_tracked(workspace: &Path, path: &Path) -> bool {
    git_command(workspace)
        .args(["ls-files", "--error-unmatch", "--"])
        .arg(path)
        .reliable_output()
        .is_ok_and(|output| output.status.success())
}

/// A temporary launch outside the operator's home: an agent home (managed or
/// the user's own), and a git workspace whose `committed` files are tracked.
struct Launch {
    _root: tempfile::TempDir,
    home: PathBuf,
    workspace: PathBuf,
    context: DeliveryContext,
}

impl Launch {
    fn new(managed: bool, committed: &[(&str, &str)]) -> Self {
        let root = tempfile::Builder::new()
            .prefix("ah-sac-m16-")
            .tempdir_in("/tmp")
            .expect("tempdir");
        assert_eq!(
            claude_md_above(root.path()),
            None,
            "the fixture's ancestors hold a Claude Code instruction file, which would decide \
             Claude Code's native condition for every case here"
        );
        let home = root.path().join("home");
        let workspace = root.path().join("workspace");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        git(&workspace, &["init", "-q"]);
        for (name, text) in committed {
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

    /// The agent starts in `relative` below the workspace root.
    fn start_in(mut self, relative: &str) -> Self {
        self.context.workspace = self.workspace.join(relative);
        self
    }

    fn plan_with(
        &self,
        resolution: &AgentConfigResolution,
        agent: AgentSoftware,
        version: &str,
        proxy_in_path: bool,
    ) -> AgentConfigPlan {
        let inputs = AgentConfigInputs {
            resolution,
            extensions: Vec::new(),
            consent: &NoConsent,
            hook_runtime: Default::default(),
        };
        plan_for_launch(
            &inputs,
            // `""`: no version (ZCode, whose probe may open its GUI).
            &TargetAgent::new(agent, (!version.is_empty()).then(|| version.to_string())),
            &self.context,
            &LaunchFacts {
                proxy_in_path: Some(proxy_in_path),
                ..LaunchFacts::default()
            },
        )
    }

    /// A user with no `[agent-config]` section, a proxy in the path.
    fn plan(&self, agent: AgentSoftware, version: &str) -> AgentConfigPlan {
        self.plan_with(&resolve_user(""), agent, version, true)
    }

    /// Every file (with its contents) and directory under the home, the
    /// workspace (its `.git/info/exclude` included) and the session
    /// directory.
    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        for root in [&self.home, &self.workspace, &self.context.session_dir] {
            walk(root, &mut files);
        }
        let exclude = self.workspace.join(".git/info/exclude");
        if let Ok(bytes) = fs::read(&exclude) {
            files.insert(exclude, bytes);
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
            continue;
        }
        if path.is_dir() {
            files.insert(path.clone(), b"<directory>".to_vec());
            walk(&path, files);
        } else {
            files.insert(path.clone(), fs::read(&path).unwrap());
        }
    }
}

/// The plan's one `agents-md` line.
fn agents_md_line(plan: &AgentConfigPlan) -> &ReportLine {
    let lines: Vec<&ReportLine> =
        plan.report.lines.iter().filter(|line| line.key == AGENTS_MD_KEY).collect();
    assert_eq!(lines.len(), 1, "one agents-md line: {:#?}", plan.report);
    lines[0]
}

// ---------------------------------------------------------------------------
// sac_m16_delivery_never_touches_tracked_files
// ---------------------------------------------------------------------------

/// Deliver `plan` and hold it to the delivery rules: every file it writes is
/// session-private (the session directory or the managed home), or a
/// workspace path that was neither tracked nor present before the launch and
/// is excluded from git while delivered; the workspace's git status is the
/// same during the session (ignored files aside) and after teardown, and
/// teardown leaves the trees exactly as they were.
fn deliver_and_check(launch: &Launch, plan: &AgentConfigPlan, case: &str, log: &mut TestLog) {
    log.record(&format!("{case}: report"), &plan.report);
    log.record(&format!("{case}: delivery"), &plan.delivery);
    let before = launch.snapshot();
    let status_before = git_status(&launch.workspace, false);
    let ignored_before = git_status(&launch.workspace, true);
    for file in &plan.delivery.files {
        match file.rule {
            DeliveryRule::LaunchArgument => assert!(
                file.path.starts_with(&launch.context.session_dir),
                "{case}: a rule-1 file is in the session directory: {}",
                file.path.display()
            ),
            DeliveryRule::ManagedHome => {
                assert!(
                    matches!(&launch.context.home, AgentHome::Managed(home) if file.path.starts_with(home)),
                    "{case}: a rule-2 file is in the managed home: {}",
                    file.path.display()
                );
            }
            DeliveryRule::Workspace => {
                assert!(
                    file.path.starts_with(&launch.workspace),
                    "{case}: {}",
                    file.path.display()
                );
                assert!(
                    !file.path.exists(),
                    "{case}: a workspace file is written only when absent: {}",
                    file.path.display()
                );
                assert!(
                    !is_tracked(&launch.workspace, &file.path),
                    "{case}: a workspace file is never a tracked one: {}",
                    file.path.display()
                );
            }
        }
    }
    let mut delivered = plan.deliver().expect("deliver");
    assert_eq!(
        git_status(&launch.workspace, false),
        status_before,
        "{case}: the workspace's git status does not change while delivered (a workspace \
         file is excluded for the session)"
    );
    let ignored = git_status(&launch.workspace, true);
    for file in plan.delivery.files.iter().filter(|file| file.rule == DeliveryRule::Workspace) {
        let relative = file.path.strip_prefix(&launch.workspace).unwrap();
        assert!(
            ignored.lines().any(|line| line == format!("!! {}", relative.display())),
            "{case}: {} is excluded for the session: {ignored}",
            relative.display()
        );
    }
    delivered.teardown();
    assert_eq!(
        git_status(&launch.workspace, true),
        ignored_before,
        "{case}: the workspace's git status after teardown, ignored files included"
    );
    assert_eq!(
        launch.snapshot(),
        before,
        "{case}: teardown leaves the trees as they were"
    );
}

/// Delivering `AGENTS.md` to an agent that lacks native support writes only
/// session-private files or an untracked, absent, excluded workspace file,
/// and teardown removes them; a tracked or pre-existing file at the
/// location is never written, and the chain falls through instead.
#[test]
fn sac_m16_delivery_never_touches_tracked_files() {
    let mut log = TestLog::new("sac_m16_delivery_never_touches_tracked_files");
    let agents_md = ("AGENTS.md", "SACM16ROOT: the root AGENTS.md.\n");

    // Gemini CLI, no section: the setting goes in the workspace's
    // `.gemini/settings.json` (rule 3), excluded and removed at teardown.
    let launch = Launch::new(true, &[agents_md]);
    let plan = launch.plan(AgentSoftware::Gemini, "0.68.0");
    let line = agents_md_line(&plan);
    assert_eq!(line.result, ReportResult::Partial, "{line:?}");
    assert!(line.detail.starts_with("setting: "), "{line:?}");
    let settings = launch.workspace.join(".gemini/settings.json");
    assert!(
        plan.delivery
            .files
            .iter()
            .any(|file| file.path == settings && file.rule == DeliveryRule::Workspace),
        "{:?}",
        plan.delivery
    );
    deliver_and_check(&launch, &plan, "gemini setting", &mut log);

    // A tracked `.gemini/settings.json` without AGENTS.md: refused, its
    // bytes kept; the chain falls through to the first user turn.
    let tracked_settings = "{\"context\": {\"fileName\": \"GEMINI.md\"}}\n";
    let launch = Launch::new(
        true,
        &[agents_md, (".gemini/settings.json", tracked_settings)],
    );
    let plan = launch.plan(AgentSoftware::Gemini, "0.68.0");
    let line = agents_md_line(&plan);
    assert_eq!(line.result, ReportResult::Partial, "{line:?}");
    assert!(line.detail.starts_with("first user turn only"), "{line:?}");
    assert!(line.detail.contains("location-occupied"), "{line:?}");
    assert!(
        !plan.delivery.files.iter().any(|file| file.path.starts_with(&launch.workspace)),
        "nothing is written in the workspace: {:?}",
        plan.delivery
    );
    assert!(
        plan.delivery
            .first_turn
            .as_deref()
            .is_some_and(|text| text.contains("SACM16ROOT")),
        "{:?}",
        plan.delivery
    );
    deliver_and_check(&launch, &plan, "gemini tracked settings", &mut log);
    assert_eq!(
        fs::read_to_string(launch.workspace.join(".gemini/settings.json")).unwrap(),
        tracked_settings
    );

    // A tracked `.gemini/settings.json` deleted from the working tree is
    // still the repository's: absent is not enough, the path is not written
    // (the deletion stays the only change git shows).
    let launch = Launch::new(
        true,
        &[agents_md, (".gemini/settings.json", tracked_settings)],
    );
    fs::remove_file(settings_path(&launch)).unwrap();
    let plan = launch.plan(AgentSoftware::Gemini, "0.68.0");
    let line = agents_md_line(&plan);
    assert!(line.detail.contains("location-occupied"), "{line:?}");
    assert!(
        !plan.delivery.files.iter().any(|file| file.path.starts_with(&launch.workspace)),
        "a tracked path is never written, even when deleted: {:?}",
        plan.delivery
    );
    deliver_and_check(&launch, &plan, "gemini tracked settings deleted", &mut log);
    assert!(!settings_path(&launch).exists());

    // An untracked settings file the user left there: not overwritten.
    let launch = Launch::new(true, &[agents_md]);
    fs::create_dir_all(launch.workspace.join(".gemini")).unwrap();
    fs::write(settings_path(&launch), "{\"theme\": \"dark\"}\n").unwrap();
    let plan = launch.plan(AgentSoftware::Gemini, "0.68.0");
    let line = agents_md_line(&plan);
    assert!(line.detail.contains("location-occupied"), "{line:?}");
    assert!(
        !plan.delivery.files.iter().any(|file| file.path.starts_with(&launch.workspace)),
        "{:?}",
        plan.delivery
    );
    deliver_and_check(&launch, &plan, "gemini untracked settings", &mut log);
    assert_eq!(
        fs::read_to_string(settings_path(&launch)).unwrap(),
        "{\"theme\": \"dark\"}\n"
    );

    // Claude Code beside a tracked CLAUDE.md, on a managed home and on the
    // user's own: the import goes in a `CLAUDE.md` of the session's own
    // directory, named with `--add-dir`, never the home's or the workspace's.
    for managed in [true, false] {
        let case = if managed {
            "claude import"
        } else {
            "claude import, host home"
        };
        let launch = Launch::new(managed, &[agents_md, ("CLAUDE.md", "Project rules.\n")]);
        let plan = launch.plan(AgentSoftware::Claude, "2.1.322");
        let line = agents_md_line(&plan);
        assert_eq!(line.result, ReportResult::Delivered, "{case}: {line:?}");
        assert!(line.detail.starts_with("import: "), "{case}: {line:?}");
        let dir = launch.context.session_dir.join("claude-add-dir");
        let file = plan
            .delivery
            .files
            .iter()
            .find(|file| file.path == dir.join("CLAUDE.md"))
            .unwrap_or_else(|| panic!("{case}: the session's CLAUDE.md: {:?}", plan.delivery));
        assert_eq!(file.rule, DeliveryRule::LaunchArgument, "{case}");
        let import = format!("@{}", launch.workspace.join("AGENTS.md").display());
        assert!(
            String::from_utf8_lossy(&file.contents).lines().any(|line| line == import),
            "{case}: {}",
            String::from_utf8_lossy(&file.contents)
        );
        assert!(
            plan.delivery
                .launch_args
                .windows(2)
                .any(|pair| pair[0] == "--add-dir" && pair[1] == dir.display().to_string()),
            "{case}: {:?}",
            plan.delivery.launch_args
        );
        assert!(
            plan.delivery.env.iter().any(|(name, value)| name
                == CLAUDE_ADDITIONAL_DIRECTORIES_CLAUDE_MD
                && value == "1"),
            "{case}: {:?}",
            plan.delivery.env
        );
        assert!(
            !plan.delivery.files.iter().any(|file| file.path.starts_with(&launch.home)),
            "{case}: nothing about the workspace in the agent's home: {:?}",
            plan.delivery
        );
        deliver_and_check(&launch, &plan, case, &mut log);
    }

    // MiniMax Code started in `pkg/`: it reads a user-level AGENTS.md only
    // from its home, which concurrent sessions share, so no copy is written;
    // the root's AGENTS.md goes in front of the first user turn.
    let launch =
        Launch::new(true, &[agents_md, ("pkg/AGENTS.md", "SACM16NESTED\n")]).start_in("pkg");
    let plan = launch.plan(AgentSoftware::MinimaxCode, "0.7.6");
    let line = agents_md_line(&plan);
    assert_eq!(line.result, ReportResult::Partial, "{line:?}");
    assert!(line.detail.starts_with("first user turn only"), "{line:?}");
    assert!(
        line.detail.contains("no location private to this session"),
        "{line:?}"
    );
    assert!(plan.delivery.files.is_empty(), "{:?}", plan.delivery);
    let first_turn = plan.delivery.first_turn.as_deref().unwrap_or_default();
    assert!(first_turn.contains("SACM16ROOT"), "{first_turn}");
    assert!(
        !first_turn.contains("SACM16NESTED"),
        "the start directory's own file is read natively: {first_turn}"
    );
    deliver_and_check(&launch, &plan, "minimax first turn", &mut log);
}

fn settings_path(launch: &Launch) -> PathBuf {
    launch.workspace.join(".gemini/settings.json")
}

// ---------------------------------------------------------------------------
// sac_m16_concurrent_sessions_keep_their_agents_md_apart
// ---------------------------------------------------------------------------

/// Everything a session's agent reads that Agent Harbor put there for the
/// launch: every file under the agent's (shared) home, the files the plan
/// delivers, its system prompt, first turn, launch arguments and variables.
fn what_the_agent_reads(home: &Path, plan: &AgentConfigPlan) -> String {
    let mut files = BTreeMap::new();
    walk(home, &mut files);
    let mut text = String::new();
    for (path, bytes) in files {
        text.push_str(&format!(
            "{}\n{}\n",
            path.display(),
            String::from_utf8_lossy(&bytes)
        ));
    }
    for file in &plan.delivery.files {
        text.push_str(&format!(
            "{}\n{}\n",
            file.path.display(),
            String::from_utf8_lossy(&file.contents)
        ));
    }
    for part in [&plan.delivery.system_prompt, &plan.delivery.first_turn].into_iter().flatten() {
        text.push_str(part);
        text.push('\n');
    }
    text.push_str(&plan.delivery.launch_args.join("\n"));
    for (name, value) in &plan.delivery.env {
        text.push_str(&format!("\n{name}={value}"));
    }
    text
}

/// Two concurrent sessions of the same agent, in two workspaces, sharing one
/// managed home: neither agent is handed the other workspace's `AGENTS.md`
/// (its path or its text), and tearing one session down leaves the other's
/// delivery in place (Instructions-and-Rules.md § `agents-md`: the import
/// and the copy go only to a location private to the session, never the
/// agent's shared home). Claude Code beside a `CLAUDE.md` (the import) and
/// MiniMax Code started below the root (the copy) are the agents whose
/// delivery would write text about the workspace.
#[test]
fn sac_m16_concurrent_sessions_keep_their_agents_md_apart() {
    let mut log = TestLog::new("sac_m16_concurrent_sessions_keep_their_agents_md_apart");
    for (agent, version, extra, start) in [
        (
            AgentSoftware::Claude,
            "2.1.322",
            ("CLAUDE.md", "Project rules.\n"),
            "",
        ),
        (
            AgentSoftware::MinimaxCode,
            "0.7.6",
            ("pkg/notes.txt", "notes\n"),
            "pkg",
        ),
    ] {
        let session = |marker: &str| {
            let agents_md = format!("{marker}: this workspace's AGENTS.md.\n");
            let launch = Launch::new(true, &[("AGENTS.md", agents_md.as_str()), extra]);
            if start.is_empty() {
                launch
            } else {
                launch.start_in(start)
            }
        };
        let first = session("SACM16FIRSTWS");
        let mut second = session("SACM16SECONDWS");
        // One managed home, as two `ah` sessions of one agent share
        // `$AH_HOME/agents/<agent>`.
        second.home = first.home.clone();
        second.context.home = AgentHome::Managed(first.home.clone());
        let home_before = {
            let mut files = BTreeMap::new();
            walk(&first.home, &mut files);
            files
        };

        let first_plan = first.plan(agent, version);
        let mut first_delivered = first_plan.deliver().expect("deliver the first session");
        let second_plan = second.plan(agent, version);
        let mut second_delivered = second_plan.deliver().expect("deliver the second session");
        log.record(&format!("{agent:?} first"), &first_plan);
        log.record(&format!("{agent:?} second"), &second_plan);

        let first_reads = what_the_agent_reads(&first.home, &first_plan);
        let second_reads = what_the_agent_reads(&second.home, &second_plan);
        for (reader, reads, other, other_marker) in [
            ("second", &second_reads, &first, "SACM16FIRSTWS"),
            ("first", &first_reads, &second, "SACM16SECONDWS"),
        ] {
            assert!(
                !reads.contains(other_marker)
                    && !reads.contains(&other.workspace.display().to_string()),
                "{agent:?}: the {reader} session's agent is handed the other workspace's \
                 AGENTS.md: {reads}"
            );
        }
        // Each session still gets its own.
        for (plan, marker, launch) in [
            (&first_plan, "SACM16FIRSTWS", &first),
            (&second_plan, "SACM16SECONDWS", &second),
        ] {
            let own = what_the_agent_reads(&launch.home, plan);
            assert!(
                own.contains(marker)
                    || own.contains(&launch.workspace.join("AGENTS.md").display().to_string()),
                "{agent:?}: a session gets its own AGENTS.md: {own}"
            );
        }

        // Tearing the first session down leaves the second's delivery.
        first_delivered.teardown();
        for file in &second_plan.delivery.files {
            assert_eq!(
                fs::read(&file.path).ok().as_deref(),
                Some(file.contents.as_slice()),
                "{agent:?}: the second session's {} survives the first's teardown",
                file.path.display()
            );
        }
        second_delivered.teardown();
        let mut home_after = BTreeMap::new();
        walk(&first.home, &mut home_after);
        assert_eq!(
            home_after, home_before,
            "{agent:?}: the shared home is as it was"
        );
    }
}

// ---------------------------------------------------------------------------
// sac_m16_facet_records_agents_md_support
// ---------------------------------------------------------------------------

/// One row of the measured table (Instructions-and-Rules.md § `agents-md`).
struct Row {
    agent: AgentSoftware,
    version: &'static str,
    support: &'static str,
    step: Option<AgentsMdStep>,
    native: &'static str,
    nested: &'static str,
    user_level: &'static str,
    /// The version the record says it was measured on, `None` where it is
    /// not a measurement.
    measured: Option<&'static str>,
}

/// `supported`, `partial`, `unsupported` or `unverified`.
fn kind(support: ConfigSupport) -> &'static str {
    match support {
        ConfigSupport::Supported => "supported",
        ConfigSupport::Partial(_) => "partial",
        ConfigSupport::Unsupported(_) => "unsupported",
        ConfigSupport::Unverified(_) => "unverified",
    }
}

const TABLE: &[Row] = &[
    Row {
        agent: AgentSoftware::Claude,
        version: "2.1.322",
        support: "supported",
        step: Some(AgentsMdStep::Import),
        native: "partial",
        nested: "partial",
        user_level: "unsupported",
        measured: Some("2.1.322"),
    },
    Row {
        agent: AgentSoftware::Codex,
        version: "0.167.1",
        support: "supported",
        step: None,
        native: "supported",
        nested: "partial",
        user_level: "supported",
        measured: Some("0.167.1"),
    },
    Row {
        agent: AgentSoftware::Gemini,
        version: "0.68.0",
        support: "partial",
        step: Some(AgentsMdStep::Setting),
        native: "partial",
        nested: "partial",
        user_level: "supported",
        measured: Some("0.68.0"),
    },
    Row {
        agent: AgentSoftware::Qwen,
        version: "0.23.4",
        support: "unverified",
        step: Some(AgentsMdStep::Setting),
        native: "unverified",
        nested: "unverified",
        user_level: "unverified",
        measured: None,
    },
    Row {
        agent: AgentSoftware::Copilot,
        version: "1.0.105",
        support: "unverified",
        step: None,
        native: "unverified",
        nested: "unverified",
        user_level: "unverified",
        measured: None,
    },
    Row {
        agent: AgentSoftware::CursorCli,
        version: "2026.11.10-731fb78",
        support: "supported",
        step: None,
        native: "supported",
        nested: "supported",
        user_level: "unsupported",
        measured: Some("2026.11.10-731fb78"),
    },
    Row {
        agent: AgentSoftware::Opencode,
        version: "1.19.5",
        support: "supported",
        step: None,
        native: "supported",
        nested: "partial",
        user_level: "supported",
        measured: Some("1.19.5"),
    },
    Row {
        agent: AgentSoftware::Amp,
        version: "0.0.1794369644-gb4be3c",
        support: "supported",
        step: None,
        native: "supported",
        nested: "partial",
        user_level: "supported",
        measured: Some("0.0.1794369644-gb4be3c"),
    },
    Row {
        agent: AgentSoftware::Goose,
        version: "1.61.1",
        support: "supported",
        step: None,
        native: "supported",
        nested: "unverified",
        user_level: "unverified",
        measured: None,
    },
    Row {
        agent: AgentSoftware::Grok,
        version: "1.0.77",
        support: "supported",
        step: None,
        native: "supported",
        nested: "partial",
        user_level: "supported",
        measured: Some("1.0.77"),
    },
    Row {
        agent: AgentSoftware::AntiGravity,
        version: "1.5.18",
        support: "partial",
        step: None,
        native: "partial",
        nested: "partial",
        user_level: "supported",
        measured: Some("1.5.18"),
    },
    Row {
        agent: AgentSoftware::Zcode,
        version: "",
        support: "unverified",
        step: None,
        native: "unverified",
        nested: "unverified",
        user_level: "unverified",
        measured: None,
    },
    Row {
        agent: AgentSoftware::Muse,
        version: "1.4.15",
        support: "unverified",
        step: None,
        native: "unverified",
        nested: "unverified",
        user_level: "unverified",
        measured: None,
    },
    Row {
        agent: AgentSoftware::MinimaxCode,
        version: "0.7.6",
        support: "partial",
        step: Some(AgentsMdStep::Copy),
        native: "partial",
        nested: "partial",
        user_level: "supported",
        measured: Some("0.7.6"),
    },
];

/// The configuration facet records `AGENTS.md` support per agent and
/// version as the measured table says, and the launch report of a user with
/// no `[agent-config]` section names how `AGENTS.md` reached each agent: its
/// own loading with the measured version, or the delivery used.
#[test]
fn sac_m16_facet_records_agents_md_support() {
    let mut log = TestLog::new("sac_m16_facet_records_agents_md_support");
    // Every launcher agent the facet seeds is in the table.
    for (agent, _) in SEEDED_VERSIONS {
        if matches!(agent, AgentSoftware::Cursor | AgentSoftware::Antigravity) {
            continue; // the GUI launchers, measured on macOS (SAC-M9)
        }
        assert!(
            TABLE.iter().any(|row| row.agent == *agent),
            "{agent:?} has a row in the measured table"
        );
    }
    for row in TABLE {
        let version = (!row.version.is_empty()).then(|| row.version.to_string());
        let facet = TargetAgent::new(row.agent, version).facet(INSTRUCTIONS_AGENTS_MD);
        log.record(&format!("{:?} {}", row.agent, row.version), facet);
        let context = format!("{:?} {}: {facet:?}", row.agent, row.version);
        assert_eq!(kind(facet.support), row.support, "support: {context}");
        let step = match facet.native_form {
            Some(NativeForm::AgentsMd { step, .. }) => Some(step),
            None => None,
            Some(other) => panic!("an agents-md form: {other:?}; {context}"),
        };
        assert_eq!(step, row.step, "native_form: {context}");
        for (feature, want) in [
            (AGENTS_MD_NATIVE, row.native),
            (AGENTS_MD_NESTED, row.nested),
            (AGENTS_MD_USER_LEVEL, row.user_level),
        ] {
            assert_eq!(kind(facet.feature(feature)), want, "{feature}: {context}");
        }
        match (row.measured, facet.basis) {
            (
                Some(version),
                Some(Basis::Measured {
                    version: on,
                    record,
                }),
            ) => {
                assert_eq!(on, version, "{context}");
                assert!(record.contains("SAC-M16"), "{context}");
            }
            (None, Some(Basis::Documented { .. })) => {}
            (want, got) => panic!("basis: want measured on {want:?}, got {got:?}; {context}"),
        }
    }

    // The report names the route: the native loading with the measured
    // version, or the step taken and where.
    let root = ("AGENTS.md", "SACM16ROOT\n");
    let mut report = |launch: &Launch, agent, version, proxy: bool| {
        let plan = launch.plan_with(&resolve_user(""), agent, version, proxy);
        log.record(&format!("{agent:?} {version} proxy={proxy}"), &plan.report);
        let line = agents_md_line(&plan).clone();
        (line.result, line.detail)
    };
    let plain = Launch::new(true, &[root]);
    for (agent, version) in [
        (AgentSoftware::Codex, "0.167.1"),
        (AgentSoftware::CursorCli, "2026.11.10-731fb78"),
        (AgentSoftware::Opencode, "1.19.5"),
        (AgentSoftware::Amp, "0.0.1794369644-gb4be3c"),
        (AgentSoftware::Grok, "1.0.77"),
        (AgentSoftware::MinimaxCode, "0.7.6"),
    ] {
        let (result, detail) = report(&plain, agent, version, true);
        assert_eq!(result, ReportResult::Delivered, "{agent:?}: {detail}");
        assert!(
            detail.starts_with("native: the agent reads it itself (measured on "),
            "{agent:?}: {detail}"
        );
    }
    let (result, detail) = report(&plain, AgentSoftware::Claude, "2.1.322", true);
    assert_eq!(result, ReportResult::Delivered);
    assert_eq!(
        detail,
        "native: the agent reads it itself (measured on 2.1.322): no CLAUDE.md in the start \
         directory or above"
    );
    let (result, detail) = report(&plain, AgentSoftware::Goose, "1.61.1", true);
    assert_eq!(result, ReportResult::Delivered);
    assert!(detail.contains("not measured"), "{detail}");
    let (result, detail) = report(&plain, AgentSoftware::Gemini, "0.68.0", true);
    assert_eq!(result, ReportResult::Partial);
    assert!(detail.starts_with("setting: context.fileName"), "{detail}");
    assert!(detail.contains("trusts"), "{detail}");
    // Antigravity CLI: the proxy's flag edit (SAC-AREQ8); without a proxy,
    // the first user turn.
    let (result, detail) = report(&plain, AgentSoftware::AntiGravity, "1.5.18", true);
    assert_eq!(result, ReportResult::Delivered);
    assert!(
        detail.starts_with(
            "proxy: the proxy turns enable-customization-kind-rule on in listExperiments when \
             Google's answer does not"
        ),
        "{detail}"
    );
    let (result, detail) = report(&plain, AgentSoftware::AntiGravity, "1.5.18", false);
    assert_eq!(result, ReportResult::Partial);
    assert!(detail.starts_with("first user turn only"), "{detail}");
    assert!(detail.contains("no LLM API proxy"), "{detail}");
    // Unverified agents get nothing and say why.
    for (agent, version) in [
        (AgentSoftware::Qwen, "0.23.4"),
        (AgentSoftware::Copilot, "1.0.105"),
    ] {
        let (result, detail) = report(&plain, agent, version, true);
        assert_eq!(result, ReportResult::Unsupported, "{agent:?}");
        assert!(detail.starts_with("unverified: "), "{agent:?}: {detail}");
    }
    // Claude Code beside a CLAUDE.md: the import.
    let beside = Launch::new(true, &[root, ("CLAUDE.md", "rules\n")]);
    let (result, detail) = report(&beside, AgentSoftware::Claude, "2.1.322", true);
    assert_eq!(result, ReportResult::Delivered);
    assert!(detail.starts_with("import: @"), "{detail}");
    // Started in `pkg/` below it: `pkg/AGENTS.md` is imported, the root's,
    // outside the agent's working directories, is copied (measured on
    // 2.1.322: Claude Code does not follow that import).
    let in_pkg = Launch::new(
        true,
        &[
            root,
            ("CLAUDE.md", "rules\n"),
            ("pkg/AGENTS.md", "SACM16NESTED\n"),
        ],
    )
    .start_in("pkg");
    let plan = in_pkg.plan(AgentSoftware::Claude, "2.1.322");
    let line = agents_md_line(&plan).clone();
    assert_eq!(line.result, ReportResult::Partial, "{line:?}");
    assert!(
        line.detail.starts_with(&format!(
            "import: @{} imported from",
            in_pkg.workspace.join("pkg/AGENTS.md").display()
        )),
        "{line:?}"
    );
    assert!(
        line.detail.contains(&format!(
            "copy: {} copied into",
            in_pkg.workspace.join("AGENTS.md").display()
        )) && line.detail.contains("outside its working directories"),
        "{line:?}"
    );
    let file = plan
        .delivery
        .files
        .iter()
        .find(|file| file.path.ends_with("claude-add-dir/CLAUDE.md"))
        .expect("the session's CLAUDE.md");
    let text = String::from_utf8_lossy(&file.contents);
    assert!(
        text.contains("SACM16ROOT") && !text.contains("SACM16NESTED"),
        "{text}"
    );
    // MiniMax Code below the root: no session-private location for the
    // copy, so the first user turn.
    let below = Launch::new(true, &[root, ("pkg/notes.txt", "x\n")]).start_in("pkg");
    let (result, detail) = report(&below, AgentSoftware::MinimaxCode, "0.7.6", true);
    assert_eq!(result, ReportResult::Partial);
    assert!(detail.starts_with("first user turn only"), "{detail}");
    assert!(
        detail.contains("no copy: no location private to this session"),
        "{detail}"
    );
    assert!(detail.contains("snapshot"), "{detail}");
    // No AGENTS.md at all.
    let none = Launch::new(true, &[]);
    let (result, detail) = report(&none, AgentSoftware::Codex, "0.167.1", true);
    assert_eq!(result, ReportResult::Ignored);
    assert!(detail.starts_with("no AGENTS.md between"), "{detail}");

    // `agents-md = false`: an agent that reads it natively cannot be stopped;
    // any other gets nothing.
    let off = resolve_user("[agent-config.instructions]\nagents-md = false\n");
    let plan = plain.plan_with(&off, AgentSoftware::Codex, "0.167.1", true);
    let line = agents_md_line(&plan);
    assert_eq!(line.result, ReportResult::Unsupported);
    assert_eq!(
        line.detail,
        "the agent reads it itself; Agent Harbor cannot stop it"
    );
    assert_eq!(line.layer, "user layer", "{line:?}");
    let plan = plain.plan_with(&off, AgentSoftware::Gemini, "0.68.0", true);
    let line = agents_md_line(&plan);
    assert_eq!(line.result, ReportResult::Delivered);
    assert_eq!(line.detail, "nothing added");
    assert!(
        !plan.delivery.affects_launch(),
        "nothing is delivered: {:?}",
        plan.delivery
    );
}

/// SAC-AREQ8 (Proxy-Delivery.md § "Antigravity CLI's experiment flag"): the
/// plan asks the proxy to turn agy's `enable-customization-kind-rule` on
/// exactly when the launch delivers something agy loads only under it (the
/// default `agents-md`, an instructions value, a rule), names that route on
/// each such line, and without a proxy in the path asks for nothing and
/// reports the rules and instructions `partial`. Any other agent never asks.
#[test]
fn sac_m16_agy_rule_flag_is_asked_of_the_proxy_only_when_something_needs_it() {
    let mut log = TestLog::new("sac_m16_agy_rule_flag_is_asked_of_the_proxy");
    const ROUTE: &str = "proxy: the proxy turns enable-customization-kind-rule on in \
                         listExperiments when Google's answer does not";
    const LOSS: &str = "loaded only if Google's listExperiments answer turns \
                        enable-customization-kind-rule on";
    let launch = Launch::new(true, &[("AGENTS.md", "SACM16ROOT\n")]);
    let agy = |resolution: &AgentConfigResolution, proxy: bool| {
        launch.plan_with(resolution, AgentSoftware::AntiGravity, "1.5.18", proxy)
    };

    // The default: agents-md alone asks for it.
    let plan = agy(&resolve_user(""), true);
    log.record("default", &plan.report);
    assert_eq!(
        plan.delivery.experiment_flag,
        vec![AGENTS_MD_KEY.to_string()]
    );

    // agents-md = false and nothing else: no edit.
    let off = resolve_user("[agent-config.instructions]\nagents-md = false\n");
    let plan = agy(&off, true);
    log.record("agents-md = false", &plan.report);
    assert!(
        plan.delivery.experiment_flag.is_empty(),
        "{:?}",
        plan.delivery
    );

    // agents-md = false with instructions and a rule: they ask for it, and
    // their lines name the route.
    let with_rules = resolve_user(
        "[agent-config.instructions]\nagents-md = false\ntext = \"SACM16TEXT\"\n\n\
         [agent-config.rules.always-rule]\ntext = \"SACM16RULE\"\n",
    );
    let plan = agy(&with_rules, true);
    log.record("rules and instructions", &plan.report);
    let flagged: Vec<&ReportLine> = plan
        .report
        .lines
        .iter()
        .filter(|line| line.kind == "rule" || line.kind == "instructions")
        .collect();
    assert_eq!(flagged.len(), 2, "{:#?}", plan.report);
    for line in &flagged {
        assert_eq!(line.result, ReportResult::Delivered, "{line:?}");
        assert!(line.detail.ends_with(ROUTE), "{line:?}");
    }
    let mut keys: Vec<String> = flagged.iter().map(|line| line.key.clone()).collect();
    keys.sort();
    let mut asked = plan.delivery.experiment_flag.clone();
    asked.sort();
    assert_eq!(asked, keys);

    // No proxy in the path: nothing is asked, and the lines say what is lost.
    let plan = agy(&with_rules, false);
    log.record("no proxy", &plan.report);
    assert!(plan.delivery.experiment_flag.is_empty());
    for line in plan
        .report
        .lines
        .iter()
        .filter(|line| line.kind == "rule" || line.kind == "instructions")
    {
        assert_eq!(line.result, ReportResult::Partial, "{line:?}");
        assert!(line.detail.ends_with(LOSS), "{line:?}");
    }
    let plan = agy(&resolve_user(""), false);
    assert!(plan.delivery.experiment_flag.is_empty());

    // Other agents never ask.
    for &(agent, version) in SEEDED_VERSIONS {
        if agent == AgentSoftware::AntiGravity {
            continue;
        }
        let plan = launch.plan_with(&with_rules, agent, version.unwrap_or_default(), true);
        assert!(
            plan.delivery.experiment_flag.is_empty(),
            "{agent:?}: {:?}",
            plan.delivery.experiment_flag
        );
    }
}

/// SAC-M16 phase 2c (Proxy-Delivery.md § "Where proxy delivery ranks", § "The
/// read injection"): an agent whose chain passes the native and configuring
/// steps reaches the proxy step when a proxy is in the path and its
/// `proxy-read` record is `supported`. MiniMax Code started in `pkg/` does
/// not read the root `AGENTS.md` and has no session-private copy; given a
/// measured `proxy-read` record (a test's facet table: no authored record is
/// changed), its `agents-md` line is `delivered` with the planned route and
/// the plan asks the proxy to inject a read of the root file, with nothing
/// for the first user turn. Falsifying mutations: `beyond_configuring`
/// ignoring `ProxyStep::ReadInjection` (the line is then the first user
/// turn's `partial`), or `request_read_injection` dropping the files.
/// Negative controls: the authored records, and the measured record without
/// a proxy in the path, take the first user turn and ask the proxy nothing.
#[test]
fn sac_m16_a_measured_proxy_read_record_plans_the_read_injection() {
    use ah_domain_types::agent_config_delivery::{ConversationRule, ReadTrigger};
    use ah_scenario_format::agent_question::capabilities::VersionScope;
    use ah_scenario_format::agent_question::config_facet::{
        CONFIG_FACETS, ConfigFacetEntry, ConfigFacets, ProxyConversation, ProxyReadForm,
    };
    use ah_scenario_format::agent_question::config_facet_records::PROXY_READ;

    let mut log = TestLog::new("sac_m16_a_measured_proxy_read_record_plans_the_read_injection");
    const FORM: ProxyReadForm = ProxyReadForm {
        tool: "read_file",
        path_argument: "path",
        path_template: None,
        other_arguments: &[],
        touch_tools: &[],
        load_marker: None,
        conversation: ProxyConversation::Unnamed,
    };
    let mut entries: Vec<ConfigFacetEntry> = CONFIG_FACETS.entries().cloned().collect();
    entries.push(ConfigFacetEntry {
        agent: AgentSoftware::MinimaxCode,
        versions: VersionScope::From("0.7.6"),
        key: PROXY_READ,
        support: ConfigSupport::Supported,
        native_form: Some(NativeForm::ProxyRead(FORM)),
        features: &[],
        known_paths: &[],
        basis: Basis::Measured {
            version: "0.7.6",
            record: "SAC-M16 phase 2c test: a synthetic measured record",
        },
    });
    let table: &'static [ConfigFacetEntry] = Box::leak(entries.into_boxed_slice());
    let measured = TargetAgent {
        facets: ConfigFacets::new(Box::leak(Box::new([table]))),
        ..TargetAgent::new(AgentSoftware::MinimaxCode, Some("0.7.6".to_string()))
    };
    let launch = Launch::new(
        true,
        &[
            ("AGENTS.md", "SACM16ROOT\n"),
            ("pkg/notes.txt", "SACM16NOTES\n"),
        ],
    )
    .start_in("pkg");
    let resolution = resolve_user("");
    let inputs = AgentConfigInputs {
        resolution: &resolution,
        extensions: Vec::new(),
        consent: &NoConsent,
        hook_runtime: Default::default(),
    };
    let plan_with = |target: &TargetAgent, proxy: bool| {
        plan_for_launch(
            &inputs,
            target,
            &launch.context,
            &LaunchFacts {
                proxy_in_path: Some(proxy),
                ..LaunchFacts::default()
            },
        )
    };
    let agents_md = |plan: &AgentConfigPlan| -> ReportLine {
        plan.report
            .lines
            .iter()
            .find(|line| line.key == AGENTS_MD_KEY)
            .cloned()
            .expect("the agents-md line")
    };
    let root = launch.workspace.join("AGENTS.md");

    let plan = plan_with(&measured, true);
    log.record("measured, proxy", &plan);
    let line = agents_md(&plan);
    assert_eq!(line.result, ReportResult::Delivered, "{line:?}");
    assert!(
        line.detail
            .starts_with("proxy: read injected on session start through `read_file` of "),
        "{line:?}"
    );
    assert!(
        line.detail.contains(&root.display().to_string()),
        "{line:?}"
    );
    let injection = plan.delivery.read_injection.clone().expect("the read injection");
    assert_eq!(injection.tool.name, "read_file");
    assert_eq!(injection.tool.path_argument, "path");
    assert_eq!(injection.conversation, ConversationRule::Unnamed);
    assert_eq!(injection.values.len(), 1, "{injection:?}");
    assert_eq!(injection.values[0].key, AGENTS_MD_KEY);
    assert_eq!(injection.values[0].path, root);
    assert_eq!(injection.values[0].trigger, ReadTrigger::SessionStart);
    assert!(
        plan.delivery.first_turn.is_none(),
        "{:?}",
        plan.delivery.first_turn
    );
    assert!(plan.delivery.system_prompt.is_none());

    for (name, plan) in [
        ("measured, no proxy", plan_with(&measured, false)),
        (
            "authored",
            plan_with(
                &TargetAgent::new(AgentSoftware::MinimaxCode, Some("0.7.6".to_string())),
                true,
            ),
        ),
    ] {
        log.record(name, &plan);
        let line = agents_md(&plan);
        assert_eq!(line.result, ReportResult::Partial, "{name}: {line:?}");
        assert!(
            line.detail.starts_with("first user turn only"),
            "{name}: {line:?}"
        );
        assert!(plan.delivery.read_injection.is_none(), "{name}");
    }
}

/// Without an `[agent-config]` section the default `agents-md = true` is the
/// only thing planned: each launcher agent's report has exactly its
/// `agents-md` line, and every other concept plans nothing.
#[test]
fn sac_m16_without_a_section_only_agents_md_is_planned() {
    let mut log = TestLog::new("sac_m16_without_a_section_only_agents_md_is_planned");
    let launch = Launch::new(true, &[("AGENTS.md", "SACM16ROOT\n")]);
    let empty = resolve_user("");
    for &(agent, version) in SEEDED_VERSIONS {
        let plan = launch.plan_with(&empty, agent, version.unwrap_or_default(), true);
        log.record(&format!("{agent:?} {version:?}"), &plan.report);
        assert_eq!(plan.report.lines.len(), 1, "{agent:?}: {:#?}", plan.report);
        assert_eq!(plan.report.lines[0].key, AGENTS_MD_KEY);
        assert_eq!(plan.report.lines[0].layer, "default");
        // Only the agents-md delivery itself may touch the launch.
        let delivery = &plan.delivery;
        assert!(
            delivery.launch_args.is_empty()
                && delivery.env.is_empty()
                && delivery.model.is_none()
                && delivery.keyed_files.is_empty()
                && delivery.permissions.is_none()
                && delivery.launch_hooks.is_none(),
            "{agent:?}: {delivery:?}"
        );
    }
}

/// Claude Code's commands and its `agents-md` import share the session's one
/// `--add-dir` directory: the launch names it once, and both files are in
/// it (`commands::CLAUDE_ADD_DIR_NAME`).
#[test]
fn sac_m16_claude_commands_and_agents_md_share_one_add_dir() {
    let mut log = TestLog::new("sac_m16_claude_commands_and_agents_md_share_one_add_dir");
    let launch = Launch::new(
        true,
        &[
            ("AGENTS.md", "SACM16ROOT\n"),
            ("CLAUDE.md", "Project rules.\n"),
        ],
    );
    let resolution = resolve_user(
        "[agent-config.commands.review]\ndescription = \"Review the change\"\nprompt = \"Review it.\"\n",
    );
    let plan = launch.plan_with(&resolution, AgentSoftware::Claude, "2.1.322", true);
    log.record("plan", &plan);
    let dir = launch.context.session_dir.join("claude-add-dir");
    let named: Vec<&[String]> = plan
        .delivery
        .launch_args
        .windows(2)
        .filter(|pair| pair[0] == "--add-dir")
        .collect();
    assert_eq!(
        named,
        vec![&["--add-dir".to_string(), dir.display().to_string()][..]],
        "{:?}",
        plan.delivery.launch_args
    );
    for file in [
        dir.join("CLAUDE.md"),
        dir.join(".claude/commands/review.md"),
    ] {
        assert!(
            plan.delivery.files.iter().any(|delivered| delivered.path == file),
            "{} is delivered: {:?}",
            file.display(),
            plan.delivery.files
        );
    }
}
