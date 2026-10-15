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
    let cwd = std::env::current_dir().unwrap();
    // What production binds: the launch directory, writable, and each Git
    // metadata directory outside it on its own; the cwd is unchanged.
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

/// Run `sandbox_command_child` in `cwd`, in its own child cgroup.
fn run_sandboxed(cwd: &Path, env: &[(&str, &str)]) -> Output {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};
    let scope = nested_scope();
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
        )
        .current_dir(cwd);
    for (key, value) in env {
        command.env(key, value);
    }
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
    let path =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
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
    // A workspace marker on the member does not bound the boundary (nor does
    // this source checkout); the Git directory widens it to the fixture root.
    fs::write(repo.join(".ah-workspace"), "").unwrap();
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
    assert!(stdout.lines().any(|line| line == "sandbox"), "{hint}");
    assert!(
        // libtest prints "test sandbox_command_child ... " before the
        // child's first line, so match the end of a line.
        stdout.lines().any(|line| line.ends_with(head.as_str())),
        "wrong repository: {hint}"
    );
    // Static mode binds the Git metadata, each directory on its own, never
    // the boundary: a sibling of the launch directory stays sealed. The
    // dynamic posture seals nothing; the sibling lands in the view.
    let sibling = if static_mode {
        "sibling-sealed"
    } else {
        "sibling-written"
    };
    assert!(stdout.lines().any(|line| line == sibling), "{hint}");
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
fn an_in_place_linked_worktree_binds_its_git_metadata_not_the_home_directory() {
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
        "git -c core.hooksPath=/dev/null commit --allow-empty -qm sandbox; echo committed; {}{}",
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
        stdout.lines().any(|line| line == "committed"),
        "Git must commit in place: {hint}"
    );
    for path in [
        home.join("sandbox-sibling"),
        repo.join("sandbox-main-worktree"),
    ] {
        assert!(
            stdout.lines().any(|line| line == format!("sealed {}", path.display())),
            "{} must not be writable: {hint}",
            path.display()
        );
    }
    assert_eq!(
        git(&worktree, &["log", "-1", "--format=%s"], &mut log),
        "sandbox",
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
        &worktree,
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
        stdout
            .lines()
            .any(|line| line == format!("written {}", worktree.join("sandbox-worktree").display())),
        "the worktree must be writable: {hint}"
    );
    for path in &probes {
        assert!(
            stdout.lines().any(|line| line == format!("sealed {}", path.display())),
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
        stdout.lines().any(|line| line == format!("{outcome} {}", path.display())),
        "{} must be {outcome}: {}",
        path.display(),
        hint.display()
    );
}

/// In place from a subdirectory of a repository, Git commits, and neither the
/// worktree above the launch directory nor a repository nested in it is
/// writable: `~/m/dev` is itself a repository holding ~150 others.
#[test]
fn an_in_place_launch_in_a_subdirectory_binds_no_nested_repository() {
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
        stdout.lines().any(|line| line == "committed"),
        "Git must commit in place: {}",
        log_path.display()
    );
    assert_probed(&stdout, "written", &notes.join("planted"), &log_path);
    assert_probed(&stdout, "sealed", &outer.join("sib/planted"), &log_path);
    assert_probed(&stdout, "sealed", &outer.join("planted"), &log_path);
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
/// project's `rr-cache` in `project-objects` is bound. Its siblings are not.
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
        stdout.lines().any(|line| line == "committed"),
        "Git must commit in place: {}",
        log_path.display()
    );
    assert_probed(
        &stdout,
        "written",
        &store.join("rr-cache/planted"),
        &log_path,
    );
    assert_probed(&stdout, "sealed", &store.join("planted"), &log_path);
    assert_probed(&stdout, "sealed", &dev.join("y/planted"), &log_path);
}

/// An earlier in-place agent can rewrite the links in the Git directory it was
/// given; Git accepts any directory as `objects`. The next in-place launch
/// must not bind what they name: a directory of the home directory, another
/// project's object store, or (through `.git`) another project's Git
/// directory. Git then cannot write there, and nothing is planted.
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
    assert_probed(&stdout, "sealed", &y_objects.join("planted"), &log_path);

    fs::remove_file(&objects).unwrap();
    std::os::unix::fs::symlink("../../project-objects/x.git/objects", &objects).unwrap();
    fs::remove_file(x.join(".git")).unwrap();
    std::os::unix::fs::symlink("../.repo/projects/y.git", x.join(".git")).unwrap();
    let y_git = dev.join(".repo/projects/y.git");
    let stdout = in_place_static(&x, &home, &probe(&y_git.join("planted")), &mut log);
    assert_probed(&stdout, "sealed", &y_git.join("planted"), &log_path);
}
