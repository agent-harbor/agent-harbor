// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Extensions an `ah agent start` launch runs find their own folder in the
//! Linux sandbox, and nothing else of the Extension store in Agent Harbor's
//! managed state root (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.2).
//!
//! The Extension `tool` has an MCP server and a `session-start` hook, each a
//! program named by its absolute path in the Extension's folder. A stand-in
//! `claude` (`AH_CLAUDE_BINARY`, a shell script) does what the agent does with
//! them: it runs the command of every server in the `--mcp-config` file it is
//! handed, and the command of every registered hook with a session's start on
//! its standard input. The programs lie in the store at its default place
//! (`~/.config/agent-harbor/extensions`) and below `AH_HOME`.
//!
//! Controls: the test runs the server's program outside first, and the
//! stand-in runs a copy that lies in the workspace, so a program that does not
//! answer in the sandbox is one the sandbox does not show.
//!
//! Nothing is mocked but the agent; the `ah` binary and its sandbox are real.
//! The agent is a script because the test is about the files the launch shows
//! it, which must not depend on a login or on a model's answers.

#![cfg(target_os = "linux")]

mod owner_death_support;

use ah_process_output::ReliableOutput;
use owner_death_support::*;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Where the Extension store of a launch is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Store {
    /// `AH_HOME` unset: `~/.config/agent-harbor/extensions`.
    Default,
    /// `$AH_HOME/extensions`.
    AhHome,
    /// `$AH_HOME/extensions`, with `AH_HOME` a symbolic link to its directory.
    LinkedAhHome,
}

/// One launch: its scratch tree, and what the stand-in agent reported.
struct Launch {
    h: Harness,
    /// The directory that holds `extensions/`, as the launch names it.
    base: PathBuf,
    /// Arguments added to `ah agent start`.
    extra_args: Vec<String>,
    store: Store,
    report: String,
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("fixture directory");
    std::fs::write(path, content).expect("fixture file");
}

fn write_program(path: &Path, script: &str) {
    write(path, script);
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// The server's program: it answers with a file that lies beside it.
const SERVER: &str = "#!/bin/sh\nread -r word < \"${0%/*}/word\"\necho \"answer $word\"\n";

impl Launch {
    fn new(test: &str, store: Store) -> Self {
        let h = Harness::new(test);
        let scratch = h.scratch.path().canonicalize().expect("resolved scratch");
        let base = match store {
            Store::Default => scratch.join("home/.config/agent-harbor"),
            Store::AhHome => scratch.join("ah-root"),
            Store::LinkedAhHome => {
                std::fs::create_dir(scratch.join("ah-root")).expect("state root");
                std::os::unix::fs::symlink(scratch.join("ah-root"), scratch.join("ah-link"))
                    .expect("link to the state root");
                scratch.join("ah-link")
            }
        };
        std::fs::create_dir_all(base.join("extensions")).expect("store");
        Self {
            h,
            base,
            extra_args: Vec::new(),
            store,
            report: String::new(),
        }
    }

    fn folder(&self, name: &str) -> PathBuf {
        self.base.join("extensions").join(name)
    }

    /// Put an Extension with an MCP server into `folder`; its manifest names
    /// the server's program by the path below `named`.
    fn install_at(&self, name: &str, folder: &Path, named: &Path, more: &str) {
        write(
            &folder.join("extension.toml"),
            &format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"A test Extension\"\n\n\
                 [[mcp_servers]]\nname = \"{name}-server\"\ntype = \"stdio\"\n\
                 command = \"{}\"\n{more}",
                named.join("bin/server").display()
            ),
        );
        write_program(&folder.join("bin/server"), SERVER);
        write(&folder.join("bin/word"), &format!("{name}\n"));
        ah_extensions::provenance::ExtensionProvenance::known_publisher(
            ah_extensions::provenance::InstallSource::Marketplace,
            "fixtures",
            ah_extensions::load_extension(folder)
                .expect("a fixture Extension")
                .version_identity()
                .to_string(),
        )
        .write_to_store_dir(folder)
        .expect("the record of a signed install");
    }

    fn install(&self, name: &str, more: &str) {
        let folder = self.folder(name);
        self.install_at(name, &folder, &folder, more);
    }

    /// [`Self::start`] the agent and read its report.
    fn run(&mut self, look_at: &[(&str, PathBuf)]) {
        if !self.start(look_at) {
            self.h.fail("vacuity: the stand-in agent never ran in the sandbox");
        }
        let report = self.h.ws().join("report");
        self.report = std::fs::read_to_string(report).unwrap_or_default();
        self.h.note(format!("report:\n{}", self.report));
        self.require("control", "answer control");
    }

    /// Start the agent and answer whether it ran. `look_at` are paths the
    /// stand-in lists or prints, each under a name of its own.
    fn start(&mut self, look_at: &[(&str, PathBuf)]) -> bool {
        let scratch = self.h.scratch.path().canonicalize().expect("resolved scratch");
        let (home, ws) = (scratch.join("home"), scratch.join("ws"));
        write_program(&ws.join("control/server"), SERVER);
        write(&ws.join("control/word"), "control\n");
        let outside = Command::new(self.folder("tool").join("bin/server"))
            .reliable_output()
            .expect("the server's program outside");
        assert_eq!(
            String::from_utf8_lossy(&outside.stdout),
            "answer tool\n",
            "vacuity: the server's program does not answer outside the sandbox"
        );
        let mut git = Command::new("git");
        assert!(
            git.args(["init", "-q"]).current_dir(&ws).status().expect("git").success(),
            "git init"
        );

        let looks: String = look_at
            .iter()
            .map(|(name, path)| {
                let path = path.display();
                format!(
                    "if [ -d '{path}' ]; then echo \"{name}=$(ls -A '{path}' | tr '\\n' ,)\"; \
                     else echo \"{name}=$(cat '{path}' 2>/dev/null)\"; fi\n"
                )
            })
            .collect();
        let agent = scratch.join("bin/claude");
        write_program(
            &agent,
            &format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = --version ]; then echo '2.1.322 (Claude Code)'; exit 0; fi\n\
                 commands() {{ tr ',{{' '\\n\\n' | sed -n 's/.*\"command\" *: *\"\\([^\"]*\\)\".*/\\1/p'; }}\n\
                 {{\n\
                 echo \"control=$(control/server 2>&1)\"\n\
                 servers= settings= prev=\n\
                 for a in \"$@\"; do\n\
                   case \"$prev\" in --mcp-config) servers=$a ;; --settings) settings=$a ;; esac\n\
                   prev=$a\n\
                 done\n\
                 if [ -n \"$servers\" ]; then\n\
                   commands < \"$servers\" | while read -r program; do\n\
                     case \"$program\" in */bin/server) echo \"server=$program|$(\"$program\" 2>&1)\" ;; esac\n\
                   done\n\
                 fi\n\
                 if [ -f \"$settings\" ]; then settings=$(cat \"$settings\"); fi\n\
                 {{ printf '%s\\n' \"$settings\"; cat \"$HOME/.claude/settings.json\" 2>/dev/null; }} \\\n\
                   | commands | grep 'agent-hook run' | sort -u | while read -r line; do\n\
                     echo \"hook_command=$line\"\n\
                     printf '{{\"session_id\":\"s\",\"hook_event_name\":\"SessionStart\",\"source\":\"startup\",\"cwd\":\"%s\"}}' \"$PWD\" \\\n\
                       | sh -c \"$line\" 2>&1 | sed 's/^/hook_output=/'\n\
                   done\n\
                 {looks}\
                 if {{ echo x > '{tool}/written'; }} 2>/dev/null; then echo written=yes; else echo written=no; fi\n\
                 }} > report 2>&1\n\
                 touch started\n",
                tool = self.folder("tool").display(),
            ),
        );

        let mut command = Command::new(AH);
        command
            .current_dir(&ws)
            .args([
                "agent",
                "start",
                "--agent",
                "claude",
                "--sandbox",
                "--non-interactive",
                "--no-record",
                "--working-copy",
                "in-place",
                "--prompt",
                "hi",
                "--with",
                "tool",
                "--cwd",
            ])
            .arg(&ws)
            .args(&self.extra_args)
            .env("HOME", &home)
            .env("_AH_TEST_HOME", &home)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    scratch.join("bin").display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .env("RUST_LOG", "warn")
            .env("AH_LEAK_GC_ENABLED", "0")
            // No managed configuration of the machine: a file that doesn't exist.
            .env("AH_TEST_HARNESS", "1")
            .env(
                "AH_MANAGED_CONFIG",
                scratch.join("no-managed-config/config.toml"),
            )
            .env("AH_CLAUDE_BINARY", &agent)
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key");
        // Every Agent Harbor directory resolves inside the scratch tree.
        for key in [
            "AH_HOME",
            "AH_DAEMON_DB_PATH",
            "AH_USER_CONFIG_LOCATION",
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            "XDG_DATA_HOME",
            "AH_TASK_MANAGER_SOCKET",
            "AH_RECORDER_IPC_SOCKET",
            "AH_NOTIFICATION_SOCKET",
            "AH_SESSION_ID",
            "AH_BRANCH_ID",
            "AH_BRANCH_PATH",
            "IN_AGENT_SHELL",
            ah_extensions::gateway_launch::HANDED_OFF_CONNECTORS_ENV,
        ] {
            command.env_remove(key);
        }
        if self.store != Store::Default {
            command.env("AH_HOME", &self.base);
        }
        let status = command
            .stdin(Stdio::null())
            .stdout(Stdio::from(self.h.log.try_clone().expect("log handle")))
            .stderr(Stdio::from(self.h.log.try_clone().expect("log handle")))
            .status()
            .expect("ah agent start");
        self.h.note(format!("ah agent start ({:?}) ended: {status}", self.store));
        ws.join("started").exists()
    }

    fn value(&self, key: &str) -> String {
        self.report
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{key}=")))
            .unwrap_or("<missing>")
            .to_string()
    }

    fn require(&mut self, key: &str, want: &str) {
        let got = self.value(key);
        if got != want {
            let report = self.report.clone();
            self.h.fail(format!(
                "{key}: want {want:?}, got {got:?}\nreport:\n{report}"
            ));
        }
    }

    /// What the program of `name`'s server printed in the sandbox.
    fn server_answer(&mut self, name: &str) -> String {
        let command = self.folder(name).join("bin/server").display().to_string();
        let handed = self
            .report
            .lines()
            .filter_map(|line| line.strip_prefix("server="))
            .filter_map(|line| line.split_once('|'))
            .find(|(program, _)| *program == command)
            .map(|(_, answer)| answer.to_string());
        match handed {
            Some(answer) => answer,
            None => {
                let report = self.report.clone();
                self.h.fail(format!(
                    "vacuity: the agent was not handed the server {command}\nreport:\n{report}"
                ))
            }
        }
    }

    fn require_server(&mut self, name: &str) {
        let answer = self.server_answer(name);
        if answer != format!("answer {name}") {
            self.h.fail(format!(
                "the MCP server of {name} did not start from its folder: {answer:?}"
            ));
        }
    }
}

/// A hook whose program lies in the Extension's folder, beside `ran`.
fn install_hook(launch: &Launch) -> String {
    let program = launch.folder("tool").join("bin/on-start");
    let ran = launch.h.ws().join("hook-ran");
    write_program(
        &program,
        &format!("#!/bin/sh\necho started > '{}'\n", ran.display()),
    );
    format!(
        "\n[[hooks]]\nid = \"on-start\"\nevent = \"session-start\"\ncommand = [\"{}\"]\n",
        program.display()
    )
}

fn require_hook(launch: &mut Launch) {
    if launch.value("hook_command") == "<missing>" {
        let report = launch.report.clone();
        launch.h.fail(format!(
            "vacuity: the agent was handed no hook of the launch\nreport:\n{report}"
        ));
    }
    let ran = std::fs::read_to_string(launch.h.ws().join("hook-ran")).unwrap_or_default();
    if ran != "started\n" {
        let report = launch.report.clone();
        launch.h.fail(format!(
            "the hook's program did not start from its folder\nreport:\n{report}"
        ));
    }
}

#[test]
fn an_extension_runs_from_the_store_at_its_default_place() {
    let mut launch = Launch::new(
        "an_extension_runs_from_the_store_at_its_default_place",
        Store::Default,
    );
    let hook = install_hook(&launch);
    launch.install("tool", &hook);
    launch.run(&[]);
    launch.require_server("tool");
    require_hook(&mut launch);
}

#[test]
fn an_extension_runs_from_the_store_in_ah_home() {
    let mut launch = Launch::new("an_extension_runs_from_the_store_in_ah_home", Store::AhHome);
    let hook = install_hook(&launch);
    launch.install("tool", &hook);
    launch.run(&[]);
    launch.require_server("tool");
    require_hook(&mut launch);
    launch.require("written", "no");
}

/// No hook here: only the Extension's folder is asked for in the linked root.
#[test]
fn an_extension_runs_from_the_store_in_a_linked_ah_home() {
    let mut launch = Launch::new(
        "an_extension_runs_from_the_store_in_a_linked_ah_home",
        Store::LinkedAhHome,
    );
    launch.install("tool", "");
    launch.run(&[]);
    launch.require_server("tool");
}

#[test]
fn the_rest_of_the_store_in_ah_home_stays_hidden() {
    let mut launch = Launch::new(
        "the_rest_of_the_store_in_ah_home_stays_hidden",
        Store::AhHome,
    );
    launch.install("tool", "");
    launch.install("unused", "");
    let seed = launch.folder("publisher.seed");
    write(&seed, "SEED");
    let look_at = [
        ("store", launch.base.join("extensions")),
        ("seed", seed),
        ("unused", launch.folder("unused").join("bin/word")),
    ];
    launch.run(&look_at);
    launch.require_server("tool");
    launch.require("seed", "");
    launch.require("unused", "");
    launch.require("store", "tool,");
}

/// The user's choice for a role is shown. A launch whose repository gives a
/// role an Extension is refused, so nothing of it is.
#[test]
fn a_roles_extension_is_shown_unless_only_the_repository_adds_it() {
    let mut launch = Launch::new(
        "a_roles_extension_is_shown_unless_only_the_repository_adds_it",
        Store::AhHome,
    );
    for name in ["tool", "chosen", "repositorys"] {
        launch.install(name, "");
    }
    launch.extra_args = vec!["--role-with".into(), "reviewer:chosen".into()];
    let look_at = [("chosen", launch.folder("chosen").join("bin/word"))];
    launch.run(&look_at);
    launch.require("chosen", "chosen");

    // The same launch, once the repository's own file gives a role an Extension.
    write(
        &launch.h.ws().join(".agents/config.toml"),
        "[roles.planning]\nextensions = [\"repositorys\"]\n",
    );
    std::fs::remove_file(launch.h.ws().join("started")).expect("the first launch's mark");
    if launch.start(&look_at) {
        launch
            .h
            .fail("the agent ran with an Extension that only the repository adds to a role");
    }
    let log = std::fs::read_to_string(&launch.h.log_path).expect("the launch's output");
    if !log.contains("[\"repositorys\"] are third-party") {
        launch.h.fail("vacuity: the launch ended for another reason than the refusal");
    }
}

#[test]
fn an_extension_that_is_a_link_in_the_store_is_not_shown() {
    let mut launch = Launch::new(
        "an_extension_that_is_a_link_in_the_store_is_not_shown",
        Store::AhHome,
    );
    launch.install("tool", "");
    let target = launch.base.join("elsewhere/linked");
    let link = launch.folder("linked");
    launch.install_at("linked", &target, &link, "");
    std::os::unix::fs::symlink(&target, &link).expect("link in the store");
    launch.extra_args = vec!["--with".into(), "linked".into()];
    launch.run(&[("target", target.join("bin/word"))]);
    launch.require_server("tool");
    let answer = launch.server_answer("linked");
    if answer.contains("answer") {
        launch.h.fail(format!(
            "an Extension that is a link in the store was shown: {answer:?}"
        ));
    }
    launch.require("target", "");
}
