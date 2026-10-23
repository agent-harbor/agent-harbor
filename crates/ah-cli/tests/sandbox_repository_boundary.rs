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
    process::{Command, Output},
};

const SCRIPT: &str = "git rev-parse HEAD; git -c core.hooksPath=/dev/null commit --allow-empty -m sandbox; git log -1 --format=%s; if touch ../sandbox-sibling 2>/dev/null; then echo sibling-written; else echo sibling-sealed; fi; test \"$(basename \"$PWD\")\" = x";

/// The writable binds production gives a sandbox in the child's cwd, by
/// `AH_TEST_BINDS`: `view` is `ah sandbox` over a ZFS/Btrfs view of the
/// repository boundary (`RepositoryIsolation::git_binds`); `live:<provider>`
/// is a sandbox without its own snapshot, `ah agent start`'s
/// (`ah_cli::sandbox::live_git_binds`).
fn production_git_binds(cwd: &Path) -> Vec<PathBuf> {
    let binds = std::env::var("AH_TEST_BINDS").unwrap();
    if binds == "view" {
        return ah_core::repository_isolation::RepositoryIsolation::discover(cwd)
            .unwrap()
            .git_binds();
    }
    let provider = match binds.strip_prefix("live:").unwrap() {
        "none" => None,
        "disable" => Some(ah_fs_snapshots::SnapshotProviderKind::Disable),
        "git" => Some(ah_fs_snapshots::SnapshotProviderKind::Git),
        other => panic!("unknown provider {other}"),
    };
    ah_cli::sandbox::live_git_binds(cwd, provider.as_ref())
}

// The real command entrypoint, in a fresh child process. In an AH sandbox the
// user bus is deliberately hidden. Subdivide its already delegated cgroup and
// retain the outer limits, without asking systemd for a scope outside it.
#[test]
#[ignore = "subprocess entrypoint exercised by the isolation tests"]
fn sandbox_command_child() {
    use ah_cli::sandbox::{SandboxArgs, create_sandbox};
    use sandbox_core::{
        AgentHarborFsOverlayConfig, CgroupConfig, CpuLimits, MemoryLimits, PidLimits, ProcessConfig,
    };
    if std::env::var_os("AH_TEST_ZFS").is_some() {
        use ah_cli::{sandbox::SandboxRunArgs, tui::FsSnapshotsType};
        use ah_config_types::sandbox::{SandboxConfig, SandboxLimits, SandboxMode};
        use ah_fs_snapshots::FsSnapshotProvider;
        use clap::{Args, FromArgMatches};
        #[allow(clippy::disallowed_methods)]
        {
            eprintln!(
                "ZFS capabilities: {:?}",
                ah_fs_snapshots::ZfsProvider::new()
                    .detect_capabilities(&std::env::current_dir().unwrap())
            );
        }
        let script = std::env::var("AH_TEST_SCRIPT").unwrap();
        let matches = SandboxRunArgs::augment_args(clap::Command::new("sandbox"))
            .try_get_matches_from(["sandbox", "--", "sh", "-ec", &script])
            .unwrap();
        let args = SandboxRunArgs::from_arg_matches(&matches).unwrap();
        let config = SandboxConfig {
            mode: Some(SandboxMode::Static),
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
        return;
    }
    let cwd = std::env::current_dir().unwrap();
    // Production binds the whole workspace; the launch cwd is independent.
    let git_binds = production_git_binds(&cwd);
    // The parent writes the child's stderr into the test log.
    #[allow(clippy::disallowed_methods)]
    {
        eprintln!("git binds: {git_binds:?}");
    }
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
    // A view is bound over the boundary a provider snapshotted.
    let overlay = std::env::var("AH_TEST_VIEW").ok().map(|view| {
        let boundary = ah_core::repository_isolation::RepositoryIsolation::discover(&cwd).unwrap();
        AgentHarborFsOverlayConfig {
            fuse_mount_path: view.clone(),
            branch_view_path: view,
            branch_id: None,
            bind_target: Some(boundary.root.to_string_lossy().into_owned()),
            carried_host_paths: Vec::new(),
        }
    });
    // SDS7: directory data sources, as `ah agent start` passes them
    // (`ah_cli::agent::data_source_grant::DirectoryExposure`), colon-separated.
    let paths_of = |key: &str| -> Vec<PathBuf> {
        std::env::var(key)
            .ok()
            .map(|list| list.split(':').filter(|p| !p.is_empty()).map(PathBuf::from).collect())
            .unwrap_or_default()
    };
    let data_source_hidden = paths_of("AH_TEST_DATA_SOURCE_HIDDEN");
    let data_source_read_only = paths_of("AH_TEST_DATA_SOURCE_READ_ONLY");
    let mut sandbox = create_sandbox(SandboxArgs {
        allow_network: false,
        allow_containers: false,
        allow_kvm: false,
        seccomp: false,
        seccomp_debug: false,
        mount_rw: &git_binds,
        overlay: &[],
        working_dir: Some(&cwd),
        tmpfs_size: None,
        cgroup,
        static_mode: std::env::var("AH_TEST_STATIC").unwrap() == "1",
        blacklist: &[],
        ipc_endpoint_dirs: &[],
        data_source_hidden: &data_source_hidden,
        data_source_read_only: &data_source_read_only,
    })
    .unwrap()
    .with_process_config(ProcessConfig {
        command: vec![
            "sh".into(),
            "-ec".into(),
            std::env::var("AH_TEST_SCRIPT").unwrap(),
        ],
        working_dir: Some(cwd.to_string_lossy().into_owned()),
        env: std::env::vars()
            .chain(std::iter::once((
                "PWD".into(),
                cwd.to_string_lossy().into_owned(),
            )))
            .collect(),
        agentharborfs_overlay: overlay,
        ..Default::default()
    });
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let result = runtime.block_on(sandbox.exec_process_status());
    sandbox.stop().unwrap();
    runtime.block_on(sandbox.cleanup()).unwrap();
    assert!(result.unwrap().success(), "sandboxed command failed");
}

fn nested_scope() -> PathBuf {
    let membership = fs::read_to_string("/proc/self/cgroup").unwrap();
    let current = membership.lines().find_map(|line| line.strip_prefix("0::")).unwrap();
    let scope = Path::new("/sys/fs/cgroup").join(current.trim_start_matches('/')).join(format!(
        "ah-sandbox-git-test-{}.scope",
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir(&scope).expect("create child cgroup inside this test's delegation");
    scope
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

/// The child's stdout lines, with libtest's progress text stripped.
///
/// `run_sandboxed` re-invokes this test binary with `--nocapture`, and libtest
/// prints `test sandbox_command_child ... ` WITHOUT a trailing newline before
/// the body runs. The test script's FIRST `echo` therefore shares that line,
/// so a whole-line comparison against it can never match -- which is why every
/// assertion below that happened to sit first in its script failed while the
/// same assertion passed for later lines. Removing the one known prefix keeps
/// those comparisons exact whole-line matches rather than a weaker
/// `ends_with`, which cannot tell `written /p` from `unwritten /p`.
fn child_lines(stdout: &str) -> impl Iterator<Item = &str> {
    const PROGRESS: &str = "test sandbox_command_child ... ";
    stdout.lines().map(|line| line.strip_prefix(PROGRESS).unwrap_or(line))
}

/// Run `sandbox_command_child` in `cwd`, in its own child cgroup.
fn run_sandboxed(cwd: &Path, env: &[(&str, &str)]) -> Output {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "sandbox_command_child",
            "--ignored",
            "--nocapture",
        ])
        .current_dir(cwd);
    for (key, value) in env {
        command.env(key, value);
    }
    // A full CLI launch on the host acquires its normal systemd delegation.
    // Inside an AH workload the user bus is hidden, so reuse its delegation.
    let membership = fs::read_to_string("/proc/self/cgroup").unwrap();
    if env.iter().any(|(key, _)| *key == "AH_TEST_ZFS")
        && !membership.split('/').any(|part| part.starts_with("sbx-"))
    {
        return command.output().unwrap();
    }
    let scope = nested_scope();
    let procs = fs::OpenOptions::new().write(true).open(scope.join("cgroup.procs")).unwrap();
    command.env(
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
    let output = command.output().unwrap();
    remove_scope(&scope);
    output
}

/// Where fixtures live: not under the host `/tmp`, which the sandbox
/// replaces with a private tmpfs. A fixture there has writable tmpfs parents
/// inside the sandbox, so a write beside the binds proves nothing.
fn fixture_dir() -> &'static Path {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    assert!(
        !dir.starts_with("/tmp"),
        "fixtures under the private /tmp cannot show the seal: {}",
        dir.display()
    );
    dir
}

fn test_log(name: &str) -> (fs::File, PathBuf) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/ah-w6f");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
    (fs::File::create(&path).unwrap(), path)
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

fn init_repository(repo: &Path, log: &mut fs::File) -> String {
    fs::create_dir_all(repo).unwrap();
    git(repo, &["init"], log);
    git(repo, &["config", "user.name", "Sandbox test"], log);
    git(
        repo,
        &["config", "user.email", "sandbox@example.invalid"],
        log,
    );
    git(repo, &["config", "commit.gpgsign", "false"], log);
    git(
        repo,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--allow-empty",
            "-m",
            "host",
        ],
        log,
    );
    git(repo, &["rev-parse", "HEAD"], log)
}

/// A shell line that reports whether `path` could be created, then removes it.
fn probe(path: &Path) -> String {
    format!(
        "if touch '{0}' 2>/dev/null; then rm -f '{0}'; echo 'written {0}'; else echo 'sealed {0}'; fi; ",
        path.display()
    )
}

fn external_git_directory(gitfile: bool, alternate: bool, static_mode: bool) {
    let root = tempfile::Builder::new()
        .prefix("git-dir-regression-")
        .tempdir_in(fixture_dir())
        .unwrap();
    let (mut log, log_path) = test_log("sandbox-external-git");
    let repo = root.path().join("x");
    let head = init_repository(&repo, &mut log);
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
    // The explicit marker bounds the fixture independently of its checkout.
    fs::write(root.path().join(".ah-workspace"), "").unwrap();
    let home = tempfile::tempdir().unwrap();
    let snapshot = tempfile::Builder::new()
        .prefix("git-boundary-view-")
        .tempdir_in(fixture_dir())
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
    let output = run_sandboxed(
        &repo,
        &[
            ("AH_HOME", home.path().to_str().unwrap()),
            ("AH_TEST_VIEW", snapshot.path().to_str().unwrap()),
            ("AH_TEST_BINDS", "view"),
            ("AH_TEST_STATIC", if static_mode { "1" } else { "0" }),
            ("AH_TEST_SCRIPT", SCRIPT),
        ],
    );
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
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(child_lines(&stdout).any(|line| line == "sandbox"), "{hint}");
    assert!(
        child_lines(&stdout).any(|line| line == head.as_str()),
        "wrong repository: {hint}"
    );
    // Both postures bind the whole workspace from the snapshot.
    let sibling = "sibling-written";
    assert!(child_lines(&stdout).any(|line| line == sibling), "{hint}");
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
    external_git_directory(false, false, true);
}

#[test]
fn sandbox_keeps_gitfile_git_dir_isolated() {
    external_git_directory(true, false, true);
}

#[test]
fn sandbox_keeps_git_dir_with_external_alternates_isolated() {
    external_git_directory(false, true, true);
}

/// The dynamic posture (`ah agent start`'s) seals nothing; the view alone
/// keeps the commit and the sibling write off the host.
#[test]
fn a_dynamic_sandbox_keeps_symlink_git_dir_isolated() {
    external_git_directory(false, false, false);
}

#[test]
fn a_dynamic_sandbox_keeps_gitfile_git_dir_isolated() {
    external_git_directory(true, false, false);
}

/// In place (`--fs-snapshots disable`), a linked worktree whose repository is
/// elsewhere under the home directory binds the repository's common directory,
/// not their common ancestor (the home directory): Git commits, and nothing
/// else under that ancestor is writable.
#[test]
fn an_in_place_linked_worktree_leaves_external_git_metadata_unbound() {
    let fixture = tempfile::Builder::new()
        .prefix("git-linked-in-place-")
        .tempdir_in(fixture_dir())
        .unwrap();
    let (mut log, log_path) = test_log("sandbox-linked-in-place");
    let home = fixture.path().join("home");
    let repo = home.join("repo");
    init_repository(&repo, &mut log);
    let worktree = home.join("x");
    git(
        &repo,
        &["worktree", "add", "-q", worktree.to_str().unwrap()],
        &mut log,
    );
    let ah_home = tempfile::tempdir().unwrap();
    let script = format!(
        "if git -c core.hooksPath=/dev/null commit --allow-empty -qm sandbox; then exit 91; fi; echo refused; {}{}",
        probe(&home.join("sandbox-sibling")),
        probe(&repo.join("sandbox-main-worktree")),
    );
    let output = run_sandboxed(
        &worktree,
        &[
            ("AH_HOME", ah_home.path().to_str().unwrap()),
            ("HOME", home.to_str().unwrap()),
            ("AH_TEST_BINDS", "live:disable"),
            ("AH_TEST_STATIC", "1"),
            ("AH_TEST_SCRIPT", &script),
        ],
    );
    writeln!(log, "sandbox: {output:?}").unwrap();
    let hint = log_path.display();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "sandbox failed: {hint}");
    assert!(
        child_lines(&stdout).any(|line| line == "refused"),
        "Git must not write external metadata: {hint}"
    );
    for path in [
        home.join("sandbox-sibling"),
        repo.join("sandbox-main-worktree"),
    ] {
        assert!(
            child_lines(&stdout).any(|line| line == format!("sealed {}", path.display())),
            "{} must not be writable: {hint}",
            path.display()
        );
    }
    assert_eq!(
        git(&worktree, &["log", "-1", "--format=%s"], &mut log),
        "host",
        "{hint}"
    );
}

/// `ah agent start` on the Git provider: in worktree mode the working
/// directory is a linked worktree of the primary repository, in snapshot mode
/// one of a shadow repository, both under the cache in the home directory.
/// Their Git metadata's common ancestor with the worktree is the home
/// directory or the whole cache; none of it is bound, so the sandbox can write
/// the worktree and nothing beside it. `cache_known` false is a launch handed
/// the provider (the sandbox cannot recognise the cache path); true one handed
/// only the working directory (a daemon-started agent at a provider path).
fn git_provider_workspace_is_contained(snapshot_mode: bool, cache_known: bool) {
    use ah_fs_snapshots::{FsSnapshotProvider, WorkingCopyMode};
    let fixture = tempfile::Builder::new()
        .prefix("git-provider-agent-")
        .tempdir_in(fixture_dir())
        .unwrap();
    let (mut log, log_path) = test_log("sandbox-git-provider");
    let home = fixture.path().join("home");
    let repo = home.join("repo");
    init_repository(&repo, &mut log);
    let cache = home.join(".cache");
    let provider = ah_fs_snapshots::GitProvider::with_config(
        cache.join("ah/git-shadows"),
        cache.join("ah/git-worktrees"),
        false,
    );
    let mut workspace =
        provider.prepare_writable_workspace(&repo, WorkingCopyMode::Worktree).unwrap();
    if snapshot_mode {
        let snapshot = provider.snapshot_now(&workspace, Some("agent")).unwrap();
        workspace = provider.branch_from_snapshot(&snapshot, WorkingCopyMode::Worktree).unwrap();
    }
    let worktree = workspace.exec_path.canonicalize().unwrap();
    writeln!(log, "worktree: {}", worktree.display()).unwrap();
    let common = PathBuf::from(git(
        &worktree,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        &mut log,
    ));
    assert!(
        common.starts_with(&home) && !common.starts_with(&worktree),
        "the fixture's metadata lies outside the worktree: {}",
        common.display()
    );
    // The cache may be below a workspace declaration. It still contains
    // separate snapshot worktrees, not writable aliases of the live workspace.
    fs::write(home.join(".repro-workspace.toml"), "").unwrap();
    let cwd = worktree.join("sub");
    fs::create_dir(&cwd).unwrap();
    let ah_home = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let probes = [
        home.join("sandbox-sibling"),
        repo.join("sandbox-primary-worktree"),
        common.join("sandbox-common-dir"),
        cache.join("ah/sandbox-cache"),
    ];
    let script = format!(
        "{}{}",
        probe(&worktree.join("sandbox-worktree")),
        probes.iter().map(|path| probe(path)).collect::<String>()
    );
    let output = run_sandboxed(
        &cwd,
        &[
            ("AH_HOME", ah_home.path().to_str().unwrap()),
            ("HOME", home.to_str().unwrap()),
            (
                "AH_CACHE_HOME",
                if cache_known {
                    cache.to_str().unwrap()
                } else {
                    elsewhere.path().to_str().unwrap()
                },
            ),
            (
                "AH_TEST_BINDS",
                if cache_known { "live:none" } else { "live:git" },
            ),
            ("AH_TEST_STATIC", "1"),
            ("AH_TEST_SCRIPT", &script),
        ],
    );
    writeln!(log, "sandbox: {output:?}").unwrap();
    let hint = log_path.display();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "sandbox failed: {hint}");
    assert!(
        child_lines(&stdout)
            .any(|line| line == format!("written {}", worktree.join("sandbox-worktree").display())),
        "the worktree must be writable: {hint}"
    );
    for path in &probes {
        assert!(
            child_lines(&stdout).any(|line| line == format!("sealed {}", path.display())),
            "{} must not be writable: {hint}",
            path.display()
        );
    }
}

#[test]
fn an_agent_on_the_git_provider_in_worktree_mode_writes_only_its_worktree() {
    git_provider_workspace_is_contained(false, false);
}

#[test]
fn an_agent_on_the_git_provider_in_snapshot_mode_writes_only_its_worktree() {
    git_provider_workspace_is_contained(true, false);
}

#[test]
fn an_agent_at_a_git_provider_worktree_without_its_provider_writes_only_its_worktree() {
    git_provider_workspace_is_contained(false, true);
    git_provider_workspace_is_contained(true, true);
}

/// Run `script` in a static in-place sandbox (`--fs-snapshots disable`) at
/// `cwd` with the home directory `home`; the sandbox must succeed.
fn in_place_static(cwd: &Path, home: &Path, script: &str, log: &mut fs::File) -> String {
    let ah_home = tempfile::tempdir().unwrap();
    let output = run_sandboxed(
        cwd,
        &[
            ("AH_HOME", ah_home.path().to_str().unwrap()),
            ("HOME", home.to_str().unwrap()),
            ("AH_TEST_BINDS", "live:disable"),
            ("AH_TEST_STATIC", "1"),
            ("AH_TEST_SCRIPT", script),
        ],
    );
    writeln!(log, "sandbox: {output:?}").unwrap();
    assert!(output.status.success(), "sandbox failed: {output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn assert_probed(stdout: &str, outcome: &str, path: &Path, hint: &Path) {
    assert!(
        child_lines(stdout).any(|line| line == format!("{outcome} {}", path.display())),
        "{} must be {outcome}: {}",
        path.display(),
        hint.display()
    );
}

/// W6f: a Git toplevel fallback includes the parent worktree and nested repos.
#[test]
fn an_in_place_launch_in_a_subdirectory_writes_nested_repositories() {
    let fixture = tempfile::Builder::new()
        .prefix("git-subdirectory-in-place-")
        .tempdir_in(fixture_dir())
        .unwrap();
    let (mut log, log_path) = test_log("sandbox-subdirectory-in-place");
    let home = fixture.path().join("home");
    let outer = home.join("dev");
    init_repository(&outer, &mut log);
    init_repository(&outer.join("sib"), &mut log);
    let notes = outer.join("notes");
    fs::create_dir(&notes).unwrap();
    let script = format!(
        "git -c core.hooksPath=/dev/null commit --allow-empty -qm sandbox; echo committed; {}{}{}",
        probe(&notes.join("planted")),
        probe(&outer.join("sib/planted")),
        probe(&outer.join("planted")),
    );
    let stdout = in_place_static(&notes, &home, &script, &mut log);
    assert!(
        child_lines(&stdout).any(|line| line == "committed"),
        "Git must commit in place: {}",
        log_path.display()
    );
    assert_probed(&stdout, "written", &notes.join("planted"), &log_path);
    assert_probed(&stdout, "written", &outer.join("sib/planted"), &log_path);
    assert_probed(&stdout, "written", &outer.join("planted"), &log_path);
    assert_eq!(
        git(&outer, &["log", "-1", "--format=%s"], &mut log),
        "sandbox"
    );
}

/// A repo-tool workspace with members `x` and `y`, each Git directory in
/// `.repo/projects` with its `objects` and `rr-cache` linked into
/// `.repo/project-objects`, as `repo` lays them out.
fn repo_tool_workspace(dev: &Path, log: &mut fs::File) {
    for project in ["x", "y"] {
        let member = dev.join(project);
        init_repository(&member, log);
        let git_dir = dev.join(".repo/projects").join(format!("{project}.git"));
        let store = dev.join(".repo/project-objects").join(format!("{project}.git"));
        fs::create_dir_all(git_dir.parent().unwrap()).unwrap();
        fs::create_dir_all(store.join("rr-cache")).unwrap();
        fs::rename(member.join(".git"), &git_dir).unwrap();
        fs::rename(git_dir.join("objects"), store.join("objects")).unwrap();
        for name in ["objects", "rr-cache"] {
            std::os::unix::fs::symlink(
                format!("../../project-objects/{project}.git/{name}"),
                git_dir.join(name),
            )
            .unwrap();
        }
        std::os::unix::fs::symlink(
            format!("../.repo/projects/{project}.git"),
            member.join(".git"),
        )
        .unwrap();
    }
}

/// In place in a repo-tool member, Git commits and rerere can record: the
/// whole workspace, including siblings and project-objects, is writable.
#[test]
fn an_in_place_repo_tool_member_binds_its_rr_cache() {
    let fixture = tempfile::Builder::new()
        .prefix("git-repo-tool-in-place-")
        .tempdir_in(fixture_dir())
        .unwrap();
    let (mut log, log_path) = test_log("sandbox-repo-tool-in-place");
    let home = fixture.path().join("home");
    let dev = home.join("dev");
    repo_tool_workspace(&dev, &mut log);
    let x = dev.join("x");
    let store = dev.join(".repo/project-objects/x.git");
    let script = format!(
        "git -c core.hooksPath=/dev/null commit --allow-empty -qm sandbox; echo committed; {}{}{}",
        probe(&store.join("rr-cache/planted")),
        probe(&store.join("planted")),
        probe(&dev.join("y/planted")),
    );
    let stdout = in_place_static(&x, &home, &script, &mut log);
    assert!(
        child_lines(&stdout).any(|line| line == "committed"),
        "Git must commit in place: {}",
        log_path.display()
    );
    assert_probed(
        &stdout,
        "written",
        &store.join("rr-cache/planted"),
        &log_path,
    );
    assert_probed(&stdout, "written", &store.join("planted"), &log_path);
    assert_probed(&stdout, "written", &dev.join("y/planted"), &log_path);
}

/// An earlier in-place agent can rewrite the links in the Git directory it was
/// given; Git accepts any directory as `objects`. The next in-place launch
/// must leave external metadata sealed. Internal project metadata is already
/// part of the writable workspace, regardless of per-repository ownership.
#[test]
fn an_in_place_launch_does_not_bind_a_retargeted_object_store_or_git_directory() {
    let fixture = tempfile::Builder::new()
        .prefix("git-retargeted-in-place-")
        .tempdir_in(fixture_dir())
        .unwrap();
    let (mut log, log_path) = test_log("sandbox-retargeted-in-place");
    let home = fixture.path().join("home");
    let secret = home.join("secret");
    fs::create_dir_all(&secret).unwrap();

    let plain = home.join("plain");
    init_repository(&plain, &mut log);
    fs::rename(plain.join(".git/objects"), home.join("plain-objects")).unwrap();
    std::os::unix::fs::symlink(&secret, plain.join(".git/objects")).unwrap();
    let stdout = in_place_static(&plain, &home, &probe(&secret.join("planted")), &mut log);
    assert_probed(&stdout, "sealed", &secret.join("planted"), &log_path);

    let dev = home.join("dev");
    repo_tool_workspace(&dev, &mut log);
    let x = dev.join("x");
    let objects = dev.join(".repo/projects/x.git/objects");
    let y_objects = dev.join(".repo/project-objects/y.git/objects");
    fs::remove_file(&objects).unwrap();
    std::os::unix::fs::symlink("../../project-objects/y.git/objects", &objects).unwrap();
    let stdout = in_place_static(&x, &home, &probe(&y_objects.join("planted")), &mut log);
    assert_probed(&stdout, "written", &y_objects.join("planted"), &log_path);

    fs::remove_file(&objects).unwrap();
    std::os::unix::fs::symlink("../../project-objects/x.git/objects", &objects).unwrap();
    fs::remove_file(x.join(".git")).unwrap();
    std::os::unix::fs::symlink("../.repo/projects/y.git", x.join(".git")).unwrap();
    let y_git = dev.join(".repo/projects/y.git");
    let stdout = in_place_static(&x, &home, &probe(&y_git.join("planted")), &mut log);
    assert_probed(&stdout, "written", &y_git.join("planted"), &log_path);
    let outside = home.join("outside");
    init_repository(&outside, &mut log);
    fs::remove_file(x.join(".git")).unwrap();
    fs::write(
        x.join(".git"),
        format!("gitdir: {}\n", outside.join(".git").display()),
    )
    .unwrap();
    let planted = outside.join(".git/planted");
    let stdout = in_place_static(&x, &home, &probe(&planted), &mut log);
    assert_probed(&stdout, "sealed", &planted, &log_path);
}

/// W6f: multi-repository work items need the complete manifest workspace,
/// even when the agent starts below a member repository's root.
#[derive(Clone, Copy)]
enum WorkspaceMode {
    InPlace,
    SnapshotView,
    Zfs,
    InheritedBinds,
    InheritedCli,
}

fn whole_workspace_is_writable(mode: WorkspaceMode) {
    let zfs = matches!(mode, WorkspaceMode::Zfs);
    let inherited = matches!(
        mode,
        WorkspaceMode::InheritedBinds | WorkspaceMode::InheritedCli
    );
    let copied_view = matches!(mode, WorkspaceMode::SnapshotView);
    let fixture = tempfile::Builder::new()
        .prefix("w6f-workspace-")
        .tempdir_in(fixture_dir())
        .unwrap();
    let (mut log, log_path) = test_log("w6f-workspace");
    let home = fixture.path();
    let ws = home.join("ws");
    init_repository(&ws, &mut log);
    fs::write(ws.join(".repro-workspace.toml"), "").unwrap();
    repo_tool_workspace(&ws, &mut log);
    let nested = ws.join("x/nested");
    init_repository(&nested, &mut log);
    let cwd = ws.join("x/sub");
    fs::create_dir(&cwd).unwrap();
    let secret = home.join("secret");
    init_repository(&secret, &mut log);
    let mut script = String::new();
    for repo in [&ws, &ws.join("y"), &nested] {
        script.push_str(&format!(
            "printf changed > '{0}/w6f'; git -C '{0}' add w6f; git -C '{0}' -c core.hooksPath=/dev/null commit -qm w6f; ",
            repo.display()
        ));
    }
    script.push_str(&format!("test \"$PWD\" = '{}'; ", cwd.display()));
    script.push_str(&probe(&secret.join("planted")));
    // Retarget writable Git pointers at an external directory. Neither the
    // direct name nor access through the pointer may become writable.
    let objects = ws.join(".repo/projects/y.git/objects");
    script.push_str(&format!(
        "rm '{0}'; ln -s '{1}' '{0}'; ",
        objects.display(),
        secret.display()
    ));
    script.push_str(&probe(&objects.join("planted")));
    script.push_str(&format!(
        "rm '{0}'; ln -s ../../project-objects/y.git/objects '{0}'; ",
        objects.display()
    ));
    script.push_str(&format!(
        "rm '{0}/y/.git'; printf 'gitdir: {1}/.git\\n' > '{0}/y/.git'; git -C '{0}/y' rev-parse HEAD >/dev/null; if git -C '{0}/y' -c core.hooksPath=/dev/null commit --allow-empty -qm escaped 2>/dev/null; then exit 91; fi; rm '{0}/y/.git'; ln -s ../.repo/projects/y.git '{0}/y/.git'; ",
        ws.display(), secret.display()
    ));
    let snapshot = tempfile::Builder::new().prefix("w6f-view-").tempdir_in(fixture_dir()).unwrap();
    if copied_view {
        let output = Command::new("cp")
            .args(["-a", "--reflink=auto"])
            .arg(ws.join("."))
            .arg(snapshot.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "copy view: {output:?}");
        let view = ah_cli::branch_context::plan_workspace_branch_view(
            &snapshot.path().join("x/sub"),
            &cwd,
            "zfs",
        )
        .unwrap();
        assert_eq!(
            view.visible_path(),
            ws,
            "branch identity must name the whole workspace"
        );
        assert_eq!(view.provider_path(), snapshot.path());
    }
    let stdout = if zfs || inherited || copied_view {
        let ah_home = tempfile::Builder::new()
            .prefix("w6f-ah-home-")
            .tempdir_in(fixture_dir())
            .unwrap();
        let identity = ah_cli::branch_context::directory_identity(&ws).unwrap();
        let daemon_socket = daemon_socket();
        let mut env = vec![
            ("AH_HOME", ah_home.path().to_str().unwrap()),
            ("HOME", home.to_str().unwrap()),
            ("AH_TEST_BINDS", "live:disable"),
            ("AH_TEST_STATIC", "1"),
            ("AH_TEST_SCRIPT", &script),
            ("AH_FS_SNAPSHOTS_DAEMON_SOCKET", daemon_socket.as_str()),
        ];
        if zfs || matches!(mode, WorkspaceMode::InheritedCli) {
            env.push(("AH_TEST_ZFS", "1"));
        }
        if copied_view {
            env.extend([
                ("AH_TEST_BINDS", "view"),
                ("AH_TEST_VIEW", snapshot.path().to_str().unwrap()),
            ]);
        }
        if inherited {
            // A verified branch root wins even over a marker nearer the cwd.
            fs::write(ws.join("x/.ah-workspace"), "").unwrap();
            env.extend([
                ("AH_BRANCH_PATH", ws.to_str().unwrap()),
                ("AH_BRANCH_EXEC_PATH", ws.to_str().unwrap()),
                ("AH_BRANCH_EXEC_INODE", identity.as_str()),
                ("AH_BRANCH_PROVIDER", "zfs"),
            ]);
        }
        let output = run_sandboxed(&cwd, &env);
        writeln!(log, "sandbox: {output:?}").unwrap();
        assert!(
            output.status.success(),
            "ZFS sandbox failed: {}",
            log_path.display()
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    } else {
        in_place_static(&cwd, home, &script, &mut log)
    };
    assert_probed(&stdout, "sealed", &secret.join("planted"), &log_path);
    assert_probed(&stdout, "sealed", &objects.join("planted"), &log_path);
    for repo in [&ws, &ws.join("y"), &nested] {
        if zfs || copied_view {
            assert_eq!(git(repo, &["log", "-1", "--format=%s"], &mut log), "host");
            assert!(!repo.join("w6f").exists(), "snapshot write reached source");
        } else {
            assert_eq!(git(repo, &["log", "-1", "--format=%s"], &mut log), "w6f");
            assert_eq!(fs::read_to_string(repo.join("w6f")).unwrap(), "changed");
        }
    }
}

#[test]
fn w6f_in_place_whole_workspace_is_writable() {
    whole_workspace_is_writable(WorkspaceMode::InPlace);
}

#[test]
fn w6f_zfs_whole_workspace_is_writable() {
    whole_workspace_is_writable(WorkspaceMode::Zfs);
}

#[test]
fn w6f_verified_branch_root_overrides_nearer_workspace_marker() {
    whole_workspace_is_writable(WorkspaceMode::InheritedBinds);
}

/// The real bind/namespace path, with a copied view, isolates snapshot policy
/// from provider allocation; the separate ZFS test still requires real ZFS.
#[test]
fn w6f_snapshot_view_whole_workspace_is_writable() {
    whole_workspace_is_writable(WorkspaceMode::SnapshotView);
}

/// Full CLI coverage also requires memory-controller delegation, like the
/// real ZFS CLI case. Keep this test distinct from the bind-policy coverage.
#[test]
fn w6f_inherited_branch_cli_preserves_launch_cwd() {
    whole_workspace_is_writable(WorkspaceMode::InheritedCli);
}

/// Host-only CLI regression: allocate from a member cwd, then inherit the
/// branch into a static sandbox. No provider or namespace is mocked.
#[test]
fn w6g_member_created_branch_static_workspace_commits() {
    member_created_branch_static_workspace_commits(false);
}

#[test]
fn w6g_member_create_exec_static_workspace_commits() {
    member_created_branch_static_workspace_commits(true);
}

fn member_created_branch_static_workspace_commits(create_exec: bool) {
    let fixture = tempfile::Builder::new().prefix("w6g-").tempdir_in(fixture_dir()).unwrap();
    let (mut log, log_path) = test_log("w6g-member-created");
    let ws = fixture.path().join("ws");
    init_repository(&ws, &mut log);
    fs::write(ws.join(".repro-workspace.toml"), "").unwrap();
    repo_tool_workspace(&ws, &mut log);
    let nested = ws.join("x/nested");
    init_repository(&nested, &mut log);
    let cwd = ws.join("x/sub");
    fs::create_dir_all(&cwd).unwrap();
    let home = fixture.path().join("ah-home");
    fs::create_dir_all(&home).unwrap();
    let ah = Path::new(env!("CARGO_BIN_EXE_ah"));
    let command = || branch_command(&home);
    let mut script = format!(
        "test \"$AH_BRANCH_PATH\" = '{}'; test \"$PWD\" = '{}'; ",
        ws.display(),
        cwd.display()
    );
    for repo in [&ws, &ws.join("y"), &ws.join("x"), &nested] {
        script.push_str(&format!(
            "printf changed > '{0}/w6g'; git -C '{0}' add w6g; git -C '{0}' -c core.hooksPath=/dev/null commit -qm w6g; test \"$(git -C '{0}' log -1 --format=%s)\" = w6g; ", repo.display()));
    }
    let name = format!("w6g-{}", uuid::Uuid::new_v4());
    let mut launch = command();
    if create_exec {
        launch.current_dir(&cwd).args([
            "branch",
            "create",
            "--fs-snapshots",
            "zfs",
            "--working-copy",
            "cow-overlay",
            "--name",
            &name,
            "--exec",
        ]);
    } else {
        let created = command()
            .current_dir(&cwd)
            .args([
                "branch",
                "create",
                "--json",
                "--fs-snapshots",
                "zfs",
                "--working-copy",
                "cow-overlay",
                "--name",
                &name,
            ])
            .output()
            .unwrap();
        writeln!(log, "create: {created:?}").unwrap();
        assert!(created.status.success(), "create: {}", log_path.display());
        launch.args(["branch", "exec", &name, "--"]);
    }
    let output = launch
        .arg(ah)
        .args(["sandbox", "--mode", "static", "--", "sh", "-ec", &script])
        .output()
        .unwrap();
    writeln!(log, "exec: {output:?}").unwrap();
    let deleted = command().args(["branch", "delete", &name]).output().unwrap();
    writeln!(log, "delete: {deleted:?}").unwrap();
    assert!(
        output.status.success(),
        "static probe: {}",
        log_path.display()
    );
    assert!(deleted.status.success(), "delete: {}", log_path.display());
    for repo in [&ws, &ws.join("y"), &ws.join("x"), &nested] {
        assert!(
            !repo.join("w6g").exists(),
            "branch write reached source: {}",
            log_path.display()
        );
        assert_eq!(git(repo, &["log", "-1", "--format=%s"], &mut log), "host");
    }
}

fn branch_command(home: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("AH_BRANCH_") {
            cmd.env_remove(key);
        }
    }
    cmd.env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", daemon_socket())
        .env("AH_HOME", home)
        .env("AH_CACHE_HOME", home.join("cache"))
        .env_remove("AH_SNAPSHOT_PROVIDER")
        .env_remove("AH_SNAPSHOT_CLEANUP_TOKEN")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .env_remove("AH_API_BASE_URL");
    cmd
}

#[test]
fn w6h_branch_command_has_daemon_socket() {
    let command = branch_command(Path::new("unused-test-home"));
    let expected = std::env::var_os("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
        .unwrap_or_else(|| "/run/agentharborfsd/ah-fs-snapshots-daemon".into());
    let (mut log, path) = test_log("w6h-socket");
    writeln!(log, "{command:?}").unwrap();
    assert_eq!(
        command
            .get_envs()
            .find(|(key, _)| *key == "AH_FS_SNAPSHOTS_DAEMON_SOCKET")
            .and_then(|(_, value)| value),
        Some(expected.as_os_str()),
        "{}",
        path.display()
    );
}

/// Real persistent ZFS branch, entered in fresh CLI processes after the live
/// source changes. No provider, catalog, or namespace is mocked.
#[test]
fn w6h_saved_branch_survives_source_changes() {
    let (mut log, path) = test_log("w6h-saved-branch");
    let fixture = tempfile::Builder::new()
        .prefix("w6h-")
        .tempdir_in(path.parent().unwrap())
        .unwrap();
    let ws = fixture.path().join("ws");
    init_repository(&ws, &mut log);
    fs::write(ws.join(".repro-workspace.toml"), "").unwrap();
    let ws = ws.canonicalize().unwrap();
    let cwd = ws.join("x/sub");
    fs::create_dir_all(&cwd).unwrap();
    let home = fixture.path().join("home");
    fs::create_dir_all(&home).unwrap();
    let name = format!("w6h-{}", uuid::Uuid::new_v4());
    let created = branch_command(&home)
        .current_dir(&cwd)
        .args([
            "branch",
            "create",
            "--fs-snapshots",
            "zfs",
            "--working-copy",
            "cow-overlay",
            "--name",
            &name,
        ])
        .output()
        .unwrap();
    writeln!(log, "create: {created:?}").unwrap();
    assert!(created.status.success(), "{}", path.display());
    fs::write(ws.join("x/.repro-workspace.toml"), "").unwrap();
    let script = format!(
        "test \"$AH_BRANCH_PATH\" = '{}'; test \"$PWD\" = '{}'; printf recovered",
        ws.display(),
        cwd.display()
    );
    let marker = branch_command(&home)
        .args(["branch", "exec", &name, "--", "sh", "-ec", &script])
        .output()
        .unwrap();
    writeln!(log, "marker added: {marker:?}").unwrap();
    fs::remove_dir_all(&cwd).unwrap();
    let mut results = vec![marker];
    for verb in ["exec", "enter"] {
        let output = branch_command(&home)
            .args(["branch", verb, &name, "--", "sh", "-ec", &script])
            .output()
            .unwrap();
        writeln!(log, "removed source {verb}: {output:?}").unwrap();
        results.push(output);
    }
    let deleted = branch_command(&home).args(["branch", "delete", &name]).output().unwrap();
    writeln!(log, "delete: {deleted:?}").unwrap();
    for output in results {
        assert!(output.status.success(), "{}", path.display());
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "recovered",
            "{}",
            path.display()
        );
    }
    assert!(deleted.status.success(), "{}", path.display());
}

fn daemon_socket() -> String {
    std::env::var("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
        .unwrap_or_else(|_| "/run/agentharborfsd/ah-fs-snapshots-daemon".into())
}

/// SDS7 (`specs/Sensitive-Data-Sources.md` § "Directory sources"): in the
/// real Linux sandbox, in both postures, a directory data source the session
/// is not granted is hidden (its file cannot be read or listed), and a
/// granted one is visible at its own path and read-only, even when it lies
/// inside the writable workspace. The same run without the exposure is the
/// negative control: both directories are then readable and the workspace
/// one writable, so the hiding and the seal are the exposure's doing.
///
/// No mock: the fixtures are real directories, the sandbox is
/// `ah_cli::sandbox::create_sandbox` in user and mount namespaces.
#[test]
fn sds7_directory_sources_are_hidden_unless_granted_and_then_read_only() {
    for static_mode in [false, true] {
        let fixture =
            tempfile::Builder::new().prefix("sds7-dir-").tempdir_in(fixture_dir()).unwrap();
        let (mut log, log_path) = test_log("sds7-directory-sources");
        let ws = fixture.path().join("ws");
        init_repository(&ws, &mut log);
        let finance = fixture.path().join("finance-fixture");
        fs::create_dir_all(&finance).unwrap();
        fs::write(finance.join("ledger.txt"), "invented ledger line\n").unwrap();
        // A granted directory inside the writable workspace.
        let notes = ws.join("notes-fixture");
        fs::create_dir_all(&notes).unwrap();
        fs::write(notes.join("note.txt"), "invented note\n").unwrap();
        let script = format!(
            "if cat '{0}/ledger.txt' >/dev/null 2>&1; then echo 'hidden-readable'; else echo 'hidden-unreadable'; fi; \
             if [ -n \"$(ls -A '{0}' 2>/dev/null)\" ]; then echo 'hidden-listed'; else echo 'hidden-empty'; fi; \
             if cat '{1}/note.txt' >/dev/null 2>&1; then echo 'granted-readable'; else echo 'granted-unreadable'; fi; \
             {2}",
            finance.display(),
            notes.display(),
            probe(&notes.join("new-note.txt")),
        );
        let static_flag = if static_mode { "1" } else { "0" };
        let hidden = finance.display().to_string();
        let read_only = notes.display().to_string();
        let mut runs = Vec::new();
        for exposed in [true, false] {
            let mut env = vec![
                ("AH_TEST_BINDS", "live:none"),
                ("AH_TEST_STATIC", static_flag),
                ("AH_TEST_SCRIPT", script.as_str()),
            ];
            if exposed {
                env.push(("AH_TEST_DATA_SOURCE_HIDDEN", hidden.as_str()));
                env.push(("AH_TEST_DATA_SOURCE_READ_ONLY", read_only.as_str()));
            }
            let output = run_sandboxed(&ws, &env);
            writeln!(log, "static={static_mode} exposed={exposed}: {output:?}").unwrap();
            assert!(
                output.status.success(),
                "sandbox run: {}",
                log_path.display()
            );
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            runs.push(child_lines(&stdout).map(str::to_owned).collect::<Vec<_>>());
        }
        let written = format!("written {}", notes.join("new-note.txt").display());
        let sealed = format!("sealed {}", notes.join("new-note.txt").display());
        let exposed = &runs[0];
        for expected in [
            "hidden-unreadable",
            "hidden-empty",
            "granted-readable",
            sealed.as_str(),
        ] {
            assert!(
                exposed.iter().any(|line| line == expected),
                "static={static_mode}: missing {expected:?} in {exposed:?} ({})",
                log_path.display()
            );
        }
        let control = &runs[1];
        for expected in [
            "hidden-readable",
            "hidden-listed",
            "granted-readable",
            written.as_str(),
        ] {
            assert!(
                control.iter().any(|line| line == expected),
                "static={static_mode}: the control lacks {expected:?} in {control:?} ({})",
                log_path.display()
            );
        }
        assert!(
            finance.join("ledger.txt").exists(),
            "the host file is untouched"
        );
    }
}
