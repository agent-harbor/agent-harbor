// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA3b F1: interpose branches can be bound (`specs/CLI/snapshot.md`
//! § `ah branch exec`, "Branches isolated by process interposition";
//! `specs/AgentHarborFS/AgentHarborFS.md` § Interpose).
//!
//! - an interpose branch made by `ah branch create` outlives the `ah` that
//!   made it: a later `ah branch exec` binds to it, and `ah branch delete`
//!   reclaims it;
//! - `ah branch exec` starts `CMD` bound, and every descendant of `CMD`
//!   inherits the binding; concurrent bound processes share the branch;
//! - a bound process cannot start an image the shim cannot load into
//!   (`EPERM`; `ah branch exec` exits 126 for such a `CMD`);
//! - a snapshot of an interpose branch taken by one process is branched by
//!   another through the daemon socket it recorded;
//! - the `[branch] post-create` hook runs bound;
//! - a nested `ah branch exec` of a child moves the binding down.
//!
//! No mocks: the real `ah`, this checkout's `ah-fs-snapshots-daemon` as the
//! long-lived supervisor of the interpose daemon (test-owned, on a private
//! socket; `common/interpose_branches.rs`), the real `agentharborfs-daemon`
//! and the real interpose shim. Linux only for now: the macOS cells need a
//! macOS host (and `sandbox-tools`), which this suite does not run on.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[path = "common/user_profile.rs"]
mod user_profile;

#[path = "common/interpose_branches.rs"]
mod interpose_branches;

use interpose_branches::{CLEARED_ENV, SnapshotsDaemon};

/// One test's world: a git repository, an `ah` profile and its own
/// supervisor of the interpose daemon.
struct World {
    daemon: SnapshotsDaemon,
    source: PathBuf,
    profile: PathBuf,
    _dir: tempfile::TempDir,
}

impl World {
    fn new(tag: &str) -> Self {
        let daemon = SnapshotsDaemon::start(tag);
        let dir = tempfile::Builder::new()
            .prefix(&format!("wa3b-f1-{tag}-ws-"))
            .tempdir()
            .unwrap();
        let source = dir.path().join("ws");
        std::fs::create_dir(&source).unwrap();
        for args in [
            &["init", "-q"][..],
            &["config", "user.email", "test@example.com"],
            &["config", "user.name", "Test User"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(&source, args);
        }
        std::fs::write(source.join("README.md"), "# interpose\n").unwrap();
        git(&source, &["add", "."]);
        git(&source, &["commit", "-q", "-m", "init"]);
        let profile = dir.path().join("profile");
        std::fs::create_dir(&profile).unwrap();
        Self {
            daemon,
            source,
            profile,
            _dir: dir,
        }
    }

    /// `ah` with this world's profile and daemon, and nothing inherited
    /// from the caller's own branch or interpose binding.
    fn ah(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
        cmd.envs(user_profile::user_profile_env(&self.profile));
        for key in CLEARED_ENV {
            cmd.env_remove(key);
        }
        cmd.env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", self.daemon.socket());
        let (key, shim) = interpose_branches::shim_env();
        cmd.env(key, shim);
        let (key, hint) = self.daemon.runtime_hint_env();
        cmd.env(key, hint);
        cmd.current_dir(&self.source);
        cmd
    }

    fn ok(&self, what: &str, output: &Output) -> String {
        assert!(
            output.status.success(),
            "{what} failed ({}):\nstdout:\n{}\nstderr:\n{}\ndaemon log: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            self.daemon.log().display()
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// `ah branch create --fs-snapshots agentharborfs-interpose --json`.
    fn create(&self, extra: &[&str]) -> serde_json::Value {
        let out = self
            .ah()
            .args([
                "branch",
                "create",
                "--json",
                "--working-copy",
                "cow-overlay",
            ])
            .args(["--fs-snapshots", "agentharborfs-interpose", "--cwd"])
            .arg(&self.source)
            .args(extra)
            .reliable_output()
            .unwrap();
        json(&self.ok("branch create (interpose)", &out))
    }

    /// `ah branch exec <b> -- sh -ec <script>`.
    fn exec_sh(&self, b: &str, script: &str) -> Output {
        self.ah()
            .args(["branch", "exec", b, "--", "sh", "-ec", script])
            .reliable_output()
            .unwrap()
    }

    fn exec_ok(&self, b: &str, script: &str) -> String {
        let out = self.exec_sh(b, script);
        self.ok(&format!("exec in {b}: {script}"), &out)
    }

    /// A second git repository in this world, beside `source`.
    fn add_source(&self, name: &str) -> PathBuf {
        let source = self._dir.path().join(name);
        std::fs::create_dir(&source).unwrap();
        for args in [
            &["init", "-q"][..],
            &["config", "user.email", "test@example.com"],
            &["config", "user.name", "Test User"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(&source, args);
        }
        std::fs::write(source.join("README.md"), format!("# {name}\n")).unwrap();
        git(&source, &["add", "."]);
        git(&source, &["commit", "-q", "-m", "init"]);
        source
    }

    /// `ah branch create --fs-snapshots agentharborfs-interpose --json` of
    /// `source` as production runs it: no runtime hint, so each create asks
    /// the supervisor for a fresh session under `$XDG_RUNTIME_DIR`, which is
    /// `runtime` (a private directory of this world's).
    fn create_unhinted(&self, source: &Path, runtime: &Path) -> serde_json::Value {
        let out = self
            .ah()
            .env_remove("AGENTHARBORFS_INTERPOSE_RUNTIME_DIR_HINT")
            .env("XDG_RUNTIME_DIR", runtime)
            .args([
                "branch",
                "create",
                "--json",
                "--working-copy",
                "cow-overlay",
            ])
            .args(["--fs-snapshots", "agentharborfs-interpose", "--cwd"])
            .arg(source)
            .reliable_output()
            .unwrap();
        json(&self.ok("branch create (interpose, no runtime hint)", &out))
    }

    fn delete(&self, b: &str) {
        let out = self.ah().args(["branch", "delete", b]).reliable_output().unwrap();
        self.ok(&format!("branch delete {b}"), &out);
    }
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git").args(args).current_dir(dir).reliable_output().expect("git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("not JSON ({e}):\n{text}"))
}

fn id(value: &serde_json::Value) -> String {
    value["branch_id"].as_str().expect("branch_id").to_string()
}

/// `ah branch create --fs-snapshots agentharborfs-interpose --json` exits; a
/// later `ah branch exec <id> -- sh -c 'echo x > f'` and a third `ah branch
/// exec <id> -- cat f` print `x`, and the source has no `f`. Red before:
/// `exec` refused the branch ("isolates by process interposition") — and
/// had it run, the branch's daemon session was gone with its creator.
#[test]
fn f1_interpose_branch_outlives_its_creator() {
    let world = World::new("outlives");
    let created = world.create(&[]);
    let b = id(&created);
    let binding = &created["interpose"];
    assert!(
        binding["endpoint"].is_string() && binding["branch_id"].is_string(),
        "the create names its interpose binding: {created:#}"
    );
    world.exec_ok(&b, "echo x > f");
    assert_eq!(
        world.exec_ok(&b, "cat f"),
        "x\n",
        "a later process sees the branch"
    );
    assert!(
        !world.source.join("f").exists(),
        "the source is untouched by the bound writes"
    );
    world.delete(&b);
    let out = world.exec_sh(&b, "true");
    assert!(!out.status.success(), "a deleted branch cannot be entered");
}

/// Two interpose branches of two repositories, and a second one of the
/// first repository, each created as production does (no runtime hint):
/// every branch stays enterable after the later creates, deleting one leaves
/// the others, and once all are deleted their sessions are gone and so are
/// their runtime directories (`specs/CLI/snapshot.md` § `ah branch exec`,
/// "The binding belongs to the branch";
/// `issues/2026-11-26-the-interpose-supervisor-serves-one-session-so-a-second-interpose-branch-ends-the-first.org`).
/// Red before: the second create replaced the first branch's session, so
/// `exec` of the first branch failed (its daemon and socket were gone), and
/// a deleted branch's runtime directory stayed behind.
#[test]
fn f1_interpose_branches_of_two_repositories_keep_their_sessions() {
    let world = World::new("two-repos");
    let other = world.add_source("ws2");
    // A short root, as `/run/user/<uid>` is: the session's socket goes
    // below `<runtime>/agentharborfs-interpose-sessions/agentharborfs-driver-*/`
    // and must fit a Unix socket path (`unix(7)`), which the test's own
    // temporary directory does not leave room for.
    let runtime_dir = tempfile::Builder::new()
        .prefix("wa3b-xdg-")
        .tempdir_in("/tmp")
        .expect("short runtime directory");
    let runtime = runtime_dir.path().to_path_buf();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    // Each step's duration goes to a log of this case's own, so a run that
    // stalls (the third m3 session, 2026-11-27) shows where.
    let mut trace = StepTrace::new("f1_interpose_branches_of_two_repositories_keep_their_sessions");
    let a = trace.step("create A", || {
        id(&world.create_unhinted(&world.source, &runtime))
    });
    trace.step("write A", || world.exec_ok(&a, "echo a > f"));
    let b = trace.step("create B", || id(&world.create_unhinted(&other, &runtime)));
    trace.step("write B", || world.exec_ok(&b, "echo b > f"));
    let a2 = trace.step("create A2", || {
        id(&world.create_unhinted(&world.source, &runtime))
    });
    trace.step("write A2", || world.exec_ok(&a2, "echo a2 > f"));

    assert_eq!(
        world.exec_ok(&a, "cat f"),
        "a\n",
        "A keeps its session after later creates"
    );
    assert_eq!(world.exec_ok(&b, "cat f"), "b\n", "B keeps its session");
    assert_eq!(world.exec_ok(&a2, "cat f"), "a2\n", "A2 keeps its session");
    assert!(!world.source.join("f").exists() && !other.join("f").exists());

    trace.step("delete B", || world.delete(&b));
    assert_eq!(world.exec_ok(&a, "cat f"), "a\n", "deleting B leaves A");
    assert_eq!(world.exec_ok(&a2, "cat f"), "a2\n", "deleting B leaves A2");
    trace.step("delete A", || world.delete(&a));
    trace.step("delete A2", || world.delete(&a2));

    let sessions = runtime.join("agentharborfs-interpose-sessions");
    let left: Vec<PathBuf> = std::fs::read_dir(&sessions)
        .map(|dir| dir.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    assert!(
        left.is_empty(),
        "every session's runtime directory is reclaimed with it: {left:?}"
    );
}

/// A grandchild of `CMD` writes into the branch; two concurrent `ah branch
/// exec` of the same branch see each other's writes; the source and a branch
/// made from the same baseline see neither. Negative control: a plain
/// process at the source path does not see `d`.
#[test]
fn f1_branch_exec_binds_cmd_and_its_descendants() {
    let world = World::new("descendants");
    let b = id(&world.create(&[]));
    let other = id(&world.create(&[]));
    world.exec_ok(&b, r#"sh -c 'sh -c "mkdir d && echo y > d/g"'"#);
    assert_eq!(world.exec_ok(&b, "cat d/g"), "y\n");

    // Two bound processes at once: each waits (bounded) for the other's
    // file and reads it.
    let waits = |mine: &str, theirs: &str| {
        format!(
            "echo {mine} > {mine}.txt; i=0; while [ ! -f {theirs}.txt ]; do \
             i=$((i+1)); [ $i -lt 300 ] || exit 3; sleep 0.1; done; cat {theirs}.txt"
        )
    };
    let first = world
        .ah()
        .args([
            "branch",
            "exec",
            &b,
            "--",
            "sh",
            "-ec",
            &waits("one", "two"),
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let second = world.exec_ok(&b, &waits("two", "one"));
    let first = first.reliable_wait_with_output().unwrap();
    assert_eq!(world.ok("first concurrent exec", &first), "two\n");
    assert_eq!(second, "one\n");

    assert!(
        !world.source.join("d").exists(),
        "negative control: the source has no d"
    );
    let unseen = world.exec_ok(&other, "ls -a");
    for name in ["d", "one.txt", "two.txt"] {
        assert!(
            !unseen.lines().any(|line| line == name),
            "a branch of the same baseline does not see {name}: {unseen}"
        );
    }
    world.delete(&b);
    world.delete(&other);
}

#[cfg(target_os = "linux")]
/// Linux: a bound `sh` starting a statically linked image fails with
/// `EPERM`, naming the image, and `ah branch exec <id> -- <static>` exits
/// 126. Nothing is written to the source. Red before: the static image ran
/// unbound (or `exec` refused the branch altogether).
#[test]
fn f1_bound_tree_refuses_an_image_the_shim_cannot_load() {
    let world = World::new("unloadable");
    let tools = world._dir.path().join("tools");
    std::fs::create_dir(&tools).unwrap();
    let image = tools.join("static-exit0");
    interpose_branches::write_static_exit0(&image);
    // Negative control: the image runs outside any branch.
    let plain = Command::new(&image).reliable_output().unwrap();
    assert!(plain.status.success(), "the static test image runs unbound");

    let b = id(&world.create(&[]));
    let before: Vec<_> = std::fs::read_dir(&world.source)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    let out = world.exec_sh(
        &b,
        &format!("rc=0; {} || rc=$?; echo status=$rc", image.display()),
    );
    let stdout = world.ok("sh starting the static image", &out);
    assert_eq!(
        stdout, "status=126\n",
        "the shell reports the refused start"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("static-exit0") && stderr.contains("statically linked"),
        "the refusal names the image: {stderr}"
    );

    let direct = world
        .ah()
        .args(["branch", "exec", &b, "--"])
        .arg(&image)
        .reliable_output()
        .unwrap();
    assert_eq!(
        direct.status.code(),
        Some(126),
        "{}",
        String::from_utf8_lossy(&direct.stderr)
    );
    assert!(
        String::from_utf8_lossy(&direct.stderr).contains("statically linked"),
        "{}",
        String::from_utf8_lossy(&direct.stderr)
    );
    let after: Vec<_> = std::fs::read_dir(&world.source)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(before, after, "nothing is written to the source");
    world.delete(&b);
}

/// A snapshot taken by one `ah` process (`ah snapshot create --branch B`)
/// is branched by `ah branch create --from-snapshot` in another, through the
/// daemon socket it recorded, and the branch holds the snapshot's content.
/// Red before: the snapshot named the session of a process that was gone.
#[test]
fn f1_from_snapshot_of_an_interpose_snapshot_in_a_fresh_process() {
    let world = World::new("from-snapshot");
    let b = id(&world.create(&[]));
    world.exec_ok(&b, "echo at-snapshot > s.txt");
    let out = world
        .ah()
        .args(["snapshot", "create", "--json", "--branch", &b])
        .reliable_output()
        .unwrap();
    let snap = json(&world.ok("snapshot create --branch", &out));
    let snap_id = snap["id"].as_str().expect("snapshot id").to_string();
    world.exec_ok(&b, "echo later > s.txt");

    let out = world
        .ah()
        .args(["branch", "create", "--json", "--from-snapshot", &snap_id])
        .args(["--working-copy", "cow-overlay", "--cwd"])
        .arg(&world.source)
        .reliable_output()
        .unwrap();
    let c = json(&world.ok("branch create --from-snapshot", &out));
    assert!(
        c["interpose"].is_object(),
        "the branch is an interpose branch: {c:#}"
    );
    let c = id(&c);
    assert_eq!(world.exec_ok(&c, "cat s.txt"), "at-snapshot\n");
    assert!(!world.source.join("s.txt").exists());
    world.delete(&c);
    let out = world.ah().args(["snapshot", "delete", &snap_id]).reliable_output().unwrap();
    world.ok("snapshot delete", &out);
    world.delete(&b);
}

/// An interpose branch's `[branch] post-create` hook (`touch marker`) writes
/// into the branch, not the source. Red before: the hook ran as a plain
/// process in the provider's directory.
#[test]
fn f1_post_create_hook_runs_bound() {
    let world = World::new("post-create");
    let b = id(&world.create(&["--branch-post-create", "touch marker"]));
    assert!(
        !world.source.join("marker").exists(),
        "the source has no marker"
    );
    world.exec_ok(&b, "test -f marker");
    world.delete(&b);
}

/// `ah branch exec <id> -- ah sandbox --mode static -- sh -c 'echo z > n'`
/// writes `n` into the branch, and the source has no `n`.
#[cfg(target_os = "linux")]
#[test]
fn f1_nested_sandbox_keeps_the_binding() {
    let world = World::new("nested-sandbox");
    let b = id(&world.create(&[]));
    let out = world
        .ah()
        .args(["branch", "exec", &b, "--", env!("CARGO_BIN_EXE_ah")])
        .args([
            "sandbox",
            "--mode",
            "static",
            "--",
            "sh",
            "-c",
            "echo z > n",
        ])
        .reliable_output()
        .unwrap();
    world.ok("nested ah sandbox", &out);
    assert!(!world.source.join("n").exists(), "the source has no n");
    assert_eq!(world.exec_ok(&b, "cat n"), "z\n");
    world.delete(&b);
}

/// Inside B, `ah branch exec C -- sh -c 'sh -c "echo x > g"'` writes `g`
/// into C only: B, the baseline and the host do not see it. The binding
/// moves down from B to its child C.
#[test]
fn tree_nested_exec_moves_the_binding_down() {
    let world = World::new("moves-down");
    let b = id(&world.create(&[]));
    let out = world
        .ah()
        .args(["branch", "exec", &b, "--", env!("CARGO_BIN_EXE_ah")])
        .args([
            "branch",
            "create",
            "--json",
            "--working-copy",
            "cow-overlay",
        ])
        .args(["--fs-snapshots", "agentharborfs-interpose"])
        .reliable_output()
        .unwrap();
    let c_row = json(&world.ok("branch create inside B", &out));
    let c = id(&c_row);
    let out = world
        .ah()
        .args(["branch", "exec", &b, "--", env!("CARGO_BIN_EXE_ah")])
        .args([
            "branch",
            "exec",
            &c,
            "--",
            "sh",
            "-c",
            r#"sh -c "echo x > g""#,
        ])
        .reliable_output()
        .unwrap();
    world.ok("nested exec of C inside B", &out);
    assert_eq!(world.exec_ok(&c, "cat g"), "x\n", "C has g");
    let in_b = world.exec_ok(&b, "ls -a");
    assert!(
        !in_b.lines().any(|line| line == "g"),
        "B does not see g: {in_b}"
    );
    assert!(!world.source.join("g").exists(), "the host does not see g");
    world.delete(&c);
    world.delete(&b);
}

/// The A2 refusals reach `ah` over the interpose path as exit 1 with a
/// diagnostic naming the error and the branch, and allocate nothing: a
/// process bound to B whose `ah` context does not say so (its `AH_BRANCH_*`
/// stripped, so `ah`'s own subtree check cannot answer first) still cannot
/// delete B (`own_branch_immutable`) nor enter a sibling (the daemon holds
/// nothing outside B's scope for it).
#[test]
fn a2_refusals_over_the_interpose_path_exit_1() {
    let world = World::new("a2-exit1");
    let b = id(&world.create(&[]));
    let sibling = id(&world.create(&[]));
    let strip = "unset AH_BRANCH_ID AH_BRANCH_PATH AH_BRANCH_EXEC_PATH AH_BRANCH_EXEC_INODE \
                 AH_BRANCH_BINDING;";
    let ah = env!("CARGO_BIN_EXE_ah");
    let out = world.exec_sh(
        &b,
        &format!("{strip} rc=0; {ah} branch delete {b} || rc=$?; echo status=$rc"),
    );
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        stdout.ends_with("status=1\n"),
        "delete of its own branch exits 1: {stdout}\n{stderr}"
    );
    assert!(
        stderr.contains("own_branch_immutable") && stderr.contains(&b),
        "the diagnostic names the refusal and the branch: {stderr}"
    );
    let out = world.exec_sh(
        &b,
        &format!("{strip} rc=0; {ah} branch exec {sibling} -- true || rc=$?; echo status=$rc"),
    );
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        stdout.ends_with("status=1\n"),
        "entering a sibling exits 1: {stdout}\n{stderr}"
    );
    assert!(
        stderr.contains(&sibling),
        "the diagnostic names the branch: {stderr}"
    );
    // Both branches are intact.
    world.exec_ok(&b, "true");
    world.exec_ok(&sibling, "true");
    world.delete(&b);
    world.delete(&sibling);
}

/// macOS: a bound `sh` starting a SIP-protected image (`/bin/ls`, which
/// `dyld` would start without the shim) fails, naming the image, and
/// `ah branch exec <id> -- /bin/ls` exits 126; `sh` itself is the packaged
/// `sandbox-tools` one, which `ah branch exec` puts first on `PATH`.
/// Nothing is written to the source.
#[cfg(target_os = "macos")]
#[test]
fn f1_bound_tree_refuses_an_image_the_shim_cannot_load_macos() {
    let world = World::new("sip-image");
    let b = id(&world.create(&[]));
    let before: Vec<_> = std::fs::read_dir(&world.source)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    let out = world.exec_sh(&b, "rc=0; /bin/ls >/dev/null || rc=$?; echo status=$rc");
    let stdout = world.ok("sh starting a SIP-protected image", &out);
    assert_eq!(
        stdout, "status=126\n",
        "the shell reports the refused start"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("/bin/ls") && stderr.contains("SIP-protected"),
        "the refusal names the image: {stderr}"
    );
    let direct = world
        .ah()
        .args(["branch", "exec", &b, "--", "/bin/ls"])
        .reliable_output()
        .unwrap();
    assert_eq!(
        direct.status.code(),
        Some(126),
        "{}",
        String::from_utf8_lossy(&direct.stderr)
    );
    let after: Vec<_> = std::fs::read_dir(&world.source)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(before, after, "nothing is written to the source");
    world.delete(&b);
}

/// macOS: with FSKit reported unavailable (the provider's debug-build test
/// seam, `AGENTHARBORFS_TEST_FSKIT_UNAVAILABLE`, so the host's FSKit
/// extension is left alone), `ah branch create --fs-snapshots agentharborfs`
/// resolves to the interpose transport and records an interpose binding,
/// and the branch is entered bound. The resolution itself is
/// `f1_macos_auto_without_fskit_resolves_interpose`
/// (`crates/ah-fs-snapshots/src/agentharborfs.rs`).
#[cfg(target_os = "macos")]
#[test]
fn f1_macos_auto_without_fskit_records_an_interpose_binding() {
    let world = World::new("auto-no-fskit");
    let out = world
        .ah()
        .env(
            "AGENTHARBORFS_TEST_FSKIT_UNAVAILABLE",
            "reported unavailable by the test",
        )
        .args([
            "branch",
            "create",
            "--json",
            "--working-copy",
            "cow-overlay",
        ])
        .args(["--fs-snapshots", "agentharborfs", "--cwd"])
        .arg(&world.source)
        .reliable_output()
        .unwrap();
    let created = json(&world.ok("branch create (agentharborfs, FSKit unavailable)", &out));
    let binding = &created["interpose"];
    assert!(
        binding["endpoint"].is_string() && binding["branch_id"].is_string(),
        "auto without FSKit records an interpose binding: {created:#}"
    );
    let b = id(&created);
    world.exec_ok(&b, "echo m > f");
    assert_eq!(world.exec_ok(&b, "cat f"), "m\n");
    assert!(!world.source.join("f").exists(), "the source is untouched");
    world.delete(&b);
}

/// The duration of each step of one case, written to a log file of its own
/// under the system temporary directory (its path goes to stderr once).
struct StepTrace {
    file: std::fs::File,
    started: std::time::Instant,
}

impl StepTrace {
    fn new(case: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{case}-{}.trace.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("step trace log");
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), "step trace: {}", path.display());
        Self {
            file,
            started: std::time::Instant::now(),
        }
    }

    fn step<T>(&mut self, name: &str, f: impl FnOnce() -> T) -> T {
        use std::io::Write as _;
        let _ = writeln!(
            self.file,
            "{:>8.1}s start {name}",
            self.started.elapsed().as_secs_f64()
        );
        let step = std::time::Instant::now();
        let out = f();
        let _ = writeln!(
            self.file,
            "{:>8.1}s done  {name} ({:.1}s)",
            self.started.elapsed().as_secs_f64(),
            step.elapsed().as_secs_f64()
        );
        out
    }
}
