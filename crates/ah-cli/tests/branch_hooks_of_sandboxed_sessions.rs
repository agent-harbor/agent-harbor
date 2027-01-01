// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The branch hooks of a repository or a workspace, in a launch whose session
//! will run in a sandbox (`specs/Configuration.md` § "[branch] Section"). The
//! branch is made before the sandbox, so a hook would run on the host. It is
//! skipped with a message, whatever was consented to, and the launch goes on.
//!
//! The real `ah`, real Git repositories and a real consent database, all
//! under one temporary directory per test. The agent of the launch test is a
//! shell script, named by the production `AH_CLAUDE_BINARY`:
//! an agent needs an account and the network, and the hook has run or been
//! skipped before one starts.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

#[path = "common/user_profile.rs"]
mod user_profile;

/// Where the hook is configured.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Source {
    /// The repository's `.agents/config.toml`, read with `--repo`.
    Repository,
    /// The workspace's `.agents/workspace.toml`, read from the directory.
    Workspace,
}

/// The arguments and the variables of one `ah branch create`.
type Way<'a> = (&'a [&'a str], &'a [(&'a str, &'a str)]);

const HOOKS: [&str; 2] = ["pre-create", "post-create"];

/// A repository with one hook that writes `marker`, outside every branch.
struct World {
    root: TempDir,
    source: Source,
    hook: &'static str,
}

impl World {
    fn new(source: Source, hook: &'static str) -> Self {
        let world = Self {
            root: TempDir::new().expect("temp root"),
            source,
            hook,
        };
        std::fs::create_dir_all(world.repo().join(".agents")).expect("repo");
        std::fs::create_dir_all(world.home()).expect("home");
        for args in [
            &["init", "-q"][..],
            &["config", "user.email", "test@example.invalid"],
            &["config", "user.name", "Test"],
            &["config", "commit.gpgsign", "false"],
            &["commit", "-q", "--allow-empty", "-m", "init"],
        ] {
            let out = Command::new("git")
                .args(args)
                .current_dir(world.repo())
                .reliable_output()
                .expect("git");
            assert!(out.status.success(), "git {args:?}: {}", text(&out.stderr));
        }
        // The repository is its own workspace, wherever the test's folder is.
        std::fs::write(world.repo().join(".ah-workspace"), "").expect("the workspace marker");
        std::fs::create_dir_all(world.path("managed")).expect("managed");
        world.configure();
        world
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().canonicalize().expect("canonical root").join(name)
    }

    fn repo(&self) -> PathBuf {
        self.path("repo")
    }

    fn home(&self) -> PathBuf {
        self.path("home")
    }

    fn marker(&self) -> PathBuf {
        self.path("hook-ran-on-the-host")
    }

    /// The hook's table; the marker does not depend on where the hook runs.
    fn table(&self) -> String {
        format!(
            "[branch]\n{} = \"touch '{}'\"\n",
            self.hook,
            self.marker().display()
        )
    }

    fn configure(&self) {
        let hook = self.table();
        let file = match self.source {
            Source::Repository => "config.toml",
            Source::Workspace => "workspace.toml",
        };
        std::fs::write(self.repo().join(".agents").join(file), hook).expect("write the hook");
    }

    /// `ah` in this world, without what the environment of the test run says
    /// about branches, sandboxes and consent.
    fn ah(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command.envs(user_profile::user_profile_env(&self.path("profile")));
        for (name, _) in std::env::vars_os() {
            let name = name.to_string_lossy().into_owned();
            if name.starts_with("AH_BRANCH_")
                || name.starts_with("AH_SANDBOX")
                || (name.starts_with("AH_")
                    && name.ends_with("_SOCKET")
                    && name != "AH_FS_SNAPSHOTS_DAEMON_SOCKET")
                || [
                    "AH_AGENT_SANDBOX",
                    "AH_API_BASE_URL",
                    "AH_REMOTE_SERVER",
                    "AH_REST_BASE_URL",
                    "AH_SESSION_ID",
                    "AH_SNAPSHOT_PROVIDER",
                    "AH_TASK_CONFIG",
                    "AH_THIRD_PARTY_GRANT",
                    "IN_AGENT_SHELL",
                    "TMUX",
                    "container",
                ]
                .contains(&name.as_str())
            {
                command.env_remove(name);
            }
        }
        command
            .env("HOME", self.home())
            .env("AH_HOME", self.home())
            // This computer's own settings are not read: the marker leaves
            // out its system file, and the managed file is not there.
            .env("AH_TEST_HARNESS", "1")
            .env("AH_MANAGED_CONFIG", self.path("managed/config.toml"))
            .env("AH_DAEMON_INPROC", "1")
            .env("AH_LEAK_GC_ENABLED", "0")
            .env("AH_CACHE_HOME", self.home().join("cache"))
            .env("AH_DAEMON_DB_PATH", self.home().join("daemon.sqlite"))
            .current_dir(self.repo());
        command
    }

    fn create_command(&self, args: &[&str]) -> Command {
        let mut command = self.ah();
        if self.source == Source::Repository {
            command.arg("--repo").arg(self.repo());
        }
        command
            .args(["branch", "create", "--json"])
            .args(["--working-copy", "worktree", "--fs-snapshots", "git"])
            .args(args)
            .arg("--cwd")
            .arg(self.repo());
        command
    }

    fn create(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        self.create_command(args)
            .envs(env.iter().copied())
            .reliable_output()
            .expect("run ah branch create")
    }

    /// Whether the hook ran since the last call.
    fn hook_ran(&self) -> bool {
        std::fs::remove_file(self.marker()).is_ok()
    }

    /// Give the ordinary consent, by a create for no sandboxed session.
    fn consent_as_usual(&self) {
        let out = self.create(&[], &[("AH_BRANCH_TRUST_REPO_HOOKS", "1")]);
        assert!(out.status.success(), "{}", text(&out.stderr));
        assert!(self.hook_ran(), "precondition: the consented hook runs");
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The reasons for skipped hooks in the answer of a create that made its
/// branch.
#[track_caller]
fn skipped(out: &Output) -> Vec<String> {
    assert!(out.status.success(), "{}", text(&out.stderr));
    let answer: serde_json::Value = serde_json::from_slice(&out.stdout).expect("the --json answer");
    let exec_path = answer["exec_path"].as_str().expect("exec_path");
    assert!(Path::new(exec_path).is_dir(), "the branch exists: {answer}");
    answer.get("skipped_hooks").map_or_else(Vec::new, |hooks| {
        serde_json::from_value(hooks.clone()).expect("a list of texts")
    })
}

/// No consent, neither a stored one nor the environment's, lets the hook run
/// for a sandboxed session, whether the launcher says that there is a sandbox or
/// the environment asks for one. The same consent still counts without a sandbox.
#[test]
fn a_sandboxed_launch_skips_the_hook_whatever_was_consented_to() {
    for source in [Source::Repository, Source::Workspace] {
        for hook in HOOKS {
            let world = World::new(source, hook);
            let case = format!("{source:?} {hook}");
            let unconsented = world.create(&["--for-sandbox"], &[]);
            assert_eq!(skipped(&unconsented).len(), 1, "{case}: without a consent");
            world.consent_as_usual();
            let launcher: &[&str] = &["--for-sandbox"];
            let ways: [Way<'_>; 5] = [
                (launcher, &[]),
                (launcher, &[("AH_BRANCH_TRUST_REPO_HOOKS", "1")]),
                (launcher, &[("AH_SANDBOX_MODE", "static")]),
                (&[], &[("AH_SANDBOX_MODE", "static")]),
                (&[], &[("AH_SANDBOXED", "1")]),
            ];
            for (args, env) in ways {
                let out = world.create(args, env);
                let case = format!("{case} {args:?} {env:?}");
                assert!(!world.hook_ran(), "{case}: the hook ran");
                let why = skipped(&out);
                let [why] = &why[..] else {
                    panic!("{case}: one reason, not {why:?}");
                };
                let name = format!("`branch.{hook}`");
                for needle in [name.as_str(), "on the host", "touch"] {
                    assert!(why.contains(needle), "{case}: {needle:?} in {why:?}");
                }
                let stderr = text(&out.stderr);
                assert!(stderr.contains(why.as_str()), "{case}: said in {stderr:?}");
            }
            assert!(skipped(&world.create(&[], &[])).is_empty(), "{case}");
            assert!(world.hook_ran(), "{case}: the usual consent still counts");
        }
    }
}

/// Controls: with no hook, or with the user's own, a sandboxed launch's create
/// skips nothing.
#[test]
fn nothing_is_skipped_without_an_untrusted_hook() {
    for hook in HOOKS {
        let world = World::new(Source::Workspace, hook);
        std::fs::remove_dir_all(world.repo().join(".agents")).expect("remove the hook");
        let create = || skipped(&world.create(&["--for-sandbox"], &[]));
        assert!(create().is_empty(), "no {hook} hook");

        std::fs::write(world.home().join("config.toml"), world.table())
            .expect("the user's configuration");
        assert!(create().is_empty(), "the user's own {hook}");
        assert!(world.hook_ran(), "the user's own {hook} runs");
    }
}

/// In a process that is in an agent's sandbox already, the hook inherits that
/// sandbox, so nothing is skipped (`AH_AGENT_SANDBOX` is what every sandbox
/// launcher sets).
#[test]
fn a_hook_inside_the_sandbox_still_runs() {
    for hook in HOOKS {
        // macOS confines a `post-create` to the branch then, so it cannot write
        // the marker (`e2e_branch_untrusted_post_create_confined_macos`).
        if cfg!(target_os = "macos") && hook == "post-create" {
            continue;
        }
        // A new database: in a sandbox `ah` never loads the key of an existing one.
        let world = World::new(Source::Repository, hook);
        let inside = [
            ("AH_AGENT_SANDBOX", "1"),
            ("AH_SANDBOX_MODE", "static"),
            ("AH_BRANCH_TRUST_REPO_HOOKS", "1"),
        ];
        let out = world.create(&[], &inside);
        assert!(
            skipped(&out).is_empty(),
            "{hook}: skipped inside the sandbox"
        );
        assert!(world.hook_ran(), "{hook}: the hook runs in the sandbox");
    }
}

/// The launcher says which it is: `ah claude` in a workspace with a consented
/// hook skips it, visibly, unless the launch itself has no sandbox. A Linux
/// launch prepares its sandbox's cgroup before the branch, so the sandboxed
/// half needs a host where a sandbox can start.
#[test]
fn a_sandboxed_launch_skips_the_hook_and_says_so() {
    let world = World::new(Source::Workspace, "post-create");
    world.consent_as_usual();
    let agent = world.path("fake-claude");
    ah_test_process_tree::write_executable(
        &agent,
        "#!/bin/sh\n[ \"$1\" = --version ] && echo '1.2.3 (Claude Code)'\nexit 0\n",
    )
    .expect("write the agent");
    let launch = |args: &[&str]| {
        let out = world
            .ah()
            .args(["claude", "--no-record", "--non-interactive"])
            .args(args)
            .args([
                "--working-copy",
                "worktree",
                "--fs-snapshots",
                "git",
                "--cwd",
            ])
            .arg(world.repo())
            .arg("say nothing")
            .env("AH_CLAUDE_BINARY", &agent)
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .reliable_output()
            .expect("run ah claude");
        (world.hook_ran(), text(&out.stderr))
    };
    // The control comes first: this launch does reach the hook.
    let (ran, stderr) = launch(&["--no-sandbox"]);
    assert!(ran, "without a sandbox the consented hook runs: {stderr}");
    let probe = world
        .ah()
        .args(["sandbox", "--fs-snapshots", "git", "--", "true"])
        .reliable_output()
        .expect("run ah sandbox");
    if !probe.status.success() {
        ci_skip_tracker::skip_void!("the local sandbox cannot start on this host");
    }
    let (ran, stderr) = launch(&[]);
    assert!(
        !ran,
        "the hook ran on the host before the sandbox: {stderr}"
    );
    assert!(
        stderr.contains("skipped the `branch.post-create` hook"),
        "{stderr}"
    );
}
