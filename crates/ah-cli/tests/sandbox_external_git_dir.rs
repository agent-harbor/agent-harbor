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
    use ah_config_types::sandbox::{SandboxConfig, SandboxLimits};
    use clap::{Args, FromArgMatches};
    let matches = SandboxRunArgs::augment_args(clap::Command::new("sandbox"))
        .try_get_matches_from(["sandbox", "--", "sh", "-ec", SCRIPT])
        .unwrap();
    let args = SandboxRunArgs::from_arg_matches(&matches).unwrap();
    let config = SandboxConfig {
        limits: Some(SandboxLimits {
            pids_max: None,
            memory_max: None,
            memory_high: None,
            cpu_max: None,
            io_max: None,
        }),
        ..Default::default()
    };
    tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(args.run(Some(FsSnapshotsType::Zfs), Some(&config)))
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
        .env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &snapshots_socket)
        .reliable_output()
        .unwrap();
    if let Some(scope) = scope {
        remove_scope(&scope);
    }
    writeln!(log, "sandbox: {output:?}").unwrap();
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
