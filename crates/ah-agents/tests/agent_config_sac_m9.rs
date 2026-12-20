// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SAC-M9 Verification tests: the GUI launchers get commands and rules at
//! the application's user-level location (delivery rule 2) when the
//! application instance runs with the launch's own home, and in the
//! workspace (rule 3) otherwise, which is every `ah antigravity` and
//! `ah cursor-gui` launch today: they reach the user's own application
//! (`delivery::launch_home`;
//! `milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`,
//! `specs/Shared-Agent-Configuration/README.md` § Delivery).
//!
//! - `sac_m9_gui_launchers_rule3_delivery` runs the real Antigravity
//!   application (`/Applications/Antigravity.app`) on macOS, on a profile of
//!   its own (a fresh `HOME` and Chromium user-data directory, through the
//!   launcher's `IsolatedInstance`). One launch, whose application is that
//!   instance, delivers one command and four rules into the instance's
//!   `~/.gemini/config/skills` and `~/.gemini/config/rules` (rule 2); a
//!   second, the production launch, delivers them into its temporary git
//!   workspace (rule 3). The evidence that the application loads them is
//!   its own language server's answer to the queries its UI makes
//!   (`GetAllSkills`, `GetAllRules`) for each workspace. The slash-command
//!   menu itself needs a Google sign-in, which a test never makes: that part
//!   is the operator's decision (the plan's SAC-M9 entry). It runs only with
//!   `AH_SAC_M9_GUI=1` (`just test-sac-m9-gui`), because it opens a window on
//!   the host's display; otherwise it prints `SKIP-LOUD … NOT RUN` and
//!   records the skip, which is not a pass. With the gate set, a host without
//!   the application fails the test, and so does a user preferences domain
//!   the instance would write into (BLOCKED). The instance's update checks
//!   are off (its own setting, asserted from its log). Its Chromium and the
//!   helpers have no network beyond loopback (a refusing loopback proxy),
//!   asserted per process with `lsof` every half second; the language
//!   server's network is not contained (its token refresh ignores the
//!   proxy), and without a stored login it made no connection in SAC-M9's
//!   runs, so a connection of it fails the test as new. The installed
//!   application's version and modification times are asserted unchanged.
//! - `sac_m9_gui_rule3_delivery_decisions` checks the same delivery
//!   decisions on every OS without the application: the native files
//!   (golden, `tests/golden/agent_config/sac_m9/`), rule 2 for an
//!   application on the launch's own home and rule 3 for the production
//!   launch (nothing written into the managed home it names or the user's),
//!   the per-session exclude block, `location-occupied` for a present or
//!   tracked file in either location, the fallback to the workspace when the
//!   user-level location is taken, nothing at rule 3 outside a git
//!   repository, a release SAC-M9 did not measure, and teardown, for both
//!   GUI launchers at the release SAC-M9 measured.
//! - `sac_m9_gui_launchers_rule3_delivery_cursor` is the Cursor GUI's twin of
//!   the first test, gated the same way: the installed application (found by
//!   its bundle identifier, under either name) on a profile of its own
//!   (`cursor_gui_app::IsolatedInstance`), twice: on the first launch's own
//!   home (rule 2 for the command) and on a fresh home (the production
//!   launch, rule 3). Its window is read through macOS accessibility
//!   (`tests/support/macos_accessibility.rs`; keystrokes go to the
//!   instance's process only, and nothing is submitted): the command in the
//!   composer's slash menu, and the command and each rule in its Customize
//!   view under the scope it was read from. No connection of its processes
//!   beyond loopback, its updater off, the installed version and bundle and
//!   the user's own Cursor profile unchanged. The user's preferences domain,
//!   which `cfprefsd` writes whatever the home, is shared and not compared
//!   (its existence and size are logged). Before it launches anything it
//!   refuses (BLOCKED) a host where an update is staged or another instance
//!   of the application runs.
//!
//! No mocks: the real resolver, translator and delivery write into real
//! temporary git workspaces; the GUI tests run the installed applications.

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
    ANTIGRAVITY_GUI_MEASURED_VERSION, CURSOR_GUI_MEASURED_VERSION,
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

/// Whose home a GUI application runs with in a test launch, which decides
/// whether its commands and rules go to its user-level location (rule 2) or
/// to the workspace (rule 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Home {
    /// The application instance runs with this launch's own home (an
    /// `IsolatedInstance`): [`AgentHome::Managed`], rule 2.
    Private,
    /// What `ah antigravity` / `ah cursor-gui` decide for an isolated launch
    /// (`delivery::launch_home`): the application runs with the user's home
    /// (a stand-in here), so rule 2 is not used.
    Production,
}

/// A temporary launch: a home the launch names, a stand-in for the user's
/// own home, and a workspace holding a tracked rule and the user's own
/// command file (in a private home, at its user-level location too).
struct Launch {
    _root: tempfile::TempDir,
    home: PathBuf,
    users_home: PathBuf,
    workspace: PathBuf,
    context: DeliveryContext,
}

impl Launch {
    fn new(forms: &GuiForms, git_repo: bool, kind: Home) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        // Canonical: the application reports real paths (`/private/var/…`).
        let base = root.path().canonicalize().expect("canonical tempdir");
        let home = base.join("home");
        let users_home = base.join("users-home");
        let workspace = base.join("workspace");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&users_home).unwrap();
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
        let home_kind = match kind {
            Home::Private => {
                // A file already at the user-level location is never
                // replaced either.
                if let Some(relative) = forms.home_users_command {
                    let path = home.join(relative);
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(&path, USERS_COMMAND_TEXT).unwrap();
                }
                AgentHome::Managed(home.clone())
            }
            Home::Production => ah_agents::agent_config::delivery::launch_home(
                forms.agent,
                true,
                home.clone(),
                Some(users_home.clone()),
            ),
        };
        let context = DeliveryContext {
            session_dir: base.join("session"),
            home: home_kind,
            workspace: workspace.clone(),
            first_turn: true,
        };
        Self {
            _root: root,
            home,
            users_home,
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
        for root in [
            &self.home,
            &self.users_home,
            &self.workspace,
            &self.context.session_dir,
        ] {
            walk(root, &mut files);
        }
        let exclude = self.workspace.join(".git/info/exclude");
        if let Ok(bytes) = fs::read(&exclude) {
            files.insert(exclude, bytes);
        }
        files
    }
}

impl Launch {
    /// [`Self::snapshot`] restricted to the workspace, its `info/exclude`
    /// and `dirs` (the delivered user-level directories of a home the
    /// application itself also writes into).
    fn delivered_snapshot(&self, dirs: &[PathBuf]) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        walk(&self.workspace, &mut files);
        for dir in dirs {
            walk(dir, &mut files);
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

/// The paths a GUI agent's command and rules go to: workspace-relative
/// under rule 3, home-relative under rule 2.
struct GuiForms {
    agent: AgentSoftware,
    command: &'static str,
    rule_dir: &'static str,
    rule_extension: &'static str,
    /// Where the `occupied` command would go, which the user's file holds.
    users_command: &'static str,
    /// A file the repository tracks inside the rule directory.
    tracked_rule: &'static str,
    /// The command's user-level file, relative to the home the application
    /// runs with, when the application reads one (rule 2).
    home_command: Option<&'static str>,
    /// The user-level rule directory, relative to that home.
    home_rule_dir: Option<&'static str>,
    /// Where the `occupied` command would go at the user level.
    home_users_command: Option<&'static str>,
}

const ANTIGRAVITY: GuiForms = GuiForms {
    agent: AgentSoftware::Antigravity,
    command: ".agents/skills/m9review/SKILL.md",
    rule_dir: ".agents/rules",
    rule_extension: "md",
    users_command: ".agents/skills/occupied/SKILL.md",
    tracked_rule: ".agents/rules/team.md",
    // Antigravity 2.41.1's user-level skills and rules (`GetAllSkills`,
    // `GetAllRules`: global scope), measured in SAC-M9.
    home_command: Some(".gemini/config/skills/m9review/SKILL.md"),
    home_rule_dir: Some(".gemini/config/rules"),
    home_users_command: Some(".gemini/config/skills/occupied/SKILL.md"),
};

/// The Cursor GUI's user-level command file, relative to its home: the
/// application reads `$HOME/.cursor/commands` (SAC-M9, listed by 3.35.4; read from
/// the bundle).
const CURSOR_HOME_COMMAND: Option<&str> = Some(".cursor/commands/m9review.md");
/// The Cursor GUI reads no user-level rule file (its "User Rules" are the
/// server's), so its rules go to the workspace even on a private home.
const CURSOR_HOME_RULE_DIR: Option<&str> = None;
/// Where the `occupied` command would go at the Cursor GUI's user level.
const CURSOR_HOME_USERS_COMMAND: Option<&str> = Some(".cursor/commands/occupied.md");

const CURSOR: GuiForms = GuiForms {
    agent: AgentSoftware::Cursor,
    command: ".cursor/commands/m9review.md",
    rule_dir: ".cursor/rules",
    rule_extension: "mdc",
    users_command: ".cursor/commands/occupied.md",
    tracked_rule: ".cursor/rules/team.mdc",
    home_command: CURSOR_HOME_COMMAND,
    home_rule_dir: CURSOR_HOME_RULE_DIR,
    home_users_command: CURSOR_HOME_USERS_COMMAND,
};

impl GuiForms {
    /// Every file delivery may write for [`CONFIG`] under rule 3 (the
    /// `occupied` command is refused), workspace-relative.
    fn delivered(&self) -> Vec<String> {
        let mut paths = vec![self.command.to_string()];
        for (name, _, _) in RULES {
            paths.push(format!("{}/{name}.{}", self.rule_dir, self.rule_extension));
        }
        paths.sort();
        paths
    }

    /// Every file delivery writes for [`CONFIG`] when the application runs
    /// with the launch's own home: the user-level form where the
    /// application reads one (rule 2, home-relative), the workspace's
    /// otherwise (rule 3, workspace-relative).
    fn private_home_placements(&self) -> Vec<(DeliveryRule, String)> {
        let mut placements = vec![match self.home_command {
            Some(path) => (DeliveryRule::ManagedHome, path.to_string()),
            None => (DeliveryRule::Workspace, self.command.to_string()),
        }];
        for (name, _, _) in RULES {
            placements.push(match self.home_rule_dir {
                Some(dir) => (
                    DeliveryRule::ManagedHome,
                    format!("{dir}/{name}.{}", self.rule_extension),
                ),
                None => (
                    DeliveryRule::Workspace,
                    format!("{}/{name}.{}", self.rule_dir, self.rule_extension),
                ),
            });
        }
        placements.sort_by(|a, b| a.1.cmp(&b.1));
        placements
    }
}

/// The Antigravity GUI at the release SAC-M9 measured, read against the
/// authored facet.
fn antigravity_target(version: &str) -> TargetAgent {
    TargetAgent::new(AgentSoftware::Antigravity, Some(version.to_string()))
}

/// The Cursor GUI at `version`, read against the authored facet: its
/// `commands` and `rules` hold from the release SAC-M9 ran
/// (`CURSOR_GUI_MEASURED_VERSION`).
fn cursor_target(version: &str) -> TargetAgent {
    TargetAgent::new(AgentSoftware::Cursor, Some(version.to_string()))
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
    // The report says which rule placed each file, and why not rule 2 where
    // the application has a user-level location.
    for (kind, name, has_home) in [
        ("command", "m9review", forms.home_command.is_some()),
        ("rule", "always-rule", forms.home_rule_dir.is_some()),
    ] {
        let delivered = line(planned, kind, name);
        assert!(
            delivered.detail.starts_with("workspace, excluded from git for the session"),
            "{agent:?}: the report names rule 3: {delivered:?}"
        );
        assert_eq!(
            delivered
                .detail
                .contains("is not used, because the application runs with the user's own home"),
            has_home,
            "{agent:?}: the report says why rule 2 is not used: {delivered:?}"
        );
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

/// The delivery checks for an application instance that runs with the
/// launch's own home: its command and rules go to its user-level location
/// (rule 2) where it reads one, the rest to the workspace (rule 3); a file
/// already at both locations is refused; the report names the rule and the
/// home.
fn check_private_home_plan(
    launch: &Launch,
    planned: &AgentConfigPlan,
    forms: &GuiForms,
    log: &mut TestLog,
) {
    let agent = forms.agent;
    log.record(&format!("{agent:?} report (private home)"), &planned.report);
    log.record(
        &format!("{agent:?} delivery (private home)"),
        &planned.delivery,
    );
    assert_eq!(
        launch.context.home,
        AgentHome::Managed(launch.home.clone()),
        "{agent:?}: the launch runs the application on its own home"
    );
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
        occupied.detail.contains("location-occupied"),
        "{agent:?}: the user's own files refuse both locations: {occupied:?}"
    );
    for (name, _, _) in RULES {
        let rule = line(planned, "rule", name);
        assert_eq!(rule.result, ReportResult::Delivered, "{agent:?}: {rule:?}");
    }
    for (kind, name, has_home) in [
        ("command", "m9review", forms.home_command.is_some()),
        ("rule", "always-rule", forms.home_rule_dir.is_some()),
    ] {
        let delivered = line(planned, kind, name);
        if has_home {
            assert!(
                delivered.detail.starts_with("managed home: ")
                    && delivered.detail.contains(&launch.home.display().to_string())
                    && delivered
                        .detail
                        .contains("the home this session's own application instance runs with"),
                "{agent:?}: the report names rule 2 and the home: {delivered:?}"
            );
        } else {
            assert_eq!(
                delivered.detail, "workspace, excluded from git for the session",
                "{agent:?}: {delivered:?}"
            );
        }
    }
    assert!(
        planned.delivery.launch_args.is_empty(),
        "{agent:?}: no rule-1 argument"
    );
    assert!(
        planned.delivery.keyed_files.is_empty(),
        "{agent:?}: no settings merge"
    );
    let mut placed: Vec<(DeliveryRule, String)> = planned
        .delivery
        .files
        .iter()
        .map(|file| {
            let base = match file.rule {
                DeliveryRule::ManagedHome => &launch.home,
                DeliveryRule::Workspace => &launch.workspace,
                DeliveryRule::LaunchArgument => panic!("{agent:?}: no rule-1 file: {file:?}"),
            };
            let relative = file.path.strip_prefix(base).unwrap_or_else(|_| {
                panic!(
                    "{agent:?}: {} is outside {}",
                    file.path.display(),
                    base.display()
                )
            });
            (file.rule, relative.display().to_string())
        })
        .collect();
    placed.sort_by(|a, b| a.1.cmp(&b.1));
    assert_eq!(
        placed,
        forms.private_home_placements(),
        "{agent:?}: the planned files"
    );
    let mut excluded = planned.delivery.exclude_entries.clone();
    excluded.sort();
    let expected_entries: Vec<String> = forms
        .private_home_placements()
        .into_iter()
        .filter(|(rule, _)| *rule == DeliveryRule::Workspace)
        .map(|(_, path)| format!("/{path}"))
        .collect();
    assert_eq!(
        excluded, expected_entries,
        "{agent:?}: an exclude pattern for each workspace file only"
    );
}

/// After a private-home delivery: every file exists with its planned bytes,
/// the user-level ones in the home and nowhere in the workspace, the
/// workspace's own untracked and excluded; the user's files and the tracked
/// rule as they were.
fn check_delivered_private(launch: &Launch, planned: &AgentConfigPlan, forms: &GuiForms) {
    let agent = forms.agent;
    for file in &planned.delivery.files {
        assert_eq!(
            fs::read(&file.path).unwrap(),
            file.contents,
            "{agent:?}: {}",
            file.path.display()
        );
    }
    let exclude =
        fs::read_to_string(launch.workspace.join(".git/info/exclude")).unwrap_or_default();
    let workspace_files: Vec<String> = forms
        .private_home_placements()
        .into_iter()
        .filter(|(rule, _)| *rule == DeliveryRule::Workspace)
        .map(|(_, path)| path)
        .collect();
    if workspace_files.is_empty() {
        assert!(
            !exclude.contains("agent-harbor agent-config"),
            "{agent:?}: no exclude block without a workspace file: {exclude}"
        );
    }
    for relative in &workspace_files {
        let ignored = git_ok(&launch.workspace, &["check-ignore", "-v", relative]);
        assert!(
            ignored.starts_with(".git/info/exclude:"),
            "{agent:?}: {relative} is excluded: {ignored}"
        );
    }
    for relative in [forms.users_command]
        .into_iter()
        .map(|p| launch.workspace.join(p))
        .chain(forms.home_users_command.map(|p| launch.home.join(p)))
    {
        assert_eq!(
            fs::read_to_string(&relative).unwrap(),
            USERS_COMMAND_TEXT,
            "{agent:?}: the user's own {} is untouched",
            relative.display()
        );
    }
    assert_eq!(
        fs::read_to_string(launch.workspace.join(forms.tracked_rule)).unwrap(),
        TRACKED_RULE_TEXT,
        "{agent:?}: the tracked rule is untouched"
    );
    let status = git_ok(
        &launch.workspace,
        &["status", "--porcelain", "--untracked-files=all"],
    );
    assert_eq!(
        status.trim(),
        format!("?? {}", forms.users_command),
        "{agent:?}: git status"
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
/// an application instance that runs with the launch's own home gets its
/// command and rules at its user-level location (rule 2) where it reads
/// one; the production launch (`delivery::launch_home`, the application on
/// the user's own home) and a host-home launch fall back to the workspace
/// (rule 3) and write nothing into either home; the native files (golden);
/// `location-occupied` for a file present or tracked at the location;
/// nothing at rule 3 outside a git repository; a release SAC-M9 did not
/// measure delivers nothing; teardown leaves both homes, the workspace and
/// its `info/exclude` as they were.
#[test]
fn sac_m9_gui_rule3_delivery_decisions() {
    let mut log = TestLog::new("sac_m9_gui_rule3_delivery_decisions");
    let resolution = resolve_user(CONFIG);

    for (forms, target) in [
        (
            &ANTIGRAVITY,
            antigravity_target(ANTIGRAVITY_GUI_MEASURED_VERSION),
        ),
        (&CURSOR, cursor_target(CURSOR_GUI_MEASURED_VERSION)),
    ] {
        for kind in [Home::Private, Home::Production] {
            let launch = Launch::new(forms, true, kind);
            let before = launch.snapshot();
            let planned = launch.plan(&resolution, &target);
            match kind {
                Home::Private => {
                    check_private_home_plan(&launch, &planned, forms, &mut log);
                }
                Home::Production => {
                    // The launcher's decision: the application runs with the
                    // user's home, never the managed one the launch names.
                    assert_eq!(
                        launch.context.home,
                        AgentHome::Host(launch.users_home.clone()),
                        "{:?}: the production launch's home is the user's",
                        forms.agent
                    );
                    check_rule3_plan(&launch, &planned, forms, &mut log);
                }
            }
            let mut delivered = planned.deliver().expect("deliver");
            match kind {
                Home::Private => check_delivered_private(&launch, &planned, forms),
                Home::Production => {
                    check_delivered(&launch, &planned, forms);
                    // Neither the managed home the launch named nor the
                    // user's own home is written.
                    let after = launch.snapshot();
                    let homes: Vec<&PathBuf> = after
                        .keys()
                        .filter(|p| {
                            p.starts_with(&launch.home) || p.starts_with(&launch.users_home)
                        })
                        .collect();
                    assert!(
                        homes.is_empty(),
                        "{:?}: nothing in either home: {homes:?}",
                        forms.agent
                    );
                }
            }
            if forms.agent == AgentSoftware::Antigravity {
                for file in &planned.delivery.files {
                    let (prefix, base) = match file.rule {
                        DeliveryRule::ManagedHome => ("antigravity.home", &launch.home),
                        _ => ("antigravity", &launch.workspace),
                    };
                    let relative = file.path.strip_prefix(base).unwrap().display().to_string();
                    let text = String::from_utf8(file.contents.clone())
                        .unwrap()
                        .replace(&launch.workspace.display().to_string(), "<workspace>");
                    let name = relative.trim_start_matches('.').replace('/', ".");
                    check_golden(&format!("{prefix}.{name}.golden"), &text, &mut log);
                }
            }
            delivered.teardown();
            assert_eq!(
                launch.snapshot(),
                before,
                "{:?} ({kind:?}): teardown restores the tree",
                forms.agent
            );
        }
    }

    check_refusals(
        &ANTIGRAVITY,
        &antigravity_target(ANTIGRAVITY_GUI_MEASURED_VERSION),
        &mut log,
    );
    check_refusals(
        &CURSOR,
        &cursor_target(CURSOR_GUI_MEASURED_VERSION),
        &mut log,
    );

    // A release SAC-M9 did not measure delivers nothing, even to an
    // application on a private home: the Antigravity GUI before 2.39.0, the
    // Cursor GUI before 3.35.4.
    let resolution = resolve_user(CONFIG);
    for (forms, target, reason) in [
        (&ANTIGRAVITY, antigravity_target("2.2.1"), "2.39.0"),
        (&CURSOR, cursor_target("3.11.19"), "3.35.4"),
    ] {
        let launch = Launch::new(forms, true, Home::Private);
        let before = launch.snapshot();
        let planned = launch.plan(&resolution, &target);
        log.record(
            &format!("{:?}: unmeasured release", forms.agent),
            &planned.report,
        );
        for (kind, name) in [("command", "m9review"), ("rule", "always-rule")] {
            let unverified = line(&planned, kind, name);
            assert_eq!(
                unverified.result,
                ReportResult::Unsupported,
                "{:?}: {unverified:?}",
                forms.agent
            );
            assert!(
                unverified.detail.contains(reason),
                "{:?}: the reason names why: {unverified:?}",
                forms.agent
            );
        }
        assert!(
            planned.delivery.files.is_empty(),
            "{:?}: nothing is delivered",
            forms.agent
        );
        drop(planned.deliver().expect("an empty delivery"));
        assert_eq!(
            launch.snapshot(),
            before,
            "{:?}: nothing changed",
            forms.agent
        );
    }
}

/// The refusals and fallbacks of one GUI launcher, read against `target` (a
/// facet that delivers its commands and rules): a file the repository
/// tracks at a rule's location; a workspace outside any git repository (no
/// rule-3 location; an application on a private home still gets its
/// user-level files); a user-level location already taken in a private
/// home, which falls back to the workspace.
fn check_refusals(forms: &GuiForms, target: &TargetAgent, log: &mut TestLog) {
    let agent = forms.agent;
    let resolution = resolve_user(CONFIG);
    let always_rule = format!("{}/always-rule.{}", forms.rule_dir, forms.rule_extension);

    // A file the repository tracks at the location: never replaced, even
    // when it is deleted from the working tree (the path is still the
    // repository's; a present file is the `occupied` command's case above).
    let launch = Launch::new(forms, true, Home::Production);
    fs::write(launch.workspace.join(&always_rule), "the team's\n").unwrap();
    git_ok(&launch.workspace, &["add", &always_rule]);
    git_ok(&launch.workspace, &["commit", "-q", "-m", "team rule"]);
    fs::remove_file(launch.workspace.join(&always_rule)).unwrap();
    let before = launch.snapshot();
    let planned = launch.plan(&resolution, target);
    log.record(
        &format!("{agent:?}: tracked at the location"),
        &planned.report,
    );
    let tracked = line(&planned, "rule", "always-rule");
    assert_eq!(
        tracked.result,
        ReportResult::Unsupported,
        "{agent:?}: {tracked:?}"
    );
    assert!(
        tracked.detail.contains("location-occupied"),
        "{agent:?}: {tracked:?}"
    );
    assert!(
        planned
            .delivery
            .files
            .iter()
            .all(|f| !f.path.ends_with(format!("always-rule.{}", forms.rule_extension))),
        "{agent:?}: a tracked file is never planned over"
    );
    let mut delivered = planned.deliver().expect("deliver");
    assert!(
        !launch.workspace.join(&always_rule).exists(),
        "{agent:?}: the tracked path stays deleted"
    );
    delivered.teardown();
    assert_eq!(
        launch.snapshot(),
        before,
        "{agent:?}: teardown restores the tree"
    );

    // Outside a git repository there is no rule-3 location: reported.
    let launch = Launch::new(forms, false, Home::Production);
    let before = launch.snapshot();
    let planned = launch.plan(&resolution, target);
    log.record(&format!("{agent:?}: non-git"), &planned.report);
    for (kind, name) in [
        ("command", "m9review"),
        ("rule", "always-rule"),
        ("rule", "manual-rule"),
    ] {
        let refused = line(&planned, kind, name);
        assert_eq!(
            refused.result,
            ReportResult::Unsupported,
            "{agent:?}: {refused:?}"
        );
        assert!(
            refused.detail.contains("is not a git repository"),
            "{agent:?}: {refused:?}"
        );
    }
    assert!(
        planned.delivery.files.is_empty(),
        "{agent:?}: nothing is written outside a git repository"
    );
    drop(planned.deliver().expect("an empty delivery"));
    assert_eq!(launch.snapshot(), before, "{agent:?}: nothing changed");

    let Some(home_command) = forms.home_command else {
        return;
    };

    // An application on a private home gets its user-level files outside a
    // git repository too (rule 2 needs no repository); what has no
    // user-level location is refused there as before.
    let launch = Launch::new(forms, false, Home::Private);
    let before = launch.snapshot();
    let planned = launch.plan(&resolution, target);
    log.record(
        &format!("{agent:?}: non-git, private home"),
        &planned.report,
    );
    assert_eq!(
        line(&planned, "command", "m9review").result,
        ReportResult::Delivered,
        "{agent:?}"
    );
    let mut paths: Vec<PathBuf> = planned.delivery.files.iter().map(|f| f.path.clone()).collect();
    paths.sort();
    let mut expected = vec![launch.home.join(home_command)];
    for (name, _, _) in RULES {
        match forms.home_rule_dir {
            Some(dir) => {
                expected.push(launch.home.join(format!("{dir}/{name}.{}", forms.rule_extension)))
            }
            None => {
                let refused = line(&planned, "rule", name);
                assert!(
                    refused.result == ReportResult::Unsupported
                        && refused.detail.contains("is not a git repository"),
                    "{agent:?}: {refused:?}"
                );
            }
        }
    }
    expected.sort();
    assert_eq!(paths, expected, "{agent:?}: the user-level files only");
    let mut delivered = planned.deliver().expect("deliver");
    delivered.teardown();
    assert_eq!(
        launch.snapshot(),
        before,
        "{agent:?}: teardown restores the home"
    );

    // A private home whose user-level location already holds the file: the
    // file falls back to the workspace (rule 3), the home's file untouched.
    let launch = Launch::new(forms, true, Home::Private);
    let users_skill = launch.home.join(home_command);
    fs::create_dir_all(users_skill.parent().unwrap()).unwrap();
    fs::write(&users_skill, USERS_COMMAND_TEXT).unwrap();
    let before = launch.snapshot();
    let planned = launch.plan(&resolution, target);
    log.record(
        &format!("{agent:?}: user-level location taken"),
        &planned.report,
    );
    let fallback = line(&planned, "command", "m9review");
    assert_eq!(
        (fallback.result, fallback.detail.as_str()),
        (
            ReportResult::Delivered,
            "workspace, excluded from git for the session"
        ),
        "{agent:?}: {fallback:?}"
    );
    assert!(
        planned
            .delivery
            .files
            .iter()
            .any(|f| f.path == launch.workspace.join(forms.command)
                && f.rule == DeliveryRule::Workspace),
        "{agent:?}: the command falls back to the workspace"
    );
    let mut delivered = planned.deliver().expect("deliver");
    assert_eq!(
        fs::read_to_string(&users_skill).unwrap(),
        USERS_COMMAND_TEXT,
        "{agent:?}: the home's own file is untouched"
    );
    delivered.teardown();
    assert_eq!(
        launch.snapshot(),
        before,
        "{agent:?}: teardown restores the tree"
    );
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
/// The files inside [`APP`] whose modification times a run must leave as
/// they were (an update replaces them).
const ANTIGRAVITY_BUNDLE_FILES: &[&str] = &[
    "Contents/MacOS/Antigravity",
    "Contents/Resources/app.asar",
    "Contents/Resources/bin/language_server",
];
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

/// Launching the Antigravity GUI with one command and four rules, twice
/// over one application instance on a home of its own: a launch whose
/// application runs with that home gets them at the application's
/// user-level location (`~/.gemini/config/skills`, `~/.gemini/config/rules`,
/// rule 2), and the production launch (`delivery::launch_home`: the
/// application on the user's home) gets them in its workspace (rule 3),
/// untracked inside the session's exclude block, nothing tracked or
/// pre-existing touched. The application's language server lists the
/// command (as its `/m9review` skill) and loads every rule with its trigger
/// from both, the workspace's skill shadowing the user-level one of the same
/// name; teardown removes exactly what was delivered. Chromium and its
/// helpers stay on loopback, and so does the language server, which holds
/// no login. The user's own Antigravity profile is left as it was.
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
    let bundle = Path::new(APP);
    let bundle_before = bundle_state(bundle, ANTIGRAVITY_BUNDLE_FILES);
    log.record("bundle before", &bundle_before);
    let resolution = resolve_user(CONFIG);
    let target = antigravity_target(&version);

    // Rule 2: the application instance below runs with this launch's home.
    let private = Launch::new(&ANTIGRAVITY, true, Home::Private);
    // The production decision: the application runs with the user's home,
    // so the same configuration goes to this launch's workspace (rule 3).
    let production = Launch::new(&ANTIGRAVITY, true, Home::Production);
    let home_command = ANTIGRAVITY.home_command.expect("Antigravity's user-level command");
    let home_rule_dir = ANTIGRAVITY.home_rule_dir.expect("Antigravity's user-level rules");
    let user_level_dirs = [
        private.home.join(Path::new(home_command).parent().unwrap().parent().unwrap()),
        private.home.join(home_rule_dir),
    ];
    // What the application may change in its own home is its business; the
    // delivered locations are the session's, compared before and after.
    let private_before = private.delivered_snapshot(&user_level_dirs);
    let production_before = production.snapshot();
    let private_plan = private.plan(&resolution, &target);
    check_private_home_plan(&private, &private_plan, &ANTIGRAVITY, &mut log);
    let production_plan = production.plan(&resolution, &target);
    check_rule3_plan(&production, &production_plan, &ANTIGRAVITY, &mut log);
    let mut private_delivered = private_plan.deliver().expect("deliver (private home)");
    check_delivered_private(&private, &private_plan, &ANTIGRAVITY);
    let mut production_delivered = production_plan.deliver().expect("deliver (production)");
    check_delivered(&production, &production_plan, &ANTIGRAVITY);

    // The application, on the private launch's home and a profile of its own.
    let profile = tempfile::tempdir().expect("profile tempdir");
    let user_data = profile.path().canonicalize().unwrap().join("user-data");
    fs::create_dir_all(&user_data).unwrap();
    let app_home = private.home.clone();
    let instance = ah_agents::antigravity_gui::IsolatedInstance::start(
        &bundle.join("Contents/MacOS/Antigravity"),
        &app_home,
        &user_data,
    )
    .expect("start the application");
    log.record("application pid", instance.pid());
    let main_log = app_home.join("Library/Logs/Antigravity/main.log");
    let sampler = ConnectionSampler::start(instance.pid(), user_data.clone());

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
        let mut answers = Vec::new();
        for workspace in [&private.workspace, &production.workspace] {
            let skills = client.skills(workspace).await.map_err(|e| format!("{e}"))?;
            let rules = client.rules(workspace).await.map_err(|e| format!("{e}"))?;
            answers.push((skills, rules));
        }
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
        Ok::<_, String>((discovery, answers))
    }
    .await;
    let stopped = instance.stop();
    let network = sampler.stop();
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
    log.record("connections beyond loopback", &network);
    let main_log_text = fs::read_to_string(&main_log).unwrap_or_default();
    log.record("the instance's main.log", &main_log_text);
    log.record(
        "the instance's language_server.log",
        fs::read_to_string(app_home.join("Library/Logs/Antigravity/language_server.log"))
            .unwrap_or_default(),
    );
    stopped.expect("stop the application");
    let (discovery, answers) = observed.expect("the application's language server answered");

    assert_eq!(
        discovery.app_version, version,
        "the instance is the release planned for"
    );
    assert_eq!(
        line(&private_plan, "command", "m9review").native_name.as_deref(),
        Some("/m9review"),
        "the report names what the user types"
    );
    for ((skills, rules), (launch, skill_path, rule_dir)) in answers.iter().zip([
        (
            &private,
            app_home.join(home_command),
            app_home.join(home_rule_dir),
        ),
        (
            &production,
            production.workspace.join(ANTIGRAVITY.command),
            production.workspace.join(ANTIGRAVITY.rule_dir),
        ),
    ]) {
        // The production workspace's skill shadows the user-level one of
        // the same name, so each workspace lists exactly its own.
        let listed: Vec<&PathBuf> = skills
            .iter()
            .filter(|skill| skill.name == "m9review")
            .map(|skill| &skill.path)
            .collect();
        assert_eq!(
            listed,
            [&skill_path],
            "the application lists the command's skill from {}: {skills:#?}",
            skill_path.display()
        );
        for (name, _, trigger) in RULES {
            let path = rule_dir.join(format!("{name}.md"));
            let rule = rules
                .iter()
                .find(|rule| rule.path == path)
                .unwrap_or_else(|| panic!("the application loads {}: {rules:#?}", path.display()));
            assert_eq!(
                rule.trigger.as_deref(),
                Some(format!("CORTEX_MEMORY_TRIGGER_{trigger}").as_str()),
                "{name}: {rule:?}"
            );
            if name == "paths-rule" {
                assert_eq!(
                    rule.globs,
                    [format!("{}/**/*.rs", launch.workspace.display())],
                    "the glob is anchored at the launch's workspace: {rule:?}"
                );
            }
        }
    }

    private_delivered.teardown();
    production_delivered.teardown();
    assert_eq!(
        private.delivered_snapshot(&user_level_dirs),
        private_before,
        "teardown removes exactly what was delivered to the home"
    );
    assert_eq!(
        production.snapshot(),
        production_before,
        "teardown removes exactly what was delivered to the workspace"
    );
    for launch in [&private, &production] {
        assert!(
            !fs::read_to_string(launch.workspace.join(".git/info/exclude"))
                .unwrap_or_default()
                .contains("agent-harbor agent-config"),
            "teardown removes the session's exclude block"
        );
    }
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
    assert!(network.samples > 0, "the connections were sampled");
    assert!(
        network.application.is_empty(),
        "Chromium and its helpers connected only on loopback: {:#?}",
        network.application
    );
    // The language server's network is not contained (its token refresh
    // ignores the proxy). Without a stored login it made no connection in
    // SAC-M9's runs, so one appearing here is new: reported and failed.
    assert!(
        network.language_server.is_empty(),
        "the language server, which holds no login, connected beyond loopback (new; report \
         it): {:#?}",
        network.language_server
    );
    assert_eq!(
        app_version(),
        version,
        "the run left the installed application as it was"
    );
    assert_eq!(
        bundle_state(bundle, ANTIGRAVITY_BUNDLE_FILES),
        bundle_before,
        "the run left the installed bundle's version and modification times as they were"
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

/// The connections beyond loopback of an application instance's processes,
/// sampled every half second (`lsof`, `cursor_gui_app::remote_connections`)
/// from its start until [`ConnectionSampler::stop`], each attributed when it
/// is seen to the language server (a `language_server` process of the
/// instance or one it started) or to the application (Chromium and its
/// helpers).
struct ConnectionSampler {
    running: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: std::thread::JoinHandle<SampledConnections>,
}

/// What [`ConnectionSampler`] saw.
#[derive(Debug, Default)]
struct SampledConnections {
    samples: usize,
    /// The application (Chromium) and its helpers.
    application: Vec<String>,
    /// The language servers and what they started.
    language_server: Vec<String>,
}

impl ConnectionSampler {
    /// Sample the processes of the instance whose application is `root_pid`
    /// and whose Chromium profile is `user_data_dir`.
    fn start(root_pid: u32, user_data_dir: PathBuf) -> Self {
        let running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let flag = running.clone();
        let thread = std::thread::spawn(move || {
            let mut seen = SampledConnections::default();
            while flag.load(std::sync::atomic::Ordering::SeqCst) {
                let pids = cursor_gui_app::instance_processes(root_pid, &user_data_dir);
                let table = process_table();
                let servers: Vec<u32> = table
                    .iter()
                    .filter(|(pid, _, command)| {
                        pids.contains(pid) && command.contains("language_server")
                    })
                    .map(|(pid, _, _)| *pid)
                    .collect();
                let servers = descendants_in(&table, &servers);
                if let Ok(lines) = cursor_gui_app::remote_connections(&pids) {
                    seen.samples += 1;
                    for line in lines {
                        let pid: u32 = line
                            .split_whitespace()
                            .nth(1)
                            .and_then(|pid| pid.parse().ok())
                            .unwrap_or(0);
                        let bucket = if servers.contains(&pid) {
                            &mut seen.language_server
                        } else {
                            &mut seen.application
                        };
                        if !bucket.contains(&line) {
                            bucket.push(line);
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            seen
        });
        Self { running, thread }
    }

    /// Stop sampling and return what was seen.
    fn stop(self) -> SampledConnections {
        self.running.store(false, std::sync::atomic::Ordering::SeqCst);
        self.thread.join().expect("the connection sampler")
    }
}

/// Every process of the host: pid, parent pid, command (`ps -axo
/// pid=,ppid=,comm=`; metadata only).
fn process_table() -> Vec<(u32, u32, String)> {
    let Ok(output) = Command::new("ps").args(["-axo", "pid=,ppid=,comm="]).reliable_output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let parent = fields.next()?.parse().ok()?;
            Some((pid, parent, fields.collect::<Vec<_>>().join(" ")))
        })
        .collect()
}

/// `roots` and every process of `table` descended from them.
fn descendants_in(table: &[(u32, u32, String)], roots: &[u32]) -> Vec<u32> {
    let mut found: Vec<u32> = roots.to_vec();
    loop {
        let before = found.len();
        for (pid, parent, _) in table {
            if found.contains(parent) && !found.contains(pid) {
                found.push(*pid);
            }
        }
        if found.len() == before {
            return found;
        }
    }
}

// ---------------------------------------------------------------------------
// The real Cursor application
// ---------------------------------------------------------------------------

use ah_agents::cursor_gui_app::{self, IsolatedInstance, IsolatedProfile};

/// The user's own Cursor profile, login and caches, by metadata only (path,
/// kind, size, modification time, recursively; nothing is read): a
/// session-private instance must leave every entry as it was.
fn users_cursor_state(
    home: &Path,
) -> BTreeMap<PathBuf, Option<(bool, u64, std::time::SystemTime)>> {
    fn visit(path: &Path, out: &mut BTreeMap<PathBuf, Option<(bool, u64, std::time::SystemTime)>>) {
        let Ok(meta) = fs::symlink_metadata(path) else {
            out.insert(path.to_path_buf(), None);
            return;
        };
        out.insert(
            path.to_path_buf(),
            meta.modified().ok().map(|m| (meta.is_dir(), meta.len(), m)),
        );
        if meta.is_dir() {
            if let Ok(entries) = fs::read_dir(path) {
                for entry in entries.flatten() {
                    visit(&entry.path(), out);
                }
            }
        }
    }
    let bundle = cursor_gui_app::BUNDLE_ID;
    let mut out = BTreeMap::new();
    for path in [
        home.join("Library/Application Support/Cursor"),
        home.join(".cursor"),
        home.join(".cursor-server"),
        home.join("Library/Logs/Cursor"),
        home.join(format!("Library/Caches/{bundle}")),
        home.join(format!("Library/Caches/{}", cursor_gui_app::SHIPIT_JOB)),
        home.join(format!("Library/HTTPStorages/{bundle}")),
        home.join(format!(
            "Library/Saved Application State/{bundle}.savedState"
        )),
    ] {
        visit(&path, &mut out);
    }
    out
}

/// The installed bundle's release and the modification times of the bundle,
/// its `Contents` and its `Info.plist`: an update installed over it changes
/// them.
fn bundle_state(
    bundle: &Path,
    inner: &[&str],
) -> (Option<String>, Vec<Option<std::time::SystemTime>>) {
    let times = [
        bundle.to_path_buf(),
        bundle.join("Contents"),
        bundle.join("Contents/Info.plist"),
    ]
    .into_iter()
    .chain(inner.iter().map(|path| bundle.join(path)))
    .map(|path| fs::metadata(path).and_then(|m| m.modified()).ok())
    .collect();
    (cursor_gui_app::bundle_version(bundle), times)
}

/// `launchctl list <ShipIt job>`: whether Squirrel.Mac's installer job is
/// loaded for the user, its PID and its last exit status.
fn shipit_job_state() -> String {
    Command::new("launchctl")
        .args(["list", cursor_gui_app::SHIPIT_JOB])
        .reliable_output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// Processes of the application at `bundle` that this test did not start
/// (`ps -axo pid=,command=`, by the bundle's executable path).
fn other_instances(bundle: &Path) -> Vec<String> {
    let executable = bundle.join(cursor_gui_app::EXECUTABLE).display().to_string();
    let output = Command::new("ps")
        .args(["-axo", "pid=,command="])
        .reliable_output()
        .expect("run ps");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| {
            line.trim_start()
                .split_once(' ')
                .is_some_and(|(_, cmd)| cmd.trim_start().starts_with(&executable))
        })
        .map(str::to_string)
        .collect()
}

#[cfg(target_os = "macos")]
#[path = "support/macos_accessibility.rs"]
mod ax;

/// The DOM class of the agent composer in Cursor 3.35.4's workbench (a
/// contenteditable, an `AXTextArea` to accessibility).
const COMPOSER_CLASS: &str = "aislash-editor-input";

/// The most elements and levels one read of the window walks.
const AX_MAX_NODES: usize = 20_000;
const AX_MAX_DEPTH: usize = 80;

/// What the application showed, read through accessibility. Each entry is
/// the element's log line ([`ax::Node::line`]).
#[derive(Debug, Default)]
struct CursorObservation {
    /// The slash menu's items for the command after typing `/m9review`
    /// into the composer (`AXMenuItem`s whose value names it).
    command_menu: Vec<String>,
    /// The command's entries in the Customize view's Commands list, with
    /// the group each is listed under ("User" for `~/.cursor/commands`).
    command_listed: Vec<(String, String)>,
    /// Each rule's entries in the Customize view's Rules list, with the
    /// group each is listed under.
    rules_listed: Vec<(String, Vec<(String, String)>)>,
    /// What the window showed where an expected entry was missing.
    notes: Vec<String>,
}

/// Read the window until `found` returns something for its elements, or
/// `timeout` passes; the last read is returned either way.
#[cfg(target_os = "macos")]
async fn read_until<T>(
    app: &ax::Element,
    timeout: std::time::Duration,
    found: impl Fn(&[ax::Node]) -> Option<T>,
) -> (Option<T>, Vec<ax::Node>) {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let nodes = ax::walk(app, AX_MAX_NODES, AX_MAX_DEPTH);
        if let Some(value) = found(&nodes) {
            return (Some(value), nodes);
        }
        if std::time::Instant::now() >= deadline {
            return (None, nodes);
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

/// The texts a window shows, for a failure message.
#[cfg(target_os = "macos")]
fn window_text(nodes: &[ax::Node]) -> String {
    nodes
        .iter()
        .filter(|n| n.role == "AXStaticText" && !n.value.trim().is_empty())
        .map(|n| n.value.trim().to_string())
        .take(80)
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Empty the focused composer of process `pid`: select all, delete.
#[cfg(target_os = "macos")]
fn clear_composer(pid: u32) {
    ax::press_key(pid, ax::KEY_A, ax::FLAG_COMMAND);
    ax::press_key(pid, ax::KEY_DELETE, 0);
}

/// The entries of the Customize view's list named `name` (`AXButton`s
/// described by it), each with the group it is listed under.
#[cfg(target_os = "macos")]
fn listed(nodes: &[ax::Node], name: &str) -> Vec<(String, String)> {
    nodes
        .iter()
        .filter(|n| n.role == "AXButton" && n.description == name)
        .map(|n| (n.line(), n.group.clone()))
        .collect()
}

/// Press the Customize view's filter pill `pill` (an `AXToggleButton`
/// titled with it), waiting up to fifteen seconds for it.
#[cfg(target_os = "macos")]
async fn press_pill(app: &ax::Element, pill: &str) -> Result<(), String> {
    let (button, nodes) = read_until(app, std::time::Duration::from_secs(15), |nodes| {
        nodes
            .iter()
            .find(|n| n.subrole == "AXToggleButton" && n.title == pill)
            .map(|n| n.element.clone())
    })
    .await;
    let button = button.ok_or_else(|| {
        format!(
            "no {pill:?} filter in the Customize view; the window shows: {}",
            window_text(&nodes)
        )
    })?;
    button.press().map_err(|e| format!("press the {pill:?} filter: AXError {e}"))
}

/// Read the window of the instance whose application is `pid` through
/// accessibility, without submitting anything:
///
/// 1. wait for the agent composer, focus it, type `/m9review` (keystrokes
///    posted to `pid` only) and read the slash menu's items, then empty it;
/// 2. open the Customize view (the agent sidebar's "Customize" cell) and
///    read its Rules list, then its Commands list: what the application
///    loaded, with the group (scope) each is listed under.
#[cfg(target_os = "macos")]
async fn observe_cursor_window(pid: u32) -> Result<CursorObservation, String> {
    use std::time::Duration;
    if !ax::is_trusted() {
        return Err("BLOCKED: this process has no Accessibility permission \
                    (AXIsProcessTrusted is false), so the window cannot be read"
            .to_string());
    }
    let app = ax::Element::application(pid).ok_or("no accessibility element for the pid")?;
    // Chromium builds its accessibility tree once a client asks for it. The
    // window re-renders while it starts, and an element read before that is
    // gone (AXError -25202, invalid element), so the composer is looked up
    // again until focusing it succeeds.
    let (focused, nodes) = read_until(&app, Duration::from_secs(90), |nodes| {
        let _ = app.set_bool("AXManualAccessibility", true);
        nodes
            .iter()
            .filter(|n| n.has_class(COMPOSER_CLASS))
            .find(|n| n.element.set_bool("AXFocused", true).is_ok())
            .map(|_| ())
    })
    .await;
    if focused.is_none() {
        return Err(format!(
            "no agent composer (class {COMPOSER_CLASS}) could be focused within 90s; a sign-in \
             may be required (BLOCKED: a test never signs in). The window shows: {}",
            window_text(&nodes)
        ));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    clear_composer(pid);
    ax::type_text(pid, "/m9review");
    let (menu, nodes) = read_until(&app, Duration::from_secs(15), |nodes| {
        let items: Vec<String> = nodes
            .iter()
            // Exactly the command: with no such command, the menu offers
            // "Create /m9review skill" instead.
            .filter(|n| n.role == "AXMenuItem" && n.value.trim() == "/m9review")
            .map(ax::Node::line)
            .collect();
        (!items.is_empty()).then_some(items)
    })
    .await;
    ax::press_key(pid, ax::KEY_ESCAPE, 0);
    clear_composer(pid);
    let mut observation = CursorObservation {
        command_menu: menu.unwrap_or_default(),
        ..Default::default()
    };
    if observation.command_menu.is_empty() {
        observation.notes.push(format!(
            "slash menu: no item names m9review; the window shows: {}",
            window_text(&nodes)
        ));
    }

    // The Customize view: the agent sidebar's cell labelled "Customize".
    // The sidebar can still be settling (a run saw it without the cell for
    // fifteen seconds, and a press can go unanswered), so the cell is looked
    // for and pressed again until the view's filters show, for up to two
    // minutes.
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    loop {
        let (cell, nodes) = read_until(&app, Duration::from_secs(5), |nodes| {
            nodes
                .iter()
                .filter(|n| n.role == "AXStaticText" && n.value == "Customize")
                .filter_map(|n| n.element.parent())
                .find(|parent| {
                    parent
                        .text("AXDOMClassList")
                        .split_whitespace()
                        .any(|c| c == "agent-sidebar-cell")
                })
        })
        .await;
        if let Some(cell) = cell {
            cell.press().map_err(|e| format!("open the Customize view: AXError {e}"))?;
            let (pill, _) = read_until(&app, Duration::from_secs(5), |nodes| {
                nodes
                    .iter()
                    .any(|n| n.subrole == "AXToggleButton" && n.title == "Rules")
                    .then_some(())
            })
            .await;
            if pill.is_some() {
                break;
            }
        }
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "the Customize view did not open within 120s; the window shows: {}",
                window_text(&nodes)
            ));
        }
    }
    press_pill(&app, "Rules").await?;
    let (_, nodes) = read_until(&app, Duration::from_secs(15), |nodes| {
        RULES.iter().all(|(name, _, _)| !listed(nodes, name).is_empty()).then_some(())
    })
    .await;
    for (name, _, _) in RULES {
        observation.rules_listed.push((name.to_string(), listed(&nodes, name)));
    }
    if observation.rules_listed.iter().any(|(_, entries)| entries.is_empty()) {
        observation.notes.push(format!("Rules list: {}", window_text(&nodes)));
    }
    press_pill(&app, "Rules").await?;
    press_pill(&app, "Commands").await?;
    let (_, nodes) = read_until(&app, Duration::from_secs(15), |nodes| {
        (!listed(nodes, "m9review").is_empty()).then_some(())
    })
    .await;
    observation.command_listed = listed(&nodes, "m9review");
    if observation.command_listed.is_empty() {
        observation.notes.push(format!("Commands list: {}", window_text(&nodes)));
    }
    Ok(observation)
}

#[cfg(not(target_os = "macos"))]
async fn observe_cursor_window(_pid: u32) -> Result<CursorObservation, String> {
    Err("the Cursor window is read through macOS accessibility only".to_string())
}

/// One isolated instance's run.
struct CursorRun {
    /// What its window showed, or why it could not be read.
    observed: Result<CursorObservation, String>,
    /// Its processes' connections beyond loopback.
    network: SampledConnections,
    /// Its `main.log`.
    main_log: String,
    /// Its own home's `ShipIt` cache existed after the run.
    staged_in_profile: bool,
    /// Its processes still running after it was stopped.
    left_running: Vec<u32>,
}

/// Start the application at `bundle` on a profile of its own
/// (`cursor_gui_app::IsolatedInstance`) whose home is `home`, or a fresh one,
/// with `workspace` open; read its window ([`observe_cursor_window`]); stay
/// until it has logged its update service off; and stop it by the PIDs it
/// started. The profile carries an `OWNER` marker (who started it, when,
/// why, and when it stops), since its window is on the host's display
/// meanwhile.
async fn run_cursor_instance(
    bundle: &Path,
    home: Option<&Path>,
    workspace: &Path,
    label: &str,
    log: &mut TestLog,
) -> CursorRun {
    // A short directory name: the application's IPC socket lives in the
    // user-data directory, and a macOS socket path is limited to 104 bytes.
    let root = tempfile::Builder::new().prefix("m9cg").tempdir().expect("profile tempdir");
    let base = root.path().canonicalize().expect("canonical profile tempdir");
    let mut profile = IsolatedProfile::create(&base).expect("profile");
    if let Some(home) = home {
        profile.home = home.to_path_buf();
    }
    let owner = std::env::var("AH_SAC_M9_OWNER")
        .unwrap_or_else(|_| format!("the SAC-M9 GUI test, pid {}", std::process::id()));
    fs::write(
        base.join("OWNER"),
        format!(
            "owner: {owner}\nstarted: {:?}\npurpose: sac_m9_gui_launchers_rule3_delivery_cursor \
             ({label}): an isolated Cursor instance\nstop: by the test, by the PIDs it \
             started, when its window has been read\n",
            std::time::SystemTime::now()
        ),
    )
    .expect("write the OWNER marker");
    let instance =
        IsolatedInstance::start(bundle, &profile, workspace).expect("start the application");
    let pid = instance.pid();
    log.record(
        &format!("{label}: application pid, profile"),
        (pid, &profile),
    );
    let sampler = ConnectionSampler::start(pid, profile.user_data_dir.clone());
    let observed = observe_cursor_window(pid).await;
    // Stay until the application has started its update service, so the
    // run shows it off rather than stopping before it would have started.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !profile
        .main_log()
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default()
        .contains(cursor_gui_app::UPDATES_DISABLED_LOG_LINE)
        && std::time::Instant::now() < deadline
    {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    let stopped = instance.stop();
    let network = sampler.stop();
    let main_log = profile
        .main_log()
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default();
    log.record(&format!("{label}: observed"), &observed);
    log.record(&format!("{label}: connections beyond loopback"), &network);
    log.record(&format!("{label}: main.log"), &main_log);
    stopped.expect("stop the application");
    let left_running = cursor_gui_app::instance_processes(pid, &profile.user_data_dir);
    let staged_in_profile = profile
        .home
        .join(format!("Library/Caches/{}", cursor_gui_app::SHIPIT_JOB))
        .exists();
    CursorRun {
        observed,
        network,
        main_log,
        staged_in_profile,
        left_running,
    }
}

/// The size of the user's preferences domain file, or `None` when it does
/// not exist: all a run records of it (never its values).
fn preferences_size(path: &Path) -> Option<u64> {
    fs::metadata(path).map(|m| m.len()).ok()
}

/// Launching the Cursor GUI with one command and four rules, twice: a
/// launch whose application instance runs with that launch's own home gets
/// the command at the application's user-level location
/// (`~/.cursor/commands`, rule 2) and the rules in its workspace (Cursor
/// reads no user-level rule file), and the production launch
/// (`delivery::launch_home`: the application on the user's home) gets
/// everything in its workspace (rule 3), untracked inside the session's
/// exclude block, nothing tracked or pre-existing touched. Each launch is
/// opened in an isolated instance of the installed application (the second
/// on a fresh home, so its command can come only from the workspace), which
/// lists the command in its slash menu, and the command (under "User" for
/// the home, the workspaces otherwise) and each rule (under the
/// workspaces) in its Customize view; its
/// processes connect to nothing beyond loopback and its updater stays off;
/// teardown removes exactly what was delivered. The user's own Cursor
/// profile and the installed bundle are left as they were. The user's
/// preferences domain, which `cfprefsd` writes whatever the home, is shared
/// and not compared: its existence and size are recorded, nothing else.
#[tokio::test]
async fn sac_m9_gui_launchers_rule3_delivery_cursor() {
    const TEST: &str = "sac_m9_gui_launchers_rule3_delivery_cursor";
    let requested = std::env::var(GATE).as_deref() == Ok("1");
    let bundle = cursor_gui_app::locate();
    let unavailable = if !cfg!(target_os = "macos") {
        Some("the Cursor application runs only on macOS here.".to_string())
    } else if bundle.is_none() {
        Some(format!(
            "no Cursor application (bundle id {}) is installed on this host ({} or Spotlight).",
            cursor_gui_app::BUNDLE_ID,
            cursor_gui_app::BUNDLE_PATHS.join(", ")
        ))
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
                    "Set {GATE}=1 (just test-sac-m9-gui); it opens the Cursor application \
                     on this host's display."
                ),
            );
        }
        (true, None) => {}
    }
    let bundle = bundle.expect("located above");
    let mut log = TestLog::new(TEST);
    log.record("application", &bundle);
    let users_home = ah_core::resolve_real_user_home().expect("the user's home");

    // The user's preferences domain: `cfprefsd` ignores `HOME`, so an
    // isolated instance may write Chromium's keys into it. It is shared and
    // not compared (the operator's decision of 2026-12-18): its existence
    // and size are recorded, its values are never read, and it is neither
    // asserted unchanged nor removed.
    let preferences = users_home.join(format!(
        "Library/Preferences/{}.plist",
        cursor_gui_app::PREFERENCES_DOMAIN
    ));
    log.record(
        "preferences domain before (size; shared, not compared)",
        preferences_size(&preferences),
    );

    // Refusals before anything is launched or written.
    let staged = cursor_gui_app::staged_update(&users_home);
    assert!(
        staged.is_none(),
        "{TEST}: BLOCKED: an update is staged at {staged:?}, which ShipIt installs over {} when \
         the last instance of the application quits (this run's could be it); not run",
        bundle.display()
    );
    let others = other_instances(&bundle);
    assert!(
        others.is_empty(),
        "{TEST}: BLOCKED: another instance of {} runs ({others:#?}): the user's own profile \
         would change under the comparison; not run",
        bundle.display()
    );

    let profile_before = users_cursor_state(&users_home);
    let bundle_before = bundle_state(&bundle, &[cursor_gui_app::EXECUTABLE]);
    let shipit_before = shipit_job_state();
    log.record("bundle before", &bundle_before);
    let version = bundle_before.0.clone().expect("the bundle's version");

    let resolution = resolve_user(CONFIG);
    let target = cursor_target(&version);
    // Rule 2: the first instance below runs with this launch's home.
    let private = Launch::new(&CURSOR, true, Home::Private);
    // The production decision: the application runs with the user's home,
    // so the same configuration goes to this launch's workspace (rule 3).
    let production = Launch::new(&CURSOR, true, Home::Production);
    let home_command = CURSOR.home_command.expect("Cursor's user-level command");
    let home_dirs = [private.home.join(Path::new(home_command).parent().unwrap())];
    // What the application may change in its own home is its business; the
    // delivered location is the session's, compared before and after.
    let private_before = private.delivered_snapshot(&home_dirs);
    let production_before = production.snapshot();
    let private_plan = private.plan(&resolution, &target);
    check_private_home_plan(&private, &private_plan, &CURSOR, &mut log);
    let production_plan = production.plan(&resolution, &target);
    check_rule3_plan(&production, &production_plan, &CURSOR, &mut log);
    let mut private_delivered = private_plan.deliver().expect("deliver (private home)");
    check_delivered_private(&private, &private_plan, &CURSOR);
    let mut production_delivered = production_plan.deliver().expect("deliver (production)");
    check_delivered(&production, &production_plan, &CURSOR);

    // The first instance runs with the private launch's home: its command
    // can come only from `<home>/.cursor/commands` (rule 2), since the
    // workspace holds none. The second runs with a fresh home, which holds
    // none: its command can come only from the workspace (rule 3).
    let runs = [
        (
            "private-home",
            run_cursor_instance(
                &bundle,
                Some(&private.home),
                &private.workspace,
                "private-home",
                &mut log,
            )
            .await,
        ),
        (
            "production",
            run_cursor_instance(&bundle, None, &production.workspace, "production", &mut log).await,
        ),
    ];

    private_delivered.teardown();
    production_delivered.teardown();
    log.record(
        "preferences domain after (size; shared, not compared)",
        preferences_size(&preferences),
    );
    assert_eq!(
        private.delivered_snapshot(&home_dirs),
        private_before,
        "teardown removes exactly what was delivered to the home and the workspace"
    );
    assert_eq!(
        production.snapshot(),
        production_before,
        "teardown removes exactly what was delivered to the workspace"
    );
    for launch in [&private, &production] {
        assert!(
            !fs::read_to_string(launch.workspace.join(".git/info/exclude"))
                .unwrap_or_default()
                .contains("agent-harbor agent-config"),
            "teardown removes the session's exclude block"
        );
    }
    assert_eq!(
        line(&private_plan, "command", "m9review").native_name.as_deref(),
        Some("/m9review"),
        "the report names what the user types"
    );

    for (label, run) in &runs {
        assert!(
            run.left_running.is_empty(),
            "{label}: no process of the instance is left: {:?}",
            run.left_running
        );
        assert!(
            run.network.samples > 0,
            "{label}: the connections were sampled"
        );
        assert!(
            run.network.application.is_empty() && run.network.language_server.is_empty(),
            "{label}: no process of the instance connected beyond loopback: {:#?}",
            run.network
        );
        assert!(
            run.main_log.contains(cursor_gui_app::UPDATES_DISABLED_LOG_LINE),
            "{label}: the instance's update service was off"
        );
        assert!(
            !run.staged_in_profile,
            "{label}: the instance's updater staged nothing"
        );
        let observation = run
            .observed
            .as_ref()
            .unwrap_or_else(|error| panic!("{label}: the application's window answered: {error}"));
        assert!(
            !observation.command_menu.is_empty(),
            "{label}: the application lists the command in its slash menu: {observation:#?}"
        );
        // Where the application read the command from: the first instance's
        // home (rule 2, listed under "User"), the second's workspace (rule 3,
        // listed under the open workspaces, "1 Workspaces").
        let groups: Vec<&str> =
            observation.command_listed.iter().map(|(_, g)| g.as_str()).collect();
        let from_home = *label == "private-home";
        assert!(
            !groups.is_empty()
                && groups.iter().all(|g| {
                    if from_home {
                        *g == "User"
                    } else {
                        g.contains("Workspaces")
                    }
                }),
            "{label}: the Customize view lists the command under {}: {observation:#?}",
            if from_home { "User" } else { "the workspace" }
        );
        for (name, entries) in &observation.rules_listed {
            assert!(
                !entries.is_empty() && entries.iter().all(|(_, g)| g.contains("Workspaces")),
                "{label}: the Customize view lists {name} as a workspace rule (loaded): \
                 {observation:#?}"
            );
        }
    }

    assert_eq!(
        shipit_job_state(),
        shipit_before,
        "no ShipIt job was submitted or run"
    );
    let bundle_after = bundle_state(&bundle, &[cursor_gui_app::EXECUTABLE]);
    log.record("bundle after", &bundle_after);
    assert_eq!(
        bundle_after, bundle_before,
        "the installed application is as it was"
    );
    assert_eq!(bundle_after.0.as_deref(), Some(version.as_str()));
    assert_eq!(
        users_cursor_state(&users_home),
        profile_before,
        "the user's own Cursor profile is left as it was"
    );
}
