// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which layer's `[sudo]` counts for a real `ah agent start`, also for the one that
//! `ah manager run` starts
//! (`specs/Configuration.md`, "`[sudo]` Section").
//!
//! The `ah` binary, its configuration files, the workspace and the task inputs that
//! the daemon hands to a launch are real. Stand-ins:
//!
//! - `sudo`: a script that notes its arguments, runs nothing and succeeds, as with a
//!   ticket that is still valid. `ah` takes it from `AH_SUDO_REAL_SUDO`, before any
//!   other place, so no case reaches the host's `sudo`.
//! - `claude`: a script that notes the commands its broker allows, and whether it may be
//!   asked for others. The broker is armed before the agent starts and gives them to it.
//! - The program that the broker's shim names, which no case runs.
//! - For a daemon, the `ah` it launches sessions with: a script that notes the sudo
//!   settings it is handed and then runs the real one. The adapter that a daemon needs
//!   to start does nothing.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ah_local_db::{
    ConfigFragmentsStore, DEFAULT_TENANT_ID, Database, FragmentScope, NewConfigFragment, PoolConfig,
};
use ah_process_output::ReliableOutput as _;
use ah_rest_server::task_config::{TaskConfigInputs, TaskDbLayer, TaskDbScope, TaskEnrolledSource};

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/private_daemon.rs"]
mod private_daemon;

/// The user's settings.
const USERS: &str = "[sudo]\nallowed-commands = \"made-up-users\"\n";
/// Another layer's.
const OTHERS: &str = "[sudo]\nallowed-commands = \"made-up-others\"\n";
/// The same, which the layer also pins.
const OTHERS_PINNED: &str =
    "enforced = [\"sudo\"]\n[sudo]\nallowed-commands = \"made-up-others\"\n";
/// What the agent notes when it has no broker.
const NONE: &str = "none";

/// What a launch did.
struct Launch {
    stderr: String,
    /// The commands that the agent's broker allows.
    allowed: String,
    /// `1` when the agent may ask its broker for other commands.
    asks: String,
    /// The arguments of each call of the stand-in for `sudo`.
    sudo: Vec<String>,
    /// The sudo settings that a daemon handed to each `ah` it ran.
    handed: Vec<String>,
}

impl Launch {
    /// The broker allows `expected`, or there is none.
    #[track_caller]
    fn assert_allows(&self, expected: &str) {
        assert_eq!(self.allowed, expected);
        let validated = self.sudo.iter().any(|call| call == "-v");
        assert_eq!(validated, expected != NONE, "{:?}", self.sudo);
    }

    /// The daemon handed on these settings and no others.
    #[track_caller]
    fn assert_handed(&self, expected: &str) {
        assert!(!self.handed.is_empty(), "the daemon ran no `ah`");
        assert!(
            self.handed.iter().all(|settings| settings == expected),
            "{:?}",
            self.handed
        );
    }

    /// The daemon handed on nothing of what a file or its shell allows.
    #[track_caller]
    fn assert_handed_nothing(&self) {
        assert!(!self.handed.is_empty(), "the daemon ran no `ah`");
        assert!(
            self.handed.iter().all(|settings| !settings.contains("made-up")),
            "{:?}",
            self.handed
        );
    }

    /// `ah` says that it ignored the value of `layer`, without the value.
    #[track_caller]
    fn assert_ignored(&self, layer: &str) {
        self.assert_ignored_by(layer, 1);
    }

    /// The same, said by each of `processes` that load the configuration.
    #[track_caller]
    fn assert_ignored_by(&self, layer: &str, processes: usize) {
        let start = format!("warning: ignoring sudo.allowed-commands from the {layer}");
        let said: Vec<&str> = self.stderr.lines().filter(|line| line.starts_with(&start)).collect();
        assert_eq!(said.len(), processes, "{layer}");
        // A file is named, a database layer has none.
        let named = said.iter().all(|line| line.contains(" at "));
        assert_eq!(named, !layer.starts_with("db-"), "{layer}");
        self.assert_says_no_value();
    }

    #[track_caller]
    fn assert_nothing_ignored(&self) {
        assert!(!self.stderr.contains("ignoring sudo"));
        self.assert_says_no_value();
    }

    #[track_caller]
    fn assert_says_no_value(&self) {
        assert!(!self.stderr.contains("made-up"), "a value is said");
    }
}

struct Fixture {
    log: failure_log::FailureLog,
    daemon: private_daemon::PrivateDaemon,
    root: PathBuf,
    work: PathBuf,
    _directory: tempfile::TempDir,
}

fn git(directory: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .args(["-c", "user.email=t@example.invalid", "-c", "user.name=T"])
        .args(["-c", "commit.gpgsign=false"])
        .args(arguments)
        .current_dir(directory)
        .reliable_output()
        .expect("run git");
    assert!(output.status.success(), "git {arguments:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

impl Fixture {
    fn new(test: &str) -> Self {
        // Under /tmp, because a socket's path has a length limit.
        let directory =
            tempfile::Builder::new().prefix("ahs-").tempdir_in("/tmp").expect("directory");
        let root = std::fs::canonicalize(directory.path()).expect("the directory's path");
        let work = root.join("work");
        for name in ["ah", "home", "bin", "run", "work/.agents"] {
            std::fs::create_dir_all(root.join(name)).expect("make a directory");
        }
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        std::fs::set_permissions(root.join("run"), private).expect("chmod");
        let note = |name: &str| root.join(name).display().to_string();
        for (name, text) in [
            (
                "sudo",
                format!("#!/bin/sh\necho \"$*\" >>'{}'\n", note("sudo.calls")),
            ),
            (
                "claude",
                format!(
                    "#!/bin/sh\n\
                     if [ \"$1\" = --version ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
                     echo \"${{AH_SUDO_ALLOW_DYNAMIC-{NONE}}}\" >'{}'\n\
                     echo \"${{AH_SUDO_ALLOWED_COMMANDS-{NONE}}}\" >'{}'\n",
                    note("asks"),
                    note("allowed")
                ),
            ),
            ("broker", "#!/bin/sh\nexit 4\n".to_string()),
            ("adapter", "#!/bin/sh\nexit 0\n".to_string()),
            (
                "ah-noting",
                format!(
                    "#!/bin/sh\n\
                     echo \"${{AH_SUDO_CONFIG_JSON-{NONE}}} ${{AH_SUDO_ALLOWED_COMMANDS-{NONE}}} \
                     ${{AH_SUDO_ALLOW_DYNAMIC-{NONE}}}\" >>'{}'\nexec '{}' \"$@\"\n",
                    note("handed"),
                    env!("CARGO_BIN_EXE_ah")
                ),
            ),
        ] {
            ah_test_process_tree::write_executable(root.join("bin").join(name), text)
                .expect("write a stand-in");
        }
        git(&work, &["init", "-q"]);
        git(&work, &["commit", "-q", "--allow-empty", "-m", "init"]);
        Self {
            log: failure_log::FailureLog::new("the_sudo_settings_of_a_launch", test),
            daemon: private_daemon::PrivateDaemon::new(root.join("ah")),
            root,
            work,
            _directory: directory,
        }
    }

    /// Write the user's file.
    fn user(&self, text: &str) {
        std::fs::write(self.root.join("ah/config.toml"), text).expect("the user's file");
    }

    /// Write a file in the repository's `.agents`.
    fn agents(&self, name: &str, text: &str) {
        std::fs::write(self.work.join(".agents").join(name), text).expect("the file");
    }

    /// `ah agent start` in the repository, with `global` before the command, `flags`
    /// after it, and `variables`. It ends when the agent does.
    fn start(&mut self, global: &[&str], flags: &[&str], variables: &[(&str, &str)]) -> Launch {
        let mut arguments = global.to_vec();
        arguments.extend(["agent", "start", "--agent", "claude", "--non-interactive"]);
        arguments.extend(["--no-record", "--no-sandbox", "--working-copy", "in-place"]);
        arguments.extend(["--fs-snapshots", "disable"]);
        arguments.extend(flags);
        arguments.extend(["--prompt", "hi"]);
        self.run(&arguments, variables)
    }

    /// `ah manager run` in the repository. It starts `ah agent start` there, which
    /// takes the kind of its working copy and its sandbox from the user's file.
    fn start_manager(&mut self) -> Launch {
        self.run(
            &[
                "manager",
                "run",
                "--agent",
                "claude",
                "--non-interactive",
                "hi",
            ],
            &[],
        )
    }

    /// `ah` in the repository, with `arguments` and `variables`, and no notes of
    /// an earlier launch.
    fn command(&self, arguments: &[&str], variables: &[(&str, &str)]) -> Command {
        let stand_in = self.root.join("bin/sudo");
        let text = std::fs::read_to_string(&stand_in).expect("the stand-in for sudo");
        assert!(text.contains("sudo.calls"), "it is no stand-in");
        for note in ["sudo.calls", "allowed", "asks", "handed"] {
            let _ = std::fs::remove_file(self.root.join(note));
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::iter::once(self.root.join("bin")).chain(std::env::split_paths(&path));
        let home = self.root.join("home");
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .env_clear()
            // Keeps the host's own configuration out of the launch.
            .env("AH_TEST_HARNESS", "1")
            .env("PATH", std::env::join_paths(path).expect("PATH"));
        self.daemon.configure(&mut command);
        command
            .args(arguments)
            .current_dir(&self.work)
            .env("HOME", &home)
            .env(ah_core::AH_TEST_HOME_ENV, &home)
            .env("TERM", "xterm-256color")
            .env("XDG_RUNTIME_DIR", self.root.join("run"))
            .env("ANTHROPIC_API_KEY", "a-stand-in")
            .env("AH_CLAUDE_BINARY", self.root.join("bin/claude"))
            .env("AH_CMDTRACE_LOG", "0")
            .env(
                "AH_FS_SNAPSHOTS_DAEMON_SOCKET",
                self.root.join("no-snapshots"),
            )
            .env("AH_SUDO_BROKER_BIN", self.root.join("bin/broker"))
            .envs(variables.iter().copied())
            .env("AH_SUDO_REAL_SUDO", &stand_in)
            .stdin(Stdio::null());
        command
    }

    fn run(&mut self, arguments: &[&str], variables: &[(&str, &str)]) -> Launch {
        let output = self.command(arguments, variables).reliable_output().expect("run ah");
        self.log.output(&format!("{arguments:?} {variables:?}"), &output);
        self.launched(String::from_utf8_lossy(&output.stderr).into_owned())
    }

    /// What the stand-ins noted about an agent that started.
    fn launched(&self, stderr: String) -> Launch {
        let launch = self.noted(stderr);
        assert!(!launch.allowed.is_empty(), "the agent did not start");
        launch
    }

    /// What the stand-ins noted.
    fn noted(&self, stderr: String) -> Launch {
        let read = |name: &str| std::fs::read_to_string(self.root.join(name)).unwrap_or_default();
        let lines = |name: &str| read(name).lines().map(str::to_string).collect();
        Launch {
            stderr,
            allowed: read("allowed").trim().to_string(),
            asks: read("asks").trim().to_string(),
            sudo: lines("sudo.calls"),
            handed: lines("handed"),
        }
    }

    /// The launch of a task with `inputs`, as the daemon starts it.
    fn start_task(&mut self, inputs: &TaskConfigInputs) -> Launch {
        let file = self.root.join("task.json");
        let text = serde_json::to_string(inputs).expect("the inputs");
        std::fs::write(&file, text).expect("write the inputs");
        let file = file.display().to_string();
        self.start(&[], &[], &[("AH_TASK_CONFIG", &file)])
    }

    /// Store profile `mine` in the organization's layer, the one the daemon reads
    /// profiles from. No daemon runs yet.
    fn organization_profile(&self, profile: serde_json::Value) {
        let runtime = tokio::runtime::Runtime::new().expect("a runtime");
        runtime.block_on(async {
            let file = self.daemon.home().join("daemon.sqlite");
            let database = Database::open_sqlite_path(&file, &PoolConfig::default())
                .await
                .expect("open the daemon's database");
            ConfigFragmentsStore::for_database(&database)
                .upsert_fragment(
                    DEFAULT_TENANT_ID,
                    &NewConfigFragment {
                        scope: FragmentScope::Org,
                        scope_key: String::new(),
                        fragment_name: "execution-profiles".to_string(),
                        document: serde_json::json!({ "execution-profiles": { "mine": profile } }),
                        enforced: Vec::new(),
                        updated_by: None,
                    },
                )
                .await
                .expect("store the profile");
            database.pool().close().await;
        });
    }

    /// The launch of a task that a request makes, by a daemon that was started
    /// with `variables`; or the answer that refuses it. With a `profile` the task is
    /// sandboxed, because settings for sudo need a sandbox, and a sandbox needs more of
    /// the host than a test may use: the launch then counts once the daemon has handed
    /// its settings on, whether or not the agent starts.
    fn start_through_a_daemon(
        &mut self,
        variables: &[(&str, &str)],
        profile: Option<&str>,
    ) -> Result<Launch, String> {
        // An earlier daemon of this test wrote to the same log.
        let earlier = std::fs::read_to_string(self.daemon.log_file()).map_or(0, |log| log.len());
        let started = self.root.join("daemon.stderr");
        let file = std::fs::File::create(&started).expect("a file");
        // A server needs one agent adapter. The stand-in takes the place of the
        // programs it would look for on PATH.
        let adapter = self.root.join("bin/adapter").display().to_string();
        let arguments = [
            "server",
            "start",
            "--acp-standard-agents=false",
            "--acp-agent-cmd",
            adapter.as_str(),
        ];
        let daemon = self
            .command(&arguments, variables)
            .env("AH_BIN", self.root.join("bin/ah-noting"))
            .stdout(Stdio::null())
            .stderr(file)
            .spawn()
            .expect("start the daemon");
        let daemon = std::cell::RefCell::new(daemon);
        let said = || {
            let log = std::fs::read_to_string(self.daemon.log_file()).unwrap_or_default();
            let new = log.get(earlier..).unwrap_or(&log);
            std::fs::read_to_string(&started).unwrap_or_default() + new
        };
        let port = wait_for("the daemon's port", &said, || {
            let ended = daemon.borrow_mut().try_wait().expect("the daemon's state");
            assert!(ended.is_none(), "the daemon ended\n{}", said());
            let record = ah_cli::daemon::read_pid_file_opt(&self.daemon.pid_file()).ok()??;
            Some(record.rest?.port)
        });
        let mut request = serde_json::json!({
            "prompt": "hi",
            "repo": { "mode": "none" },
            "runtime": { "type": "local" },
            "workspace_path": self.work,
            "working_copy_mode": "in_place",
            "sandbox": { "profile": "disabled" },
            "output": { "format": "text", "flavor": "native" },
            "agents": [{
                "agent": { "software": "claude", "version": "latest" }, "model": "sonnet",
            }],
        });
        if let Some(profile) = profile {
            request["agents"] = serde_json::json!([]);
            request.as_object_mut().expect("an object").remove("sandbox");
            request["executionProfile"] = serde_json::json!({ "profile": profile });
        }
        let runtime = tokio::runtime::Runtime::new().expect("a runtime");
        let (status, answer) = runtime.block_on(async {
            let response = reqwest::Client::builder()
                .no_proxy()
                .build()
                .expect("a client")
                .post(format!("http://127.0.0.1:{port}/api/v1/tasks"))
                .json(&request)
                .send()
                .await
                .expect("an answer");
            (response.status(), response.text().await.unwrap_or_default())
        });
        assert!(!status.is_server_error(), "{answer}\n{}", said());
        let launch = if status.as_u16() == 201 {
            let noted = if profile.is_some() {
                "handed"
            } else {
                "allowed"
            };
            wait_for("note of the launch", &said, || {
                let note = std::fs::read_to_string(self.root.join(noted)).ok()?;
                note.ends_with('\n').then_some(())
            });
            Ok(self.noted(said()))
        } else {
            Err(format!("{status}: {answer}\n{}", said()))
        };
        self.daemon.stop();
        let mut daemon = daemon.into_inner();
        let _ = daemon.kill();
        let _ = daemon.wait();
        launch
    }

    /// Inputs of a task in the repository.
    fn task(&self) -> TaskConfigInputs {
        TaskConfigInputs {
            workspace_root: Some(self.work.clone()),
            repo_root: Some(self.work.clone()),
            ..TaskConfigInputs::empty()
        }
    }
}

/// Wait for what `check` finds. A failure says what the daemon said.
#[track_caller]
fn wait_for<T>(what: &str, said: &dyn Fn() -> String, check: impl Fn() -> Option<T>) -> T {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(180);
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(std::time::Instant::now() < end, "no {what}\n{}", said());
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// A real daemon starts the task that a request makes with the settings of its
/// contract only: not the workspace's, not the user's `[sudo]`, and not the ones in
/// the variables of the shell that started the daemon. A profile of the organization's
/// does allow commands.
#[test]
fn a_daemon_gives_a_task_neither_the_workspaces_sudo_nor_its_own() {
    let mut fixture = Fixture::new("a_daemon_gives_a_task_neither_the_workspaces_sudo_nor_its_own");
    fixture.agents("workspace.toml", OTHERS_PINNED);
    git(&fixture.work, &["add", "."]);
    git(&fixture.work, &["commit", "-q", "-m", "workspace"]);
    let config = r#"{"allowed-commands":"made-up-shell"}"#;
    let shell = [
        ("AH_SUDO_ALLOWED_COMMANDS", "made-up-shell"),
        ("AH_SUDO_ALLOW_DYNAMIC", "1"),
        ("AH_SUDO_CONFIG_JSON", config),
    ];
    let profile = serde_json::json!({
        "agents": [{
            "agent": { "software": "claude", "version": "latest" }, "model": "sonnet",
        }],
        "sudo": { "allowed-commands": "made-up-organizations" },
    });
    fixture.organization_profile(profile);
    for (user, named) in [("", None), (USERS, None), ("", Some("mine"))] {
        fixture.user(user);
        let launch = fixture.start_through_a_daemon(&shell, named).expect("a launch");
        if named.is_some() {
            launch.assert_handed(r#"{"allowed-commands":"made-up-organizations"} none none"#);
        } else {
            launch.assert_allows(NONE);
            launch.assert_handed_nothing();
        }
        let start = "`[sudo]` of the configuration is not used";
        let said: Vec<_> = launch.stderr.lines().filter(|line| line.contains(start)).collect();
        assert_eq!(said.len(), usize::from(user == USERS), "{said:?}");
        assert!(
            said.iter().all(|line| !line.contains("made-up")),
            "a value is said"
        );
    }
}

/// The daemon reads no profile from the user's file: a request that names one gets no
/// sudo from it. The daemon may refuse the request or start the task without.
#[test]
fn a_daemon_takes_no_profile_from_the_users_file() {
    let mut fixture = Fixture::new("a_daemon_takes_no_profile_from_the_users_file");
    fixture.user(
        "[execution-profiles.own]\n\
         agents = [{ agent = { software = \"claude\", version = \"latest\" }, model = \"sonnet\" }]\n\
         [execution-profiles.own.sudo]\nallowed-commands = \"made-up-own\"\n",
    );
    match fixture.start_through_a_daemon(&[], Some("own")) {
        Ok(launch) => launch.assert_handed_nothing(),
        Err(answer) => {
            assert!(answer.contains("unknown-profile"), "{answer}");
            assert!(!fixture.root.join("allowed").exists(), "an agent started");
        }
    }
}

/// A launch that a server settled takes nothing from the user's file.
#[test]
fn a_settled_launch_takes_no_sudo_from_a_file() {
    let mut fixture = Fixture::new("a_settled_launch_takes_no_sudo_from_a_file");
    fixture.user(USERS);
    let given = r#"{"allowed-commands":"made-up-given"}"#;
    let settled = ("AH_SUDO_SETTLED", "1");
    fixture.start(&[], &[], &[settled]).assert_allows(NONE);
    let launch = fixture.start(&[], &[], &[settled, ("AH_SUDO_CONFIG_JSON", given)]);
    launch.assert_allows("made-up-given");
    fixture.start(&[], &[], &[]).assert_allows("made-up-users");
}

/// The machine's `[sudo]`, which allows two commands and requests for others.
const MACHINES: &str =
    "[sudo]\nallow-dynamic = true\nallowed-commands = \"made-up-a, made-up-b\"\n";

/// A session's launch, as a server starts it with `sudo` for its settings, on a machine whose
/// `[sudo]` allows more: in the user's file, in the managed file, and pinned there.
/// `check` gets each launch.
fn on_a_machine_that_allows_more(test: &str, sudo: Option<&str>, check: impl Fn(&Launch)) {
    let mut fixture = Fixture::new(test);
    let managed = fixture.root.join("managed.toml");
    let named = managed.display().to_string();
    let pinned = format!("enforced = [\"sudo\"]\n{MACHINES}");
    for (users, manageds) in [(MACHINES, ""), ("", MACHINES), ("", pinned.as_str())] {
        fixture.user(users);
        std::fs::write(&managed, manageds).expect("the managed file");
        let mut variables = vec![("AH_MANAGED_CONFIG", named.as_str())];
        // Control: the machine's settings count for a launch that no server decided on.
        let own = fixture.start(&[], &[], &variables);
        own.assert_allows("made-up-a, made-up-b");
        assert_eq!(own.asks, "1");

        variables.push(("AH_SUDO_SETTLED", "1"));
        variables.extend(sudo.map(|sudo| ("AH_SUDO_CONFIG_JSON", sudo)));
        check(&fixture.start(&[], &[], &variables));
    }
}

/// Sudo that a session has explicitly off stays off on a machine that allows it. The server
/// hands over no settings then (`a_launcher_gets_the_sudo_settings_of_its_session_and_no_others`).
/// Falsified by taking the configuration's in their place.
#[test]
fn sudo_that_a_session_has_off_is_not_turned_on_by_the_machine() {
    let test = "sudo_that_a_session_has_off_is_not_turned_on_by_the_machine";
    on_a_machine_that_allows_more(test, None, |launch| {
        launch.assert_allows(NONE);
        assert_eq!(launch.asks, NONE);
    });
}

/// A session's shorter list is not made longer by the machine's, and the session may ask for
/// nothing else. Falsified by taking the configuration's list, or its `allow-dynamic`.
#[test]
fn a_sessions_shorter_list_is_not_made_longer_by_the_machine() {
    let test = "a_sessions_shorter_list_is_not_made_longer_by_the_machine";
    let shorter = r#"{"allowed-commands":"made-up-a"}"#;
    on_a_machine_that_allows_more(test, Some(shorter), |launch| {
        launch.assert_allows("made-up-a");
        assert_eq!(launch.asks, "0");
    });
}

#[test]
fn a_workspace_file_allows_nothing() {
    let mut fixture = Fixture::new("a_workspace_file_allows_nothing");
    let layer = "workspace-file (not the enrolled revision) layer";
    for text in [OTHERS, OTHERS_PINNED] {
        fixture.agents("workspace.toml", text);
        for (user, allowed) in [("", NONE), (USERS, "made-up-users")] {
            fixture.user(user);
            let launch = fixture.start(&[], &[], &[]);
            launch.assert_allows(allowed);
            launch.assert_ignored(layer);
        }
    }

    // The same file at the revision that is enrolled.
    git(&fixture.work, &["add", "."]);
    git(&fixture.work, &["commit", "-q", "-m", "workspace"]);
    let workspace = ah_core::workspace::detect_workspace(&fixture.work).expect("a workspace");
    let mut task = fixture.task();
    task.workspace_id = Some(workspace.id);
    task.enrolled_source = Some(TaskEnrolledSource {
        repository: ".".to_string(),
        path: ".agents/workspace.toml".to_string(),
        revision: git(&fixture.work, &["rev-parse", "HEAD"]),
    });
    for (user, allowed) in [("", NONE), (USERS, "made-up-users")] {
        fixture.user(user);
        let launch = fixture.start_task(&task);
        launch.assert_allows(allowed);
        launch.assert_ignored("workspace-file (enrolled revision) layer");
    }
}

#[test]
fn a_workspace_file_allows_a_manager_nothing() {
    let mut fixture = Fixture::new("a_workspace_file_allows_a_manager_nothing");
    let launch_settings = "fs-snapshots = \"git\"\n[sandbox]\nprofile = \"disabled\"\n";
    for text in [OTHERS, OTHERS_PINNED] {
        fixture.agents("workspace.toml", text);
        for (user, allowed) in [("", NONE), (USERS, "made-up-users")] {
            fixture.user(&format!("{launch_settings}{user}"));
            let launch = fixture.start_manager();
            launch.assert_allows(allowed);
            // `ah manager run` and the `ah agent start` it runs.
            launch.assert_ignored_by("workspace-file (not the enrolled revision) layer", 2);
        }
    }
}

#[test]
fn a_repositorys_files_allow_nothing() {
    for (name, layer) in [
        ("config.toml", "repo (untrusted) layer"),
        ("config.user.toml", "repo-user (untrusted) layer"),
    ] {
        let mut fixture = Fixture::new("a_repositorys_files_allow_nothing");
        fixture.agents(name, OTHERS_PINNED);
        let repository = fixture.work.display().to_string();
        let task = fixture.task();
        for (user, allowed) in [("", NONE), (USERS, "made-up-users")] {
            fixture.user(user);
            for launch in [
                fixture.start(&["--repo", &repository], &[], &[]),
                fixture.start_task(&task),
            ] {
                launch.assert_allows(allowed);
                launch.assert_ignored(layer);
            }
        }
    }
}

#[test]
fn a_database_layer_counts_from_the_organization_and_the_team_only() {
    let mut fixture =
        Fixture::new("a_database_layer_counts_from_the_organization_and_the_team_only");
    let document: serde_json::Value = toml::from_str(OTHERS_PINNED).expect("the document");
    for (scope, ignored) in [
        (TaskDbScope::Org, None),
        (TaskDbScope::Team, None),
        (
            TaskDbScope::Workspace,
            Some("db-workspace (configured) layer"),
        ),
        (TaskDbScope::Repo, Some("db-repo (configured) layer")),
    ] {
        let mut task = fixture.task();
        task.db_layers = vec![TaskDbLayer {
            scope,
            document: document.clone(),
            fragment: Some("a-fragment".to_string()),
        }];
        for (user, allowed) in [("", NONE), (USERS, "made-up-users")] {
            fixture.user(user);
            let launch = fixture.start_task(&task);
            match ignored {
                None => {
                    launch.assert_allows("made-up-others");
                    launch.assert_nothing_ignored();
                }
                Some(layer) => {
                    launch.assert_allows(allowed);
                    launch.assert_ignored(layer);
                }
            }
        }
    }
}

#[test]
fn what_a_person_gives_for_a_launch_counts() {
    let mut fixture = Fixture::new("what_a_person_gives_for_a_launch_counts");
    fixture.user(USERS);
    fixture.agents("workspace.toml", OTHERS_PINNED);
    let given = fixture.root.join("given.toml");
    std::fs::write(&given, "[sudo]\nallowed-commands = \"made-up-given\"\n").expect("the file");
    let given = given.display().to_string();
    let flags = ["--allowed-sudo-commands", "made-up-given"];
    let variables = [("AH_SUDO_ALLOWED_COMMANDS", "made-up-given")];
    for launch in [
        fixture.start(&["--config", &given], &[], &[]),
        fixture.start(&[], &flags, &[]),
        fixture.start(&[], &[], &variables),
    ] {
        launch.assert_allows("made-up-given");
        launch.assert_ignored("workspace-file (not the enrolled revision) layer");
    }
}
