// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Enabled-Practices **EP2**: what the assembled prompt does to the request a
//! REAL agent sends (`milestones/2026-10-06-Enabled-Practices.milestones.org`;
//! `specs/Enabled-Practices.md` § "Prompt assembly").
//!
//! Every cell drives the real `ah` binary, the real private daemon (REST server
//! and task executor over its own SQLite database) and the real `claude` CLI.
//! What each agent sent is read off the mocked provider's request log, and
//! what each server session recorded off the daemon's `session_prompt_snapshots`
//! table.
//!
//! The practices are the fixture Extensions committed under
//! `crates/ah-cli/tests/fixtures/enabled-practices-ep2/extensions/`, installed
//! into the harness's Extension store: `branch-rules` contributes a
//! `target = "base"` fragment (marker `EP2-FIXTURE-BASE`), a reviewer/full-only
//! role fragment and a `target = "task"` fragment for implementation and
//! reviewer sessions (`EP2-FIXTURE-TASK`); `computed-guidance` contributes a
//! prompt program's output (`EP2-FIXTURE-PROGRAM`). Local launches read them
//! from the user configuration file; server sessions from the organization's
//! `extensions` fragment, written through `PUT /api/v1/extensions/defaults`. Cells
//! that need another practice write it at run time: a prompt program that
//! counts its runs (assembly happens once per launch), and a fragment that
//! names an admin `ah-db://` virtual file, written into the daemon's own
//! `config_files` table.
//!
//! The executor-placement leg starts a second real server, a self-hosted hub
//! (`ah server start` with its fleet listener), and a real enrollment daemon
//! enrolled to it (`ah login --bootstrap-token-file`, `ah server enrollment-agent`), whose
//! agents run with this test's provider pinning; the hub places the session on
//! that executor and the executor runs the real agent. The `ah acp client` legs
//! run Zed's real Claude Code ACP adapter (`claude-agent-acp`).
//!
//! The resumed-session cell runs on the shared ZFS test dataset, where the
//! resume forks the session's workspace into a clone; the cell asserts the
//! server removes the clone once the session ends, and a drop guard removes it
//! (through the server, then the snapshots daemon) if the cell fails first.
//!
//! # Mocks
//!
//! Only the LLM provider: `llm-api-proxy test-server` with this crate's
//! `scenarios/enabled-practices-ep2.yaml`, which answers each session once.
//! Nothing about the agent, the launcher, the daemon, the hub, the executor or
//! assembly is simulated.
//!
//! Each cell writes its full output to its own log under
//! `target/test-logs/loop-modes/` and names it only on failure.

// The two cases that run a `/bin/sh` prompt program or fork a ZFS workspace
// are Unix-only, and so are the fixtures only they use.
#![cfg_attr(not(unix), allow(dead_code))]

use ah_process_output::ReliableOutput;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use loop_modes_e2e::proxy::UpstreamRequest;
use loop_modes_e2e::{LoopModeTest, workspace_root};
use serde_json::{Value, json};

const AGENT: &str = "claude";
const SCENARIO: &str = "enabled-practices-ep2.yaml";

/// The tenant a local daemon serves (`ah_local_db::DEFAULT_TENANT_ID`), whose
/// organization scope the cells write virtual files at.
const DEFAULT_TENANT: &str = "00000000-0000-0000-0000-000000000000";

/// Fixture markers (see the module documentation).
const BASE_FRAGMENT: &str = "EP2-FIXTURE-BASE";
const TASK_FRAGMENT: &str = "EP2-FIXTURE-TASK";
const PROGRAM_FRAGMENT: &str = "EP2-FIXTURE-PROGRAM";
/// The marker of the counting practice ([`PracticeHarness::install_counting_practice`]).
const COUNTED_FRAGMENT: &str = "EP2-FIXTURE-COUNTED";

/// One unique log per cell.
struct TestLog {
    file: File,
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let directory = workspace_root().join("target/test-logs/loop-modes");
        fs::create_dir_all(&directory).expect("create the loop-mode test log directory");
        let path = directory.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
        let file = File::create(&path).expect("create a unique loop-mode test log");
        let mut log = Self { file, path };
        log.append(&format!("test={test_name}"));
        log
    }

    fn append(&mut self, text: &str) {
        writeln!(self.file, "{text}").expect("append to the test log");
        self.file.flush().expect("flush the test log");
    }

    fn hint(&self) -> String {
        let size = fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("full log: {} ({size} bytes)", self.path.display())
    }
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

fn fixture_extensions() -> PathBuf {
    workspace_root().join("crates/ah-cli/tests/fixtures/enabled-practices-ep2/extensions")
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create the copy");
    for entry in fs::read_dir(from).expect("read the source tree") {
        let entry = entry.expect("dir entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy a fixture file");
        }
    }
}

#[cfg(unix)]
fn set_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let mut permissions = fs::metadata(path).expect("metadata").permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).expect("chmod +x");
}

/// Record the installed Extension `name` under `ah_home` as signed by a known
/// publisher. Another may have no prompt program and needs a sandbox, which these
/// launches don't have; what they check doesn't depend on who published it. The
/// record names the folder's files as they are now.
fn vouch_for(ah_home: &Path, name: &str) {
    let dir = ah_home.join("extensions").join(name);
    let installed = ah_extensions::load_extension(&dir).expect("the installed fixture");
    ah_extensions::provenance::ExtensionProvenance::known_publisher(
        ah_extensions::provenance::InstallSource::Marketplace,
        "fixtures",
        installed.version_identity().to_string(),
    )
    .write_to_store_dir(&dir)
    .expect("the record of a signed install");
}

/// The first line of an ah-lib prompt: a heading no agent's own system prompt
/// carries, so its presence is attributable to assembly.
fn heading(relative: &str) -> String {
    let text = fs::read_to_string(workspace_root().join("ah-lib").join(relative))
        .unwrap_or_else(|error| panic!("read ah-lib/{relative}: {error}"));
    text.lines().next().expect("a heading").trim().to_string()
}

fn lite_base_heading() -> String {
    heading("AH-lite-system-prompt.md")
}

fn role_heading(role: &str) -> String {
    heading(&format!("roles/{role}/lite-prompt.md"))
}

/// A harness with both fixture practices installed into its Extension store,
/// `branch-rules` and `computed-guidance` enabled in the user configuration
/// file (local launches) and, once the daemon runs, in the organization's
/// `extensions` fragment (server sessions).
struct PracticeHarness {
    t: LoopModeTest,
    log: TestLog,
}

impl PracticeHarness {
    fn new(test_name: &str) -> Self {
        let t = LoopModeTest::new(AGENT, SCENARIO).unwrap_or_else(|error| {
            panic!(
                "this cell's claim is about the request a real `{AGENT}` sends, and the harness \
                 could not be prepared: {error:#}"
            )
        });
        for name in ["branch-rules", "computed-guidance"] {
            copy_tree(
                &fixture_extensions().join(name),
                &t.ah_home().join("extensions").join(name),
            );
            vouch_for(t.ah_home(), name);
        }
        let harness = Self {
            t,
            log: TestLog::new(test_name),
        };
        harness.write_user_config("");
        harness
    }

    /// Replace the user configuration file, keeping the two practices enabled
    /// for local launches.
    fn write_user_config(&self, extra: &str) {
        fs::write(
            self.t.ah_home().join("config.toml"),
            format!(
                "[extensions.branch-rules]\nenabled = true\n\n\
                 [extensions.computed-guidance]\nenabled = true\n\n{extra}"
            ),
        )
        .expect("write the user configuration");
    }

    /// Enable (`true`) or disable a practice in the organization's fragment.
    fn set_org_enabled(&mut self, name: &str, enabled: bool) {
        self.t.ensure_daemon();
        let body = if enabled {
            json!({ "scope": "org", "add": [{ "name": name }] })
        } else {
            json!({ "scope": "org", "remove": [name] })
        };
        let (status, response) = self
            .t
            .rest_put("/extensions/defaults", body.clone())
            .expect("PUT /extensions/defaults");
        self.log.append(&format!(
            "PUT /extensions/defaults {body} -> {status} {response}"
        ));
        assert!(
            status < 300,
            "the org fragment write was refused: {status} {response}; {}",
            self.log.hint()
        );
    }

    /// Run `ah <args>`, logging it, and answer `(stdout, stderr, ok)`.
    fn ah(&mut self, args: &[&str]) -> (String, String, bool) {
        let (stdout, stderr, ok) = self.t.run_ah(args);
        self.log.append(&format!(
            "$ ah {}\nok={ok}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
            args.join(" ")
        ));
        (stdout, stderr, ok)
    }

    /// A local launch through `ah <launcher…> --role <role>` with `prompt`.
    fn local_launch(&mut self, launcher: &[&str], role: &str, prompt: &str) {
        let workspace = self.t.workspace().display().to_string();
        let mut args: Vec<&str> = launcher.to_vec();
        args.extend([
            "--role",
            role,
            "--non-interactive",
            "--no-record",
            "--working-copy",
            "in-place",
            "--home-isolation",
            "host",
            "--cwd",
            workspace.as_str(),
        ]);
        // `ah agent start` takes its prompt as `--prompt` and runs unsandboxed
        // by default; the launchers take a positional prompt and sandbox by
        // default.
        if launcher.first() == Some(&"agent") {
            args.extend(["--prompt", prompt]);
        } else {
            args.extend(["--no-sandbox", prompt]);
        }
        let (_, _, ok) = self.ah(&args);
        assert!(ok, "`ah {}` failed; {}", args.join(" "), self.log.hint());
    }

    /// A server session: a task created over `POST /api/v1/tasks` — the
    /// route the WebUI and every REST client create work through — running in
    /// this harness's workspace, whose `role` label names the role the server
    /// assembles its prompt for. Answers `(task_id, session_id)`.
    fn server_session(&mut self, role: &str, prompt: &str) -> (String, String) {
        self.server_session_in(role, prompt, "in_place")
    }

    /// [`Self::server_session`] with an explicit working-copy mode. A session
    /// that will be resumed needs `git_worktree`: the resume forks the
    /// session's workspace, which the git provider does only for a worktree.
    fn server_session_in(
        &mut self,
        role: &str,
        prompt: &str,
        working_copy_mode: &str,
    ) -> (String, String) {
        let workspace = self.t.workspace().to_path_buf();
        self.server_session_at(role, prompt, working_copy_mode, &workspace)
    }

    /// [`Self::server_session_in`] in an explicit workspace directory.
    fn server_session_at(
        &mut self,
        role: &str,
        prompt: &str,
        working_copy_mode: &str,
        workspace: &Path,
    ) -> (String, String) {
        self.server_session_with(role, prompt, working_copy_mode, workspace, None)
    }

    /// [`Self::server_session_at`] with the task request's `extras` (per-task
    /// Extension selections and their options).
    fn server_session_with(
        &mut self,
        role: &str,
        prompt: &str,
        working_copy_mode: &str,
        workspace: &Path,
        extras: Option<Value>,
    ) -> (String, String) {
        self.t.ensure_daemon();
        let workspace = workspace.display().to_string();
        let mut body = json!({
            "prompt": prompt,
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "workspace_path": workspace,
            "working_copy_mode": working_copy_mode,
            "agents": [{ "agent": { "software": AGENT, "version": "latest" }, "model": "default" }],
            "output": { "format": "text", "flavor": "native", "nonInteractive": true },
            "labels": { "role": role },
        });
        if let Some(extras) = extras {
            body["extras"] = extras;
        }
        self.create_task(body)
    }

    /// A server session whose agent is an external ACP agent
    /// ([`acp_agent_command`]) the executor runs through `ah acp client`: the
    /// task's agent carries an `acp_stdio_launch_command`. Answers
    /// `(task_id, session_id)`.
    fn server_acp_session(&mut self, role: &str, prompt: &str) -> (String, String) {
        self.t.ensure_daemon();
        let workspace = self.t.workspace().display().to_string();
        let body = json!({
            "prompt": prompt,
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "workspace_path": workspace,
            "working_copy_mode": "in_place",
            "agents": [{
                "agent": { "software": AGENT, "version": "latest" },
                "model": ACP_AGENT_MODEL,
                "acp_stdio_launch_command": { "binary": acp_agent_command() },
            }],
            // The session's provider, named explicitly so the launch selects
            // a model the adapter offers rather than the daemon's default
            // provider model, which it refuses; it is the same mock.
            "llmProvider": {
                "apiStyle": "anthropic",
                "baseUrl": self.t.provider_url(),
                "apiKey": "sk-ant-ep2-placeholder",
                "model": ACP_AGENT_MODEL,
            },
            "output": { "format": "text", "flavor": "native", "nonInteractive": true },
            "labels": { "role": role },
        });
        self.create_task(body)
    }

    /// `POST /api/v1/tasks` with `body`, answering `(task_id, session_id)`.
    fn create_task(&mut self, body: Value) -> (String, String) {
        let (status, response) = self.t.rest_post("/tasks", body.clone()).expect("POST /tasks");
        self.log.append(&format!("POST /tasks {body} -> {status} {response}"));
        assert!(
            status < 300,
            "the task was refused: {status} {response}; {}",
            self.log.hint()
        );
        let task = response["task_id"]
            .as_str()
            .or_else(|| response["taskId"].as_str())
            .expect("a task id")
            .to_string();
        let session = response["session_ids"][0]
            .as_str()
            .or_else(|| response["sessionIds"][0].as_str())
            .expect("a session id")
            .to_string();
        (task, session)
    }

    /// A local `ah acp client --role <role>` launch of the external ACP agent
    /// [`acp_agent_command`] with `prompt`.
    fn local_acp_launch(&mut self, role: &str, prompt: &str) {
        let workspace = self.t.workspace().display().to_string();
        let agent = acp_agent_command();
        let args = [
            "acp",
            "client",
            "--acp-agent-cmd",
            agent.as_str(),
            // A model the adapter lists (`configOptions.model`): left implicit,
            // the launcher selects Claude Code's native policy alias, which
            // this adapter does not offer and refuses.
            "--model",
            ACP_AGENT_MODEL,
            "--role",
            role,
            "--non-interactive",
            "--no-record",
            "--no-sandbox",
            "--working-copy",
            "in-place",
            "--home-isolation",
            "host",
            "--cwd",
            workspace.as_str(),
            "--prompt",
            prompt,
        ];
        let (_, _, ok) = self.ah(&args);
        assert!(ok, "`ah {}` failed; {}", args.join(" "), self.log.hint());
    }

    /// An SDK sub-session of `task_id`, as an ah-lib loop spawns one.
    fn sdk_sub_session(
        &mut self,
        task_id: &str,
        role: &str,
        prompt: &str,
        parents: &[&str],
    ) -> String {
        let body = json!({ "role": role, "prompt": prompt, "parentSessionIds": parents });
        let (status, response) = self
            .t
            .sdk_post(
                task_id,
                &format!("/tasks/{task_id}/sub-sessions"),
                body.clone(),
            )
            .expect("spawn a sub-session");
        self.log.append(&format!("SDK spawn {body} -> {status} {response}"));
        assert!(
            status < 300,
            "the SDK spawn was refused: {status}; {}",
            self.log.hint()
        );
        response["id"].as_str().expect("a sub-session id").to_string()
    }

    /// A session a workflow starts: a `session` operation on the task's
    /// durable operation API (`POST /tasks/{id}/operations`), the route a
    /// program or graph workflow launches its agent work through. Answers the
    /// operation's bound session.
    fn workflow_session(&mut self, task_id: &str, role: &str, prompt: &str, key: &str) -> String {
        let body = json!({
            "contractVersion": 1,
            "kind": "session",
            "key": key,
            "role": role,
            "prompt": prompt,
        });
        let (status, response) = self
            .t
            .sdk_post(
                task_id,
                &format!("/tasks/{task_id}/operations"),
                body.clone(),
            )
            .expect("start a session operation");
        self.log.append(&format!("operation {body} -> {status} {response}"));
        assert!(
            status < 300,
            "the session operation was refused: {status} {response}; {}",
            self.log.hint()
        );
        response["operation"]["sessionId"]
            .as_str()
            .unwrap_or_else(|| panic!("the operation names its session: {response}"))
            .to_string()
    }

    /// A timeline fork of `parent`: an AgentHarborFS snapshot of its workspace
    /// (`POST /sessions/{id}/fs-snapshots`) branched into a child session that
    /// takes `message` (`POST /sessions/{id}/branch`, the route
    /// `ah session branch` drives). Answers the child's id.
    fn fork(&mut self, parent: &str, message: &str) -> String {
        let (status, snapshot) = self
            .t
            .rest_post(
                &format!("/sessions/{parent}/fs-snapshots"),
                json!({ "label": "EP2 fork point" }),
            )
            .expect("snapshot the parent");
        self.log.append(&format!("fs-snapshot of {parent} -> {status} {snapshot}"));
        assert!(
            status < 300,
            "the snapshot was refused; {}",
            self.log.hint()
        );
        let snapshot_id = snapshot["id"].as_str().expect("a snapshot id").to_string();
        let body = json!({
            "snapshotId": snapshot_id,
            "name": "ep2-fork",
            "injectedMessage": message,
        });
        let (status, child) = self
            .t
            .rest_post(&format!("/sessions/{parent}/branch"), body.clone())
            .expect("branch the parent");
        self.log.append(&format!("branch {body} -> {status} {child}"));
        assert!(status < 300, "the fork was refused; {}", self.log.hint());
        child["id"].as_str().expect("a child session id").to_string()
    }

    /// `ah agent start --role <role> --server <daemon>`: a remote launch, in
    /// which the CLI sends the role as the task's `role` label and the server
    /// assembles. Answers the session the server created.
    fn remote_launch(&mut self, role: &str, prompt: &str) -> String {
        self.t.ensure_daemon();
        let server = self.t.daemon_base_url().expect("the daemon's REST base URL");
        let workspace = self.t.workspace().display().to_string();
        let args = [
            "agent",
            "start",
            "--agent",
            AGENT,
            "--role",
            role,
            "--server",
            server.as_str(),
            "--non-interactive",
            "--working-copy",
            "in-place",
            "--cwd",
            workspace.as_str(),
            "--prompt",
            prompt,
        ];
        let (stdout, _, ok) = self.ah(&args);
        assert!(ok, "`ah {}` failed; {}", args.join(" "), self.log.hint());
        // "Task <id> created on <url> (sessions: <id>[, …]). …"
        stdout
            .split("(sessions: ")
            .nth(1)
            .and_then(|rest| rest.split([')', ',']).next())
            .map(|session| session.trim().to_string())
            .filter(|session| !session.is_empty())
            .unwrap_or_else(|| panic!("no session id in `{stdout}`; {}", self.log.hint()))
    }

    /// Install a practice whose role fragment is a prompt program that
    /// appends one line to a counter file per run (the file's path is the
    /// default of its `counter-file` option, which the program reads from its
    /// stdin), and enable it for local launches. Answers the counter file.
    ///
    /// Counting runs is the observable for "assembled once per launch":
    /// assembly is the only thing that runs a prompt program. The program is
    /// a `/bin/sh` script, so this is Unix-only.
    #[cfg(unix)]
    fn install_counting_practice(&mut self) -> PathBuf {
        let counter = self.t.workspace().parent().expect("parent").join("ep2-program-runs");
        let dir = self.t.ah_home().join("extensions/counted-guidance");
        fs::create_dir_all(dir.join("prompts")).expect("create the counting practice");
        fs::write(
            dir.join("extension.toml"),
            format!(
                "name = \"counted-guidance\"\nversion = \"1.0.0\"\n\
                 description = \"EP2 fixture: a prompt program that counts its runs\"\n\n\
                 [[options]]\nkey = \"counter-file\"\ntype = \"string\"\ndefault = {:?}\n\n\
                 [[prompt_fragments]]\nid = \"counted\"\ntarget = \"role\"\norder = 60\n\
                 program = \"prompts/counted.sh\"\n",
                // A plain temporary path: a TOML basic string as Rust's
                // `Debug` quotes it.
                counter.display().to_string()
            ),
        )
        .expect("write the counting manifest");
        let program = dir.join("prompts/counted.sh");
        fs::write(
            &program,
            format!(
                "#!/bin/sh\n\
                 input=$(cat)\n\
                 counter=$(printf '%s' \"$input\" | sed -n 's/.*\"counter-file\":\"\\([^\"]*\\)\".*/\\1/p')\n\
                 echo run >> \"$counter\"\n\
                 printf '## Counted guidance ({COUNTED_FRAGMENT})\\n'\n"
            ),
        )
        .expect("write the counting program");
        set_executable(&program);
        vouch_for(self.t.ah_home(), "counted-guidance");
        self.write_user_config("[extensions.counted-guidance]\nenabled = true\n");
        counter
    }

    /// How many times the counting practice's program has run.
    fn program_runs(counter: &Path) -> usize {
        fs::read_to_string(counter).map(|text| text.lines().count()).unwrap_or(0)
    }

    /// Wait until `session_id` reaches a terminal status, answering it.
    fn wait_terminal(&mut self, session_id: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(240);
        loop {
            let (status, body) =
                self.t.rest_get(&format!("/sessions/{session_id}")).expect("read the session");
            let state = body["status"].as_str().unwrap_or_default().to_string();
            if matches!(
                state.as_str(),
                "completed" | "failed" | "cancelled" | "stopped" | "merged"
            ) {
                self.log.append(&format!("session {session_id}: {state}"));
                if state != "completed" {
                    // Why it did not complete, for the failure that follows.
                    let events = self.t.rest_get(&format!("/sessions/{session_id}/events"));
                    self.log.append(&format!("events of {session_id}: {events:?}"));
                    let logs = self.t.rest_get(&format!("/sessions/{session_id}/logs"));
                    self.log.append(&format!("logs of {session_id}: {logs:?}"));
                    let daemon = fs::read_to_string(self.t.daemon_log_file()).unwrap_or_default();
                    let tail: String = daemon
                        .chars()
                        .rev()
                        .take(20_000)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    self.log.append(&format!("--- daemon log tail ---\n{tail}"));
                }
                return state;
            }
            assert!(
                Instant::now() < deadline,
                "session {session_id} never finished (HTTP {status}, last status {state:?}); {}",
                self.log.hint()
            );
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    /// Every request whose user turns carry `marker`.
    fn requests_with(&self, marker: &str) -> Vec<UpstreamRequest> {
        self.t
            .upstream_requests()
            .into_iter()
            .filter(|request| !request.is_agent_housekeeping())
            .filter(|request| request.user_texts().iter().any(|text| text.contains(marker)))
            .collect()
    }

    /// The opening request of the session whose task text carries `marker`.
    fn opening(&mut self, marker: &str) -> UpstreamRequest {
        let requests = self.requests_with(marker);
        self.log.append(&format!("{} request(s) carry {marker}", requests.len()));
        requests
            .into_iter()
            .find(UpstreamRequest::is_conversation_opening)
            .unwrap_or_else(|| {
                panic!(
                    "no agent sent a request carrying {marker}; {}\n{}",
                    self.log.hint(),
                    self.t.provider_log()
                )
            })
    }

    /// The prompt snapshot document the daemon recorded for `session_id`, as
    /// stored.
    fn snapshot_raw(&self, session_id: &str) -> Option<String> {
        let connection = rusqlite::Connection::open_with_flags(
            self.t.daemon_db_path(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("open the daemon database");
        connection
            .query_row(
                "SELECT snapshot FROM session_prompt_snapshots WHERE session_id = ?1",
                [session_id],
                |row| row.get::<_, String>(0),
            )
            .ok()
    }

    /// Write an admin virtual file at the organization scope of the daemon's
    /// default tenant, into the daemon's own `config_files` table — the store
    /// `ah-db://$org/<name>` references read (no REST projection edits it
    /// yet; `specs/Configuration.md` § "File references and virtual files").
    fn seed_org_virtual_file(&mut self, name: &str, content: &str) {
        self.t.ensure_daemon();
        let connection =
            rusqlite::Connection::open(self.t.daemon_db_path()).expect("open the daemon database");
        connection
            .execute(
                "INSERT INTO config_files (org_id, scope, scope_key, name, content, \
                 content_type, version, updated_by, updated_at) \
                 VALUES (?1, 'org', '', ?2, ?3, 'text/markdown', 1, 'admin', \
                 strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
                rusqlite::params![DEFAULT_TENANT, name, content],
            )
            .expect("write the virtual file");
        self.log.append(&format!("virtual file ah-db://$org/{name} written"));
    }

    /// The prompt snapshot the daemon recorded for `session_id`.
    fn snapshot(&self, session_id: &str) -> Option<Value> {
        let connection = rusqlite::Connection::open_with_flags(
            self.t.daemon_db_path(),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .expect("open the daemon database");
        connection
            .query_row(
                "SELECT snapshot FROM session_prompt_snapshots WHERE session_id = ?1",
                [session_id],
                |row| row.get::<_, String>(0),
            )
            .ok()
            .map(|json| serde_json::from_str(&json).expect("a JSON snapshot"))
    }

    /// The `system` block that carries Agent Harbor's assembled text.
    fn assembled_block(&self, request: &UpstreamRequest) -> String {
        let base = lite_base_heading();
        let mut blocks = Vec::new();
        collect_system_blocks(&request.body, &mut blocks);
        blocks.into_iter().find(|block| block.contains(&base)).unwrap_or_else(|| {
            panic!(
                "no system block carries the base prompt; {}",
                self.log.hint()
            )
        })
    }
}

/// A model `claude-agent-acp` offers in its `session/new` `configOptions`
/// (the scenario LLM mock answers whichever model is asked for).
const ACP_AGENT_MODEL: &str = "sonnet";

/// The external ACP agent the `ah acp client` legs run: Zed's Claude Code
/// adapter (`claude-agent-acp`, from the development shell), which drives the
/// same Claude Code against the scenario LLM mock as the other legs. It has no
/// system-prompt flag, so Agent Harbor's instructions reach it in its first
/// user turn. Answered as an absolute path, because the server's launcher
/// resolves it in its own environment.
fn acp_agent_command() -> String {
    const ADAPTER: &str = "claude-agent-acp";
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join(ADAPTER))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| {
            panic!(
                "the `ah acp client` legs drive a real ACP agent, and `{ADAPTER}` is not on PATH \
                 (run the suite inside the development shell)"
            )
        })
        .display()
        .to_string()
}

// ---------------------------------------------------------------------------
// A hub with an organization executor (the hosted-placement launch path)
// ---------------------------------------------------------------------------

/// How long the hub may take to start (it opens SQLite and runs every
/// migration) and an executor to enroll and connect, on a loaded host.
const HUB_READY_TIMEOUT: Duration = Duration::from_secs(240);

/// A self-hosted hub — a real `ah server start` process with its fleet
/// listener, `AH_API_KEY` authenticated, BYO executors enabled — and one real
/// enrollment daemon (`ah server enrollment-agent`) enrolled through the real
/// `ah login --bootstrap-token-file` with a token the hub's operator route minted, exactly
/// the headless path of `specs/Self-Hosted-Fleet.md` §3.2
/// (`crates/ah-cli/tests/common/oss_hub_harness.rs` drives the same one).
///
/// A session that names the executor is placed through the hosted placement
/// path (`hosted_placement::{choose_executor, place_session, spawn_jobs}`),
/// the one an organization's executors are given work through, and its agent
/// runs on the executor (`InVmLocalServices::execute_agent`), not on the hub.
/// The executor's agents run with this test's provider pinning and agent home
/// ([`LoopModeTest::agent_process_env`]), so what the agent sent is read off the
/// same mock provider log as every other leg.
struct ExecutorHub {
    home: PathBuf,
    db_path: PathBuf,
    rest_port: u16,
    api_key: String,
    executor_id: String,
    // Field order is drop order: the executor stops before the hub.
    _executor: ChildGuard,
    _hub: ChildGuard,
}

/// Kill-on-drop guard for one process this test started.
struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A free loopback TCP port (REST) or UDP port (the fleet QUIC listener).
fn reserve_port(udp: bool) -> u16 {
    if udp {
        std::net::UdpSocket::bind("127.0.0.1:0")
            .and_then(|socket| socket.local_addr())
            .expect("reserve a UDP port")
            .port()
    } else {
        std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("reserve a TCP port")
            .port()
    }
}

impl ExecutorHub {
    /// Start the hub with the fixture practices installed in its Extension
    /// store, enroll one executor and wait until the hub holds its gateway
    /// lease.
    fn start(h: &mut PracticeHarness) -> Self {
        let root = h.t.workspace().parent().expect("parent").join("executor-hub");
        let home = root.join("hub-home");
        let sockets = root.join("hub-sockets");
        fs::create_dir_all(&sockets).expect("create the hub's socket directory");
        for name in ["branch-rules", "computed-guidance"] {
            copy_tree(
                &fixture_extensions().join(name),
                &home.join("extensions").join(name),
            );
            vouch_for(&home, name);
        }
        copy_tree(
            &h.t.ah_home().join("extensions/counted-guidance"),
            &home.join("extensions/counted-guidance"),
        );
        let db_path = home.join("daemon.sqlite");
        let rest_port = reserve_port(false);
        let fleet_port = reserve_port(true);
        let api_key = format!("sk-ep2-hub-{}", uuid::Uuid::new_v4().simple());
        let rest_base = format!("http://127.0.0.1:{rest_port}");
        let fleet_url = format!("https://127.0.0.1:{fleet_port}");
        let pid_file = home.join("daemon.pid");
        let hub_log = h.log.path.with_extension("hub.log");
        h.log.append(&format!(
            "hub at {rest_base} (fleet {fleet_url}), log {}",
            hub_log.display()
        ));
        let mut command = Command::new(h.t.ah_binary_path());
        command
            .args(["server", "start", "--rest-port"])
            .arg(rest_port.to_string())
            .arg("--fleet-listen")
            .arg(format!("127.0.0.1:{fleet_port}"))
            .arg("--db-path")
            .arg(&db_path)
            .args([
                "--acp-standard-agents=false",
                "--acp-agent-cmd",
                "/bin/echo",
                "--acp-uds",
            ])
            .arg(sockets.join("acp.sock"))
            .env("AH_HOME", &home)
            .env("HOME", &home)
            .env("AH_DAEMON_PID_FILE", &pid_file)
            .env("AH_DAEMON_CONTROL_SOCK", sockets.join("daemon.sock"))
            .env("AH_DAEMON_DB_PATH", &db_path)
            .env("AH_SOCKET_DIR", &sockets)
            .env("AH_LOG_FILE", &hub_log)
            .env("RUST_LOG", "info")
            .env("AH_API_KEY", &api_key)
            .env("AH_BYO_EXECUTOR_ENABLED", "1")
            .env("AH_EXECUTOR_GATEWAY_URL", &fleet_url)
            .env("AH_PREWARM_ENABLED", "false")
            // The test runner sets `AH_REST_PORT=0` for every test process
            // (`.config/nextest.toml`, `isolate-rest-port`), and the variable
            // outranks `--rest-port`: without removing it the hub binds a
            // random port instead of the reserved one this cell waits on.
            .env_remove("AH_REST_PORT")
            .env_remove("AH_JWT_SECRET")
            .env_remove("AH_API_KEY_FILE")
            .env_remove("AH_API_KEYS_DIR")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(File::create(root.join("hub.stderr")).expect("hub stderr"));
        let hub = ChildGuard(command.spawn().expect("spawn ah server start"));
        let deadline = Instant::now() + HUB_READY_TIMEOUT;
        loop {
            let listening = fs::read_to_string(&pid_file)
                .ok()
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .is_some_and(|pid| !pid["rest"].is_null() && !pid["fleet"].is_null());
            if listening
                && ureq::get(&format!("{rest_base}/api/v1/healthz"))
                    .call()
                    .is_ok_and(|response| response.status() == 200)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the hub never became ready; {}",
                h.log.hint()
            );
            std::thread::sleep(Duration::from_millis(200));
        }

        // An operator bootstrap token, redeemed by `ah login --bootstrap-token-file`.
        let display_id = "ep2-executor";
        let minted: Value = ureq::post(&format!("{rest_base}/api/v1/executors/bootstrap-token"))
            .set("Authorization", &format!("ApiKey {api_key}"))
            .send_json(json!({ "executor_id": display_id, "expires_in_seconds": 900 }))
            .expect("mint an executor bootstrap token")
            .into_json()
            .expect("decode the minted token");
        let executor_id = minted["executor_id"].as_str().expect("executor_id").to_string();
        let token_file = root.join("bootstrap.token");
        fs::write(
            &token_file,
            format!("{}\n", minted["bootstrap_token"].as_str().expect("token")),
        )
        .expect("write the bootstrap token");
        let executor_home = root.join("executor-home");
        let executor_sockets = root.join("executor-sockets");
        let state_dir = root.join("enrollment-daemon");
        let control_socket = executor_sockets.join("enroll.sock");
        fs::create_dir_all(&executor_home).expect("executor home");
        fs::create_dir_all(&executor_sockets).expect("executor sockets");
        fs::create_dir_all(&state_dir).expect("enrollment state");
        let enrolled = Command::new(h.t.ah_binary_path())
            .arg("login")
            .arg("--state-dir")
            .arg(&state_dir)
            .arg("--control-socket")
            .arg(&control_socket)
            .arg("--server")
            .arg(&rest_base)
            .arg("--fleet-url")
            .arg(&fleet_url)
            .args([
                "--enrollment",
                "hub",
                "--identity-provider",
                "spiffe",
                "--default",
                "--unless-enrolled",
            ])
            .arg("--bootstrap-token-file")
            .arg(&token_file)
            .env("AH_HOME", &executor_home)
            .env("HOME", &executor_home)
            .env_remove("AH_EXECUTOR_BOOTSTRAP_TOKEN")
            .stdin(std::process::Stdio::null())
            .reliable_output()
            .expect("run ah login --bootstrap-token-file");
        h.log.append(&format!(
            "ah login --bootstrap-token-file: {}\n{}\n{}",
            enrolled.status,
            String::from_utf8_lossy(&enrolled.stdout),
            String::from_utf8_lossy(&enrolled.stderr)
        ));
        assert!(
            enrolled.status.success(),
            "ah login --bootstrap-token-file failed; {}",
            h.log.hint()
        );

        // The executor: its agents run with this test's provider pinning and
        // agent home, its own Agent Harbor state.
        let executor_log = h.log.path.with_extension("executor.log");
        h.log.append(&format!("executor log {}", executor_log.display()));
        let mut command = Command::new(h.t.ah_binary_path());
        command
            .args(["server", "enrollment-agent", "--state-dir"])
            .arg(&state_dir)
            .arg("--control-socket")
            .arg(&control_socket)
            .args([
                "--dev-mode-allow-missing-groups",
                "--idle-shutdown",
                "never",
                "--pid-file",
            ])
            .arg(root.join("enroll.pid"))
            .env_clear()
            .envs(h.t.agent_process_env(&executor_home, &executor_sockets))
            // No managed configuration of the machine: a file that doesn't exist.
            .env("AH_TEST_HARNESS", "1")
            .env(
                "AH_MANAGED_CONFIG",
                root.join("no-managed-config/config.toml"),
            )
            // The executor serves this test's workspace, where the placed
            // session runs (`specs/Executor-Enrollment.md` §6.9); by default
            // it would serve only its HOME.
            .env("AH_EXECUTOR_WORKSPACE_ROOTS", h.t.workspace())
            .env("AH_LOG_FILE", &executor_log)
            .env("RUST_LOG", "info")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(File::create(root.join("executor.stderr")).expect("executor stderr"));
        let executor = ChildGuard(command.spawn().expect("spawn the enrollment daemon"));

        // Connected once the hub holds the executor's gateway lease, which the
        // access point writes only after verifying the peer's SVID.
        let deadline = Instant::now() + HUB_READY_TIMEOUT;
        loop {
            let connected = rusqlite::Connection::open_with_flags(
                &db_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .ok()
            .and_then(|connection| {
                connection
                    .query_row(
                        "SELECT owner_node FROM executor_gateways WHERE executor_id = ?1",
                        [&executor_id],
                        |row| row.get::<_, Option<String>>(0),
                    )
                    .ok()
            })
            .flatten()
            .is_some();
            if connected {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the executor never connected to the hub; {}",
                h.log.hint()
            );
            std::thread::sleep(Duration::from_millis(250));
        }
        h.log.append(&format!("executor {executor_id} connected"));
        Self {
            home,
            db_path,
            rest_port,
            api_key,
            executor_id,
            _executor: executor,
            _hub: hub,
        }
    }

    fn rest_base(&self) -> String {
        format!("http://127.0.0.1:{}", self.rest_port)
    }

    /// Enable `name` in the hub's organization fragment.
    fn enable(&self, h: &mut PracticeHarness, name: &str) {
        let body = json!({ "scope": "org", "add": [{ "name": name }] });
        let result = ureq::put(&format!("{}/api/v1/extensions/defaults", self.rest_base()))
            .set("Authorization", &format!("ApiKey {}", self.api_key))
            .send_json(body.clone());
        h.log.append(&format!(
            "hub PUT /extensions/defaults {body} -> {result:?}"
        ));
        assert!(
            result.is_ok(),
            "the hub refused the org fragment write; {}",
            h.log.hint()
        );
    }

    /// `ah agent start --role <role> --executor <id>` against the hub (the
    /// Direct API client a remote user runs): the hub assembles the role's
    /// prompt and places the session on its executor. Answers the session.
    fn place(&self, h: &mut PracticeHarness, role: &str, prompt: &str) -> String {
        let client_home = self.home.parent().expect("root").join("client-home");
        fs::create_dir_all(&client_home).expect("client home");
        let workspace = h.t.workspace().display().to_string();
        let args = [
            "agent",
            "start",
            "--agent",
            AGENT,
            "--role",
            role,
            "--executor",
            self.executor_id.as_str(),
            "--non-interactive",
            "--output-format",
            "json",
            "--cwd",
            workspace.as_str(),
            "--prompt",
            prompt,
        ];
        let output = Command::new(h.t.ah_binary_path())
            .args(args)
            .env("HOME", &client_home)
            .env("AH_HOME", client_home.join(".ah"))
            .env("AH_API_BASE_URL", self.rest_base())
            .env("AH_API_KEY", &self.api_key)
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .stdin(std::process::Stdio::null())
            .reliable_output()
            .expect("run ah agent start against the hub");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        h.log.append(&format!(
            "$ ah {} (hub)\nok={}\n--- stdout ---\n{stdout}\n--- stderr ---\n{}",
            args.join(" "),
            output.status.success(),
            String::from_utf8_lossy(&output.stderr)
        ));
        assert!(
            output.status.success(),
            "`ah agent start --executor` failed; {}",
            h.log.hint()
        );
        let response: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|error| {
            panic!(
                "`ah agent start --output-format json` printed no task: {error}; {}",
                h.log.hint()
            )
        });
        response["session_ids"][0]
            .as_str()
            .or_else(|| response["sessionIds"][0].as_str())
            .unwrap_or_else(|| panic!("no session id in {response}; {}", h.log.hint()))
            .to_string()
    }

    /// One column of `session_id`'s row in the hub's database.
    fn read<T: rusqlite::types::FromSql>(&self, sql: &str, session_id: &str) -> Option<T> {
        rusqlite::Connection::open_with_flags(
            &self.db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .ok()?
        .query_row(sql, [session_id], |row| row.get::<_, T>(0))
        .ok()
    }

    /// Wait until the hub records `session_id` as ended, answering its status.
    fn wait_terminal(&self, h: &PracticeHarness, session_id: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(240);
        loop {
            let status: Option<String> =
                self.read("SELECT status FROM sessions WHERE id = ?1", session_id);
            if let Some(status) = status.filter(|status| {
                matches!(
                    status.as_str(),
                    "completed" | "failed" | "cancelled" | "stopped"
                )
            }) {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "the placed session {session_id} never ended; {}",
                h.log.hint()
            );
            std::thread::sleep(Duration::from_millis(300));
        }
    }
}

/// The user turn that carries the session's task text (`marker`). An agent may
/// put its own context blocks in the same message, so the turn is found by its
/// text rather than by position.
fn turn_carrying(request: &UpstreamRequest, marker: &str) -> String {
    request
        .user_texts()
        .into_iter()
        .find(|text| text.contains(marker))
        .unwrap_or_default()
}

/// A git repository with a first commit in a fresh directory on the shared
/// ZFS test dataset, removed when dropped.
struct ZfsWorkspace {
    path: PathBuf,
}

impl ZfsWorkspace {
    fn new() -> Self {
        let mount = fs_snapshots_test_harness::zfs::get_zfs_test_mount_point()
            .expect("the shared ZFS test dataset is mounted (`just create-test-filesystems`)");
        let path = mount.join(format!("ep2-resume-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create the ZFS workspace");
        fs::write(path.join("README.md"), "# EP2 resumed session\n").expect("seed the workspace");
        for args in [
            &["init", "-q"][..],
            &["add", "README.md"][..],
            &[
                "-c",
                "user.name=EP2",
                "-c",
                "user.email=ep2@example.invalid",
                "commit",
                "-q",
                "-m",
                "seed",
            ][..],
        ] {
            let status = Command::new("git").arg("-C").arg(&path).args(args).status().expect("git");
            assert!(status.success(), "git {args:?} in {}", path.display());
        }
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ZfsWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// One ZFS branch the resume machinery allocated for a session of this
/// harness's daemon, as its resource-intent ledger records it.
#[derive(Debug, Clone)]
struct ResumeBranch {
    /// `branch-resume-<id>` (`resume_machinery::zfs_resume_branch_id`).
    branch_id: String,
    /// The clone dataset (`<dataset>-ah_branch_<branch_id>`).
    clone: String,
    /// The clone's origin snapshot (`<dataset>@ah_snapshot_<branch_id>`).
    snapshot: String,
    /// The intent's lease id, which the clone's `ah:lease-id` carries.
    lease_id: String,
    /// The intent's state (`running`, `terminated`, …).
    state: String,
}

impl ResumeBranch {
    /// Whether the clone or its origin snapshot still exists.
    fn present(&self) -> bool {
        zfs_exists(&self.clone) || zfs_exists(&self.snapshot)
    }

    /// Destroy the clone and then its origin snapshot through the snapshots
    /// daemon's exact-identity delete — the substrate call the server's own
    /// resume cleanup makes (`ZfsResumeSubstrate::cleanup_workspace_exact`),
    /// which refuses unless the datasets' owner, branch and lease properties
    /// match. Used only when the server did not clean up (the cell failed
    /// before the session ended).
    fn destroy_exact(&self) -> anyhow::Result<()> {
        let token = format!(
            "zfs:cow-v2:{}:{}{}",
            self.snapshot.len(),
            self.snapshot,
            self.clone
        );
        ah_fs_snapshots::ZfsProvider::new()
            .cleanup_workspace_exact(&token, &self.branch_id, &self.lease_id)
            .map_err(anyhow::Error::from)
    }
}

/// Whether a ZFS dataset or snapshot exists (`zfs list` needs no privilege).
fn zfs_exists(name: &str) -> bool {
    Command::new("zfs")
        .args(["list", "-H", "-o", "name", name])
        .reliable_output()
        .is_ok_and(|output| output.status.success())
}

/// Every resume branch the daemon whose database is `db` recorded.
fn resume_branches(db: &Path) -> Vec<ResumeBranch> {
    let connection =
        rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect("open the daemon database");
    let mut statement = connection
        .prepare(
            "SELECT branch_id, planned_name, idempotency_token, state FROM resource_intents \
             WHERE provider = 'zfs' AND branch_id LIKE 'branch-resume-%'",
        )
        .expect("query the resource intents");
    statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .expect("read the resource intents")
        .filter_map(Result::ok)
        .map(|(branch_id, clone, lease_id, state)| {
            let dataset = clone
                .strip_suffix(&format!("-ah_branch_{branch_id}"))
                .unwrap_or(&clone)
                .to_string();
            ResumeBranch {
                snapshot: format!("{dataset}@ah_snapshot_{branch_id}"),
                branch_id,
                clone,
                lease_id,
                state,
            }
        })
        .collect()
}

/// Removes the ZFS branch a resumed session left on the shared test dataset.
///
/// A resume forks the session's workspace into a ZFS clone of the whole test
/// dataset, owned by the resumed session. Production removes it when that
/// session stops being active: the resume machinery's lifetime monitor, or a
/// stop, runs the intent's cleanup. [`Self::wait_for_server_cleanup`] is the
/// cell's assertion that it did. Dropped — on a failure, or before the session
/// ended — the guard asks the server to stop the session and waits for that
/// same cleanup, and destroys through the snapshots daemon only what is still
/// there, so a failing run does not leak datasets either. Declared after the
/// harness, so it is dropped while the daemon still runs.
struct ResumeBranchCleanup {
    db: PathBuf,
    base_url: String,
    session_id: String,
    log: PathBuf,
}

impl ResumeBranchCleanup {
    fn new(h: &PracticeHarness, session_id: &str) -> Self {
        Self {
            db: h.t.daemon_db_path().to_path_buf(),
            base_url: h.t.daemon_base_url().expect("the daemon's REST base URL"),
            session_id: session_id.to_string(),
            log: h.log.path.clone(),
        }
    }

    /// Wait until every resume branch of this daemon is `terminated` in the
    /// ledger and gone from ZFS, answering the branches as last seen and
    /// whether that happened within `within`.
    fn wait_for_server_cleanup(&self, within: Duration) -> (Vec<ResumeBranch>, bool) {
        let deadline = Instant::now() + within;
        loop {
            let branches = resume_branches(&self.db);
            let done =
                branches.iter().all(|branch| branch.state == "terminated" && !branch.present());
            if done || Instant::now() >= deadline {
                return (branches, done);
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    fn note(&self, text: &str) {
        if let Ok(mut file) = fs::OpenOptions::new().append(true).open(&self.log) {
            let _ = writeln!(file, "{text}");
        }
    }
}

impl Drop for ResumeBranchCleanup {
    fn drop(&mut self) {
        let (branches, done) = self.wait_for_server_cleanup(Duration::ZERO);
        if done {
            return;
        }
        // The production route first: a stopped session's resume cleanup.
        let stop = ureq::post(&format!(
            "{}/api/v1/sessions/{}/stop",
            self.base_url, self.session_id
        ))
        .send_json(json!({}));
        self.note(&format!(
            "resume cleanup guard: stop {} -> {:?}; branches {branches:?}",
            self.session_id,
            stop.map(|response| response.status())
        ));
        let (branches, done) = self.wait_for_server_cleanup(Duration::from_secs(60));
        if done {
            return;
        }
        for branch in branches.iter().filter(|branch| branch.present()) {
            let outcome = branch.destroy_exact();
            self.note(&format!(
                "resume cleanup guard: exact delete of {} -> {outcome:?}",
                branch.clone
            ));
        }
    }
}

/// Whether `request` continues a conversation: its messages include one the
/// model wrote. Counted by role rather than by text, because the model's turn
/// before a tool result may be a bare `tool_use` block with no text at all.
fn is_follow_up(request: &UpstreamRequest) -> bool {
    request.body["messages"]
        .as_array()
        .is_some_and(|messages| messages.iter().any(|m| m["role"] == "assistant"))
}

/// Every string of the request's top-level `system` field (Anthropic dialect).
fn collect_system_blocks(body: &Value, out: &mut Vec<String>) {
    match body.get("system") {
        Some(Value::String(text)) => out.push(text.clone()),
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    out.push(text.to_string());
                }
            }
        }
        _ => {}
    }
}

/// Assert `request`'s system text carries the base prompt, `role`'s prompt
/// and the base fragment, and that the task fragment is not in it.
fn assert_assembled(h: &PracticeHarness, path: &str, request: &UpstreamRequest, role: &str) {
    let system = request.system_text();
    assert_assembled_text(h, path, &system, role);
    assert!(
        !system.contains(TASK_FRAGMENT),
        "{path}: a task fragment reached the system prompt; {}",
        h.log.hint()
    );
}

/// Assert an agent with no system-prompt channel (an external ACP agent
/// behind `ah acp client`) received the assembled prompt in its first user
/// turn, the one carrying `marker`: the system text, then the task fragment,
/// then the task itself.
fn assert_assembled_in_first_turn(
    h: &mut PracticeHarness,
    path: &str,
    request: &UpstreamRequest,
    role: &str,
    marker: &str,
) {
    let turn = turn_carrying(request, marker);
    h.log.append(&format!("{path}: first user turn:\n{turn}"));
    assert_assembled_text(h, path, &turn, role);
    let role_at = turn.find(&role_heading(role)).expect("role");
    let task_fragment_at = turn.find(TASK_FRAGMENT).unwrap_or_else(|| {
        panic!(
            "{path}: the task fragment did not ride the first user turn; {}",
            h.log.hint()
        )
    });
    let task_at = turn.find(marker).expect("the task text");
    assert!(
        role_at < task_fragment_at && task_fragment_at < task_at,
        "{path}: the first user turn is the system text, then the task fragments, then the \
         task; {}",
        h.log.hint()
    );
}

/// Assert `text` carries the base prompt, then `role`'s prompt, with the
/// practices' base fragment and prompt program output, and no unexpanded
/// include marker.
fn assert_assembled_text(h: &PracticeHarness, path: &str, text: &str, role: &str) {
    let system = text;
    for (what, needle) in [
        ("the base prompt", lite_base_heading()),
        ("the role prompt", role_heading(role)),
        ("the practice's base fragment", BASE_FRAGMENT.to_string()),
        (
            "the practice's prompt program",
            PROGRAM_FRAGMENT.to_string(),
        ),
    ] {
        assert!(
            system.contains(&needle),
            "{path}: {what} ({needle:?}) did not reach the agent; {}",
            h.log.hint()
        );
    }
    let base_at = system.find(&lite_base_heading()).expect("base");
    let role_at = system.find(&role_heading(role)).expect("role");
    assert!(
        base_at < role_at,
        "{path}: the base prompt precedes the role prompt"
    );
    assert!(
        !system.contains("ah-lib:include"),
        "{path}: an unexpanded include marker reached the agent"
    );
}

fn seed_repository(repo: &Path) {
    fs::create_dir_all(repo.join("src")).expect("create src/");
    fs::write(repo.join("src/lib.rs"), "pub fn save() {}\n").expect("write src/lib.rs");
    for args in [
        &["add", "--", "src/lib.rs"][..],
        &["commit", "-q", "-m", "seed the reviewed module"][..],
    ] {
        let status = Command::new("git").arg("-C").arg(repo).args(args).status().expect("git");
        assert!(status.success(), "git {args:?}");
    }
}

// ---------------------------------------------------------------------------
// Verification entries
// ---------------------------------------------------------------------------

/// For each launch path — `ah agent start --role`, an `ah <agent>` launcher,
/// `ah session new`, `ah acp client --role` (an external ACP agent, which gets
/// the prompt in its first user turn), a server task session,
/// an SDK sub-session, a workflow's session operation, a remote
/// `ah agent start --role --server` launch, a session a hub places on an
/// organization's executor (a real enrollment daemon), a server session that
/// runs an external ACP agent, a timeline fork and an `ah review`
/// reviewer — a real agent run against the scenario LLM mock sends the
/// assembled prompt: the base prompt, then its role's prompt, with the enabled
/// practices' fragments, read from the proxy request log.
///
/// Each launch assembles its prompt exactly once: a counting practice's
/// prompt program appends a line per run, and every launch path adds exactly
/// one — the validation-time check, the delivered prompt and a sandboxed
/// launcher's relaunch inside its delegated cgroup scope all reuse that one
/// assembly — except the fork, which copies its parent's recorded snapshot
/// byte for byte and runs nothing.
///
/// @tag enabled-practices
/// @tag e2e
#[cfg(unix)]
#[test]
fn e2e_practices_prompt_reaches_agent_per_launch_path() {
    let mut h = PracticeHarness::new("e2e_practices_prompt_reaches_agent_per_launch_path");
    seed_repository(h.t.workspace());
    let counter = h.install_counting_practice();
    let mut runs = 0;
    let mut assert_one_run = |h: &PracticeHarness, path: &str, expected: usize| {
        let now = PracticeHarness::program_runs(&counter);
        assert_eq!(
            now - runs,
            expected,
            "{path}: the counting practice's prompt program ran {} time(s); a launch assembles \
             its prompt once; {}",
            now - runs,
            h.log.hint()
        );
        runs = now;
    };
    let assert_counted = |h: &PracticeHarness, path: &str, request: &UpstreamRequest| {
        assert!(
            request.system_text().contains(COUNTED_FRAGMENT),
            "{path}: the counting practice's fragment did not reach the agent; {}",
            h.log.hint()
        );
    };

    // Local launches: the user configuration file enables the practices.
    h.local_launch(
        &["agent", "start", "--agent", AGENT],
        "planning",
        "EP2-TASK[agent-start] Plan.",
    );
    let request = h.opening("EP2-TASK[agent-start]");
    assert_assembled(&h, "ah agent start --role", &request, "planning");
    assert_counted(&h, "ah agent start --role", &request);
    assert_one_run(&h, "ah agent start --role", 1);

    h.local_launch(&[AGENT], "research", "EP2-TASK[launcher] Research.");
    let request = h.opening("EP2-TASK[launcher]");
    assert_assembled(&h, "ah claude --role", &request, "research");
    assert_one_run(&h, "ah claude --role", 1);

    // In its default local sandbox a launcher relaunches itself inside a
    // delegated cgroup scope, and the relaunch validates its arguments again.
    // The prompt the outer launch assembled is handed to it, so the program
    // still runs once. This harness's mock-provider credentials do not reach a
    // sandboxed `claude` (it starts and reports that it is not logged in), so
    // this leg proves the single assembly across the relaunch, not delivery;
    // the unsandboxed legs prove delivery.
    let workspace = h.t.workspace().display().to_string();
    let (stdout, stderr, _) = h.ah(&[
        AGENT,
        "--role",
        "research",
        "--non-interactive",
        "--no-record",
        "--working-copy",
        "in-place",
        "--home-isolation",
        "host",
        "--cwd",
        workspace.as_str(),
        "EP2-TASK[sandboxed] Research.",
    ]);
    assert!(
        stderr.contains("Failed to execute agent in sandbox") || stdout.contains("EP2"),
        "premise: the sandboxed launch got past its relaunch and started its agent; {}",
        h.log.hint()
    );
    assert!(
        !stderr.contains("prompt fragment") && !stderr.contains("prompt program"),
        "the sandboxed launch's prompt assembly failed; {}",
        h.log.hint()
    );
    assert_one_run(
        &h,
        "sandboxed ah claude --role (delegated-scope relaunch)",
        1,
    );

    h.local_launch(
        &["session", "new", "--agent", AGENT],
        "auditor",
        "EP2-TASK[session-new] Audit.",
    );
    let request = h.opening("EP2-TASK[session-new]");
    assert_assembled(&h, "ah session new --role", &request, "auditor");
    assert_one_run(&h, "ah session new --role", 1);

    // `ah acp client --role`: an external ACP agent has no system-prompt
    // channel, so the assembled prompt rides its first user turn.
    h.local_acp_launch("implementation", "EP2-TASK[acp-client] Implement.");
    let request = h.opening("EP2-TASK[acp-client]");
    assert_assembled_in_first_turn(
        &mut h,
        "ah acp client --role",
        &request,
        "implementation",
        "EP2-TASK[acp-client]",
    );
    assert_one_run(&h, "ah acp client --role", 1);

    // Server sessions: the organization's fragment enables the practices.
    h.set_org_enabled("branch-rules", true);
    h.set_org_enabled("computed-guidance", true);
    h.set_org_enabled("counted-guidance", true);
    let (task, session) = h.server_session("implementation", "EP2-TASK[server] Implement.");
    h.wait_terminal(&session);
    let request = h.opening("EP2-TASK[server]");
    assert_assembled(&h, "server task session", &request, "implementation");
    assert_counted(&h, "server task session", &request);
    assert_one_run(&h, "server task session", 1);
    let task_turn = turn_carrying(&request, "EP2-TASK[server]");
    assert!(
        task_turn.contains(TASK_FRAGMENT),
        "server task session: the task fragment rides the first user turn; {}",
        h.log.hint()
    );
    let snapshot = h.snapshot(&session).expect("the server session recorded its snapshot");
    assert!(
        request
            .system_text()
            .contains(snapshot["system_text"].as_str().expect("text").trim_end()),
        "the agent received exactly the recorded system text; {}",
        h.log.hint()
    );

    let sub = h.sdk_sub_session(&task, "supervisor", "EP2-TASK[sdk-sub] Supervise.", &[]);
    h.wait_terminal(&sub);
    let request = h.opening("EP2-TASK[sdk-sub]");
    assert_assembled(&h, "SDK sub-session", &request, "supervisor");
    assert_one_run(&h, "SDK sub-session", 1);

    // A workflow's agent work: a `session` operation, which admits its
    // sub-session through the same route as `spawnSession`.
    let operation = h.workflow_session(
        &task,
        "planning",
        "EP2-TASK[workflow] Plan.",
        "ep2/workflow-plan",
    );
    h.wait_terminal(&operation);
    let request = h.opening("EP2-TASK[workflow]");
    assert_assembled(&h, "workflow session operation", &request, "planning");
    assert_one_run(&h, "workflow session operation", 1);
    assert!(
        h.snapshot(&operation).is_some_and(|snapshot| snapshot["role"] == "planning"),
        "the workflow's session recorded its own snapshot; {}",
        h.log.hint()
    );

    // A remote launch: the CLI names the role and the server assembles.
    let remote = h.remote_launch("research", "EP2-TASK[remote] Research.");
    h.wait_terminal(&remote);
    let request = h.opening("EP2-TASK[remote]");
    assert_assembled(&h, "ah agent start --role --server", &request, "research");
    assert_counted(&h, "ah agent start --role --server", &request);
    assert_one_run(&h, "ah agent start --role --server", 1);
    let remote_snapshot =
        h.snapshot(&remote).expect("the remote launch's session recorded its snapshot");
    assert_eq!(remote_snapshot["role"], "research");

    // A session placed on an organization's executor: the hub assembles the
    // role's prompt when it dispatches the session, and the executor delivers
    // it to the agent unchanged (`ExecuteAgent`'s `prompt_snapshot`).
    let hub = ExecutorHub::start(&mut h);
    for name in ["branch-rules", "computed-guidance", "counted-guidance"] {
        hub.enable(&mut h, name);
    }
    let placed = hub.place(&mut h, "implementation", "EP2-TASK[executor] Implement.");
    let status = hub.wait_terminal(&h, &placed);
    assert_eq!(
        status,
        "completed",
        "the session placed on the executor did not complete; {}",
        h.log.hint()
    );
    let placed_on: Option<String> = hub.read(
        "SELECT executor_id FROM hosted_executor_assignments WHERE session_id = ?1",
        &placed,
    );
    assert_eq!(
        placed_on.as_deref(),
        Some(hub.executor_id.as_str()),
        "the session ran on the hub's executor; {}",
        h.log.hint()
    );
    let request = h.opening("EP2-TASK[executor]");
    assert_assembled(
        &h,
        "session placed on an executor",
        &request,
        "implementation",
    );
    assert_counted(&h, "session placed on an executor", &request);
    assert_one_run(&h, "session placed on an executor", 1);
    assert!(
        turn_carrying(&request, "EP2-TASK[executor]").contains(TASK_FRAGMENT),
        "session placed on an executor: the task fragment rides the first user turn; {}",
        h.log.hint()
    );
    let hub_snapshot: Value = serde_json::from_str(
        &hub.read::<String>(
            "SELECT snapshot FROM session_prompt_snapshots WHERE session_id = ?1",
            &placed,
        )
        .unwrap_or_else(|| panic!("the hub recorded no snapshot; {}", h.log.hint())),
    )
    .expect("a JSON snapshot");
    assert!(
        request
            .system_text()
            .contains(hub_snapshot["system_text"].as_str().expect("text").trim_end()),
        "the executor's agent received exactly the system text the hub recorded; {}",
        h.log.hint()
    );
    drop(hub);

    // A server session that runs an external ACP agent: the executor hands
    // `ah acp client` the snapshot, which records the first-turn delivery.
    let (_, acp) = h.server_acp_session("implementation", "EP2-TASK[server-acp] Implement.");
    h.wait_terminal(&acp);
    let recorded = h.snapshot_raw(&acp);
    h.log.append(&format!("snapshot of the ACP session: {recorded:?}"));
    let request = h.opening("EP2-TASK[server-acp]");
    assert_assembled_in_first_turn(
        &mut h,
        "server session through ah acp client",
        &request,
        "implementation",
        "EP2-TASK[server-acp]",
    );
    assert_one_run(&h, "server session through ah acp client", 1);
    let acp_snapshot = h.snapshot(&acp).expect("the ACP session recorded its snapshot");
    assert_eq!(
        acp_snapshot["delivery"],
        "assembly",
        "an external ACP agent's prompt is recorded with the first-turn delivery; {}",
        h.log.hint()
    );
    assert!(
        turn_carrying(&request, "EP2-TASK[server-acp]")
            .contains(acp_snapshot["system_text"].as_str().expect("text").trim_end()),
        "the ACP agent received exactly the recorded system text; {}",
        h.log.hint()
    );

    // A timeline fork reuses its parent's expanded prompt byte for byte: the
    // recorded document is the parent's, and nothing is assembled again.
    let fork = h.fork(&session, "EP2-RESUME[fork] Continue from the fork.");
    h.wait_terminal(&fork);
    assert_eq!(
        h.snapshot_raw(&fork),
        h.snapshot_raw(&session),
        "the fork's recorded snapshot is its parent's, byte for byte; {}",
        h.log.hint()
    );
    let request = h
        .requests_with("EP2-RESUME[fork]")
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("the fork never reached the provider; {}", h.log.hint()));
    assert!(
        request
            .system_text()
            .contains(snapshot["system_text"].as_str().expect("text").trim_end()),
        "the fork sent its parent's system text; {}",
        h.log.hint()
    );
    assert_one_run(&h, "timeline fork", 0);

    // `ah review`: the review loop composes the reviewer's task prompt and
    // spawns it through the SDK with role `reviewer`.
    let run_dir = h.t.workspace().parent().expect("parent").join("ep2-review-run");
    let run_dir = run_dir.display().to_string();
    let (_, _, ok) = h.ah(&[
        "review",
        "codebase",
        "--agent",
        AGENT,
        "--reviewers",
        "architecture",
        "--no-sandbox",
        "--no-detach",
        "--path",
        "src",
        "--output-dir",
        run_dir.as_str(),
    ]);
    assert!(ok, "`ah review` failed; {}", h.log.hint());
    let request = h.opening("TOPIC: ARCHITECTURE / LAYERING / MODULE BOUNDARIES");
    assert_assembled(&h, "ah review reviewer", &request, "reviewer");
    assert_one_run(&h, "ah review reviewer", 1);
    let task_turn = turn_carrying(&request, "# REVIEW INVOCATION CONTEXT");
    assert!(
        task_turn.contains(TASK_FRAGMENT),
        "ah review reviewer: the task fragment and the composed reviewer prompt ride the first \
         user turn; {}",
        h.log.hint()
    );
}

/// Two server sessions with the same role and Extension set but different
/// milestones and task text send byte-identical system text in the proxy
/// request log; a `target = "task"` fragment appears only in the first user
/// turn.
///
/// @tag enabled-practices
/// @tag e2e
#[test]
fn e2e_practices_system_prefix_excludes_task_context() {
    let mut h = PracticeHarness::new("e2e_practices_system_prefix_excludes_task_context");
    h.set_org_enabled("branch-rules", true);
    h.set_org_enabled("computed-guidance", true);
    let (_, first) = h.server_session(
        "implementation",
        "EP2-TASK[prefix-one] Implement milestone M1 of milestones/alpha.milestones.org: the parser.",
    );
    let (_, second) = h.server_session(
        "implementation",
        "EP2-TASK[prefix-two] Implement milestone M7 of milestones/omega.milestones.org: the \
         renderer, after the progress report shows 3 of 9 tests passing.",
    );
    h.wait_terminal(&first);
    h.wait_terminal(&second);

    let one = h.opening("EP2-TASK[prefix-one]");
    let two = h.opening("EP2-TASK[prefix-two]");
    let block_one = h.assembled_block(&one);
    let block_two = h.assembled_block(&two);
    assert_eq!(
        block_one,
        block_two,
        "two sessions with one role and configuration sent different system text; {}",
        h.log.hint()
    );
    // Non-vacuity: the identical block is the assembled prompt, practices
    // included, and the two sessions' task texts really differ.
    assert!(block_one.contains(BASE_FRAGMENT) && block_one.contains(PROGRAM_FRAGMENT));
    for marker in [
        "alpha",
        "omega",
        "M1",
        "M7",
        "prefix-one",
        "prefix-two",
        "3 of 9",
    ] {
        assert!(
            !block_one.contains(marker),
            "task context '{marker}' leaked into the system text"
        );
    }
    let (snap_one, snap_two) = (
        h.snapshot(&first).expect("snapshot one"),
        h.snapshot(&second).expect("snapshot two"),
    );
    assert_eq!(snap_one["system_sha256"], snap_two["system_sha256"]);
    assert_eq!(snap_one["system_text"], snap_two["system_text"]);

    // The task fragment: in the first user turn of every request of each
    // session, and in no other user turn and never in the system text.
    for marker in ["EP2-TASK[prefix-one]", "EP2-TASK[prefix-two]"] {
        let requests = h.requests_with(marker);
        assert!(!requests.is_empty());
        for request in &requests {
            assert!(
                !request.system_text().contains(TASK_FRAGMENT),
                "{marker}: in the system text"
            );
            let users = request.user_texts();
            let carrying: Vec<usize> = users
                .iter()
                .enumerate()
                .filter(|(_, text)| text.contains(TASK_FRAGMENT))
                .map(|(index, _)| index)
                .collect();
            let first_with_task = users.iter().position(|text| text.contains(marker));
            assert_eq!(
                carrying,
                first_with_task.into_iter().collect::<Vec<_>>(),
                "{marker}: the task fragment rides exactly the first user turn; {}",
                h.log.hint()
            );
        }
    }
}

/// Disabling a practice removes its text from new sessions, while a session
/// that was running when it was disabled and a session resumed afterwards keep
/// their snapshot.
///
/// @tag enabled-practices
/// @tag e2e
// The snapshots daemon (and its client) is Unix-only.
#[cfg(unix)]
#[test]
fn e2e_practices_disabled_practice_absent_from_new_sessions() {
    // The private daemon's hermetic HOME hides the default location of this
    // checkout's snapshots daemon, which the resume below needs to fork the
    // session's ZFS workspace; resolve it here, where the real one is visible,
    // and hand it down. Each nextest case runs in its own process.
    let snapshots_socket =
        ah_fs_snapshots_daemon::client::DaemonClient::new().socket_path().to_string();
    std::env::set_var(
        ah_fs_snapshots_daemon::client::DaemonClient::SOCKET_ENV_VAR,
        &snapshots_socket,
    );
    let mut h = PracticeHarness::new("e2e_practices_disabled_practice_absent_from_new_sessions");
    h.log.append(&format!("snapshots daemon socket: {snapshots_socket}"));
    h.set_org_enabled("branch-rules", true);
    h.set_org_enabled("computed-guidance", true);

    // A session that is still running when the practice is disabled: its
    // agent waits on a release file before its second request.
    let release = h.t.workspace().parent().expect("parent").join("ep2-release-running");
    let prompt = format!(
        "EP2-HOLD[running] Wait for the release file `{}` and then finish.",
        release.display()
    );
    // Resuming forks the session's workspace copy-on-write, so the session
    // runs in a repository on the shared ZFS test dataset
    // (`just create-test-filesystems`), served by this checkout's snapshots
    // daemon; an ordinary directory's git provider cannot branch that way.
    let zfs = ZfsWorkspace::new();
    let (_, running) = h.server_session_at("implementation", &prompt, "in_place", zfs.path());
    // Dropped before the harness: whatever happens below, the ZFS branch the
    // resume allocates does not outlive the cell.
    let resume_cleanup = ResumeBranchCleanup::new(&h, &running);
    let deadline = Instant::now() + Duration::from_secs(180);
    while h.requests_with("EP2-HOLD[running]").is_empty() {
        assert!(
            Instant::now() < deadline,
            "the held session never reached the provider; {}",
            h.log.hint()
        );
        std::thread::sleep(Duration::from_millis(300));
    }
    let snapshot_before = h.snapshot(&running).expect("the running session's snapshot");

    // Disable the practice while it runs.
    h.set_org_enabled("branch-rules", false);

    // A NEW session no longer carries it…
    let (_, fresh) = h.server_session("implementation", "EP2-TASK[after-disable] Implement.");
    h.wait_terminal(&fresh);
    let request = h.opening("EP2-TASK[after-disable]");
    let system = request.system_text();
    assert!(
        system.contains(&lite_base_heading()),
        "the new session is still assembled"
    );
    assert!(
        system.contains(PROGRAM_FRAGMENT),
        "a still-enabled practice still reaches it"
    );
    assert!(
        !system.contains(BASE_FRAGMENT),
        "a practice disabled before the session was created reached it; {}",
        h.log.hint()
    );
    assert!(!request.user_texts().iter().any(|text| text.contains(TASK_FRAGMENT)));

    // …while the running session's next request still does.
    fs::write(&release, "go").expect("release the held session");
    h.wait_terminal(&running);
    let held = h.requests_with("EP2-HOLD[running]");
    for request in &held {
        h.log.append(&format!(
            "held request: follow-up={} users={:?}",
            is_follow_up(request),
            request
                .user_texts()
                .iter()
                .map(|text| text.chars().take(160).collect::<String>())
                .collect::<Vec<_>>()
        ));
    }
    let follow_up = held.iter().find(|request| is_follow_up(request)).unwrap_or_else(|| {
        panic!(
            "the held session sent no request after its tool ran; {}",
            h.log.hint()
        )
    });
    assert!(
        follow_up.system_text().contains(BASE_FRAGMENT),
        "the running session lost its practice text when it was disabled; {}",
        h.log.hint()
    );
    assert_eq!(
        h.snapshot(&running),
        Some(snapshot_before.clone()),
        "the snapshot is unchanged"
    );

    // A resumed session keeps its snapshot too: the relaunch re-applies the
    // recorded system text, not today's configuration.
    // A turn sent to the dormant session resumes it: the relaunch forks its
    // workspace, restores its conversation and takes the turn as its initial
    // prompt (`specs/Session-Lifecycle.md` § Resume). The session settles after
    // its agent exits (the recorder's final frames); a turn that races that
    // settlement is refused, so it is retried until the session takes it.
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let (status, body) =
            h.t.rest_post(
                &format!("/sessions/{running}/prompt"),
                json!({ "message": "EP2-RESUME[running] Continue." }),
            )
            .expect("send the resumed turn");
        h.log.append(&format!(
            "POST /sessions/{running}/prompt -> {status} {body}"
        ));
        if status < 300 && body["accepted"] == true {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the dormant session never took the resumed turn; {}",
            h.log.hint()
        );
        std::thread::sleep(Duration::from_secs(2));
    }
    let deadline = Instant::now() + Duration::from_secs(240);
    let resumed = loop {
        if let Some(request) = h.requests_with("EP2-RESUME[running]").into_iter().next() {
            break request;
        }
        if Instant::now() >= deadline {
            let daemon = fs::read_to_string(h.t.daemon_log_file()).unwrap_or_default();
            let lines: Vec<&str> = daemon
                .lines()
                .filter(|line| {
                    line.contains("Executing command")
                        || line.contains("ERROR")
                        || line.contains("resum")
                        || line.contains("deliver")
                })
                .collect();
            h.log.append(&format!(
                "--- daemon log (launches) ---\n{}",
                lines.join("\n")
            ));
        }
        assert!(
            Instant::now() < deadline,
            "the resumed session never reached the provider; {}",
            h.log.hint()
        );
        std::thread::sleep(Duration::from_millis(300));
    };
    assert!(
        resumed.system_text().contains(BASE_FRAGMENT),
        "the resumed session was re-assembled from today's configuration instead of reusing \
         its snapshot; {}",
        h.log.hint()
    );
    assert!(resumed.system_text().contains(&lite_base_heading()));
    assert_eq!(
        h.snapshot(&running),
        Some(snapshot_before),
        "the snapshot is unchanged"
    );

    // The resume forked the workspace into a ZFS clone of the shared test
    // dataset. Once the resumed session ends, the server's resume cleanup
    // removes the clone and its origin snapshot; nothing is left behind.
    h.wait_terminal(&running);
    let (branches, cleaned) = resume_cleanup.wait_for_server_cleanup(Duration::from_secs(120));
    h.log.append(&format!(
        "resume branches after the session ended: {branches:?}"
    ));
    assert!(
        !branches.is_empty(),
        "the resume allocated no ZFS branch, so the cleanup below proves nothing; {}",
        h.log.hint()
    );
    assert!(
        cleaned,
        "the resumed session's ZFS branch outlived it: {branches:?}; {}",
        h.log.hint()
    );
}

/// A session spawns an SDK sub-session of another role after a practice is
/// disabled: the sub-session's prompt carries that practice's fragment for its
/// own role and its snapshot records the parent's Extension versions.
///
/// The parent is started with a per-task option override on the task request
/// (`extras.with[].options`), which is not part of any configuration layer:
/// the sub-session's fragment text carries the parent's override, not the
/// option's default, because the snapshot records the per-task selections and
/// the sub-session applies them.
///
/// @tag enabled-practices
/// @tag e2e
#[test]
fn e2e_practices_sub_session_inherits_parent_snapshot() {
    const OVERRIDE: &str = "Land every change on the `ep2-override` branch";
    const DEFAULT: &str = "Land every change on the `agents` branch";
    let mut h = PracticeHarness::new("e2e_practices_sub_session_inherits_parent_snapshot");
    h.set_org_enabled("branch-rules", true);
    h.set_org_enabled("computed-guidance", true);
    let workspace = h.t.workspace().to_path_buf();
    let (task, parent) = h.server_session_with(
        "implementation",
        "EP2-TASK[parent] Implement.",
        "in_place",
        &workspace,
        Some(json!({
            "with": [{ "name": "branch-rules", "options": { "landing-branch": "ep2-override" } }],
        })),
    );
    h.wait_terminal(&parent);
    let parent_snapshot = h.snapshot(&parent).expect("the parent's snapshot");
    let parent_request = h.opening("EP2-TASK[parent]");
    assert!(
        parent_request.system_text().contains(OVERRIDE),
        "premise: the parent's per-task option override shaped its fragment; {}",
        h.log.hint()
    );
    assert_eq!(
        parent_snapshot["extension_options"],
        json!({ "branch-rules": { "landing-branch": "ep2-override" } }),
        "the parent's snapshot records its per-task option selections"
    );

    h.set_org_enabled("branch-rules", false);

    let child = h.sdk_sub_session(&task, "reviewer", "EP2-TASK[child] Review.", &[&parent]);
    // Control: a sub-session with no parent assembles from today's
    // configuration, without the disabled practice.
    let orphan = h.sdk_sub_session(&task, "reviewer", "EP2-TASK[orphan] Review.", &[]);
    h.wait_terminal(&child);
    h.wait_terminal(&orphan);

    let request = h.opening("EP2-TASK[child]");
    let system = request.system_text();
    assert!(system.contains(&lite_base_heading()));
    assert!(
        system.contains(&role_heading("reviewer")),
        "the sub-session assembled ITS OWN role"
    );
    assert!(
        !system.contains(&role_heading("implementation")),
        "the sub-session must not reuse the parent's role prompt"
    );
    assert!(
        system.contains(BASE_FRAGMENT),
        "the practice disabled after the parent started did not reach its sub-session; {}",
        h.log.hint()
    );
    assert!(
        system.contains(OVERRIDE) && !system.contains(DEFAULT),
        "the sub-session lost the parent's per-task option override; {}",
        h.log.hint()
    );
    assert!(
        turn_carrying(&request, "EP2-TASK[child]").contains(TASK_FRAGMENT),
        "the reviewer's task fragment rides its first turn"
    );

    let orphan_request = h.opening("EP2-TASK[orphan]");
    assert!(
        !orphan_request.system_text().contains(BASE_FRAGMENT),
        "control: a parentless sub-session still received the disabled practice; {}",
        h.log.hint()
    );

    let child_snapshot = h.snapshot(&child).expect("the child's snapshot");
    assert_eq!(child_snapshot["role"], "reviewer");
    assert_eq!(
        child_snapshot["task_extensions"], parent_snapshot["task_extensions"],
        "the sub-session recorded the parent's task Extension set and versions"
    );
    assert_eq!(
        child_snapshot["extension_options"], parent_snapshot["extension_options"],
        "the sub-session recorded the parent's per-task option selections"
    );
    let versions = |snapshot: &Value| -> Vec<(String, String)> {
        snapshot["extensions"]
            .as_array()
            .expect("extensions")
            .iter()
            .map(|e| {
                (
                    e["name"].as_str().unwrap_or_default().to_string(),
                    e["content_hash"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect()
    };
    let parent_versions = versions(&parent_snapshot);
    for version in versions(&child_snapshot) {
        assert!(
            parent_versions.contains(&version),
            "the sub-session assembled {version:?}, which is not the parent's version"
        );
    }
    assert!(versions(&child_snapshot).iter().any(|(name, _)| name == "branch-rules"));
}

/// A fragment whose `path` names an admin `ah-db://` virtual file is installed
/// (`ah extensions add --from`) and resolved by the server: a server session's
/// prompt carries the file's content as the organization's `config_files`
/// table holds it, and its snapshot records what was read. After the
/// administrator edits the file, a sub-session of that session keeps the
/// content its parent read (it inherits the snapshot) while a new session
/// reads the edit. A local launch with no server configured reads the file
/// from this machine's database, the local deployment's (tenant zero), which
/// the local server shares; a local launch configured to use a remote server,
/// which holds the organization's virtual files, refuses the fragment, naming
/// the server route that resolves it.
///
/// @tag enabled-practices
/// @tag e2e
#[test]
fn e2e_practices_db_fragment_resolved_by_server() {
    const REFERENCE: &str = "ah-db://$org/prompts/ep2-guidance.md";
    const FIRST: &str = "## Org guidance (EP2-VIRTUAL-FIRST)\n\nCite the org policy.\n";
    const EDITED: &str = "## Org guidance (EP2-VIRTUAL-EDITED)\n\nCite the new policy.\n";
    let mut h = PracticeHarness::new("e2e_practices_db_fragment_resolved_by_server");

    let source = h.t.workspace().parent().expect("parent").join("ep2-sources/org-guidance");
    fs::create_dir_all(&source).expect("source dir");
    fs::write(
        source.join("extension.toml"),
        format!(
            "name = \"org-guidance\"\nversion = \"1.0.0\"\ndescription = \"EP2 fixture\"\n\n\
             [[prompt_fragments]]\nid = \"org\"\ntarget = \"role\"\npath = \"{REFERENCE}\"\n"
        ),
    )
    .expect("manifest");
    let source = source.display().to_string();
    let (_, _, ok) = h.ah(&[
        "extensions",
        "add",
        "--from",
        source.as_str(),
        "org-guidance",
    ]);
    assert!(
        ok,
        "an ah-db:// fragment was refused at install; {}",
        h.log.hint()
    );
    vouch_for(h.t.ah_home(), "org-guidance");

    // A local launch with no server configured reads the organization's
    // virtual file from this machine's database, which the local server shares.
    h.seed_org_virtual_file("prompts/ep2-guidance.md", FIRST);
    h.write_user_config("[extensions.org-guidance]\nenabled = true\n");
    h.local_launch(
        &["agent", "start", "--agent", AGENT],
        "implementation",
        "EP2-TASK[local-virtual] Implement.",
    );
    let request = h.opening("EP2-TASK[local-virtual]");
    assert!(
        request.system_text().contains("EP2-VIRTUAL-FIRST"),
        "the virtual file's content did not reach the local launch; {}",
        h.log.hint()
    );
    assert!(request.system_text().contains(&lite_base_heading()));

    // A local launch configured to use a remote server cannot read that
    // server's virtual files, and refuses before it starts anything.
    let server = h.t.daemon_base_url().expect("the daemon's REST base URL");
    let workspace = h.t.workspace().display().to_string();
    let args = [
        "agent",
        "start",
        "--agent",
        AGENT,
        "--role",
        "implementation",
        "--non-interactive",
        "--no-record",
        "--cwd",
        workspace.as_str(),
        "--prompt",
        "EP2-TASK[remote-configured-virtual] Implement.",
    ];
    let (stdout, stderr, ok) = h.t.run_ah_with_env(&args, &[("AH_REMOTE_SERVER", &server)]);
    h.log.append(&format!(
        "$ AH_REMOTE_SERVER={server} ah {}\nok={ok}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}",
        args.join(" ")
    ));
    assert!(
        !ok,
        "a launch configured to use a remote server delivered an ah-db:// fragment it cannot \
         read; {}",
        h.log.hint()
    );
    assert!(
        stderr.contains(REFERENCE) && stderr.contains("--server"),
        "the refusal names the virtual file and the route that resolves it; {}",
        h.log.hint()
    );
    assert!(
        h.requests_with("EP2-TASK[remote-configured-virtual]").is_empty(),
        "the refused launch started its agent; {}",
        h.log.hint()
    );
    h.write_user_config("");

    // The server reads it at the session's organization scope.
    h.set_org_enabled("org-guidance", true);
    let (task, parent) = h.server_session("implementation", "EP2-TASK[virtual] Implement.");
    h.wait_terminal(&parent);
    let request = h.opening("EP2-TASK[virtual]");
    assert!(
        request.system_text().contains("EP2-VIRTUAL-FIRST"),
        "the virtual file's content did not reach the server session; {}",
        h.log.hint()
    );
    assert!(request.system_text().contains(&lite_base_heading()));
    let snapshot = h.snapshot(&parent).expect("the session's snapshot");
    assert_eq!(snapshot["virtual_files"][REFERENCE], FIRST);

    // The administrator edits the file.
    let connection =
        rusqlite::Connection::open(h.t.daemon_db_path()).expect("open the daemon database");
    let edited = connection
        .execute(
            "UPDATE config_files SET content = ?1, version = version + 1 \
             WHERE org_id = ?2 AND scope = 'org' AND name = 'prompts/ep2-guidance.md'",
            rusqlite::params![EDITED, DEFAULT_TENANT],
        )
        .expect("edit the virtual file");
    assert_eq!(edited, 1, "the virtual file was edited");
    drop(connection);

    let child = h.sdk_sub_session(
        &task,
        "reviewer",
        "EP2-TASK[virtual-child] Review.",
        &[&parent],
    );
    let fresh = h.sdk_sub_session(&task, "reviewer", "EP2-TASK[virtual-fresh] Review.", &[]);
    h.wait_terminal(&child);
    h.wait_terminal(&fresh);
    let child_request = h.opening("EP2-TASK[virtual-child]");
    assert!(
        child_request.system_text().contains("EP2-VIRTUAL-FIRST")
            && !child_request.system_text().contains("EP2-VIRTUAL-EDITED"),
        "the sub-session did not keep the virtual file its parent read; {}",
        h.log.hint()
    );
    let fresh_request = h.opening("EP2-TASK[virtual-fresh]");
    assert!(
        fresh_request.system_text().contains("EP2-VIRTUAL-EDITED"),
        "a new session did not read the edited virtual file; {}",
        h.log.hint()
    );
}

/// A fragment-only Extension is accepted in a role's `with` set and its
/// fragment reaches only that role's sessions; a manifest with a fragment and
/// `affects_sessions = false`, and a fragment file containing an include
/// marker, are rejected at install (`ah extensions add --from`).
///
/// Both selection surfaces are covered: the configuration's `[roles.reviewer]`
/// on local launches, and a REST task request's `extras.roles.<role>` (EX14) on
/// server sessions — the task's own session, which the server assembles
/// afresh, and the SDK sub-sessions of each role spawned under it, which
/// assemble from its snapshot. On the server leg a role's `with` adds the
/// fragment-only Extension and overrides a task-level option for that role
/// alone, and another role's `without` removes a task-level fragment Extension
/// from that role alone; each is checked in the request the agent sent.
///
/// @tag enabled-practices
/// @tag e2e
#[test]
fn e2e_practices_fragment_extension_selectable_per_role() {
    let mut h = PracticeHarness::new("e2e_practices_fragment_extension_selectable_per_role");
    let sources = h.t.workspace().parent().expect("parent").join("ep2-sources");
    let write_source = |name: &str, manifest_extra: &str, fragment: &str| -> PathBuf {
        let dir = sources.join(name);
        fs::create_dir_all(dir.join("prompts")).expect("source dirs");
        fs::write(
            dir.join("extension.toml"),
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"EP2 fixture\"\n\
                 {manifest_extra}\n[[prompt_fragments]]\nid = \"guidance\"\ntarget = \"role\"\n\
                 path = \"prompts/guidance.md\"\n"
            ),
        )
        .expect("manifest");
        fs::write(dir.join("prompts/guidance.md"), fragment).expect("fragment");
        dir
    };

    // Rejected at install: a fragment beside `affects_sessions = false`…
    let declared_false = write_source(
        "ep2-declared-false",
        "affects_sessions = false\n",
        "Fragment text.\n",
    );
    let source = declared_false.display().to_string();
    let (_, stderr, ok) = h.ah(&[
        "extensions",
        "add",
        "--from",
        source.as_str(),
        "ep2-declared-false",
    ]);
    assert!(
        !ok,
        "a fragment beside affects_sessions = false was installed; {}",
        h.log.hint()
    );
    assert!(
        stderr.contains("affects_sessions"),
        "the refusal says why: {stderr}"
    );
    assert!(!h.t.ah_home().join("extensions/ep2-declared-false").exists());

    // …and a fragment file carrying an include marker.
    let with_marker = write_source(
        "ep2-include-marker",
        "",
        "<!-- ah-lib:include roles/fragments/session-capabilities-lite.md -->\n",
    );
    let source = with_marker.display().to_string();
    let (_, stderr, ok) = h.ah(&[
        "extensions",
        "add",
        "--from",
        source.as_str(),
        "ep2-include-marker",
    ]);
    assert!(
        !ok,
        "a fragment file with an include marker was installed; {}",
        h.log.hint()
    );
    assert!(
        stderr.contains("ah-lib:include"),
        "the refusal names the marker: {stderr}"
    );
    assert!(!h.t.ah_home().join("extensions/ep2-include-marker").exists());

    // Accepted: a fragment-only Extension, selected for the reviewer role only
    // and not enabled for the task.
    let fragment_only = write_source(
        "ep2-reviewer-guidance",
        "",
        "## Reviewer guidance (EP2-ROLE-ONLY)\n\nCheck the change against its spec.\n",
    );
    let source = fragment_only.display().to_string();
    let (_, _, ok) = h.ah(&[
        "extensions",
        "add",
        "--from",
        source.as_str(),
        "ep2-reviewer-guidance",
    ]);
    assert!(
        ok,
        "the fragment-only Extension was refused at install; {}",
        h.log.hint()
    );
    vouch_for(h.t.ah_home(), "ep2-reviewer-guidance");
    h.write_user_config("[roles.reviewer]\nwith = [\"ep2-reviewer-guidance\"]\n");

    h.local_launch(&[AGENT], "reviewer", "EP2-TASK[role-reviewer] Review.");
    h.local_launch(
        &[AGENT],
        "implementation",
        "EP2-TASK[role-implementation] Implement.",
    );
    let reviewer = h.opening("EP2-TASK[role-reviewer]");
    let implementation = h.opening("EP2-TASK[role-implementation]");
    assert!(
        reviewer.system_text().contains("EP2-ROLE-ONLY"),
        "the role-selected fragment did not reach the reviewer's session; {}",
        h.log.hint()
    );
    assert!(
        !implementation.system_text().contains("EP2-ROLE-ONLY"),
        "a fragment selected for the reviewer role reached an implementation session; {}",
        h.log.hint()
    );
    // Both sessions are assembled, so the absence above is about the role.
    assert!(implementation.system_text().contains(BASE_FRAGMENT));

    // The server leg: the selection rides the task request instead of the
    // configuration, which no longer names the role.
    const TASK_BRANCH: &str = "Land every change on the `ep2-task` branch";
    const REVIEWER_BRANCH: &str = "Land every change on the `ep2-reviewer` branch";
    h.write_user_config("");
    h.set_org_enabled("branch-rules", true);
    h.set_org_enabled("computed-guidance", true);
    let extras = json!({
        "with": [{ "name": "branch-rules", "options": { "landing-branch": "ep2-task" } }],
        "roles": {
            "reviewer": {
                "with": [
                    "ep2-reviewer-guidance",
                    { "name": "branch-rules", "options": { "landing-branch": "ep2-reviewer" } },
                ],
            },
            "implementation": { "without": ["computed-guidance"] },
        },
    });
    let workspace = h.t.workspace().to_path_buf();
    let (_, fresh_reviewer) = h.server_session_with(
        "reviewer",
        "EP2-TASK[srv-reviewer] Review.",
        "in_place",
        &workspace,
        Some(extras.clone()),
    );
    let (task, parent) = h.server_session_with(
        "implementation",
        "EP2-TASK[srv-implementation] Implement.",
        "in_place",
        &workspace,
        Some(extras),
    );
    h.wait_terminal(&fresh_reviewer);
    h.wait_terminal(&parent);
    let sub_reviewer = h.sdk_sub_session(
        &task,
        "reviewer",
        "EP2-TASK[srv-sub-reviewer] Review.",
        &[&parent],
    );
    let sub_implementation = h.sdk_sub_session(
        &task,
        "implementation",
        "EP2-TASK[srv-sub-implementation] Implement.",
        &[&parent],
    );
    h.wait_terminal(&sub_reviewer);
    h.wait_terminal(&sub_implementation);

    for (marker, path) in [
        ("EP2-TASK[srv-reviewer]", "the task's reviewer session"),
        ("EP2-TASK[srv-sub-reviewer]", "an SDK reviewer sub-session"),
    ] {
        let system = h.opening(marker).system_text();
        assert!(
            system.contains(&role_heading("reviewer")),
            "premise: {path} assembled the reviewer role; {}",
            h.log.hint()
        );
        assert!(
            system.contains("EP2-ROLE-ONLY"),
            "the task request's `roles.reviewer.with` fragment did not reach {path}; {}",
            h.log.hint()
        );
        assert!(
            system.contains(REVIEWER_BRANCH) && !system.contains(TASK_BRANCH),
            "the reviewer's own option did not override the task's in {path}; {}",
            h.log.hint()
        );
        assert!(
            system.contains(PROGRAM_FRAGMENT),
            "`roles.implementation.without` removed a practice from {path}; {}",
            h.log.hint()
        );
    }
    for (marker, path) in [
        (
            "EP2-TASK[srv-implementation]",
            "the task's implementation session",
        ),
        (
            "EP2-TASK[srv-sub-implementation]",
            "an SDK implementation sub-session",
        ),
    ] {
        let system = h.opening(marker).system_text();
        assert!(
            system.contains(&role_heading("implementation")),
            "premise: {path} assembled the implementation role; {}",
            h.log.hint()
        );
        assert!(
            !system.contains("EP2-ROLE-ONLY"),
            "a fragment the task request selected for the reviewer reached {path}; {}",
            h.log.hint()
        );
        assert!(
            system.contains(TASK_BRANCH) && !system.contains(REVIEWER_BRANCH),
            "{path} lost the task's option or took the reviewer's; {}",
            h.log.hint()
        );
        assert!(
            !system.contains(PROGRAM_FRAGMENT),
            "`roles.implementation.without` did not remove the task-level practice from \
             {path}; {}",
            h.log.hint()
        );
        assert!(
            system.contains(BASE_FRAGMENT),
            "{path} kept the task's other practice; {}",
            h.log.hint()
        );
    }

    // The sub-sessions applied the selections their parent's snapshot
    // recorded, and recorded them in turn for their own sub-sessions.
    let parent_snapshot = h.snapshot(&parent).expect("the task session's snapshot");
    assert_eq!(
        parent_snapshot["role_selections"]["reviewer"]["with"],
        json!(["ep2-reviewer-guidance", "branch-rules"]),
        "the task session's snapshot records the request's per-role selections"
    );
    assert_eq!(
        parent_snapshot["role_selections"]["implementation"]["without"],
        json!(["computed-guidance"])
    );
    for child in [&sub_reviewer, &sub_implementation] {
        let snapshot = h.snapshot(child).expect("the sub-session's snapshot");
        assert_eq!(
            snapshot["role_selections"], parent_snapshot["role_selections"],
            "a sub-session inherits its parent's per-role selections"
        );
    }
    let reviewer_snapshot = h.snapshot(&fresh_reviewer).expect("the reviewer's snapshot");
    let guidance = reviewer_snapshot["extensions"]
        .as_array()
        .expect("extensions")
        .iter()
        .find(|extension| extension["name"] == "ep2-reviewer-guidance")
        .unwrap_or_else(|| panic!("the reviewer's set names the selection: {reviewer_snapshot}"));
    assert!(
        guidance["origin"]
            .as_str()
            .unwrap_or_default()
            .contains("extras.roles.reviewer.with"),
        "the origin names the task request's role selection: {guidance}"
    );
}
