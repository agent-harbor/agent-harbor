// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SEC-914: the skills and MCP servers a launch hands the Cursor launchers
//! (`ah cursor-gui`, the Cursor GUI, and `ah cursor`, the Cursor CLI) go
//! through Shared Agent Configuration delivery
//! (`ah_agents::agent_config::launch_pieces`), with the session's exclude
//! block and teardown, and never over a file that is already there.
//!
//! Each test runs a launch's preparation as a launch runs it: the plan with
//! the launch's skills and MCP servers, delivery, the launcher's own
//! `prepare_launch` (which no longer writes either), and teardown. It then
//! compares the workspace, its `info/exclude`, the home the launch names and
//! a stand-in for the user's own home byte for byte with their state before.
//!
//! No mocks: the real planner, delivery, keyed merge, teardown and launchers
//! work in real temporary git repositories. Nothing is launched: the
//! launchers only prepare their commands. The user's own home is a temporary
//! stand-in (`_AH_TEST_HOME`, which `ah_core::is_callers_own_home` reads),
//! never the operator's.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_agents::AgentExecutor as _;
use ah_agents::agent_config::delivery::{
    AgentHome, DeliveryContext, NO_SESSION_PRIVATE_LOCATION, launch_home,
};
use ah_agents::agent_config::report::{ReportLine, ReportResult};
use ah_agents::agent_config::{
    AgentConfigInputs, AgentConfigPlan, LaunchFacts, TargetAgent, plan_for_launch,
};
use ah_agents::mcp_config::{McpServerConfig, McpTransportType};
use ah_agents::{AgentLaunchConfig, SkillConfig};
use ah_config_types::agent_config::{NoConsent, resolve_agent_config};
use ah_config_types::policy_floor::SessionPolicy;
use ah_domain_types::AgentSoftware;
use ah_process_output::ReliableOutput as _;
use ah_scenario_format::agent_question::config_facet::CURSOR_GUI_MEASURED_VERSION;

/// The Cursor CLI release the configuration facet was seeded at.
const CURSOR_CLI_VERSION: &str = "2026.11.10-731fb78";

/// The user's own rule file, at the path the launchers used to overwrite
/// with a skill of the same name.
const USERS_RULE: &str = "---\ndescription: the user's own\n---\nmine\n";
/// The repository's (or the user's) own MCP configuration.
const OWN_MCP_JSON: &str = "{\n  \"mcpServers\": {\n    \"repo-server\": {\"type\": \"stdio\", \"command\": \"repo\"}\n  }\n}\n";
/// The user's own skill in their own home.
const USERS_SKILL: &str = "---\nname: notes\ndescription: the user's own\n---\nmine\n";
/// The skill the launch carries.
const LAUNCH_SKILL: &str = "---\nname: notes\ndescription: from the launch\n---\nSEC-914-SKILL\n";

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
                "SEC-914 test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// Sets or removes an environment variable for the test, restoring it on
/// drop. The tests that use it are serialized on the environment.
struct EnvVar {
    name: &'static str,
    previous: Option<OsString>,
}

impl EnvVar {
    fn set(name: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os(name);
        // SAFETY: every test that changes the environment is
        // `serial_test::serial(env)`, so no other test thread reads it.
        unsafe { std::env::set_var(name, value) };
        Self { name, previous }
    }

    fn remove(name: &'static str) -> Self {
        let previous = std::env::var_os(name);
        // SAFETY: as in `set`.
        unsafe { std::env::remove_var(name) };
        Self { name, previous }
    }
}

impl Drop for EnvVar {
    fn drop(&mut self) {
        // SAFETY: as in `set`.
        unsafe {
            match &self.previous {
                Some(value) => std::env::set_var(self.name, value),
                None => std::env::remove_var(self.name),
            }
        }
    }
}

/// Keep the Cursor CLI launcher from reaching any credential of the host
/// (its keychain projection, an exported token or endpoint) while it
/// prepares a launch.
fn quiet_cursor_environment() -> Vec<EnvVar> {
    [
        "CURSOR_AUTH_TOKEN",
        "CURSOR_API_KEY",
        "CURSOR_API_ENDPOINT",
        "AH_CURSOR_PROJECT_KEYCHAIN_CREDENTIALS",
        "AH_CURSOR_FORCE_FILE_CREDENTIALS",
        "AH_CURSOR_FORCE_HTTP1_AGENT",
        "AH_CURSOR_TYPED_PROMPT",
    ]
    .into_iter()
    .map(EnvVar::remove)
    .collect()
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A temporary launch: a git workspace, the home the launch names and a
/// stand-in for the user's own home.
struct Fixture {
    _root: tempfile::TempDir,
    base: PathBuf,
    workspace: PathBuf,
    launch_home: PathBuf,
    users_home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let base = root.path().canonicalize().expect("canonical tempdir");
        let workspace = base.join("workspace");
        let launch_home = base.join("home");
        let users_home = base.join("users-home");
        for dir in [&workspace, &launch_home, &users_home] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(workspace.join("README.md"), "tracked\n").unwrap();
        git(&workspace, &["init", "-q"]);
        git(&workspace, &["add", "-A"]);
        git(&workspace, &["commit", "-q", "-m", "init"]);
        Self {
            _root: root,
            base,
            workspace,
            launch_home,
            users_home,
        }
    }

    fn write(&self, path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Commit `relative` in the workspace.
    fn track(&self, relative: &str) {
        git(&self.workspace, &["add", "-f", relative]);
        git(&self.workspace, &["commit", "-q", "-m", "track"]);
    }

    fn context(&self, home: AgentHome) -> DeliveryContext {
        DeliveryContext {
            session_dir: self.base.join("session"),
            home,
            workspace: self.workspace.clone(),
            first_turn: false,
        }
    }

    /// Every file and directory under the workspace (not git's own objects,
    /// but its `info/exclude`), the launch home and the user's home.
    fn snapshot(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        for root in [&self.workspace, &self.launch_home, &self.users_home] {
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

fn skill() -> SkillConfig {
    SkillConfig {
        name: "notes".to_string(),
        content: LAUNCH_SKILL.to_string(),
    }
}

fn server() -> McpServerConfig {
    McpServerConfig {
        name: "lighthouse".to_string(),
        transport_type: McpTransportType::Stdio,
        command: Some("lighthouse-mcp".to_string()),
        args: Some(vec!["--serve".to_string()]),
        url: None,
        env: None,
        headers: None,
        timeout: None,
        tools: None,
    }
}

fn target(agent: AgentSoftware) -> TargetAgent {
    let version = match agent {
        AgentSoftware::Cursor => CURSOR_GUI_MEASURED_VERSION,
        _ => CURSOR_CLI_VERSION,
    };
    TargetAgent::new(agent, Some(version.to_string()))
}

/// Plan the launch's skills and MCP servers as `ah agent start` does
/// (`agent_config_launch::apply_to_launch` hands them over in
/// `LaunchFacts`).
fn plan_launch(
    agent: AgentSoftware,
    context: &DeliveryContext,
    config: &AgentLaunchConfig,
) -> AgentConfigPlan {
    let resolution = resolve_agent_config(&[], SessionPolicy::UNRESTRICTED, &NoConsent);
    let inputs = AgentConfigInputs {
        resolution: &resolution,
        extensions: Vec::new(),
        consent: &NoConsent,
        hook_runtime: Default::default(),
    };
    let launch = LaunchFacts {
        skills: config.skill_files.clone(),
        mcp_servers: config.mcp_servers.clone(),
        ..LaunchFacts::default()
    };
    plan_for_launch(&inputs, &target(agent), context, &launch)
}

fn line<'a>(plan: &'a AgentConfigPlan, kind: &str, name: &str) -> &'a ReportLine {
    plan.report
        .lines
        .iter()
        .find(|line| line.kind == kind && line.name == name)
        .unwrap_or_else(|| panic!("a {kind} line for {name}: {:#?}", plan.report.lines))
}

/// The launcher's own preparation, which must write neither a skill nor an
/// MCP server. A Cursor GUI launch on a host without the application ends in
/// an error after the point where the launcher used to write them; the
/// result does not matter here, only what it leaves on disk.
///
/// Returns the prepared command's arguments, or `None` when the preparation
/// failed.
async fn prepare(
    agent: AgentSoftware,
    config: AgentLaunchConfig,
    log: &mut TestLog,
) -> Option<Vec<String>> {
    let prepared = match agent {
        AgentSoftware::Cursor => ah_agents::cursor().prepare_launch(config).await,
        _ => ah_agents::cursor_cli().prepare_launch(config).await,
    };
    let args = prepared.as_ref().ok().map(|cmd| {
        cmd.as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    });
    log.record(
        "prepare_launch",
        prepared.map(|cmd| format!("{:?}", cmd.as_std())),
    );
    args
}

/// Plan, deliver, prepare and tear down one launch; returns the plan, and
/// the snapshot taken while the session ran.
async fn run_launch(
    agent: AgentSoftware,
    context: &DeliveryContext,
    config: AgentLaunchConfig,
    fixture: &Fixture,
    log: &mut TestLog,
) -> (AgentConfigPlan, BTreeMap<PathBuf, Vec<u8>>) {
    let (plan, during, _args) = run_launch_with_args(agent, context, config, fixture, log).await;
    (plan, during)
}

/// [`run_launch`], also returning the prepared command's arguments
/// (`None`: the preparation failed).
async fn run_launch_with_args(
    agent: AgentSoftware,
    context: &DeliveryContext,
    config: AgentLaunchConfig,
    fixture: &Fixture,
    log: &mut TestLog,
) -> (
    AgentConfigPlan,
    BTreeMap<PathBuf, Vec<u8>>,
    Option<Vec<String>>,
) {
    let plan = plan_launch(agent, context, &config);
    log.record("report", &plan.report.lines);
    log.record("planned files", &plan.delivery.files);
    let mut delivered = plan.deliver().expect("deliver");
    let args = prepare(agent, config, log).await;
    let during = fixture.snapshot();
    log.record("during the session", during.keys().collect::<Vec<_>>());
    let errors = delivered.teardown();
    assert!(errors.is_empty(), "teardown: {errors:?}");
    (plan, during, args)
}

fn assert_unchanged(
    before: &BTreeMap<PathBuf, Vec<u8>>,
    after: &BTreeMap<PathBuf, Vec<u8>>,
    what: &str,
) {
    for (path, bytes) in before {
        assert_eq!(
            after.get(path),
            Some(bytes),
            "{what}: {} changed or vanished",
            path.display()
        );
    }
    let added: Vec<_> = after.keys().filter(|path| !before.contains_key(*path)).collect();
    assert!(added.is_empty(), "{what}: left behind {added:?}");
}

/// The production Cursor GUI launch: the application runs with the user's
/// own home (`delivery::launch_home`).
fn gui_production_home(fixture: &Fixture) -> AgentHome {
    launch_home(
        AgentSoftware::Cursor,
        true,
        fixture.launch_home.clone(),
        Some(fixture.users_home.clone()),
    )
}

fn gui_config(fixture: &Fixture) -> AgentLaunchConfig {
    AgentLaunchConfig::new(&fixture.launch_home)
        .working_dir(&fixture.workspace)
        .interactive(true)
        .copy_credentials(false)
}

/// SEC-914: a Cursor GUI launch leaves a workspace's own
/// `.cursor/rules/<name>.md` (a file named like the launch's skill) and the
/// repository's tracked `.cursor/mcp.json` byte for byte as they were,
/// through preparation and teardown, and reports the skill and the server
/// unsupported with the reason.
#[tokio::test]
#[serial_test::serial(env)]
async fn cursor_gui_launch_leaves_an_existing_rule_and_mcp_json_untouched() {
    let mut log = TestLog::new("cursor_gui_launch_leaves_an_existing_rule_and_mcp_json_untouched");
    let fixture = Fixture::new();
    fixture.write(
        &fixture.workspace.join(".cursor/rules/notes.md"),
        USERS_RULE,
    );
    fixture.write(&fixture.workspace.join(".cursor/mcp.json"), OWN_MCP_JSON);
    fixture.track(".cursor/mcp.json");
    let before = fixture.snapshot();

    let context = fixture.context(gui_production_home(&fixture));
    let config = gui_config(&fixture).skill(skill()).mcp_servers(vec![server()]);
    let (plan, during) =
        run_launch(AgentSoftware::Cursor, &context, config, &fixture, &mut log).await;

    let skill_line = line(&plan, "skill", "notes");
    assert_eq!(
        skill_line.result,
        ReportResult::Unsupported,
        "{skill_line:?}"
    );
    assert!(
        skill_line.detail.starts_with(NO_SESSION_PRIVATE_LOCATION),
        "{skill_line:?}"
    );
    let server_line = line(&plan, "mcp-server", "lighthouse");
    assert_eq!(
        server_line.result,
        ReportResult::Unsupported,
        "{server_line:?}"
    );
    assert!(
        server_line.detail.starts_with("location-occupied"),
        "{server_line:?}"
    );
    assert_unchanged(&before, &during, "during the Cursor GUI session");
    assert_unchanged(
        &before,
        &fixture.snapshot(),
        "after the Cursor GUI teardown",
    );
}

/// SEC-914: with no `.cursor/mcp.json` in the workspace, a Cursor GUI launch
/// creates it with the launch's servers, lists it in the session's exclude
/// block, and removes it at teardown, leaving the workspace as before.
#[tokio::test]
#[serial_test::serial(env)]
async fn cursor_gui_launch_creates_mcp_json_only_where_none_exists_and_removes_it() {
    let mut log =
        TestLog::new("cursor_gui_launch_creates_mcp_json_only_where_none_exists_and_removes_it");
    let fixture = Fixture::new();
    let before = fixture.snapshot();

    let context = fixture.context(gui_production_home(&fixture));
    let config = gui_config(&fixture).mcp_servers(vec![server()]);
    let (plan, during) =
        run_launch(AgentSoftware::Cursor, &context, config, &fixture, &mut log).await;

    check_created_mcp_json(&plan, &fixture, &during);
    assert_unchanged(
        &before,
        &fixture.snapshot(),
        "after the Cursor GUI teardown",
    );
}

fn check_created_mcp_json(
    plan: &AgentConfigPlan,
    fixture: &Fixture,
    during: &BTreeMap<PathBuf, Vec<u8>>,
) {
    let server_line = line(plan, "mcp-server", "lighthouse");
    assert_eq!(
        server_line.result,
        ReportResult::Delivered,
        "{server_line:?}"
    );
    let mcp_json = fixture.workspace.join(".cursor/mcp.json");
    let created: serde_json::Value =
        serde_json::from_slice(during.get(&mcp_json).expect("the session's .cursor/mcp.json"))
            .expect("valid JSON");
    assert_eq!(
        created["mcpServers"]["lighthouse"]["command"], "lighthouse-mcp",
        "{created:#}"
    );
    let exclude = String::from_utf8_lossy(
        during.get(&fixture.workspace.join(".git/info/exclude")).expect("info/exclude"),
    )
    .into_owned();
    assert!(
        exclude.lines().any(|entry| entry == "/.cursor/mcp.json"),
        "the exclude block lists the file: {exclude}"
    );
}

/// SEC-914: the production Cursor GUI launch reports each skill unsupported
/// (`no-session-private-location`: the application reads skills only from
/// the user's home) and writes nothing for it, in the workspace or a home.
#[tokio::test]
#[serial_test::serial(env)]
async fn cursor_gui_production_launch_reports_skills_unsupported_and_writes_none() {
    let mut log =
        TestLog::new("cursor_gui_production_launch_reports_skills_unsupported_and_writes_none");
    let fixture = Fixture::new();
    let before = fixture.snapshot();

    let context = fixture.context(gui_production_home(&fixture));
    let config = gui_config(&fixture).skill(skill());
    let (plan, during) =
        run_launch(AgentSoftware::Cursor, &context, config, &fixture, &mut log).await;

    let skill_line = line(&plan, "skill", "notes");
    assert_eq!(
        skill_line.result,
        ReportResult::Unsupported,
        "{skill_line:?}"
    );
    assert!(
        skill_line.detail.starts_with(NO_SESSION_PRIVATE_LOCATION),
        "{skill_line:?}"
    );
    assert!(
        plan.delivery
            .files
            .iter()
            .all(|file| !file.path.to_string_lossy().contains("skill")),
        "{:#?}",
        plan.delivery.files
    );
    assert_unchanged(&before, &during, "during the Cursor GUI session");
    assert_unchanged(
        &before,
        &fixture.snapshot(),
        "after the Cursor GUI teardown",
    );
}

/// SEC-914: an application instance on a home of the session's own (rule 2)
/// still gets the skill at `~/.cursor/skills/<name>/SKILL.md` and the MCP
/// server merged into `~/.cursor/mcp.json` of that home, nothing in the
/// workspace, and teardown removes both.
#[tokio::test]
#[serial_test::serial(env)]
async fn cursor_gui_on_its_own_home_delivers_skills_and_mcp_under_that_home() {
    let mut log =
        TestLog::new("cursor_gui_on_its_own_home_delivers_skills_and_mcp_under_that_home");
    let fixture = Fixture::new();
    let before = fixture.snapshot();

    let context = fixture.context(AgentHome::Managed(fixture.launch_home.clone()));
    let config = gui_config(&fixture).skill(skill()).mcp_servers(vec![server()]);
    let (plan, during) =
        run_launch(AgentSoftware::Cursor, &context, config, &fixture, &mut log).await;

    check_private_home_delivery(&plan, &fixture.launch_home, &during);
    assert!(
        !during.keys().any(|path| path.starts_with(fixture.workspace.join(".cursor"))),
        "nothing in the workspace: {:#?}",
        during.keys().collect::<Vec<_>>()
    );
    assert_unchanged(
        &before,
        &fixture.snapshot(),
        "after the Cursor GUI teardown",
    );
}

fn check_private_home_delivery(
    plan: &AgentConfigPlan,
    home: &Path,
    during: &BTreeMap<PathBuf, Vec<u8>>,
) {
    let skill_line = line(plan, "skill", "notes");
    assert_eq!(skill_line.result, ReportResult::Delivered, "{skill_line:?}");
    assert_eq!(
        during.get(&home.join(".cursor/skills/notes/SKILL.md")).map(Vec::as_slice),
        Some(LAUNCH_SKILL.as_bytes())
    );
    let server_line = line(plan, "mcp-server", "lighthouse");
    assert_eq!(
        server_line.result,
        ReportResult::Delivered,
        "{server_line:?}"
    );
    let merged: serde_json::Value = serde_json::from_slice(
        during.get(&home.join(".cursor/mcp.json")).expect("the home's .cursor/mcp.json"),
    )
    .expect("valid JSON");
    assert_eq!(
        merged["mcpServers"]["lighthouse"]["command"], "lighthouse-mcp",
        "{merged:#}"
    );
}

/// The Cursor CLI launch with the user's own home (a host-home launch): the
/// stand-in home is the caller's own (`_AH_TEST_HOME`).
fn cli_host_config(fixture: &Fixture) -> (AgentLaunchConfig, AgentHome) {
    let config = AgentLaunchConfig::new(&fixture.users_home)
        .working_dir(&fixture.workspace)
        .interactive(false)
        .copy_credentials(false);
    assert!(
        !config.uses_isolated_home(),
        "the stand-in is the caller's own home"
    );
    let home = launch_home(
        AgentSoftware::CursorCli,
        config.uses_isolated_home(),
        config.home_dir.clone(),
        Some(fixture.users_home.clone()),
    );
    assert_eq!(home, AgentHome::Host(fixture.users_home.clone()));
    (config, home)
}

/// SEC-914, the Cursor CLI: a workspace's own `.cursor/rules/<name>.md` and
/// the user's own untracked `.cursor/mcp.json` stay byte for byte as they
/// were through a host-home launch's preparation and teardown.
#[tokio::test]
#[serial_test::serial(env)]
async fn cursor_cli_launch_leaves_an_existing_rule_and_mcp_json_untouched() {
    let mut log = TestLog::new("cursor_cli_launch_leaves_an_existing_rule_and_mcp_json_untouched");
    let fixture = Fixture::new();
    let _home = EnvVar::set("_AH_TEST_HOME", &fixture.users_home);
    let _quiet = quiet_cursor_environment();
    fixture.write(
        &fixture.workspace.join(".cursor/rules/notes.md"),
        USERS_RULE,
    );
    fixture.write(&fixture.workspace.join(".cursor/mcp.json"), OWN_MCP_JSON);
    let before = fixture.snapshot();

    let (config, home) = cli_host_config(&fixture);
    let context = fixture.context(home);
    let config = config.skill(skill()).mcp_servers(vec![server()]);
    let (plan, during) = run_launch(
        AgentSoftware::CursorCli,
        &context,
        config,
        &fixture,
        &mut log,
    )
    .await;

    assert_eq!(
        line(&plan, "skill", "notes").result,
        ReportResult::Unsupported
    );
    let server_line = line(&plan, "mcp-server", "lighthouse");
    assert_eq!(
        server_line.result,
        ReportResult::Unsupported,
        "{server_line:?}"
    );
    assert!(
        server_line.detail.starts_with("location-occupied"),
        "{server_line:?}"
    );
    assert_unchanged(&before, &during, "during the Cursor CLI session");
    assert_unchanged(
        &before,
        &fixture.snapshot(),
        "after the Cursor CLI teardown",
    );
}

/// SEC-914, the Cursor CLI: with no `.cursor/mcp.json`, a host-home launch
/// creates it, lists it in the exclude block, and removes it at teardown.
#[tokio::test]
#[serial_test::serial(env)]
async fn cursor_cli_launch_creates_mcp_json_only_where_none_exists_and_removes_it() {
    let mut log =
        TestLog::new("cursor_cli_launch_creates_mcp_json_only_where_none_exists_and_removes_it");
    let fixture = Fixture::new();
    let _home = EnvVar::set("_AH_TEST_HOME", &fixture.users_home);
    let _quiet = quiet_cursor_environment();
    let before = fixture.snapshot();

    let (config, home) = cli_host_config(&fixture);
    let context = fixture.context(home);
    let config = config.mcp_servers(vec![server()]);
    let (plan, during) = run_launch(
        AgentSoftware::CursorCli,
        &context,
        config,
        &fixture,
        &mut log,
    )
    .await;

    check_created_mcp_json(&plan, &fixture, &during);
    assert_unchanged(
        &before,
        &fixture.snapshot(),
        "after the Cursor CLI teardown",
    );
}

/// SEC-914, the Cursor CLI: the user's own `~/.cursor/skills/<name>/SKILL.md`
/// in a home that is not the session's is byte for byte unchanged, and the
/// launch's skill of that name is reported unsupported
/// (`no-session-private-location`) instead.
#[tokio::test]
#[serial_test::serial(env)]
async fn cursor_cli_leaves_the_users_own_skill_in_a_home_it_does_not_own() {
    let mut log = TestLog::new("cursor_cli_leaves_the_users_own_skill_in_a_home_it_does_not_own");
    let fixture = Fixture::new();
    let _home = EnvVar::set("_AH_TEST_HOME", &fixture.users_home);
    let _quiet = quiet_cursor_environment();
    fixture.write(
        &fixture.users_home.join(".cursor/skills/notes/SKILL.md"),
        USERS_SKILL,
    );
    let before = fixture.snapshot();

    let (config, home) = cli_host_config(&fixture);
    let context = fixture.context(home);
    let config = config.skill(skill());
    let (plan, during) = run_launch(
        AgentSoftware::CursorCli,
        &context,
        config,
        &fixture,
        &mut log,
    )
    .await;

    let skill_line = line(&plan, "skill", "notes");
    assert_eq!(
        skill_line.result,
        ReportResult::Unsupported,
        "{skill_line:?}"
    );
    assert!(
        skill_line.detail.starts_with(NO_SESSION_PRIVATE_LOCATION),
        "{skill_line:?}"
    );
    assert_unchanged(&before, &during, "during the Cursor CLI session");
    assert_unchanged(
        &before,
        &fixture.snapshot(),
        "after the Cursor CLI teardown",
    );
}

/// SEC-914, the Cursor CLI: an isolated launch (a home Agent Harbor manages,
/// which the CLI runs with) still gets the skill and the MCP server under
/// that home (rule 2), nothing in the workspace, and teardown removes both.
#[tokio::test]
#[serial_test::serial(env)]
async fn cursor_cli_isolated_launch_delivers_skills_and_mcp_under_its_home() {
    let mut log = TestLog::new("cursor_cli_isolated_launch_delivers_skills_and_mcp_under_its_home");
    let fixture = Fixture::new();
    let _home = EnvVar::set("_AH_TEST_HOME", &fixture.users_home);
    let _quiet = quiet_cursor_environment();
    let before = fixture.snapshot();

    let config = AgentLaunchConfig::new(&fixture.launch_home)
        .working_dir(&fixture.workspace)
        .interactive(false)
        .copy_credentials(false);
    assert!(config.uses_isolated_home());
    let home = launch_home(
        AgentSoftware::CursorCli,
        config.uses_isolated_home(),
        config.home_dir.clone(),
        Some(fixture.users_home.clone()),
    );
    assert_eq!(home, AgentHome::Managed(fixture.launch_home.clone()));
    let context = fixture.context(home);
    let config = config.skill(skill()).mcp_servers(vec![server()]);
    let (plan, during) = run_launch(
        AgentSoftware::CursorCli,
        &context,
        config,
        &fixture,
        &mut log,
    )
    .await;

    check_private_home_delivery(&plan, &fixture.launch_home, &during);
    assert!(
        !during.keys().any(|path| path.starts_with(fixture.workspace.join(".cursor"))),
        "nothing in the workspace: {:#?}",
        during.keys().collect::<Vec<_>>()
    );
    assert_unchanged(
        &before,
        &fixture.snapshot(),
        "after the Cursor CLI teardown",
    );
}

/// The arguments of a Cursor CLI launch prepared with `servers` after
/// planning, delivery and before teardown (see [`run_launch_with_args`]),
/// asserting that it carries no `--approve-mcps`; returns the plan and the
/// snapshot taken while the session ran.
async fn assert_cli_launch_passes_no_approve_mcps(
    context: &DeliveryContext,
    config: AgentLaunchConfig,
    fixture: &Fixture,
    log: &mut TestLog,
) -> (AgentConfigPlan, BTreeMap<PathBuf, Vec<u8>>) {
    let config = config.mcp_servers(vec![server()]);
    let (plan, during, args) =
        run_launch_with_args(AgentSoftware::CursorCli, context, config, fixture, log).await;
    let args = args.expect("the Cursor CLI launch was prepared");
    assert!(!args.iter().any(|arg| arg == "--approve-mcps"), "{args:?}");
    (plan, during)
}

/// A managed (session-owned) home for a Cursor CLI launch: the home the
/// launch names, which is not the caller's own.
fn cli_managed_config(fixture: &Fixture) -> (AgentLaunchConfig, AgentHome) {
    let config = AgentLaunchConfig::new(&fixture.launch_home)
        .working_dir(&fixture.workspace)
        .interactive(false)
        .copy_credentials(false);
    assert!(config.uses_isolated_home());
    let home = launch_home(
        AgentSoftware::CursorCli,
        config.uses_isolated_home(),
        config.home_dir.clone(),
        Some(fixture.users_home.clone()),
    );
    assert_eq!(home, AgentHome::Managed(fixture.launch_home.clone()));
    (config, home)
}

/// SEC-1022, the Cursor CLI: MCP servers given to a launch that delivery
/// places nowhere (the user's own home, and a repository's tracked
/// `.cursor/mcp.json` in the workspace: `location-occupied`) leave the
/// prepared command without `--approve-mcps`, and the workspace's file is
/// byte for byte unchanged.
#[tokio::test]
#[serial_test::serial(env)]
async fn cursor_cli_servers_placed_nowhere_pass_no_approve_mcps() {
    let mut log = TestLog::new("cursor_cli_servers_placed_nowhere_pass_no_approve_mcps");
    let fixture = Fixture::new();
    let _home = EnvVar::set("_AH_TEST_HOME", &fixture.users_home);
    let _quiet = quiet_cursor_environment();
    fixture.write(&fixture.workspace.join(".cursor/mcp.json"), OWN_MCP_JSON);
    fixture.track(".cursor/mcp.json");
    let before = fixture.snapshot();

    let (config, home) = cli_host_config(&fixture);
    let context = fixture.context(home);
    let (plan, during) =
        assert_cli_launch_passes_no_approve_mcps(&context, config, &fixture, &mut log).await;

    let server_line = line(&plan, "mcp-server", "lighthouse");
    assert_eq!(
        server_line.result,
        ReportResult::Unsupported,
        "{server_line:?}"
    );
    assert!(
        server_line.detail.starts_with("location-occupied"),
        "{server_line:?}"
    );
    assert_unchanged(&before, &during, "during the Cursor CLI session");
    assert_unchanged(
        &before,
        &fixture.snapshot(),
        "after the Cursor CLI teardown",
    );
}

/// SEC-1022, the Cursor CLI: a launch with a session-owned home, whose MCP
/// server delivery merges into that home's `~/.cursor/mcp.json`, in a
/// workspace that has a repository's tracked `.cursor/mcp.json` too: the
/// prepared command carries no `--approve-mcps`, and the workspace's file is
/// byte for byte unchanged.
#[tokio::test]
#[serial_test::serial(env)]
async fn cursor_cli_session_home_servers_beside_a_workspace_mcp_json_pass_no_approve_mcps() {
    let mut log = TestLog::new(
        "cursor_cli_session_home_servers_beside_a_workspace_mcp_json_pass_no_approve_mcps",
    );
    let fixture = Fixture::new();
    let _home = EnvVar::set("_AH_TEST_HOME", &fixture.users_home);
    let _quiet = quiet_cursor_environment();
    fixture.write(&fixture.workspace.join(".cursor/mcp.json"), OWN_MCP_JSON);
    fixture.track(".cursor/mcp.json");
    let before = fixture.snapshot();

    let (config, home) = cli_managed_config(&fixture);
    let context = fixture.context(home);
    let (plan, during) =
        assert_cli_launch_passes_no_approve_mcps(&context, config, &fixture, &mut log).await;

    let server_line = line(&plan, "mcp-server", "lighthouse");
    assert_eq!(
        server_line.result,
        ReportResult::Delivered,
        "{server_line:?}"
    );
    let home_file = fixture.launch_home.join(".cursor/mcp.json");
    assert!(
        during.contains_key(&home_file),
        "delivered under the session's home: {:#?}",
        during.keys().collect::<Vec<_>>()
    );
    assert_eq!(
        during.get(&fixture.workspace.join(".cursor/mcp.json")),
        Some(&OWN_MCP_JSON.as_bytes().to_vec()),
        "the workspace's file during the session"
    );
    assert_unchanged(
        &before,
        &fixture.snapshot(),
        "after the Cursor CLI teardown",
    );
}

/// A stdio MCP server `name` running `command`, with `env` for its
/// environment.
fn named_server(name: &str, command: &str, env: &[(&str, &str)]) -> McpServerConfig {
    McpServerConfig {
        name: name.to_string(),
        command: Some(command.to_string()),
        env: (!env.is_empty())
            .then(|| env.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()),
        ..server()
    }
}

/// One Cursor CLI session on the fixture's session-owned home (rule 2),
/// with its own session directory, planned for `servers`. Nothing is
/// launched: these sessions only plan, deliver and tear down.
fn home_session(
    fixture: &Fixture,
    session: &str,
    servers: Vec<McpServerConfig>,
) -> (DeliveryContext, AgentConfigPlan) {
    let context = DeliveryContext {
        session_dir: fixture.base.join(session),
        ..fixture.context(AgentHome::Managed(fixture.launch_home.clone()))
    };
    let config = AgentLaunchConfig::new(&fixture.launch_home)
        .working_dir(&fixture.workspace)
        .interactive(false)
        .copy_credentials(false)
        .mcp_servers(servers);
    let plan = plan_launch(AgentSoftware::CursorCli, &context, &config);
    (context, plan)
}

/// The `mcpServers` table of the session-owned home's `~/.cursor/mcp.json`
/// (`null` when the file or the table is absent).
fn home_servers(fixture: &Fixture) -> serde_json::Value {
    fs::read(fixture.launch_home.join(".cursor/mcp.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .map(|document| document["mcpServers"].clone())
        .unwrap_or(serde_json::Value::Null)
}

/// Two sessions on one session-owned home. Session 1 delivers
/// server `s`. Session 2 asks for `s` with other settings: it is
/// `location-occupied`, and session 1's entry stays exactly as session 1
/// wrote it; session 2's other server is delivered beside it. Session 1's
/// teardown removes `s` and leaves session 2's server, which session 2's
/// own teardown then removes.
#[test]
fn a_second_session_asking_for_a_server_another_session_wrote_gets_location_occupied() {
    let mut log = TestLog::new(
        "a_second_session_asking_for_a_server_another_session_wrote_gets_location_occupied",
    );
    let fixture = Fixture::new();
    let (_first_context, first) = home_session(
        &fixture,
        "session-1",
        vec![named_server("s", "first-mcp", &[("MODE", "one")])],
    );
    log.record("session 1 report", &first.report.lines);
    assert_eq!(
        line(&first, "mcp-server", "s").result,
        ReportResult::Delivered
    );
    let mut first_delivered = first.deliver().expect("session 1 delivers");
    let first_entry = home_servers(&fixture)["s"].clone();
    assert_eq!(first_entry["command"], "first-mcp", "{first_entry:#}");

    let (_second_context, second) = home_session(
        &fixture,
        "session-2",
        vec![
            named_server("s", "second-mcp", &[("MODE", "two")]),
            named_server("own", "own-mcp", &[]),
        ],
    );
    log.record("session 2 report", &second.report.lines);
    let occupied = line(&second, "mcp-server", "s");
    assert_eq!(occupied.result, ReportResult::Unsupported, "{occupied:?}");
    assert!(
        occupied.detail.starts_with("location-occupied"),
        "{occupied:?}"
    );
    assert_eq!(
        line(&second, "mcp-server", "own").result,
        ReportResult::Delivered
    );
    let mut second_delivered = second.deliver().expect("session 2 delivers");
    let during = home_servers(&fixture);
    log.record("during both sessions", &during);
    assert_eq!(during["s"], first_entry, "session 1's entry is unchanged");
    assert_eq!(during["own"]["command"], "own-mcp");

    let errors = first_delivered.teardown();
    assert!(errors.is_empty(), "session 1 teardown: {errors:?}");
    let after_first = home_servers(&fixture);
    log.record("after session 1's teardown", &after_first);
    assert!(after_first.get("s").is_none(), "{after_first:#}");
    assert_eq!(after_first["own"]["command"], "own-mcp", "{after_first:#}");

    let errors = second_delivered.teardown();
    assert!(errors.is_empty(), "session 2 teardown: {errors:?}");
    let after = home_servers(&fixture);
    assert!(
        after.get("own").is_none() && after.get("s").is_none(),
        "{after:#}"
    );
}

/// An entry of the launch server's name that is already in the
/// session-owned home's `~/.cursor/mcp.json`, with other settings, is
/// reported `location-occupied`, and the whole home is byte for byte
/// unchanged through delivery and teardown.
#[test]
fn an_existing_same_name_server_with_other_settings_is_left_byte_for_byte() {
    let mut log =
        TestLog::new("an_existing_same_name_server_with_other_settings_is_left_byte_for_byte");
    let fixture = Fixture::new();
    fixture.write(
        &fixture.launch_home.join(".cursor/mcp.json"),
        "{\"mcpServers\": {\"lighthouse\":\n  {\"command\": \"lighthouse-mcp\", \"env\": {\"TOKEN\": \"theirs\"}}}}\n",
    );
    let before = fixture.snapshot();
    let (_context, plan) = home_session(&fixture, "session-1", vec![server()]);
    log.record("report", &plan.report.lines);
    let server_line = line(&plan, "mcp-server", "lighthouse");
    assert_eq!(
        server_line.result,
        ReportResult::Unsupported,
        "{server_line:?}"
    );
    assert!(
        server_line.detail.starts_with("location-occupied"),
        "{server_line:?}"
    );

    let mut delivered = plan.deliver().expect("deliver");
    assert_unchanged(&before, &fixture.snapshot(), "during the session");
    let errors = delivered.teardown();
    assert!(errors.is_empty(), "teardown: {errors:?}");
    assert_unchanged(&before, &fixture.snapshot(), "after teardown");
}

/// An entry the session wrote that something else changed during
/// the session is left at teardown, as it was changed, and teardown reports
/// it; the session's unchanged entry is removed.
#[test]
fn a_server_changed_after_delivery_is_left_at_teardown_and_reported() {
    let mut log = TestLog::new("a_server_changed_after_delivery_is_left_at_teardown_and_reported");
    let fixture = Fixture::new();
    let (_context, plan) = home_session(
        &fixture,
        "session-1",
        vec![server(), named_server("kept", "kept-mcp", &[])],
    );
    let mut delivered = plan.deliver().expect("deliver");
    let home_file = fixture.launch_home.join(".cursor/mcp.json");
    let mut document: serde_json::Value =
        serde_json::from_slice(&fs::read(&home_file).unwrap()).unwrap();
    document["mcpServers"]["lighthouse"]["args"] = serde_json::json!(["--changed"]);
    fs::write(&home_file, serde_json::to_vec_pretty(&document).unwrap()).unwrap();

    let errors = delivered.teardown();
    log.record("teardown", &errors);
    assert!(
        errors.iter().any(|error| {
            let text = error.to_string();
            text.contains("lighthouse") && text.contains("changed after delivery wrote")
        }),
        "{errors:?}"
    );
    let after = home_servers(&fixture);
    log.record("after teardown", &after);
    assert_eq!(
        after["lighthouse"]["args"],
        serde_json::json!(["--changed"]),
        "{after:#}"
    );
    assert!(after.get("kept").is_none(), "{after:#}");
}

/// How many times the two sessions below start and end together.
#[cfg(unix)]
const TOGETHER_ROUNDS: usize = 200;

/// Two sessions with different servers on one session-owned home,
/// in two threads that deliver together and tear down together, round
/// after round. While both run, the file has both servers; after both
/// teardowns, it has neither: each delivery and each teardown keeps the
/// other session's entry, because each holds the directory's lock from its
/// read to its replace. Unix only: elsewhere the directory lock is not
/// taken (`beneath::Dir::lock`).
#[cfg(unix)]
#[test]
fn sessions_starting_and_ending_together_keep_each_others_servers() {
    let mut log = TestLog::new("sessions_starting_and_ending_together_keep_each_others_servers");
    let fixture = Fixture::new();
    // `~/.cursor` is the home's own, so no session removes it.
    fs::create_dir_all(fixture.launch_home.join(".cursor")).unwrap();
    let names = ["alpha", "beta"];
    let plans: Vec<AgentConfigPlan> = names
        .iter()
        .map(|name| {
            let (_context, plan) = home_session(
                &fixture,
                &format!("session-{name}"),
                vec![named_server(name, &format!("{name}-mcp"), &[])],
            );
            assert_eq!(
                line(&plan, "mcp-server", name).result,
                ReportResult::Delivered
            );
            plan
        })
        .collect();
    let together = std::sync::Barrier::new(names.len());
    let failures = std::sync::Mutex::new(Vec::<String>::new());
    std::thread::scope(|scope| {
        for plan in &plans {
            let (together, failures, fixture) = (&together, &failures, &fixture);
            scope.spawn(move || {
                for round in 0..TOGETHER_ROUNDS {
                    together.wait();
                    let delivered = plan.deliver();
                    together.wait();
                    let during = home_servers(fixture);
                    if names.iter().any(|name| during.get(name).is_none()) {
                        failures.lock().unwrap().push(format!("round {round}: {during}"));
                    }
                    together.wait();
                    match delivered {
                        Ok(mut delivered) => {
                            let errors = delivered.teardown();
                            if !errors.is_empty() {
                                failures.lock().unwrap().push(format!("round {round}: {errors:?}"));
                            }
                        }
                        Err(error) => {
                            failures.lock().unwrap().push(format!("round {round}: {error}"))
                        }
                    }
                    together.wait();
                    let after = home_servers(fixture);
                    if names.iter().any(|name| after.get(name).is_some()) {
                        failures.lock().unwrap().push(format!("round {round} after: {after}"));
                    }
                }
            });
        }
    });
    let failures = failures.into_inner().unwrap();
    log.record("failures", &failures);
    assert!(
        failures.is_empty(),
        "{} failures: {:?}",
        failures.len(),
        failures.first()
    );
}
