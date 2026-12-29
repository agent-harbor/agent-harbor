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
//! - `claude`: a script that notes the commands its broker allows. The broker is armed
//!   before the agent starts and gives them to it.
//! - The program that the broker's shim names, which no case runs.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
    /// The arguments of each call of the stand-in for `sudo`.
    sudo: Vec<String>,
}

impl Launch {
    /// The broker allows `expected`, or there is none.
    #[track_caller]
    fn assert_allows(&self, expected: &str) {
        assert_eq!(self.allowed, expected);
        let validated = self.sudo.iter().any(|call| call == "-v");
        assert_eq!(validated, expected != NONE, "{:?}", self.sudo);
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
                     echo \"${{AH_SUDO_ALLOWED_COMMANDS-{NONE}}}\" >'{}'\n",
                    note("allowed")
                ),
            ),
            ("broker", "#!/bin/sh\nexit 4\n".to_string()),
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

    /// `ah` in the repository, with `arguments` and `variables`.
    fn run(&mut self, arguments: &[&str], variables: &[(&str, &str)]) -> Launch {
        let stand_in = self.root.join("bin/sudo");
        let text = std::fs::read_to_string(&stand_in).expect("the stand-in for sudo");
        assert!(text.contains("sudo.calls"), "it is no stand-in");
        for note in ["sudo.calls", "allowed"] {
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
        let output = command.reliable_output().expect("run ah");
        self.log.output(&format!("{arguments:?} {variables:?}"), &output);
        let read = |name: &str| std::fs::read_to_string(self.root.join(name)).unwrap_or_default();
        let allowed = read("allowed").trim().to_string();
        assert!(!allowed.is_empty(), "the agent did not start");
        Launch {
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            allowed,
            sudo: read("sudo.calls").lines().map(str::to_string).collect(),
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

    /// Inputs of a task in the repository.
    fn task(&self) -> TaskConfigInputs {
        TaskConfigInputs {
            workspace_root: Some(self.work.clone()),
            repo_root: Some(self.work.clone()),
            ..TaskConfigInputs::empty()
        }
    }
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
