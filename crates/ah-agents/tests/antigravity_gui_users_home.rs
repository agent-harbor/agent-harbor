// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SEC-915: the Antigravity GUI launcher writes nothing in the user's own
//! `~/.gemini`, and a production launch delivers by Shared Agent
//! Configuration delivery rule 3 (the workspace, excluded from git, torn down
//! at the end).
//!
//! Each test builds a stand-in for the user's real home (a temporary
//! directory with the application's own state in its `~/.gemini`: a project
//! registry, `projects.json`, the user's `mcp_config.json`, a user-level
//! skill and a log), takes a byte-for-byte snapshot of it (every file's
//! bytes, every entry's kind, size, permissions and modification time,
//! directories included), runs a launch's preparation and its teardown with
//! that directory as the user's home, and compares the snapshot afterwards.
//!
//! What runs for real: the agent-config resolver, the delivery planner, the
//! delivery and its teardown (`ah_agents::agent_config`), and the launcher's
//! own `AntigravityGuiAgent::prepare_launch`, against real temporary git
//! workspaces. Three stand-ins replace what a test cannot run, as the other
//! Antigravity GUI launcher tests do (`antigravity_gui.rs`):
//! - the running application and its language server: the launcher's own
//!   test switch `AH_TEST_ANTIGRAVITY_MOCK` makes discovery answer a fixed
//!   handshake instead of scanning the host's processes and logs, and
//!   `ensure_running` start nothing. The real application cannot be used:
//!   it would be the user's own, on the user's own home, which is exactly
//!   what these tests must not touch, and a test never launches it;
//! - `agy agentapi`: a fake (`fake_agent_cli`, named by `AH_AGENTAPI_PATH`)
//!   that answers a conversation id and logs the arguments and the project
//!   id it was given, so a test can see which project a launch used and
//!   whether the launch got that far;
//! - the language server's Connect API, at the address the discovery
//!   stand-in answers (`ANTIGRAVITY_LS_ADDRESS`): a loopback HTTP server
//!   ([`StandInLanguageServer`]) that records every request (its method
//!   path, its CSRF header and its JSON body) and, for `CreateProject`,
//!   does what the application does: it writes the project's file into the
//!   stand-in user's `~/.gemini/config/projects`. The real language server
//!   cannot be used for the same reason as the real application (it runs
//!   on the user's own home and would change the user's own registry), and
//!   the property under test is exactly what Agent Harbor sends it and
//!   what Agent Harbor itself writes, which the recording shows.
//!
//! All three are selected through process-wide environment variables, so
//! the tests here are serialised (`serial_test`).

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use ah_agents::AgentExecutor;
use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext, DeliveryRule};
use ah_agents::agent_config::report::ReportResult;
use ah_agents::agent_config::{AgentConfigInputs, AgentConfigPlan, TargetAgent, plan};
use ah_agents::antigravity_gui::{AntigravityGuiAgent, MissingProject, create_project_request};
use ah_agents::fake_agent_cli::{FakeAgentCli, FakeAppendLog, FakeLogValue};
use ah_agents::mcp_config::{McpServerConfig, McpTransportType};
use ah_config_types::agent_config::{AgentConfigResolution, NoConsent, resolve_agent_config};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use ah_process_output::ReliableOutput as _;
use ah_scenario_format::agent_question::config_facet::ANTIGRAVITY_GUI_RULES_VERSION;

/// The project the user's application already has for the mapped workspace.
const USERS_PROJECT_ID: &str = "0f0e0d0c-0b0a-4909-8807-060504030201";
/// The conversation id the fake agentapi answers.
const CONVERSATION_ID: &str = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
/// The id of the project the stand-in application creates on `CreateProject`.
const APP_CREATED_PROJECT_ID: &str = "11112222-3333-4444-8555-666677778888";
/// The CSRF token the discovery stand-in answers.
const DISCOVERED_CSRF_TOKEN: &str = "mock-csrf-token";

/// One request the stand-in language server received.
#[derive(Clone, Debug)]
struct Recorded {
    path: String,
    csrf: Option<String>,
    body: serde_json::Value,
}

/// The id of the second project the stand-in application creates under
/// [`Creates::TwoProjects`].
const APP_CREATED_SECOND_ID: &str = "99998888-7777-4666-8555-444433332222";

/// What the stand-in application registers on `CreateProject`.
#[derive(Clone, Copy, Debug)]
enum Creates {
    /// One project whose one folder is the folder the request names, as the
    /// application does.
    TheFolder,
    /// One project with the requested folder and another folder.
    WithAnotherFolder,
    /// Two projects, each with exactly the requested folder.
    TwoProjects,
    /// Nothing.
    Nothing,
}

/// The stand-in for the application's language server (module
/// documentation): it records every request and, on `CreateProject`,
/// writes the project file the application would write, under the
/// stand-in user's `~/.gemini/config/projects` ([`Creates::TheFolder`]),
/// or, for the tests of a registry that holds no single project of exactly
/// the folder afterwards, what [`Creates`] says.
struct StandInLanguageServer {
    addr: std::net::SocketAddr,
    requests: std::sync::Arc<std::sync::Mutex<Vec<Recorded>>>,
    task: tokio::task::JoinHandle<()>,
}

/// A project file of the stand-in registry, in the application's form:
/// `folders` are its resources' `folderUri`s.
fn project_json(id: &str, folders: &[serde_json::Value]) -> String {
    let resources: Vec<serde_json::Value> = folders
        .iter()
        .map(|folder| serde_json::json!({ "folderUri": folder }))
        .collect();
    serde_json::json!({
        "id": id,
        "name": "created by the application",
        "projectResources": { "resources": resources },
    })
    .to_string()
}

impl StandInLanguageServer {
    async fn start(users_home: &Path, creates: Creates) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("address");
        let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let projects = users_home.join(".gemini/config/projects");
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let request = read_request(stream).await;
                let Some((mut stream, request)) = request else {
                    continue;
                };
                if request.path.ends_with("/CreateProject") {
                    // The application's act: it registers the folder the
                    // request names as a project of its own.
                    if let Some(folder) =
                        request.body.pointer("/project/projectResources/resources/0/folderUri")
                    {
                        let file = |id: &str| projects.join(format!("{id}.json"));
                        let folder = folder.clone();
                        match creates {
                            Creates::TheFolder => write(
                                &file(APP_CREATED_PROJECT_ID),
                                &project_json(APP_CREATED_PROJECT_ID, &[folder]),
                            ),
                            Creates::WithAnotherFolder => {
                                let other = format!("{}-other", folder.as_str().unwrap_or(""));
                                write(
                                    &file(APP_CREATED_PROJECT_ID),
                                    &project_json(APP_CREATED_PROJECT_ID, &[folder, other.into()]),
                                );
                            }
                            Creates::TwoProjects => {
                                for id in [APP_CREATED_PROJECT_ID, APP_CREATED_SECOND_ID] {
                                    write(
                                        &file(id),
                                        &project_json(id, std::slice::from_ref(&folder)),
                                    );
                                }
                            }
                            Creates::Nothing => {}
                        }
                    }
                }
                recorded.lock().expect("lock").push(request);
                use tokio::io::AsyncWriteExt as _;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
                          Content-Length: 2\r\nConnection: close\r\n\r\n{}",
                    )
                    .await;
                let _ = stream.shutdown().await;
            }
        });
        Self {
            addr,
            requests,
            task,
        }
    }

    fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().expect("lock").clone()
    }
}

impl Drop for StandInLanguageServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Read one HTTP/1.1 request (its headers, then a `Content-Length` body).
async fn read_request(
    mut stream: tokio::net::TcpStream,
) -> Option<(tokio::net::TcpStream, Recorded)> {
    use tokio::io::AsyncReadExt as _;
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        if let Some(at) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let path = lines.next()?.split(' ').nth(1)?.to_string();
    let mut length = 0_usize;
    let mut csrf = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            match name.trim().to_ascii_lowercase().as_str() {
                "content-length" => length = value.trim().parse().ok()?,
                "x-codeium-csrf-token" => csrf = Some(value.trim().to_string()),
                _ => {}
            }
        }
    }
    while buffer.len() < header_end + length {
        let read = stream.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let body = serde_json::from_slice(&buffer[header_end..header_end + length])
        .unwrap_or(serde_json::Value::Null);
    Some((stream, Recorded { path, csrf, body }))
}

/// A per-test log under the workspace's `target/test-logs/`, as the other
/// ah-agents tests keep theirs; a failure names it.
struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-agents-antigravity-gui-users-home");
        std::fs::create_dir_all(&dir).expect("create the log directory");
        let (file, path) = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(dir)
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
                "SEC-915 test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// One entry of a directory snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    kind: &'static str,
    len: u64,
    mode: u32,
    modified: Option<std::time::SystemTime>,
    /// A file's bytes, a link's target; empty for a directory.
    bytes: Vec<u8>,
}

/// Every entry under `root` (and `root` itself, as `""`), by relative path:
/// the byte-for-byte state a launch must leave as it was.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Entry> {
    fn mode(metadata: &std::fs::Metadata) -> u32 {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            metadata.permissions().mode()
        }
        #[cfg(not(unix))]
        {
            u32::from(metadata.permissions().readonly())
        }
    }
    fn visit(root: &Path, path: &Path, out: &mut BTreeMap<PathBuf, Entry>) {
        let metadata = std::fs::symlink_metadata(path).expect("stat");
        let relative = path.strip_prefix(root).expect("under the root").to_path_buf();
        let (kind, bytes) = if metadata.file_type().is_symlink() {
            (
                "link",
                std::fs::read_link(path)
                    .expect("read link")
                    .to_string_lossy()
                    .into_owned()
                    .into_bytes(),
            )
        } else if metadata.is_dir() {
            ("dir", Vec::new())
        } else {
            ("file", std::fs::read(path).expect("read file"))
        };
        out.insert(
            relative,
            Entry {
                kind,
                len: metadata.len(),
                mode: mode(&metadata),
                modified: metadata.modified().ok(),
                bytes,
            },
        );
        if kind == "dir" {
            for entry in std::fs::read_dir(path).expect("list") {
                visit(root, &entry.expect("entry").path(), out);
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(root, root, &mut out);
    out
}

/// The paths whose entries differ between two snapshots (added, removed or
/// changed), for the failure message.
fn differences(before: &BTreeMap<PathBuf, Entry>, after: &BTreeMap<PathBuf, Entry>) -> Vec<String> {
    let mut paths: Vec<&PathBuf> = before.keys().chain(after.keys()).collect();
    paths.sort();
    paths.dedup();
    paths
        .into_iter()
        .filter_map(|path| match (before.get(path), after.get(path)) {
            (Some(a), Some(b)) if a == b => None,
            (Some(_), Some(_)) => Some(format!("changed: {}", path.display())),
            (Some(_), None) => Some(format!("removed: {}", path.display())),
            (None, _) => Some(format!("added: {}", path.display())),
        })
        .collect()
}

fn git_ok(dir: &Path, args: &[&str]) {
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

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("create the parent");
    std::fs::write(path, text).expect("write");
}

/// A temporary world: the user's home (a stand-in), the home an isolated
/// launch would name (Agent Harbor-managed), and two git workspaces, one the
/// user's application has a project for and one it has none for.
struct World {
    _root: tempfile::TempDir,
    base: PathBuf,
    users_home: PathBuf,
    managed_home: PathBuf,
    mapped: PathBuf,
    unmapped: PathBuf,
    agentapi_log: PathBuf,
}

impl World {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let base = root.path().canonicalize().expect("canonical tempdir");
        let users_home = base.join("users-home");
        let managed_home = base.join("managed-home");
        let mapped = base.join("branches/mapped/repo");
        let unmapped = base.join("branches/unmapped/repo");
        for workspace in [&mapped, &unmapped] {
            write(&workspace.join("README.md"), "tracked\n");
            git_ok(workspace, &["init", "-q"]);
            git_ok(workspace, &["add", "-A"]);
            git_ok(workspace, &["commit", "-q", "-m", "init"]);
        }
        std::fs::create_dir_all(&managed_home).unwrap();

        // The user's own application state, as Antigravity keeps it.
        let gemini = users_home.join(".gemini");
        let folder_uri = url::Url::from_directory_path(&mapped).unwrap();
        write(
            &gemini.join(format!("config/projects/{USERS_PROJECT_ID}.json")),
            &serde_json::json!({
                "id": USERS_PROJECT_ID,
                "name": "repo",
                "projectResources": {
                    "resources": [ { "folderUri": folder_uri.as_str().trim_end_matches('/') } ]
                },
            })
            .to_string(),
        );
        write(
            &gemini.join("projects.json"),
            &serde_json::json!({ "projects": { mapped.display().to_string(): "repo" } })
                .to_string(),
        );
        write(
            &gemini.join("config/mcp_config.json"),
            r#"{"mcpServers":{"users-own":{"command":"users-own-server"}}}"#,
        );
        write(
            &gemini.join("config/skills/users-skill/SKILL.md"),
            "---\nname: users-skill\ndescription: the user's own\n---\nmine\n",
        );
        write(
            &users_home.join("Library/Logs/Antigravity/language_server.log"),
            "Starting language server process with pid 12345\n",
        );

        // The stand-ins (module documentation).
        let agentapi_log = base.join("agentapi.log");
        std::fs::create_dir_all(base.join("bin")).unwrap();
        let agentapi = ah_agents::fake_agent_cli::install(
            Path::new(env!("CARGO_BIN_EXE_fake_agent_cli")),
            &base.join("bin"),
            "agentapi",
            &FakeAgentCli {
                append_log: Some(FakeAppendLog::new(
                    agentapi_log.clone(),
                    vec![
                        ("ARGS", FakeLogValue::Argv),
                        (
                            "PROJECT",
                            FakeLogValue::Env("ANTIGRAVITY_PROJECT_ID".to_string()),
                        ),
                    ],
                )),
                stdout: format!(r#"{{"conversationId": "{CONVERSATION_ID}"}}"#),
                ..FakeAgentCli::default()
            },
        )
        .expect("install the fake agentapi");
        // SAFETY: the tests of this file are serialised (`serial_test`), and
        // nothing else in the process reads these variables while one runs.
        unsafe {
            std::env::set_var("AH_TEST_ANTIGRAVITY_MOCK", "1");
            std::env::set_var("ANTIGRAVITY_LS_ADDRESS", "127.0.0.1:9");
            std::env::set_var("AH_AGENTAPI_PATH", &agentapi);
        }
        Self {
            _root: root,
            base,
            users_home,
            managed_home,
            mapped,
            unmapped,
            agentapi_log,
        }
    }

    /// The launcher as production builds it, on the (stand-in) user's home.
    fn launcher(&self) -> AntigravityGuiAgent {
        AntigravityGuiAgent::new(&self.users_home)
    }

    /// The launch configuration `ah antigravity --home-isolation host`
    /// builds: the user's own home as the launch's home, the worst case.
    fn launch_config(&self, workspace: &Path) -> ah_agents::AgentLaunchConfig {
        ah_agents::AgentLaunchConfig::new(&self.users_home)
            .working_dir(workspace)
            .interactive(false)
            .prompt("do X")
    }

    /// Plan an `ah antigravity` launch into `workspace` for the release the
    /// application's commands and rules (of every trigger) were measured on,
    /// with the delivery context the launcher decides
    /// (`delivery::launch_home`: an isolated launch whose application is
    /// still the user's own).
    fn plan(&self, toml_text: &str, workspace: &Path) -> AgentConfigPlan {
        let home = ah_agents::agent_config::delivery::launch_home(
            AgentSoftware::Antigravity,
            true,
            self.managed_home.clone(),
            Some(self.users_home.clone()),
        );
        assert_eq!(
            home,
            AgentHome::Host(self.users_home.clone()),
            "the Antigravity GUI runs with the user's home: rule 2 is never used"
        );
        let context = DeliveryContext {
            session_dir: self.base.join("session"),
            home,
            workspace: workspace.to_path_buf(),
            first_turn: true,
        };
        let resolution = resolve_user(toml_text);
        let inputs = AgentConfigInputs {
            resolution: &resolution,
            extensions: Vec::new(),
            consent: &NoConsent,
            hook_runtime: Default::default(),
        };
        plan(
            &inputs,
            &TargetAgent::new(
                AgentSoftware::Antigravity,
                Some(ANTIGRAVITY_GUI_RULES_VERSION.to_string()),
            ),
            &context,
        )
    }

    /// Start the stand-in language server on the stand-in user's home and
    /// point discovery at it.
    async fn language_server(&self) -> StandInLanguageServer {
        self.language_server_creating(Creates::TheFolder).await
    }

    /// As [`Self::language_server`], with a stand-in application that
    /// registers what `creates` says on `CreateProject`.
    async fn language_server_creating(&self, creates: Creates) -> StandInLanguageServer {
        let server = StandInLanguageServer::start(&self.users_home, creates).await;
        // SAFETY: as in `World::new`.
        unsafe {
            std::env::set_var("ANTIGRAVITY_LS_ADDRESS", server.addr.to_string());
        }
        server
    }

    fn agentapi_calls(&self) -> String {
        std::fs::read_to_string(&self.agentapi_log).unwrap_or_default()
    }

    /// Write a project file `<file>.json` into the stand-in user's registry
    /// (`~/.gemini/config/projects`), as the application keeps it, with
    /// `folder_uris` as its resources' `folderUri`s: the registry a test
    /// then launches against, on disk.
    fn register(&self, file: &str, id: &str, folder_uris: &[serde_json::Value]) {
        write(
            &self.users_home.join(format!(".gemini/config/projects/{file}.json")),
            &project_json(id, folder_uris),
        );
    }

    /// Remove a project file `register` wrote.
    fn unregister(&self, file: &str) {
        std::fs::remove_file(self.users_home.join(format!(".gemini/config/projects/{file}.json")))
            .expect("remove the project file");
    }

    /// Prepare a launch into `workspace` with `launcher`: the project its
    /// conversation was created in, or the refusal. A refused launch must
    /// not have reached `agentapi`.
    async fn launch_project(
        &self,
        log: &mut TestLog,
        launcher: &AntigravityGuiAgent,
        workspace: &Path,
    ) -> Result<String, String> {
        let calls_before = self.agentapi_calls().len();
        let launch = launcher.prepare_launch(self.launch_config(workspace)).await;
        let calls = self.agentapi_calls();
        let new_calls = &calls[calls_before..];
        let answer = match launch {
            Ok(_) => Ok(new_calls
                .lines()
                .find_map(|line| line.strip_prefix("PROJECT: "))
                .unwrap_or_else(|| panic!("prepared without a conversation: {new_calls}"))
                .to_string()),
            Err(refusal) => {
                assert!(
                    new_calls.is_empty(),
                    "a refused launch did not reach the application: {new_calls}"
                );
                Err(refusal.to_string())
            }
        };
        log.record(&format!("launch into {}", workspace.display()), &answer);
        answer
    }
}

/// `folder` as the application spells a project's folder: a percent-encoded
/// `file://` URL without a trailing slash.
fn folder_uri(folder: &Path) -> serde_json::Value {
    let uri = url::Url::from_directory_path(folder).expect("an absolute folder");
    uri.as_str().trim_end_matches('/').into()
}

impl Drop for World {
    fn drop(&mut self) {
        // SAFETY: as in `World::new`.
        unsafe {
            std::env::remove_var("AH_TEST_ANTIGRAVITY_MOCK");
            std::env::remove_var("ANTIGRAVITY_LS_ADDRESS");
            std::env::remove_var("AH_AGENTAPI_PATH");
        }
    }
}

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

/// A command and a rule for each `apply` value.
const COMMANDS_AND_RULES: &str = r#"
[agent-config.commands.sec915review]
description = "Review a file"
prompt = "Review the file the user names. SEC915-COMMAND-MARKER"

[agent-config.rules.always-rule]
text = "SEC915-RULE-ALWAYS"

[agent-config.rules.paths-rule]
text = "SEC915-RULE-PATHS"
apply = "paths"
paths = ["**/*.rs"]

[agent-config.rules.decision-rule]
text = "SEC915-RULE-DECISION"
apply = "model-decision"
description = "Migrations"

[agent-config.rules.manual-rule]
text = "SEC915-RULE-MANUAL"
apply = "manual"
description = "Release checklist"
"#;

/// A required MCP server of the configuration section.
const REQUIRED_MCP_SERVER: &str = r#"
[agent-config.mcp-servers.issues]
type = "http"
url = "https://issues.example.com/mcp"
required = true
"#;

fn stdio_server() -> McpServerConfig {
    McpServerConfig {
        name: "sec915-server".to_string(),
        transport_type: McpTransportType::Stdio,
        command: Some("sec915-mcp-server".to_string()),
        args: Some(vec!["--stdio".to_string()]),
        url: None,
        env: None,
        headers: None,
        timeout: None,
        tools: None,
    }
}

/// SEC-915: a production launch with commands and rules delivers them by
/// rule 3 into the workspace, uses the project the user's application
/// already has for it, and leaves the user's ~/.gemini (and the rest of the
/// home) byte for byte as it was across the launch's preparation and its
/// teardown.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_antigravity_launch_with_commands_and_rules_leaves_the_users_home_untouched() {
    let mut log = TestLog::new("antigravity_commands_and_rules_users_home");
    let world = World::new();
    let before = snapshot(&world.users_home);

    let planned = world.plan(COMMANDS_AND_RULES, &world.mapped);
    log.record("report", &planned.report);
    for (kind, name) in [
        ("command", "sec915review"),
        ("rule", "always-rule"),
        ("rule", "paths-rule"),
        ("rule", "decision-rule"),
        ("rule", "manual-rule"),
    ] {
        let line = planned
            .report
            .lines
            .iter()
            .find(|line| line.kind == kind && line.name == name)
            .unwrap_or_else(|| panic!("a line for {kind} {name}"));
        assert_eq!(line.result, ReportResult::Delivered, "{line:?}");
    }
    assert!(!planned.delivery.files.is_empty());
    for file in &planned.delivery.files {
        assert_eq!(file.rule, DeliveryRule::Workspace, "{file:?}");
        assert!(file.path.starts_with(&world.mapped), "{file:?}");
    }

    let mut delivered = planned.deliver().expect("deliver");
    for file in &planned.delivery.files {
        assert!(file.path.is_file(), "delivered: {}", file.path.display());
    }
    let launch = world.launcher().prepare_launch(world.launch_config(&world.mapped)).await;
    log.record(
        "prepare_launch",
        launch.as_ref().map(|_| ()).map_err(|e| e.to_string()),
    );
    let calls = world.agentapi_calls();
    log.record("agentapi calls", &calls);
    let errors = delivered.teardown();
    assert!(errors.is_empty(), "teardown: {errors:?}");

    let after = snapshot(&world.users_home);
    assert_eq!(
        differences(&before, &after),
        Vec::<String>::new(),
        "SEC-915: the user's home is byte for byte as it was"
    );
    launch.expect("the launch is prepared");
    assert!(
        calls.contains(&format!("PROJECT: {USERS_PROJECT_ID}")),
        "the conversation is created in the user's existing project: {calls}"
    );
    for file in &planned.delivery.files {
        assert!(!file.path.exists(), "torn down: {}", file.path.display());
    }
}

/// SEC-915: a launch given MCP servers delivers none of them. The servers of
/// the launch configuration refuse the launch before the application is
/// reached (each is `unsupported`, `no-session-private-location`), a
/// required server of the configuration section is reported that way and
/// fails the launch, and the user's `~/.gemini/config/mcp_config.json`, like
/// the rest of the home, is byte for byte as it was.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_antigravity_launch_with_mcp_servers_leaves_the_users_home_untouched() {
    let mut log = TestLog::new("antigravity_mcp_servers_users_home");
    let world = World::new();
    let before = snapshot(&world.users_home);

    let planned = world.plan(REQUIRED_MCP_SERVER, &world.mapped);
    log.record("report", &planned.report);
    let mut delivered = planned.deliver().expect("deliver");
    let launch = world
        .launcher()
        .prepare_launch(world.launch_config(&world.mapped).mcp_servers(vec![stdio_server()]))
        .await;
    log.record(
        "prepare_launch",
        launch.as_ref().map(|_| ()).map_err(|e| e.to_string()),
    );
    let calls = world.agentapi_calls();
    log.record("agentapi calls", &calls);
    let errors = delivered.teardown();
    assert!(errors.is_empty(), "teardown: {errors:?}");

    let after = snapshot(&world.users_home);
    assert_eq!(
        differences(&before, &after),
        Vec::<String>::new(),
        "SEC-915: the user's home is byte for byte as it was"
    );
    let refusal = launch.expect_err("a launch with MCP servers is refused").to_string();
    assert!(
        refusal.contains("no-session-private-location") && refusal.contains("sec915-server"),
        "{refusal}"
    );
    assert!(calls.is_empty(), "the application was not reached: {calls}");

    let line = planned
        .report
        .lines
        .iter()
        .find(|line| line.kind == "mcp-server" && line.name == "issues")
        .expect("the MCP server's line");
    assert_eq!(line.result, ReportResult::Unsupported, "{line:?}");
    assert!(
        line.detail.starts_with("no-session-private-location"),
        "{line:?}"
    );
    assert!(
        planned.report.launch_failures().iter().any(|failed| failed.name == "issues"),
        "a required MCP server fails the launch: {:?}",
        planned.report
    );
    assert!(
        planned.delivery.files.is_empty(),
        "{:?}",
        planned.delivery.files
    );
}

/// SEC-915: a launch into a folder the user's application has no project for
/// registers none in the user's ~/.gemini (the old launcher created
/// `config/projects/<id>.json` and rewrote `projects.json`): by default it is
/// refused, naming the remedy, without asking the application for a project
/// or reaching it at all, and the home is byte for byte as it was.
#[tokio::test]
#[serial_test::serial(env)]
async fn an_antigravity_launch_into_a_folder_without_a_project_registers_none() {
    let mut log = TestLog::new("antigravity_unmapped_users_home");
    let world = World::new();
    let server = world.language_server().await;
    let before = snapshot(&world.users_home);

    let planned = world.plan(COMMANDS_AND_RULES, &world.unmapped);
    let mut delivered = planned.deliver().expect("deliver");
    let launch = world.launcher().prepare_launch(world.launch_config(&world.unmapped)).await;
    log.record(
        "prepare_launch",
        launch.as_ref().map(|_| ()).map_err(|e| e.to_string()),
    );
    let calls = world.agentapi_calls();
    log.record("agentapi calls", &calls);
    let errors = delivered.teardown();
    assert!(errors.is_empty(), "teardown: {errors:?}");

    let after = snapshot(&world.users_home);
    assert_eq!(
        differences(&before, &after),
        Vec::<String>::new(),
        "SEC-915: the user's home is byte for byte as it was"
    );
    let refusal = launch.expect_err("no project, no launch").to_string();
    assert!(
        refusal.contains("has no project for") && refusal.contains("as a project"),
        "{refusal}"
    );
    assert!(calls.is_empty(), "the application was not reached: {calls}");
    let requests = server.requests();
    log.record("language-server requests", &requests);
    assert!(
        requests.is_empty(),
        "the default policy asks the language server for nothing: {requests:?}"
    );
}

/// The `CreateProject` body for `folder`, exactly: the one folder, as the
/// application spells it, and no other field.
fn only_the_folder(folder: &Path) -> serde_json::Value {
    let uri = url::Url::from_directory_path(folder).expect("an absolute folder");
    serde_json::json!({
        "project": {
            "projectResources": {
                "resources": [ { "folderUri": uri.as_str().trim_end_matches('/') } ]
            }
        }
    })
}

/// SEC-915, open question 12's option (b), not the default: the request a
/// launch asking the application for a project would send names the launch
/// folder and sets no other field (no id, name, settings, permission grants,
/// backend or files), and a path that names no folder is never sent.
#[test]
fn the_create_project_request_carries_only_the_launch_folder() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("a folder/with spaces");
    assert_eq!(
        create_project_request(&folder),
        Some(only_the_folder(&folder))
    );
    assert_eq!(create_project_request(Path::new("relative/folder")), None);
}

/// SEC-915, open question 12's option (b) (`MissingProject::AskApplication`,
/// never the default): a launch into a folder without a project asks the
/// application's own language server, at the discovered address with the
/// discovered CSRF token, to create one with exactly the launch folder and
/// nothing else, and uses the project the application made. Agent Harbor
/// writes nothing in the user's ~/.gemini: across the launch's preparation
/// and teardown, everything in the home is byte for byte as it was except
/// the one project file the (stand-in) application wrote, and the listing
/// of the directory it wrote it in.
#[tokio::test]
#[serial_test::serial(env)]
async fn asking_the_application_for_a_project_changes_only_the_project_it_creates() {
    let mut log = TestLog::new("antigravity_ask_application_users_home");
    let world = World::new();
    let server = world.language_server().await;
    let before = snapshot(&world.users_home);

    let planned = world.plan(COMMANDS_AND_RULES, &world.unmapped);
    let mut delivered = planned.deliver().expect("deliver");
    let launch = world
        .launcher()
        .with_missing_project(MissingProject::AskApplication)
        .prepare_launch(world.launch_config(&world.unmapped))
        .await;
    log.record(
        "prepare_launch",
        launch.as_ref().map(|_| ()).map_err(|e| e.to_string()),
    );
    let calls = world.agentapi_calls();
    log.record("agentapi calls", &calls);
    let requests = server.requests();
    log.record("language-server requests", &requests);
    let errors = delivered.teardown();
    assert!(errors.is_empty(), "teardown: {errors:?}");

    // The application's one project file, and the directory it was added to
    // (whose modification time and, on some file systems, size follow its
    // listing), are the only entries that may differ.
    let mut after = snapshot(&world.users_home);
    let created = PathBuf::from(format!(
        ".gemini/config/projects/{APP_CREATED_PROJECT_ID}.json"
    ));
    let created_entry = after.remove(&created);
    let projects_dir = PathBuf::from(".gemini/config/projects");
    if let (Some(was), Some(is)) = (before.get(&projects_dir), after.get_mut(&projects_dir)) {
        assert_eq!(
            (was.kind, was.mode),
            (is.kind, is.mode),
            "the projects directory"
        );
        is.modified = was.modified;
        is.len = was.len;
    }
    assert_eq!(
        differences(&before, &after),
        Vec::<String>::new(),
        "SEC-915: only the application's own project file is new in the user's home"
    );
    assert!(
        created_entry.is_some(),
        "the stand-in application created the project"
    );

    launch.expect("the launch is prepared");
    assert!(
        calls.contains(&format!("PROJECT: {APP_CREATED_PROJECT_ID}")),
        "the conversation is created in the project the application made: {calls}"
    );
    assert_eq!(requests.len(), 1, "one request: {requests:?}");
    let request = &requests[0];
    assert_eq!(
        request.path,
        "/exa.language_server_pb.LanguageServerService/CreateProject"
    );
    assert_eq!(request.csrf.as_deref(), Some(DISCOVERED_CSRF_TOKEN));
    assert_eq!(
        request.body,
        only_the_folder(&world.unmapped),
        "the request names the launch folder and sets nothing else"
    );
}

/// SEC-915, option (b): the application is asked for nothing when it already
/// has a project for the launch folder, and a launch whose folder is not an
/// absolute path sends no request; only the launch's own folder is ever
/// named, never one of the configuration's or the repository's.
#[tokio::test]
#[serial_test::serial(env)]
async fn asking_the_application_names_no_folder_but_the_launch_folder() {
    let mut log = TestLog::new("antigravity_ask_application_paths");
    let world = World::new();
    let server = world.language_server().await;
    // The repository and the configuration name other folders; none of them
    // may reach the request.
    write(
        &world.unmapped.join(".agents/elsewhere.txt"),
        &world.mapped.display().to_string(),
    );
    let before = snapshot(&world.users_home);

    let launcher = world.launcher().with_missing_project(MissingProject::AskApplication);
    let mapped = launcher.prepare_launch(world.launch_config(&world.mapped)).await;
    log.record(
        "mapped",
        mapped.as_ref().map(|_| ()).map_err(|e| e.to_string()),
    );
    mapped.expect("the existing project is used");
    assert!(
        server.requests().is_empty(),
        "an existing project needs no request: {:?}",
        server.requests()
    );

    let relative = launcher.prepare_launch(world.launch_config(Path::new("relative/repo"))).await;
    log.record(
        "relative",
        relative.as_ref().map(|_| ()).map_err(|e| e.to_string()),
    );
    assert!(relative.is_err(), "a relative folder is refused");
    assert!(
        server.requests().is_empty(),
        "a relative folder is never sent: {:?}",
        server.requests()
    );
    assert_eq!(
        differences(&before, &snapshot(&world.users_home)),
        Vec::<String>::new()
    );

    let unmapped = launcher.prepare_launch(world.launch_config(&world.unmapped)).await;
    log.record(
        "unmapped",
        unmapped.as_ref().map(|_| ()).map_err(|e| e.to_string()),
    );
    unmapped.expect("the application's new project is used");
    let requests = server.requests();
    log.record("language-server requests", &requests);
    let named: Vec<&serde_json::Value> = requests
        .iter()
        .map(|request| &request.body["project"]["projectResources"]["resources"])
        .collect();
    assert_eq!(
        named,
        [&only_the_folder(&world.unmapped)["project"]["projectResources"]["resources"]],
        "only the launch folder is named"
    );
}

/// SEC-915: a project's folder is its `folderUri` decoded once, compared
/// with the workspace folder exactly. A folder literally named `a%20b` does
/// not use the project of the folder `a b` (whose `folderUri` the
/// application spells `.../a%20b`, and 2.2.x spelled verbatim), and `a b`
/// does not use the project of `a%20b` (spelled `.../a%2520b`); each folder
/// still uses its own project, and the home is left as it was.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_folder_named_with_a_percent_sequence_is_not_the_folder_it_decodes_to() {
    let mut log = TestLog::new("antigravity_percent_named_folders");
    let world = World::new();
    let spaced = world.base.join("folders/a b");
    let literal = world.base.join("folders/a%20b");
    for folder in [&spaced, &literal] {
        std::fs::create_dir_all(folder).expect("create the folder");
    }
    let launcher = world.launcher();

    for (id, uri) in [
        ("spaced-project", folder_uri(&spaced)),
        (
            "spaced-verbatim",
            format!("file://{}", spaced.display()).into(),
        ),
    ] {
        world.register("spaced", id, &[uri]);
        let before = snapshot(&world.users_home);
        let refusal = world
            .launch_project(&mut log, &launcher, &literal)
            .await
            .expect_err("the folder `a%20b` does not use the project of `a b`");
        assert!(refusal.contains("has no project for"), "{refusal}");
        assert_eq!(
            world.launch_project(&mut log, &launcher, &spaced).await.as_deref(),
            Ok(id),
            "the folder `a b` uses its own project"
        );
        assert_eq!(
            differences(&before, &snapshot(&world.users_home)),
            Vec::<String>::new()
        );
    }
    world.unregister("spaced");

    world.register("literal", "literal-project", &[folder_uri(&literal)]);
    let before = snapshot(&world.users_home);
    let refusal = world
        .launch_project(&mut log, &launcher, &spaced)
        .await
        .expect_err("the folder `a b` does not use the project of `a%20b`");
    assert!(refusal.contains("has no project for"), "{refusal}");
    assert_eq!(
        world.launch_project(&mut log, &launcher, &literal).await.as_deref(),
        Ok("literal-project"),
        "the folder `a%20b` uses its own project"
    );
    assert_eq!(
        differences(&before, &snapshot(&world.users_home)),
        Vec::<String>::new()
    );
}

/// SEC-915: a project is used only when its resources are exactly one
/// folder, the workspace folder. When the user's only project for the
/// workspace also names another folder, a launch into either folder is
/// refused under either missing-project policy, naming the remedy (a
/// project of the folder's own); the application is asked for nothing and
/// the home is left as it was.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_project_that_also_names_other_folders_is_not_used() {
    let mut log = TestLog::new("antigravity_multi_folder_project");
    let world = World::new();
    let server = world.language_server().await;
    world.register(
        USERS_PROJECT_ID,
        USERS_PROJECT_ID,
        &[folder_uri(&world.mapped), folder_uri(&world.unmapped)],
    );
    let before = snapshot(&world.users_home);

    for launcher in [
        world.launcher(),
        world.launcher().with_missing_project(MissingProject::AskApplication),
    ] {
        for workspace in [&world.mapped, &world.unmapped] {
            let refusal = world
                .launch_project(&mut log, &launcher, workspace)
                .await
                .expect_err("a project with other folders is not used");
            assert!(
                refusal.contains("also name other folders")
                    && refusal.contains("as a project of its own")
                    && refusal.contains(USERS_PROJECT_ID),
                "{refusal}"
            );
        }
    }
    let requests = server.requests();
    log.record("language-server requests", &requests);
    assert!(
        requests.is_empty(),
        "the application is asked for nothing: {requests:?}"
    );
    assert_eq!(
        differences(&before, &snapshot(&world.users_home)),
        Vec::<String>::new()
    );
}

/// SEC-915: when two projects each have exactly the workspace folder as
/// their one folder, neither is chosen: the launch is refused under either
/// missing-project policy, naming both projects and the remedy (remove the
/// duplicate project in Antigravity); the application is asked for nothing
/// and the home is left as it was.
#[tokio::test]
#[serial_test::serial(env)]
async fn two_projects_of_exactly_the_folder_refuse_the_launch() {
    let mut log = TestLog::new("antigravity_duplicate_projects");
    let world = World::new();
    let server = world.language_server().await;
    world.register(
        "duplicate",
        "duplicate-project",
        &[folder_uri(&world.mapped)],
    );
    let before = snapshot(&world.users_home);

    for launcher in [
        world.launcher(),
        world.launcher().with_missing_project(MissingProject::AskApplication),
    ] {
        let refusal = world
            .launch_project(&mut log, &launcher, &world.mapped)
            .await
            .expect_err("two projects of the folder refuse the launch");
        assert!(
            refusal.contains("remove the duplicate project")
                && refusal.contains(USERS_PROJECT_ID)
                && refusal.contains("duplicate-project"),
            "{refusal}"
        );
    }
    let requests = server.requests();
    log.record("language-server requests", &requests);
    assert!(
        requests.is_empty(),
        "the application is asked for nothing: {requests:?}"
    );
    assert_eq!(
        differences(&before, &snapshot(&world.users_home)),
        Vec::<String>::new()
    );
}

/// SEC-915: the one project whose one folder is exactly the workspace
/// folder is used, whatever else the registry holds: a project that also
/// names the workspace with another folder, a parent directory's project
/// and another folder's project are not counted, and the home is left as
/// it was.
#[tokio::test]
#[serial_test::serial(env)]
async fn the_one_project_of_exactly_the_folder_is_used() {
    let mut log = TestLog::new("antigravity_single_exact_project");
    let world = World::new();
    let parent = world.mapped.parent().expect("a parent").to_path_buf();
    world.register(
        "shared",
        "shared-project",
        &[folder_uri(&world.mapped), folder_uri(&world.unmapped)],
    );
    world.register("parent", "parent-project", &[folder_uri(&parent)]);
    world.register("other", "other-project", &[folder_uri(&world.unmapped)]);
    let before = snapshot(&world.users_home);

    assert_eq!(
        world
            .launch_project(&mut log, &world.launcher(), &world.mapped)
            .await
            .as_deref(),
        Ok(USERS_PROJECT_ID)
    );
    assert_eq!(
        differences(&before, &snapshot(&world.users_home)),
        Vec::<String>::new()
    );
}

/// SEC-915, open question 12's option (b): the project the application
/// created is read back by the same rule as any other. When the registry
/// afterwards holds no single project whose one folder is the launch
/// folder (the created project also names another folder, two projects of
/// exactly the folder appear, or none does), the launch is refused after
/// the one request, naming why, and no conversation is created.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_created_project_that_is_not_exactly_the_folder_refuses_the_launch() {
    let mut log = TestLog::new("antigravity_ask_application_read_back");
    for (creates, why) in [
        (Creates::WithAnotherFolder, "also name other folders"),
        (Creates::TwoProjects, "remove the duplicate project"),
        (Creates::Nothing, "has no project for"),
    ] {
        let world = World::new();
        let server = world.language_server_creating(creates).await;
        let launcher = world.launcher().with_missing_project(MissingProject::AskApplication);
        let refusal = world
            .launch_project(&mut log, &launcher, &world.unmapped)
            .await
            .expect_err("no single project of exactly the folder, no launch");
        assert!(
            refusal.contains("was asked to create a project") && refusal.contains(why),
            "{creates:?}: {refusal}"
        );
        let requests = server.requests();
        log.record(&format!("{creates:?}: language-server requests"), &requests);
        assert_eq!(requests.len(), 1, "{creates:?}: one request: {requests:?}");
        assert_eq!(
            requests[0].body,
            only_the_folder(&world.unmapped),
            "{creates:?}"
        );
    }
}

/// The snapshot sees what the tests above rely on it to see: a new file, a
/// changed byte, a removed file and a directory's changed modification time.
#[test]
fn the_home_snapshot_notices_every_kind_of_change() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    write(&home.join(".gemini/config/a.json"), "{}");
    let before = snapshot(home);
    assert!(differences(&before, &snapshot(home)).is_empty());

    write(&home.join(".gemini/config/projects/new.json"), "{}");
    let added = differences(&before, &snapshot(home));
    assert!(added.iter().any(|d| d.starts_with("added:")), "{added:?}");

    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    write(&home.join("f"), "ab");
    let before = snapshot(home);
    std::fs::write(home.join("f"), "ac").unwrap();
    assert_eq!(differences(&before, &snapshot(home)), ["changed: f"]);

    let before = snapshot(home);
    std::fs::remove_file(home.join("f")).unwrap();
    let removed = differences(&before, &snapshot(home));
    assert!(removed.contains(&"removed: f".to_string()), "{removed:?}");

    // A directory's modification time alone (an entry added and removed).
    std::fs::create_dir_all(home.join("d")).unwrap();
    let before = snapshot(home);
    std::thread::sleep(std::time::Duration::from_millis(20));
    write(&home.join("d/tmp"), "x");
    std::fs::remove_file(home.join("d/tmp")).unwrap();
    assert_eq!(differences(&before, &snapshot(home)), ["changed: d"]);
}
