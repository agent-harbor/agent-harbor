// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M9 Verification tests: the GUI launchers get commands and rules by
//! delivery rule 3 only (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! `specs/Shared-Agent-Configuration/README.md` § Delivery).
//!
//! - `sac_m9_gui_launchers_rule3_delivery` runs the real Antigravity
//!   application (`/Applications/Antigravity.app`) on macOS, on a profile of
//!   its own (a fresh `HOME` and Chromium user-data directory, through the
//!   launcher's `IsolatedInstance`), over a temporary git workspace that the
//!   translator delivered one command and four rules into. The evidence that
//!   the application loads them is its own language server's answer to the
//!   queries its UI makes (`GetAllSkills`, `GetAllRules`). The slash-command
//!   menu itself needs a Google sign-in, which a test never makes: that part
//!   is the operator's decision (the plan's SAC-M9 entry). It runs only with
//!   `AH_SAC_M9_GUI=1` (`just test-sac-m9-gui`), because it opens a window on
//!   the host's display; otherwise it prints `SKIP-LOUD … NOT RUN` and
//!   records the skip, which is not a pass. With the gate set, a host without
//!   the application fails the test, and so does a user preferences domain
//!   the instance would write into (BLOCKED). The instance's update checks
//!   are off (its own setting, asserted from its log) and it has no network
//!   beyond loopback; the installed application's version is asserted
//!   unchanged.
//! - `sac_m9_gui_rule3_delivery_decisions` checks the same delivery
//!   decisions on every OS without the application: the native files
//!   (golden, `tests/golden/agent_config/sac_m9/`), rule 3 only whatever the
//!   home, the per-session exclude block, `location-occupied` for a present or
//!   tracked file, nothing outside a git repository, an unmeasured release,
//!   and teardown. The Cursor GUI is not installed on any fleet Mac, so its
//!   records are `unverified`; its rule-3-only locations are checked through a
//!   copy of the facet with its `commands` and `rules` records flipped to
//!   `supported` (a synthetic record, named as such).
//!
//! No mocks: the real resolver, translator and delivery write into real
//! temporary git workspaces; the GUI test runs the installed application.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext, DeliveryRule};
use ah_agents::agent_config::report::{ReportLine, ReportResult};
use ah_agents::agent_config::{AgentConfigInputs, AgentConfigPlan, TargetAgent, plan};
use ah_config_types::agent_config::{AgentConfigResolution, NoConsent, resolve_agent_config};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use ah_process_output::ReliableOutput as _;
use ah_scenario_format::agent_question::config_facet::{
    ANTIGRAVITY_GUI_MEASURED_VERSION, COMMANDS, CONFIG_FACETS, ConfigFacetEntry, ConfigFacets,
    ConfigSupport, NativeForm, RuleFile,
};

/// A per-test log under `.result/sac-m9-tests/`, named on failure only.
struct TestLog {
    file: fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.result/sac-m9-tests");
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
                "SAC-M9 test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// One command and one rule per `apply` value, each text unique, plus a
/// command whose location a file of the user's already holds.
const CONFIG: &str = r#"
[agent-config.commands.m9review]
description = "Review a file (SAC-M9)"
prompt = "Review the file the user names. M9-COMMAND-MARKER"

[agent-config.commands.occupied]
description = "A command whose skill directory the user already has"
prompt = "M9-OCCUPIED-MARKER"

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

/// The rules of [`CONFIG`]: name, `apply` value, and Antigravity 2.39.0's
/// trigger for it (`CORTEX_MEMORY_TRIGGER_<…>` in `GetAllRules`).
const RULES: [(&str, &str, &str); 4] = [
    ("always-rule", "always", "ALWAYS_ON"),
    ("paths-rule", "paths", "GLOB"),
    ("decision-rule", "model-decision", "MODEL_DECISION"),
    ("manual-rule", "manual", "MANUAL"),
];

/// The text of the user's own file at the `occupied` command's location.
const USERS_COMMAND_TEXT: &str = "---\nname: occupied\ndescription: the user's own\n---\nmine\n";
/// The text of a tracked file inside the rule directory.
const TRACKED_RULE_TEXT: &str = "---\ntrigger: manual\n---\nthe team's rule\n";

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

fn git(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .reliable_output()
        .expect("run git")
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let output = git(dir, args);
    assert!(
        output.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A temporary launch: a home the launch names (never the GUI's) and a
/// workspace holding a tracked rule and, optionally, the user's own skill.
struct Launch {
    _root: tempfile::TempDir,
    home: PathBuf,
    workspace: PathBuf,
    context: DeliveryContext,
}

impl Launch {
    fn new(forms: &GuiForms, git_repo: bool, managed_home: bool) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        // Canonical: the application reports real paths (`/private/var/…`).
        let base = root.path().canonicalize().expect("canonical tempdir");
        let home = base.join("home");
        let workspace = base.join("workspace");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&workspace).unwrap();
        fs::write(workspace.join("README.md"), "tracked\n").unwrap();
        let tracked_rule = workspace.join(forms.tracked_rule);
        fs::create_dir_all(tracked_rule.parent().unwrap()).unwrap();
        fs::write(&tracked_rule, TRACKED_RULE_TEXT).unwrap();
        if git_repo {
            git_ok(&workspace, &["init", "-q"]);
            git_ok(&workspace, &["add", "-A"]);
            git_ok(&workspace, &["commit", "-q", "-m", "init"]);
        }
        let users_command = workspace.join(forms.users_command);
        fs::create_dir_all(users_command.parent().unwrap()).unwrap();
        fs::write(&users_command, USERS_COMMAND_TEXT).unwrap();
        let context = DeliveryContext {
            session_dir: base.join("session"),
            home: if managed_home {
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

    fn plan(&self, resolution: &AgentConfigResolution, target: &TargetAgent) -> AgentConfigPlan {
        let inputs = AgentConfigInputs {
            resolution,
            extensions: Vec::new(),
            consent: &NoConsent,
            hook_runtime: Default::default(),
        };
        plan(&inputs, target, &self.context)
    }

    /// Every file and directory under the home, the workspace (with the
    /// repository's `info/exclude`, but none of git's own objects) and the
    /// session directory.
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

fn line<'a>(plan: &'a AgentConfigPlan, kind: &str, name: &str) -> &'a ReportLine {
    plan.report
        .lines
        .iter()
        .find(|line| line.kind == kind && line.name == name)
        .unwrap_or_else(|| panic!("a {kind} line for {name}: {:#?}", plan.report.lines))
}

/// The workspace-relative paths a GUI agent's command and rules go to.
struct GuiForms {
    agent: AgentSoftware,
    command: &'static str,
    rule_dir: &'static str,
    rule_extension: &'static str,
    /// Where the `occupied` command would go, which the user's file holds.
    users_command: &'static str,
    /// A file the repository tracks inside the rule directory.
    tracked_rule: &'static str,
}

const ANTIGRAVITY: GuiForms = GuiForms {
    agent: AgentSoftware::Antigravity,
    command: ".agents/skills/m9review/SKILL.md",
    rule_dir: ".agents/rules",
    rule_extension: "md",
    users_command: ".agents/skills/occupied/SKILL.md",
    tracked_rule: ".agents/rules/team.md",
};

const CURSOR: GuiForms = GuiForms {
    agent: AgentSoftware::Cursor,
    command: ".cursor/commands/m9review.md",
    rule_dir: ".cursor/rules",
    rule_extension: "mdc",
    users_command: ".cursor/commands/occupied.md",
    tracked_rule: ".cursor/rules/team.mdc",
};

impl GuiForms {
    /// Every file delivery may write for [`CONFIG`] (the `occupied` command
    /// is refused), workspace-relative.
    fn delivered(&self) -> Vec<String> {
        let mut paths = vec![self.command.to_string()];
        for (name, _, _) in RULES {
            paths.push(format!("{}/{name}.{}", self.rule_dir, self.rule_extension));
        }
        paths.sort();
        paths
    }
}

/// The Antigravity GUI at the release SAC-M9 measured, read against the
/// authored facet.
fn antigravity_target(version: &str) -> TargetAgent {
    TargetAgent::new(AgentSoftware::Antigravity, Some(version.to_string()))
}

/// The Cursor GUI read against a copy of the facet whose `commands` and
/// `rules` records are flipped to `supported` with Cursor's documented forms:
/// SYNTHETIC (Cursor.app is not installed on any fleet Mac), only to show
/// that the launcher's locations are rule 3 only.
fn cursor_flipped_target() -> TargetAgent {
    const RULE_FEATURES: &[(&str, ConfigSupport)] = &[
        ("always", ConfigSupport::Supported),
        ("paths", ConfigSupport::Supported),
        ("model-decision", ConfigSupport::Supported),
        ("manual", ConfigSupport::Supported),
    ];
    let entries: Vec<ConfigFacetEntry> = CONFIG_FACETS
        .entries()
        .map(|entry| {
            let mut entry = entry.clone();
            if entry.agent == AgentSoftware::Cursor && entry.key == COMMANDS {
                entry.support = ConfigSupport::Supported;
            }
            if entry.agent == AgentSoftware::Cursor && entry.key == "rules" {
                entry.support = ConfigSupport::Supported;
                entry.native_form = Some(NativeForm::Rule {
                    file: RuleFile::CursorMdc,
                });
                entry.features = RULE_FEATURES;
            }
            entry
        })
        .collect();
    let table: &'static [ConfigFacetEntry] = Box::leak(entries.into_boxed_slice());
    TargetAgent {
        facets: ConfigFacets::new(Box::leak(Box::new([table]))),
        ..TargetAgent::new(AgentSoftware::Cursor, None)
    }
}

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/agent_config/sac_m9")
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
        "the native file differs from {}",
        path.display()
    );
}

/// The delivery checks both tests make: the report, then the files written
/// (rule 3 only, untracked, inside one per-session exclude block, nothing
/// tracked or pre-existing touched).
fn check_rule3_plan(
    launch: &Launch,
    planned: &AgentConfigPlan,
    forms: &GuiForms,
    log: &mut TestLog,
) {
    let agent = forms.agent;
    log.record(&format!("{agent:?} report"), &planned.report);
    log.record(&format!("{agent:?} delivery"), &planned.delivery);

    let command = line(planned, "command", "m9review");
    assert_eq!(
        command.result,
        ReportResult::Delivered,
        "{agent:?}: {command:?}"
    );
    let occupied = line(planned, "command", "occupied");
    assert_eq!(
        occupied.result,
        ReportResult::Unsupported,
        "{agent:?}: {occupied:?}"
    );
    assert!(
        occupied.detail.contains("location-occupied")
            && occupied
                .detail
                .contains(&launch.workspace.join(forms.users_command).display().to_string()),
        "{agent:?}: the user's own file refuses the location: {occupied:?}"
    );
    for (name, _, _) in RULES {
        let rule = line(planned, "rule", name);
        assert_eq!(rule.result, ReportResult::Delivered, "{agent:?}: {rule:?}");
    }

    // Rule 3 only: no launch argument, no session directory, nothing in any
    // home, every file in the workspace.
    assert!(
        planned.delivery.launch_args.is_empty(),
        "{agent:?}: no rule-1 argument"
    );
    assert!(
        planned.delivery.keyed_files.is_empty(),
        "{agent:?}: no rule-2 settings merge"
    );
    let mut planned_paths: Vec<String> = Vec::new();
    for file in &planned.delivery.files {
        assert_eq!(file.rule, DeliveryRule::Workspace, "{agent:?}: {file:?}");
        let relative = file.path.strip_prefix(&launch.workspace).unwrap_or_else(|_| {
            panic!(
                "{agent:?}: {} is outside the workspace",
                file.path.display()
            )
        });
        planned_paths.push(relative.display().to_string());
    }
    planned_paths.sort();
    assert_eq!(
        planned_paths,
        forms.delivered(),
        "{agent:?}: the planned files"
    );
    let mut excluded = planned.delivery.exclude_entries.clone();
    excluded.sort();
    let expected_entries: Vec<String> = forms.delivered().iter().map(|p| format!("/{p}")).collect();
    assert_eq!(
        excluded, expected_entries,
        "{agent:?}: one exclude pattern per file"
    );
}

/// After delivery: the files exist with the planned bytes, untracked and
/// ignored through the session's block, the tracked and the user's files
/// as they were, `git status` clean.
fn check_delivered(launch: &Launch, planned: &AgentConfigPlan, forms: &GuiForms) {
    let agent = forms.agent;
    let exclude = fs::read_to_string(launch.workspace.join(".git/info/exclude")).unwrap();
    let begin = exclude
        .lines()
        .position(|l| {
            l.starts_with("# agent-harbor agent-config ")
                && l.ends_with("removed when the session ends")
        })
        .unwrap_or_else(|| panic!("{agent:?}: the session's block: {exclude}"));
    let id = exclude.lines().nth(begin).unwrap()["# agent-harbor agent-config ".len()..]
        .split(':')
        .next()
        .unwrap()
        .to_string();
    let end = exclude
        .lines()
        .position(|l| l == format!("# end agent-harbor agent-config {id}"))
        .unwrap_or_else(|| {
            panic!("{agent:?}: the block's end marker carries its id {id}: {exclude}")
        });
    let block: Vec<&str> = exclude.lines().skip(begin + 1).take(end - begin - 1).collect();
    for relative in forms.delivered() {
        let path = launch.workspace.join(&relative);
        let planned_bytes =
            &planned.delivery.files.iter().find(|file| file.path == path).unwrap().contents;
        assert_eq!(
            &fs::read(&path).unwrap(),
            planned_bytes,
            "{agent:?}: {relative}"
        );
        assert!(
            !git(
                &launch.workspace,
                &["ls-files", "--error-unmatch", &relative]
            )
            .status
            .success(),
            "{agent:?}: {relative} is not tracked"
        );
        let ignored = git_ok(&launch.workspace, &["check-ignore", "-v", &relative]);
        assert!(
            ignored.starts_with(".git/info/exclude:") && ignored.contains(&format!("/{relative}")),
            "{agent:?}: {relative} is ignored through info/exclude: {ignored}"
        );
        assert!(
            block.contains(&format!("/{relative}").as_str()),
            "{agent:?}: /{relative} is inside the session's block: {block:?}"
        );
    }
    assert_eq!(
        fs::read_to_string(launch.workspace.join(forms.tracked_rule)).unwrap(),
        TRACKED_RULE_TEXT,
        "{agent:?}: the tracked rule is untouched"
    );
    assert_eq!(
        fs::read_to_string(launch.workspace.join(forms.users_command)).unwrap(),
        USERS_COMMAND_TEXT,
        "{agent:?}: the user's own command file is untouched"
    );
    let status = git_ok(
        &launch.workspace,
        &["status", "--porcelain", "--untracked-files=all"],
    );
    // Only the user's own untracked file shows; nothing delivered does.
    assert_eq!(
        status.trim(),
        format!("?? {}", forms.users_command),
        "{agent:?}: git status"
    );
}

/// The delivery decisions of the GUI launchers, without the application:
/// rule 3 only for commands and rules, whatever home the launch names; the
/// native files (golden); `location-occupied` for a file present or tracked
/// at the location; nothing outside a git repository; a release SAC-M9 did
/// not measure delivers nothing; teardown leaves the workspace and its
/// `info/exclude` as they were.
#[test]
fn sac_m9_gui_rule3_delivery_decisions() {
    let mut log = TestLog::new("sac_m9_gui_rule3_delivery_decisions");
    let resolution = resolve_user(CONFIG);

    for (forms, target) in [
        (
            &ANTIGRAVITY,
            antigravity_target(ANTIGRAVITY_GUI_MEASURED_VERSION),
        ),
        (&CURSOR, cursor_flipped_target()),
    ] {
        for managed_home in [true, false] {
            let launch = Launch::new(forms, true, managed_home);
            let before = launch.snapshot();
            let planned = launch.plan(&resolution, &target);
            check_rule3_plan(&launch, &planned, forms, &mut log);
            let mut delivered = planned.deliver().expect("deliver");
            check_delivered(&launch, &planned, forms);
            let after = launch.snapshot();
            let home_after: Vec<&PathBuf> =
                after.keys().filter(|p| p.starts_with(&launch.home)).collect();
            assert!(
                home_after.is_empty(),
                "{:?}: nothing in the home: {home_after:?}",
                forms.agent
            );
            if forms.agent == AgentSoftware::Antigravity && managed_home {
                for relative in forms.delivered() {
                    let text = fs::read_to_string(launch.workspace.join(&relative))
                        .unwrap()
                        .replace(&launch.workspace.display().to_string(), "<workspace>");
                    let name = relative.trim_start_matches('.').replace('/', ".");
                    check_golden(&format!("antigravity.{name}.golden"), &text, &mut log);
                }
            }
            delivered.teardown();
            assert_eq!(
                launch.snapshot(),
                before,
                "{:?}: teardown restores the tree",
                forms.agent
            );
        }
    }

    // A file the repository tracks at the location: never replaced, even
    // when it is deleted from the working tree (the path is still the
    // repository's; a present file is the `occupied` command's case above).
    let launch = Launch::new(&ANTIGRAVITY, true, true);
    fs::write(
        launch.workspace.join(".agents/rules/always-rule.md"),
        "the team's\n",
    )
    .unwrap();
    git_ok(&launch.workspace, &["add", ".agents/rules/always-rule.md"]);
    git_ok(&launch.workspace, &["commit", "-q", "-m", "team rule"]);
    fs::remove_file(launch.workspace.join(".agents/rules/always-rule.md")).unwrap();
    let planned = launch.plan(
        &resolution,
        &antigravity_target(ANTIGRAVITY_GUI_MEASURED_VERSION),
    );
    log.record("tracked at the location", &planned.report);
    let tracked = line(&planned, "rule", "always-rule");
    assert_eq!(tracked.result, ReportResult::Unsupported, "{tracked:?}");
    assert!(tracked.detail.contains("location-occupied"), "{tracked:?}");
    assert!(
        planned.delivery.files.iter().all(|f| !f.path.ends_with("always-rule.md")),
        "a tracked file is never planned over"
    );

    // Outside a git repository there is no rule-3 location: reported.
    let launch = Launch::new(&ANTIGRAVITY, false, true);
    let before = launch.snapshot();
    let planned = launch.plan(
        &resolution,
        &antigravity_target(ANTIGRAVITY_GUI_MEASURED_VERSION),
    );
    log.record("non-git", &planned.report);
    for (kind, name) in [
        ("command", "m9review"),
        ("rule", "always-rule"),
        ("rule", "manual-rule"),
    ] {
        let refused = line(&planned, kind, name);
        assert_eq!(refused.result, ReportResult::Unsupported, "{refused:?}");
        assert!(
            refused.detail.contains("is not a git repository"),
            "{refused:?}"
        );
    }
    assert!(
        planned.delivery.files.is_empty(),
        "nothing is written outside a git repository"
    );
    drop(planned.deliver().expect("an empty delivery"));
    assert_eq!(launch.snapshot(), before, "nothing changed");

    // A release SAC-M9 did not measure delivers nothing.
    let launch = Launch::new(&ANTIGRAVITY, true, true);
    let planned = launch.plan(&resolution, &antigravity_target("2.2.1"));
    log.record("unmeasured release", &planned.report);
    for (kind, name) in [("command", "m9review"), ("rule", "always-rule")] {
        let unverified = line(&planned, kind, name);
        assert_eq!(
            unverified.result,
            ReportResult::Unsupported,
            "{unverified:?}"
        );
        assert!(unverified.detail.contains("2.39.0"), "{unverified:?}");
    }
    assert!(planned.delivery.files.is_empty());
}

// ---------------------------------------------------------------------------
// The real application
// ---------------------------------------------------------------------------

/// Say on standard error that the test did not run (`SKIP-LOUD … NOT RUN`,
/// which is not a pass) and record it with the skipped tests
/// (`.ci-skipped-tests/`, `scripts/collect-skipped-tests.sh`).
fn skip_loud(test: &str, reason: &str) {
    let _ = writeln!(std::io::stderr(), "SKIP-LOUD {test}: NOT RUN. {reason}");
    ci_skip_tracker::record_skipped_test(test, reason);
}

/// The application `ah antigravity` launches (`DiscoveryModule::locate_app`).
const APP: &str = "/Applications/Antigravity.app";
/// The gate: the test opens a window on the host's display.
const GATE: &str = "AH_SAC_M9_GUI";

/// Paths of the user's own Antigravity profile and login, by existence and
/// modification time: a session-private instance must leave every one as it
/// was. Metadata only; nothing is read.
fn users_profile_state(home: &Path) -> BTreeMap<PathBuf, Option<std::time::SystemTime>> {
    let mut paths = vec![
        home.join("Library/Application Support/Antigravity"),
        home.join("Library/Logs/Antigravity"),
        home.join("Library/Caches/com.google.antigravity"),
        home.join("Library/HTTPStorages/com.google.antigravity"),
        home.join("Library/Saved Application State/com.google.antigravity.savedState"),
        home.join(".gemini/antigravity"),
        home.join(".gemini/config"),
        home.join(".gemini/config/projects"),
        home.join(".gemini/config/skills"),
        home.join(".gemini/config/rules"),
        home.join(".gemini/projects.json"),
    ];
    if let Ok(entries) = fs::read_dir(home.join(".gemini/config/projects")) {
        paths.extend(entries.flatten().map(|entry| entry.path()));
    }
    paths
        .into_iter()
        .map(|path| {
            let modified = fs::symlink_metadata(&path).and_then(|m| m.modified()).ok();
            (path, modified)
        })
        .collect()
}

/// `CFBundleShortVersionString` of the application, which the launcher
/// reports as the agent's version when it is not running.
fn app_version() -> String {
    let output = Command::new("plutil")
        .args(["-extract", "CFBundleShortVersionString", "raw"])
        .arg(format!("{APP}/Contents/Info.plist"))
        .reliable_output()
        .expect("run plutil");
    assert!(output.status.success(), "plutil: {output:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Launching the Antigravity GUI on a workspace configured with one command
/// and four rules writes only untracked files inside the session's exclude
/// block, touches nothing tracked or pre-existing, the application loads
/// the command (as its `/m9review` skill) and every rule with its trigger,
/// and teardown removes exactly what was delivered and the block. The user's
/// own Antigravity profile is left as it was.
#[tokio::test]
async fn sac_m9_gui_launchers_rule3_delivery() {
    const TEST: &str = "sac_m9_gui_launchers_rule3_delivery";
    // Asked for by name (`just test-sac-m9-gui` sets the gate), a run that
    // cannot happen fails: a skip there would read as a pass.
    let requested = std::env::var(GATE).as_deref() == Ok("1");
    let unavailable = if !cfg!(target_os = "macos") {
        Some("Antigravity.app exists only on macOS here.".to_string())
    } else if !Path::new(APP).exists() {
        Some(format!("{APP} is not installed on this host."))
    } else {
        None
    };
    match (requested, unavailable) {
        (true, Some(reason)) => panic!("{TEST}: {GATE}=1 asked for the run, and {reason}"),
        (false, Some(reason)) => return skip_loud(TEST, &reason),
        (false, None) => {
            return skip_loud(
                TEST,
                &format!(
                    "Set {GATE}=1 (just test-sac-m9-gui); it opens the Antigravity \
                     application on this host's display."
                ),
            );
        }
        (true, None) => {}
    }
    let mut log = TestLog::new(TEST);
    let users_home = ah_core::resolve_real_user_home().expect("the user's home");
    let profile_before = users_profile_state(&users_home);
    let preferences = users_home.join(format!(
        "Library/Preferences/{}.plist",
        ah_agents::antigravity_gui::PREFERENCES_DOMAIN
    ));
    let preferences_existed = preferences.exists();
    // Chromium's NSUserDefaults escape HOME through cfprefsd into this
    // domain. A run may create and remove it, never write into the user's.
    assert!(
        !preferences_existed,
        "{TEST}: BLOCKED: {} exists (the user's own Antigravity preferences), and an isolated \
         instance would write into it; not run",
        preferences.display()
    );

    let version = app_version();
    log.record("application version", &version);
    let resolution = resolve_user(CONFIG);
    let launch = Launch::new(&ANTIGRAVITY, true, true);
    let before = launch.snapshot();
    let planned = launch.plan(&resolution, &antigravity_target(&version));
    check_rule3_plan(&launch, &planned, &ANTIGRAVITY, &mut log);
    let mut delivered = planned.deliver().expect("deliver");
    check_delivered(&launch, &planned, &ANTIGRAVITY);

    // The application, on a profile of its own.
    let profile = tempfile::tempdir().expect("profile tempdir");
    let app_home = profile.path().canonicalize().unwrap().join("home");
    let user_data = profile.path().canonicalize().unwrap().join("user-data");
    fs::create_dir_all(&app_home).unwrap();
    fs::create_dir_all(&user_data).unwrap();
    let instance = ah_agents::antigravity_gui::IsolatedInstance::start(
        &Path::new(APP).join("Contents/MacOS/Antigravity"),
        &app_home,
        &user_data,
    )
    .expect("start the application");
    log.record("application pid", instance.pid());
    let main_log = app_home.join("Library/Logs/Antigravity/main.log");

    let observed = async {
        let discovery = instance
            .discover(std::time::Duration::from_secs(90))
            .await
            .map_err(|e| format!("discovery: {e}"))?;
        log.record(
            "discovery (token withheld)",
            (
                &discovery.ls_http_addr,
                &discovery.app_version,
                discovery.pid,
            ),
        );
        let client = ah_agents::antigravity_gui::LanguageServerClient::new(&discovery);
        let skills = client.skills(&launch.workspace).await.map_err(|e| format!("{e}"))?;
        let rules = client.rules(&launch.workspace).await.map_err(|e| format!("{e}"))?;
        // Stay until the application has read its update setting (ten
        // seconds after its window opens), so the run shows the updater off
        // rather than stopping before it would have started.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(90);
        while !fs::read_to_string(&main_log)
            .unwrap_or_default()
            .contains(ah_agents::antigravity_gui::UPDATE_CHECKS_OFF_LOG_LINE)
        {
            if std::time::Instant::now() >= deadline {
                return Err("the application did not read its update setting within 90s".into());
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        Ok::<_, String>((discovery, skills, rules))
    }
    .await;
    let stopped = instance.stop();
    if !preferences_existed && preferences.exists() {
        // Chromium's NSUserDefaults escape HOME through cfprefsd (the
        // launcher's `IsolatedInstance` documents it): this run created the
        // domain, so it removes it.
        let _ = Command::new("defaults")
            .args(["delete", ah_agents::antigravity_gui::PREFERENCES_DOMAIN])
            .status();
        let _ = fs::remove_file(&preferences);
    }
    log.record("observed", &observed);
    let main_log_text = fs::read_to_string(&main_log).unwrap_or_default();
    log.record("the instance's main.log", &main_log_text);
    log.record(
        "the instance's language_server.log",
        fs::read_to_string(app_home.join("Library/Logs/Antigravity/language_server.log"))
            .unwrap_or_default(),
    );
    stopped.expect("stop the application");
    let (discovery, skills, rules) = observed.expect("the application's language server answered");

    assert_eq!(
        discovery.app_version, version,
        "the instance is the release planned for"
    );
    let delivered_skill = launch.workspace.join(ANTIGRAVITY.command);
    let skill = skills
        .iter()
        .find(|skill| skill.name == "m9review")
        .unwrap_or_else(|| panic!("the application lists the command's skill: {skills:#?}"));
    assert_eq!(skill.path, delivered_skill, "from the delivered file");
    assert_eq!(
        line(&planned, "command", "m9review").native_name.as_deref(),
        Some("/m9review"),
        "the report names what the user types"
    );
    for (name, _, trigger) in RULES {
        let path = launch.workspace.join(format!(".agents/rules/{name}.md"));
        let rule = rules
            .iter()
            .find(|rule| rule.path == path)
            .unwrap_or_else(|| panic!("the application loads {name}: {rules:#?}"));
        assert_eq!(
            rule.trigger.as_deref(),
            Some(format!("CORTEX_MEMORY_TRIGGER_{trigger}").as_str()),
            "{name}: {rule:?}"
        );
        if name == "paths-rule" {
            assert_eq!(
                rule.globs,
                [format!("{}/**/*.rs", launch.workspace.display())],
                "{rule:?}"
            );
        }
    }

    delivered.teardown();
    assert_eq!(
        launch.snapshot(),
        before,
        "teardown removes exactly what was delivered"
    );
    assert!(
        !fs::read_to_string(launch.workspace.join(".git/info/exclude"))
            .unwrap_or_default()
            .contains("agent-harbor agent-config"),
        "teardown removes the session's exclude block"
    );
    assert!(
        app_home.join(".gemini/antigravity").exists(),
        "the application ran on the session's home"
    );
    assert!(
        main_log_text.contains(ah_agents::antigravity_gui::UPDATE_CHECKS_OFF_LOG_LINE),
        "the instance read its update checks as off"
    );
    for line in [
        "[AutoUpdater] Starting auto update checks",
        "Checking for update",
        "Update available",
        "Downloading update",
        "Update downloaded",
    ] {
        assert!(
            !main_log_text.contains(line),
            "the instance's updater did not run ({line:?} in its main.log)"
        );
    }
    assert!(
        !app_home.join("Library/Caches/com.google.antigravity/pending").exists(),
        "the instance's updater downloaded no release"
    );
    assert_eq!(
        app_version(),
        version,
        "the run left the installed application as it was"
    );
    assert_eq!(
        users_profile_state(&users_home),
        profile_before,
        "the user's own Antigravity profile is left as it was"
    );
    assert_eq!(
        preferences.exists(),
        preferences_existed,
        "the preferences domain as it was"
    );
}
