// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real Git + namespace integration of the production sandbox path policy.
//! A copied workspace is the immutable fixture view; no provider is mocked.
//! The separate sandbox_external_git_dir test covers actual ZFS allocation.
//! Requires a writable delegated cgroup below the test process's current group.
#![cfg(target_os = "linux")]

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
    use ah_cli::sandbox::{SandboxArgs, create_sandbox};
    use sandbox_core::{
        AgentHarborFsOverlayConfig, CgroupConfig, CpuLimits, MemoryLimits, PidLimits, ProcessConfig,
    };
    let repo = std::env::current_dir().unwrap();
    // What `ah sandbox` binds: the repository boundary (worktree plus Git
    // metadata), writable, with the view over it and the cwd unchanged.
    let boundary = ah_core::repository_isolation::RepositoryIsolation::discover(&repo).unwrap();
    let membership = fs::read_to_string("/proc/self/cgroup").unwrap();
    let group = membership.lines().find_map(|line| line.strip_prefix("0::")).unwrap();
    let cgroup = CgroupConfig {
        cgroup_root: Path::new("/sys/fs/cgroup").join(group.trim_start_matches('/')),
        pids: PidLimits { max: None },
        cpu: CpuLimits { max: None },
        memory: MemoryLimits {
            high: None,
            max: None,
            swap_max: None,
        },
    };
    let view = std::env::var("AH_TEST_VIEW").unwrap();
    let mut sandbox = create_sandbox(SandboxArgs {
        allow_network: false,
        allow_containers: false,
        allow_kvm: false,
        seccomp: false,
        seccomp_debug: false,
        mount_rw: &[],
        overlay: &[],
        working_dir: Some(&boundary.root),
        tmpfs_size: None,
        cgroup,
        static_mode: true,
        blacklist: &[],
    })
    .unwrap()
    .with_process_config(ProcessConfig {
        command: vec!["sh".into(), "-ec".into(), SCRIPT.into()],
        working_dir: Some(repo.to_string_lossy().into_owned()),
        env: std::env::vars()
            .chain(std::iter::once((
                "PWD".into(),
                repo.to_string_lossy().into_owned(),
            )))
            .collect(),
        agentharborfs_overlay: Some(AgentHarborFsOverlayConfig {
            fuse_mount_path: view.clone(),
            branch_view_path: view,
            branch_id: None,
            bind_target: Some(boundary.root.to_string_lossy().into_owned()),
            carried_host_paths: Vec::new(),
        }),
        ..Default::default()
    });
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let result = runtime.block_on(sandbox.exec_process_status());
    sandbox.stop().unwrap();
    runtime.block_on(sandbox.cleanup()).unwrap();
    assert!(result.unwrap().success(), "sandboxed Git command failed");
}

fn nested_scope() -> Option<PathBuf> {
    let membership = fs::read_to_string("/proc/self/cgroup").unwrap();
    let current = membership.lines().find_map(|line| line.strip_prefix("0::")).unwrap();
    let scope = Path::new("/sys/fs/cgroup").join(current.trim_start_matches('/')).join(format!(
        "ah-sandbox-git-test-{}.scope",
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir(&scope).expect("create child cgroup inside this test's delegation");
    Some(scope)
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
    let output = Command::new("git").arg("-C").arg(repo).args(args).output().unwrap();
    writeln!(log, "git {args:?}: {output:?}").unwrap();
    assert!(
        output.status.success(),
        "git fixture command failed; see test log"
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn external_git_directory(gitfile: bool, alternate: bool) {
    // Stay on the workspace's snapshot-capable filesystem, not a /tmp tmpfs.
    let root = tempfile::Builder::new()
        .prefix("git-dir-regression-")
        .tempdir_in(std::env::current_dir().unwrap())
        .unwrap();
    let log_path = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("sandbox-external-git-{}.log", uuid::Uuid::new_v4()));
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
    // workspace, under the host's (read-only in the sandbox) home.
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
    // A workspace marker on the member does not bound the boundary (nor does
    // this source checkout); the Git directory widens it to the fixture root.
    fs::write(repo.join(".ah-workspace"), "").unwrap();
    let home = tempfile::tempdir().unwrap();
    let snapshot = tempfile::Builder::new()
        .prefix("git-boundary-view-")
        .tempdir_in(std::env::current_dir().unwrap())
        .unwrap();
    // The snapshot a provider takes: of the boundary production computes.
    let boundary = ah_core::repository_isolation::RepositoryIsolation::discover(&repo).unwrap();
    writeln!(log, "boundary: {boundary:?}").unwrap();
    let copy = Command::new("cp")
        .args(["-a", "--reflink=auto"])
        .arg(boundary.root.join("."))
        .arg(snapshot.path())
        .output()
        .unwrap();
    assert!(copy.status.success(), "copy fixture view: {copy:?}");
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
        unreachable!("the test always allocates its own child cgroup")
    };
    let output = command
        .current_dir(&repo)
        .env("AH_HOME", home.path())
        .env("AH_TEST_VIEW", snapshot.path())
        .output()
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
    assert!(
        output.status.success(),
        "sandbox must run Git and commit: {hint}"
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).lines().any(|line| line == "sandbox"),
        "{hint}"
    );
    assert!(
        // libtest prints "test sandbox_command_child ... " before the
        // child's first line, so match the end of a line.
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line.ends_with(head.as_str())),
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
