// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real CLI + ZFS + namespace integration: Git metadata and worktree must share
//! the isolated view. No agent/provider doubles; requires the snapshot daemon.
//!
//! The fixture lives on the delegated ZFS test dataset and every `ah` here
//! talks to this checkout's own snapshot daemon, never the machine-wide one
//! (`common/host_zfs_isolation.rs`): with a fixture on the home dataset and
//! the machine-wide socket, this test once snapshotted the whole of `/home`.
//! Each test ends by checking that no branch snapshot appeared outside the
//! test dataset.
#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
#[path = "common/host_zfs_isolation.rs"]
mod host_zfs_isolation;

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

const SCRIPT: &str = "git rev-parse HEAD; git -c core.hooksPath=/dev/null commit --allow-empty -m sandbox; git log -1 --format=%s; touch ../sandbox-sibling; test \"$(basename \"$PWD\")\" = x";

// The real command entrypoint, in a fresh child process. In an AH sandbox the
// user bus is deliberately hidden. Subdivide its already delegated cgroup and
// retain the outer limits, without asking systemd for a scope outside it.
#[test]
#[ignore = "subprocess entrypoint exercised by the three isolation tests"]
fn sandbox_command_child() {
    use ah_cli::{sandbox::SandboxRunArgs, tui::FsSnapshotsType};
    use clap::{Args, FromArgMatches};
    let matches = SandboxRunArgs::augment_args(clap::Command::new("sandbox"))
        .try_get_matches_from(["sandbox", "--", "sh", "-ec", SCRIPT])
        .unwrap();
    let args = SandboxRunArgs::from_arg_matches(&matches).unwrap();
    // No configuration layers: the built-in `local` profile.
    let config = ah_config_types::sandbox_profiles::EffectiveConfig::default();
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(args.run(Some(FsSnapshotsType::Zfs), &config))
        .unwrap();
}

fn nested_scope() -> Option<PathBuf> {
    let membership = fs::read_to_string("/proc/self/cgroup").unwrap();
    let current = membership.lines().find_map(|line| line.strip_prefix("0::")).unwrap();
    // Only subdivide an existing AH workload; ordinary host tests use the CLI
    // and its normal systemd delegation instead.
    if !Path::new(current).file_name().unwrap().to_string_lossy().starts_with("sbx-") {
        return None;
    }
    let scope = Path::new("/sys/fs/cgroup").join(current.trim_start_matches('/')).join(format!(
        "ah-sandbox-git-test-{}.scope",
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir(&scope).expect("create child cgroup inside this test's delegation");
    Some(scope)
}

/// The child's stdout lines, with libtest's progress text stripped.
///
/// The child is this test binary re-invoked with `--nocapture`, and libtest
/// prints `test sandbox_command_child ... ` WITHOUT a trailing newline before
/// the body runs, so SCRIPT's first `git rev-parse HEAD` shares that line.
/// Stripping the one known prefix keeps the comparisons below exact
/// whole-line matches: `ends_with(head)` would also accept a line that merely
/// ENDS in that hash. The same defect cost ten failures in
/// `sandbox_repository_boundary.rs`, which carries the same helper.
fn child_lines(stdout: &str) -> impl Iterator<Item = &str> {
    const PROGRESS: &str = "test sandbox_command_child ... ";
    stdout.lines().map(|line| line.strip_prefix(PROGRESS).unwrap_or(line))
}

fn remove_scope(path: &Path) {
    for entry in fs::read_dir(path).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            remove_scope(&entry.path());
        }
    }
    fs::remove_dir(path).expect("remove empty test cgroup");
}

fn git(repo: &Path, args: &[&str], log: &mut fs::File) -> String {
    let output = Command::new("git").arg("-C").arg(repo).args(args).reliable_output().unwrap();
    writeln!(log, "git {args:?}: {output:?}").unwrap();
    assert!(
        output.status.success(),
        "git fixture command failed; see test log"
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// `ah` on the ledger the sandbox run keeps in `ah_home`, talking to this
/// checkout's snapshot daemon, outside any branch the runner may be in.
fn ledger_command(ah_home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("AH_BRANCH_") {
            cmd.env_remove(key);
        }
    }
    cmd.env("AH_HOME", ah_home).env_remove("AH_DAEMON_DB_PATH").env(
        "AH_FS_SNAPSHOTS_DAEMON_SOCKET",
        host_zfs_isolation::isolated_snapshots_socket(),
    );
    cmd
}

/// The ZFS teardown guard of a run whose ledger is in `ah_home`: each
/// registered branch is deleted with `ah branch delete`, so a run whose own
/// cleanup failed leaves nothing on the shared test dataset
/// (issues/2026-12-06-zfs-test-suites-leave-their-branch-clones-and-snapshots-on-the-shared-test-dataset.org).
/// A branch already gone ("was already deleted at", "no branch '<id>' in the
/// local resource-intent ledger") has nothing left to delete; whether its
/// datasets really went is the guard's own re-listing.
fn zfs_branches(log_path: &Path, ah_home: &Path) -> host_zfs_isolation::ZfsTestBranches {
    let guard = host_zfs_isolation::ZfsTestBranches::capture("external_git_directory");
    guard.set_hint(format!("see {}", log_path.display()));
    let ah_home = ah_home.to_path_buf();
    guard.set_deleter(move |branch| {
        let out = ledger_command(&ah_home)
            .args(["branch", "delete", branch])
            .reliable_output()
            .map_err(|error| format!("cannot run `ah branch delete {branch}`: {error}"))?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.success()
            || stderr.contains("was already deleted at")
            || stderr.contains(&format!(
                "no branch '{branch}' in the local resource-intent ledger"
            ))
        {
            return Ok(());
        }
        Err(format!(
            "`ah branch delete {branch}` failed ({}):\nstdout:\n{}\nstderr:\n{stderr}",
            out.status,
            String::from_utf8_lossy(&out.stdout)
        ))
    });
    guard
}

/// Register every branch the ledger in `ah_home` still holds resources for
/// (`ah branch resources`, which leaves reaped branches out). The sandbox
/// prints no branch id: it records its ZFS workspace there under a fresh
/// `branch-<uuid>` (`prepare_durable_zfs_workspace`) and removes it when it
/// ends, so a branch still listed is one that removal left behind.
fn register_ledger_branches(branches: &host_zfs_isolation::ZfsTestBranches, ah_home: &Path) {
    let out = ledger_command(ah_home)
        .args(["branch", "resources", "--json"])
        .reliable_output()
        .unwrap();
    assert!(
        out.status.success(),
        "`ah branch resources --json` failed, so the run's leftovers cannot be found: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let listing: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|error| {
        panic!(
            "`ah branch resources --json` is not JSON ({error}): {}",
            String::from_utf8_lossy(&out.stdout)
        )
    });
    for row in listing["branches"].as_array().into_iter().flatten() {
        if let Some(id) = row["branch_id"].as_str() {
            branches.register_branch(id);
        }
    }
}

fn external_git_directory(gitfile: bool, alternate: bool) {
    // The workspace is snapshotted, so it lives on the ZFS test dataset
    // (never under the host /tmp, which the sandbox replaces: an outside-write
    // probe there would be vacuous).
    let host_snapshots = host_zfs_isolation::HostBranchSnapshots::capture();
    let snapshots_socket = host_zfs_isolation::isolated_snapshots_socket();
    let root = tempfile::Builder::new()
        .prefix("git-dir-regression-")
        .tempdir_in(host_zfs_isolation::zfs_fixture_root())
        .unwrap();
    let artifact_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/ah-w6f");
    fs::create_dir_all(&artifact_dir).unwrap();
    let log_path = artifact_dir.join(format!("sandbox-external-git-{}.log", uuid::Uuid::new_v4()));
    let mut log = fs::File::create(&log_path).unwrap();
    let repo = root.path().join("x");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init"], &mut log);
    git(&repo, &["config", "user.name", "Sandbox test"], &mut log);
    git(
        &repo,
        &["config", "user.email", "sandbox@example.invalid"],
        &mut log,
    );
    git(&repo, &["config", "commit.gpgsign", "false"], &mut log);
    git(
        &repo,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--allow-empty",
            "-m",
            "host",
        ],
        &mut log,
    );
    let head = git(&repo, &["rev-parse", "HEAD"], &mut log);
    fs::create_dir_all(root.path().join(".repo/projects")).unwrap();
    fs::rename(repo.join(".git"), root.path().join(".repo/projects/x.git")).unwrap();
    if gitfile {
        fs::write(repo.join(".git"), "gitdir: ../.repo/projects/x.git\n").unwrap();
    } else {
        std::os::unix::fs::symlink("../.repo/projects/x.git", repo.join(".git")).unwrap();
    }
    // Like the reprobuild clone cache of a repo-tool workspace: outside the
    // workspace, on another filesystem under the host's (read-only in the
    // sandbox) home. Nothing snapshots it: it is not in the workspace.
    let object_cache = tempfile::Builder::new()
        .prefix("git-object-cache-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let primary = root.path().join(".repo/project-objects/x.git/objects");
    fs::create_dir_all(primary.parent().unwrap()).unwrap();
    fs::rename(root.path().join(".repo/projects/x.git/objects"), &primary).unwrap();
    std::os::unix::fs::symlink(
        "../../project-objects/x.git/objects",
        root.path().join(".repo/projects/x.git/objects"),
    )
    .unwrap();
    if alternate {
        // The cache is on another filesystem: copy, then drop the original.
        let moved = Command::new("cp")
            .arg("-a")
            .arg(&primary)
            .arg(object_cache.path().join("objects"))
            .status()
            .unwrap();
        assert!(moved.success(), "copy objects into the external cache");
        fs::remove_dir_all(&primary).unwrap();
        fs::create_dir_all(primary.join("info")).unwrap();
        fs::write(
            primary.join("info/alternates"),
            format!("{}\n", object_cache.path().join("objects").display()),
        )
        .unwrap();
    }
    // Declare the whole workspace independently of the source checkout.
    fs::write(root.path().join(".ah-workspace"), "").unwrap();
    let home = tempfile::tempdir().unwrap();
    // The ZFS sandbox records its workspace in the ledger in `home` and
    // removes it itself; the guard deletes whatever that removal left.
    // Declared after `home`, it is dropped before that ledger.
    let branches = zfs_branches(&log_path, home.path());
    let scope = nested_scope();
    let mut command = if let Some(scope) = &scope {
        use std::os::{fd::AsRawFd, unix::process::CommandExt};
        let procs = fs::OpenOptions::new().write(true).open(scope.join("cgroup.procs")).unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "sandbox_command_child",
                "--ignored",
                "--nocapture",
            ])
            .env(
                "AH_INTERNAL_CGROUP_DELEGATED_SCOPE",
                scope.file_name().unwrap(),
            );
        // Only async-signal-safe write(2) runs after fork; "0" moves this child.
        unsafe {
            command.pre_exec(move || {
                if libc::write(procs.as_raw_fd(), b"0".as_ptr().cast(), 1) == 1 {
                    Ok(())
                } else {
                    Err(std::io::Error::last_os_error())
                }
            });
        }
        command
    } else {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command.args([
            "sandbox",
            "--fs-snapshots",
            "zfs",
            "--",
            "sh",
            "-ec",
            SCRIPT,
        ]);
        command
    };
    let output = command
        .current_dir(&repo)
        .env("AH_HOME", home.path())
        // The run's ledger is the one in `home`, where the guard looks.
        .env_remove("AH_DAEMON_DB_PATH")
        .env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &snapshots_socket)
        .reliable_output()
        .unwrap();
    if let Some(scope) = scope {
        remove_scope(&scope);
    }
    writeln!(log, "sandbox: {output:?}").unwrap();
    register_ledger_branches(&branches, home.path());
    let hint = format!(
        "{} ({} bytes)",
        log_path.display(),
        log.metadata().unwrap().len()
    );
    host_snapshots.assert_none_new(&hint);
    assert!(
        output.status.success(),
        "sandbox must run Git and commit: {hint}"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(child_lines(&stdout).any(|line| line == "sandbox"), "{hint}");
    assert!(
        child_lines(&stdout).any(|line| line == head.as_str()),
        "wrong repository: {hint}"
    );
    assert!(
        !root.path().join("sandbox-sibling").exists(),
        "sibling write reached host: {hint}"
    );
    assert_eq!(
        git(&repo, &["rev-parse", "HEAD"], &mut log),
        head,
        "host HEAD changed: {hint}"
    );
    assert_eq!(
        git(&repo, &["log", "--all", "--format=%s"], &mut log),
        "host",
        "host refs changed: {hint}"
    );
}

#[test]
fn sandbox_keeps_symlink_git_dir_isolated() {
    external_git_directory(false, false);
}

#[test]
fn sandbox_keeps_gitfile_git_dir_isolated() {
    external_git_directory(true, false);
}

#[test]
fn sandbox_keeps_git_dir_with_external_alternates_isolated() {
    external_git_directory(false, true);
}
