// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! No agent is launched on an AgentHarborFS interpose branch, which a launch
//! cannot bind its agent to (`specs/AgentHarborFS/AgentHarborFS.md` §
//! "Interpose Mode: Critical Requirements", requirement 4). Each way to such a
//! launch is refused before a branch is made or a hook runs, and says how to
//! go on. Launches on other providers, bound launches and launches in place
//! start as before.
//!
//! No mocks: the real `ah`, this checkout's `ah-fs-snapshots-daemon` (owned by
//! the test, on a private socket), the real `agentharborfs-daemon` and the
//! real library. The agent is a stand-in `claude`: a shell script that writes
//! one file by a relative and one by an absolute path, because what is tested
//! is where an agent's writes land, not the agent. "Without the library" hides
//! the built one behind `/dev/null` in a mount namespace of the child; the
//! file itself is not touched.
//!
//! The planted home, login and repository live on `/dev/shm`, so
//! `--fs-snapshots auto` never snapshots a dataset of the host.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[path = "common/user_profile.rs"]
mod user_profile;

#[path = "common/interpose_branches.rs"]
mod interpose_branches;

use interpose_branches::{CLEARED_ENV, SnapshotsDaemon};

const AH: &str = env!("CARGO_BIN_EXE_ah");
/// Written by a relative path, so into the agent's working directory.
const RELATIVE: &str = "by-relative-path";
/// Written by the repository's absolute path.
const ABSOLUTE: &str = "by-absolute-path";

/// The reason a launch that names the provider is refused for.
const NAMED: &str = "the provider `agentharborfs-interpose` was named";

#[derive(Clone, Copy)]
enum Library {
    Present,
    Hidden,
}

struct World {
    daemon: SnapshotsDaemon,
    dir: tempfile::TempDir,
    repo: PathBuf,
    /// The stand-in agent appends its working directory here when it runs.
    ran: PathBuf,
}

impl World {
    fn new(tag: &str) -> Self {
        let daemon = SnapshotsDaemon::start(tag);
        let dir = tempfile::Builder::new()
            .prefix("interpose-refusal-")
            .tempdir_in("/dev/shm")
            .expect("a directory for the test");
        let repo = dir.path().join("repo");
        for name in ["repo", "bin", "ah-home", "profile", "home"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "fixture@test.invalid"],
            &["config", "user.name", "Fixture"],
            &["config", "commit.gpgsign", "false"],
            &["commit", "-q", "--allow-empty", "-m", "base"],
        ] {
            let status = Command::new("git").arg("-C").arg(&repo).args(args).status().unwrap();
            assert!(status.success(), "git {args:?}");
        }
        let ran = dir.path().join("agent-ran");
        let agent = dir.path().join("bin/claude");
        std::fs::write(
            &agent,
            format!(
                "#!/bin/sh\n\
                 for arg in \"$@\"; do\n\
                 \x20 if [ \"$arg\" = --version ]; then echo '2.1.272 (Claude Code)'; exit 0; fi\n\
                 done\n\
                 pwd >> '{ran}'\n\
                 echo x > {RELATIVE}\n\
                 echo x > '{repo}/{ABSOLUTE}'\n",
                ran = ran.display(),
                repo = repo.display(),
            ),
        )
        .unwrap();
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            daemon,
            dir,
            repo,
            ran,
        }
    }

    /// `ah <args>` in `cwd`, in this world only.
    fn ah(&self, library: Library, cwd: &Path, args: &[&str]) -> Output {
        self.ah_with(&[], library, cwd, args)
    }

    /// [`Self::ah`] with the variables `env` as well.
    fn ah_with(&self, env: &[(&str, &str)], library: Library, cwd: &Path, args: &[&str]) -> Output {
        let mut command = match library {
            Library::Present => Command::new(AH),
            Library::Hidden => {
                let mut command = Command::new("unshare");
                command.args([
                    "--user",
                    "--map-current-user",
                    "--keep-caps",
                    "--mount",
                    "--propagation",
                    "slave",
                    "sh",
                    "-ec",
                    "while [ \"$1\" != -- ]; do mount --bind /dev/null \"$1\"; shift; done; \
                     shift; exec \"$@\"",
                    "hide",
                ]);
                command.args(built_libraries()).arg("--").arg(AH);
                command
            }
        };
        command.envs(user_profile::user_profile_env(
            &self.dir.path().join("profile"),
        ));
        for key in CLEARED_ENV {
            command.env_remove(key);
        }
        for key in ["AH_FS_SNAPSHOTS", "AH_EXECUTION_ENVIRONMENT"] {
            command.env_remove(key);
        }
        let (key, shim) = interpose_branches::shim_env();
        let (hint, runtime) = self.daemon.runtime_hint_env();
        let path = format!(
            "{}:{}",
            self.dir.path().join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let home = self.dir.path().join("home");
        command
            .args(args)
            // `--home-isolation host` takes the home from the password
            // database, which only `_AH_TEST_HOME` redirects.
            .env("HOME", &home)
            .env("_AH_TEST_HOME", &home)
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", self.daemon.socket())
            .env(key, shim)
            .env(hint, runtime)
            .env("AH_HOME", self.dir.path().join("ah-home"))
            .env("PATH", path)
            .envs(env.iter().copied())
            .current_dir(cwd)
            .stdin(Stdio::null());
        command.reliable_output().expect("run ah")
    }

    /// An unsandboxed launch of the stand-in agent, with `extra` arguments.
    fn agent(&self, library: Library, cwd: &Path, extra: &[&str]) -> Output {
        self.agent_in(POSTURES[0], library, cwd, extra)
    }

    /// [`Self::agent`] in one of the [`POSTURES`].
    fn agent_in(&self, posture: &[&str], library: Library, cwd: &Path, extra: &[&str]) -> Output {
        self.ah(library, cwd, &[&AGENT[..], posture, extra].concat())
    }

    fn agent_ran(&self) -> bool {
        self.ran.exists()
    }

    fn on_host(&self, name: &str) -> bool {
        self.repo.join(name).exists()
    }

    /// An interpose branch of the repository: its id and the directory in the
    /// daemon's branch view.
    fn create_branch(&self) -> (String, PathBuf) {
        let out = self.ah(
            Library::Present,
            &self.repo,
            &[
                "branch",
                "create",
                "--json",
                "--working-copy",
                "cow-overlay",
                "--fs-snapshots",
                "agentharborfs-interpose",
            ],
        );
        assert!(out.status.success(), "branch create: {}", text(&out));
        let created: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON");
        (
            created["branch_id"].as_str().expect("branch_id").to_string(),
            PathBuf::from(created["exec_path"].as_str().expect("exec_path")),
        )
    }

    /// Whether the daemon was ever asked for an interpose session, which every
    /// interpose branch needs.
    fn interpose_session_made(&self) -> bool {
        self.daemon.runtime_hint_env().1.exists()
    }

    /// The launch was refused for `reason`, and nothing was started or made in
    /// the repository.
    fn assert_refused(&self, out: &Output, reason: &str) {
        let message = text(out);
        assert!(!out.status.success(), "the launch is refused: {message}");
        assert!(!self.agent_ran(), "the agent did not start: {message}");
        for named in ["refusing to launch", reason, "ah branch exec"] {
            assert!(message.contains(named), "says {named:?}: {message}");
        }
        for name in [RELATIVE, ABSOLUTE] {
            assert!(!self.on_host(name), "{name} is not in the repository");
        }
    }
}

const AGENT: [&str; 9] = [
    "agent",
    "start",
    "--agent",
    "claude",
    "--no-record",
    "--non-interactive",
    "--home-isolation",
    "host",
    "--prompt=probe",
];

/// The posture the agent starts in: none, or a sandbox in either mode.
const POSTURES: [&[&str]; 3] = [
    &["--no-sandbox"],
    &["--sandbox", "--sandbox-mode", "dynamic"],
    &["--sandbox", "--sandbox-mode", "static"],
];

const NAMED_INTERPOSE: [&str; 4] = [
    "--working-copy",
    "cow-overlay",
    "--fs-snapshots",
    "agentharborfs-interpose",
];

/// Every copy of the library `ah` would find in this checkout's build.
fn built_libraries() -> Vec<PathBuf> {
    let (_, library) = interpose_branches::shim_env();
    let profile = library.parent().expect("target/<profile>").to_path_buf();
    let target = profile.parent().expect("target").to_path_buf();
    let in_tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let mut found = Vec::new();
    for root in [target, in_tree] {
        for dir in ["release", "release/deps", "debug", "debug/deps"] {
            for entry in std::fs::read_dir(root.join(dir)).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("libagentharborfs_interpose_shim") && name.ends_with(".so") {
                    found.push(entry.path());
                }
            }
        }
    }
    found.sort();
    found.dedup();
    assert!(found.contains(&library), "the library to hide: {found:?}");
    found
}

fn text(out: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn an_agent_launch_that_names_interpose_is_refused() {
    let world = World::new("refuse-named");
    for library in [Library::Present, Library::Hidden] {
        for posture in POSTURES {
            let out = world.agent_in(posture, library, &world.repo, &NAMED_INTERPOSE);
            world.assert_refused(&out, NAMED);
            assert!(!world.interpose_session_made(), "{posture:?}");
        }
    }
}

#[test]
fn an_agent_launch_with_interpose_in_a_variable_is_refused_by_its_name() {
    let world = World::new("refuse-variable");
    let launch = [&AGENT[..], POSTURES[0]].concat();
    let env = [("AH_FS_SNAPSHOTS", "agentharborfs-interpose")];
    let out = world.ah_with(&env, Library::Present, &world.repo, &launch);
    world.assert_refused(&out, "the variable AH_FS_SNAPSHOTS names the provider");
    assert!(!world.interpose_session_made());
}

#[test]
fn an_agent_launch_with_interpose_in_the_configuration_is_refused_by_its_key() {
    let world = World::new("refuse-configured");
    std::fs::write(
        world.dir.path().join("ah-home/config.toml"),
        "fs-snapshots = \"agentharborfs-interpose\"\n",
    )
    .unwrap();
    let out = world.agent(Library::Present, &world.repo, &[]);
    world.assert_refused(
        &out,
        "the configuration key `fs-snapshots` names the provider",
    );
    assert!(!world.interpose_session_made());
}

/// In a devcontainer too, a launch binds its agent to no branch.
#[test]
fn an_agent_launch_that_names_interpose_is_refused_in_a_devcontainer() {
    let world = World::new("refuse-container");
    let launch = [&AGENT[..], POSTURES[0], &NAMED_INTERPOSE].concat();
    let env = [("AH_EXECUTION_ENVIRONMENT", "devcontainer")];
    let out = world.ah_with(&env, Library::Present, &world.repo, &launch);
    world.assert_refused(&out, NAMED);
    assert!(!world.interpose_session_made());
}

/// A session that ran in the daemon's branch view recorded it as its folder.
/// Relaunched there it is refused, and its branch keeps its files and can
/// still be entered.
#[test]
fn an_agent_launch_in_the_daemons_branch_view_is_refused() {
    let world = World::new("refuse-relaunch");
    let (branch, view) = world.create_branch();
    let exec = |script: &str| {
        world.ah(
            Library::Present,
            &world.repo,
            &["branch", "exec", &branch, "--", "sh", "-ec", script],
        )
    };
    let made = exec("echo kept > earlier-work");
    assert!(made.status.success(), "{}", text(&made));
    for working_copy in ["in-place", "cow-overlay"] {
        let out = world.agent(Library::Present, &view, &["--working-copy", working_copy]);
        world.assert_refused(&out, "is where the AgentHarborFS daemon keeps");
    }
    let read = exec("cat earlier-work");
    assert_eq!(
        String::from_utf8_lossy(&read.stdout),
        "kept\n",
        "{}",
        text(&read)
    );
}

/// The names in the directory the daemon shows its branches in.
fn branches_beside(view: &Path) -> Vec<std::ffi::OsString> {
    let mut names: Vec<_> = std::fs::read_dir(view.parent().expect("branches"))
        .expect("the daemon's branch view")
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    names
}

/// A branch made from a snapshot takes the snapshot's transport, so a launch
/// that names no provider would end on an interpose branch too.
#[test]
fn an_agent_launch_from_a_snapshot_of_an_interpose_branch_is_refused() {
    let world = World::new("refuse-snapshot");
    let (branch, view) = world.create_branch();
    let taken = world.ah(
        Library::Present,
        &world.repo,
        &["snapshot", "create", "--json", "--branch", &branch],
    );
    assert!(taken.status.success(), "snapshot: {}", text(&taken));
    let taken: serde_json::Value = serde_json::from_slice(&taken.stdout).expect("JSON");
    let snapshot = taken["id"].as_str().expect("snapshot id");
    let before = branches_beside(&view);
    assert!(!before.is_empty(), "vacuity: the branch is listed");
    let from_snapshot = ["--working-copy", "cow-overlay", "--from-snapshot", snapshot];
    let out = world.agent(Library::Present, &world.repo, &from_snapshot);
    world.assert_refused(&out, "is a snapshot of an `agentharborfs-interpose` branch");
    assert_eq!(branches_beside(&view), before, "no branch was made");
}

/// The command every launcher makes its working copy with: told of a launch it
/// refuses before the pre-create hook runs; for a person it makes the branch.
#[test]
fn branch_create_refuses_a_launch_before_its_hook_runs() {
    let world = World::new("refuse-create");
    let marker = world.dir.path().join("hook-ran");
    let hook = format!("--branch-pre-create=echo x > '{}'", marker.display());
    let create = [&["branch", "create", "--json", &hook][..], &NAMED_INTERPOSE].concat();
    let for_launch = [&create[..], &["--for-launch"]].concat();
    let out = world.ah(Library::Present, &world.repo, &for_launch);
    world.assert_refused(&out, NAMED);
    assert!(!marker.exists() && !world.interpose_session_made());
    let out = world.ah(Library::Present, &world.repo, &create);
    assert!(out.status.success(), "a person's branch: {}", text(&out));
    assert!(
        marker.exists() && world.interpose_session_made(),
        "vacuity: the hook and the session of a branch that is made"
    );
}

/// `ah branch exec <branch> -- ah agent start` binds the agent, the way out
/// the refusal names: both writes land in the branch.
#[test]
fn a_bound_agent_starts_and_writes_into_its_branch_only() {
    let world = World::new("bound");
    let (branch, _) = world.create_branch();
    let bound = [
        &["branch", "exec", &branch, "--", AH][..],
        &AGENT[..],
        POSTURES[0],
    ]
    .concat();
    let out = world.ah(Library::Present, &world.repo, &bound);
    assert!(out.status.success(), "{}", text(&out));
    let read = world.ah(
        Library::Present,
        &world.repo,
        &["branch", "exec", &branch, "--", "cat", RELATIVE, ABSOLUTE],
    );
    assert_eq!(
        String::from_utf8_lossy(&read.stdout),
        "x\nx\n",
        "both writes are in the branch: {}",
        text(&read)
    );
    for name in [RELATIVE, ABSOLUTE] {
        assert!(!world.on_host(name), "{name} is not in the repository");
    }
}

/// `ah agent start --branch` from outside an interpose branch cannot bind the
/// agent either; it had a refusal of its own before, and keeps it.
#[test]
fn an_agent_is_not_attached_to_an_interpose_branch_from_outside() {
    let world = World::new("attach");
    let (branch, _) = world.create_branch();
    let out = world.agent(Library::Present, &world.repo, &["--branch", &branch]);
    assert!(
        !out.status.success() && !world.agent_ran(),
        "{}",
        text(&out)
    );
    assert!(text(&out).contains("ah branch exec"), "{}", text(&out));
    for name in [RELATIVE, ABSOLUTE] {
        assert!(!world.on_host(name), "{name} is not in the repository");
    }
}

/// `agentharborfs` is a mount on Linux and is bound over the repository, so
/// the agent needs no library.
#[test]
fn an_agent_behind_a_mount_starts_without_the_library() {
    let world = World::new("mounted");
    let out = world.agent(
        Library::Hidden,
        &world.repo,
        &[
            "--working-copy",
            "cow-overlay",
            "--fs-snapshots",
            "agentharborfs",
        ],
    );
    assert!(out.status.success() && world.agent_ran(), "{}", text(&out));
    for name in [RELATIVE, ABSOLUTE] {
        assert!(!world.on_host(name), "{name} is not in the repository");
    }
}

/// An ordinary launch names no provider: whatever `auto` takes on this host,
/// the launch starts, in a working copy of its own.
#[test]
fn an_automatic_choice_never_ends_in_the_refusal() {
    for working_copy in ["cow-overlay", "auto"] {
        let world = World::new("auto");
        let out = world.agent(
            Library::Hidden,
            &world.repo,
            &["--working-copy", working_copy, "--fs-snapshots", "auto"],
        );
        assert!(
            out.status.success() && world.agent_ran(),
            "{working_copy}: {}",
            text(&out)
        );
        assert!(!world.on_host(RELATIVE), "{working_copy}: isolated");
        let cwd = std::fs::read_to_string(&world.ran).unwrap();
        assert!(
            !cwd.contains("/branch-view/"),
            "{working_copy}: ran in {cwd}"
        );
    }
}

/// Whoever chose to work in place needs no library, and the writes are meant
/// for the repository.
#[test]
fn an_agent_in_place_starts_without_the_library() {
    let world = World::new("in-place");
    let out = world.agent(
        Library::Hidden,
        &world.repo,
        &["--working-copy", "in-place", "--fs-snapshots", "disable"],
    );
    assert!(out.status.success() && world.agent_ran(), "{}", text(&out));
    for name in [RELATIVE, ABSOLUTE] {
        assert!(world.on_host(name), "{name} is in the repository");
    }
}

/// `ah sandbox` mounts the branch view over the repository, so its command
/// starts without the library and its writes still stay in the branch.
#[test]
fn a_sandboxed_command_needs_no_library_behind_its_mount() {
    let world = World::new("sandbox");
    let script = format!(
        "echo x > {RELATIVE}; echo x > '{}/{ABSOLUTE}'; cat {RELATIVE} {ABSOLUTE}",
        world.repo.display()
    );
    let out = world.ah(
        Library::Hidden,
        &world.repo,
        &[
            "sandbox",
            "--fs-snapshots",
            "agentharborfs-interpose",
            "--",
            "sh",
            "-ec",
            &script,
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("x\nx\n"),
        "the command read its writes back: {}",
        text(&out)
    );
    assert!(
        text(&out).contains("interpose shim not found"),
        "vacuity: the library was hidden: {}",
        text(&out)
    );
    for name in [RELATIVE, ABSOLUTE] {
        assert!(!world.on_host(name), "{name} is not in the repository");
    }
}
